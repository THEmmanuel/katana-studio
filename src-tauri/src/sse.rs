//! Hand-rolled upstream SSE / OpenAI-compatible streaming parser.
//!
//! `eventsource-stream` is not vendored (offline), so this implements the
//! WHATWG event-stream subset llama.cpp / vLLM / Ollama emit:
//! `data:` lines (with or without space), multi-line data joined with
//! `\n`, `:` comment keep-alives, `event:`/`id:`/`retry:` ignored,
//! `[DONE]` sentinel, and tolerant handling of malformed JSON chunks.

/// One classified chunk from the upstream model stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamEvent {
    /// `delta.reasoning_content` / `delta.reasoning` (thinking models).
    Reasoning(String),
    /// `delta.content` visible text.
    Content(String),
    /// One fragment of a streamed native tool call.
    ToolDelta {
        index: i64,
        call_id: Option<String>,
        name: Option<String>,
        arguments: String,
    },
    /// Token usage (final chunk of many servers).
    Usage {
        prompt_tokens: i64,
        completion_tokens: i64,
        cached_tokens: i64,
    },
    /// `choices[0].finish_reason` (`stop`, `tool_calls`, ...).
    Finish(String),
    /// The literal `data: [DONE]` sentinel.
    Done,
}

/// Incremental SSE parser: push raw text as bytes arrive; events come back
/// as soon as a blank-line-terminated block completes.
#[derive(Debug, Default)]
pub struct SseParser {
    buf: String,
    /// Fallback tool-call index counter for streams that omit `index`.
    next_tool_index: i64,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk of the HTTP response body (any framing boundary).
    pub fn push(&mut self, chunk: &str) -> Vec<UpstreamEvent> {
        let normalized = chunk.replace("\r\n", "\n");
        self.buf.push_str(&normalized);
        let mut out = Vec::new();
        loop {
            match self.buf.find("\n\n") {
                Some(pos) => {
                    let block: String = self.buf.chars().take(pos).collect();
                    self.buf = self.buf.chars().skip(pos).skip(2).collect();
                    out.extend(self.parse_block(&block));
                }
                None => break,
            }
        }
        out
    }

    /// End of stream: flush a final block that lacked its trailing blank line.
    pub fn finish(&mut self) -> Vec<UpstreamEvent> {
        let mut out = Vec::new();
        let rest = std::mem::take(&mut self.buf);
        let trimmed = rest.trim_end_matches('\n');
        if !trimmed.is_empty() {
            out.extend(self.parse_block(trimmed));
        }
        out
    }
}

impl SseParser {
    /// Parse one blank-line-delimited SSE block into events.
    fn parse_block(&mut self, block: &str) -> Vec<UpstreamEvent> {
        let mut data_lines: Vec<&str> = Vec::new();
        for line in block.split('\n') {
            if line.is_empty() || line.starts_with(':') {
                continue; // keep-alive comment / stray blank
            }
            if let Some(rest) = line.strip_prefix("data:") {
                let v = rest.strip_prefix(' ').unwrap_or(rest);
                data_lines.push(v);
            }
            // event:/id:/retry: intentionally ignored
        }
        if data_lines.is_empty() {
            return Vec::new();
        }
        let data = data_lines.join("\n");
        if data.trim() == "[DONE]" {
            return vec![UpstreamEvent::Done];
        }
        self.parse_data(&data)
    }

    /// Parse one SSE `data:` payload (an OpenAI chat.completion.chunk JSON).
    fn parse_data(&mut self, data: &str) -> Vec<UpstreamEvent> {
        let v: serde_json::Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => return Vec::new(), // malformed chunk: skip, never panic
        };
        let mut out = Vec::new();
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            out.push(UpstreamEvent::Usage {
                prompt_tokens: u.get("prompt_tokens").and_then(|x| x.as_i64()).unwrap_or(0),
                completion_tokens: u.get("completion_tokens").and_then(|x| x.as_i64()).unwrap_or(0),
                cached_tokens: u
                    .pointer("/prompt_tokens_details/cached_tokens")
                    .and_then(|x| x.as_i64())
                    .unwrap_or(0),
            });
        }
        let choices = match v.get("choices").and_then(|c| c.as_array()) {
            Some(c) => c.clone(),
            None => return out,
        };
        for choice in choices {
            if let Some(fr) = choice.get("finish_reason").and_then(|x| x.as_str()) {
                out.push(UpstreamEvent::Finish(fr.to_string()));
            }
            let delta = match choice.get("delta").filter(|d| d.is_object()) {
                Some(d) => d,
                None => continue,
            };
            for key in ["reasoning_content", "reasoning"] {
                if let Some(s) = delta.get(key).and_then(|x| x.as_str()) {
                    if !s.is_empty() {
                        out.push(UpstreamEvent::Reasoning(s.to_string()));
                        break;
                    }
                }
            }
            if let Some(s) = delta.get("content").and_then(|x| x.as_str()) {
                if !s.is_empty() {
                    out.push(UpstreamEvent::Content(s.to_string()));
                }
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(|x| x.as_array()) {
                for tc in tcs {
                    self.push_tool_delta(&mut out, tc);
                }
            }
        }
        out
    }

    fn push_tool_delta(&mut self, out: &mut Vec<UpstreamEvent>, tc: &serde_json::Value) {
        let index = tc.get("index").and_then(|x| x.as_i64());
        let call_id = tc.get("id").and_then(|x| x.as_str()).map(str::to_string);
        let (name, arguments) = match tc.get("function") {
            Some(f) => (
                f.get("name").and_then(|x| x.as_str()).map(str::to_string),
                f.get("arguments").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            ),
            None => (None, String::new()),
        };
        let idx = index.unwrap_or_else(|| {
            let i = self.next_tool_index;
            self.next_tool_index += 1;
            i
        });
        out.push(UpstreamEvent::ToolDelta {
            index: idx,
            call_id,
            name,
            arguments,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(pieces: &[&str]) -> Vec<UpstreamEvent> {
        let mut p = SseParser::new();
        let mut out = Vec::new();
        for c in pieces {
            out.extend(p.push(c));
        }
        out.extend(p.finish());
        out
    }

    const CONTENT_CHUNK: &str = r#"data: {"choices":[{"delta":{"content":"hi"}}]}"#;

    #[test]
    fn data_with_and_without_space() {
        let ev = feed(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n",
            "data:{\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\n",
        ]);
        assert_eq!(
            ev,
            vec![
                UpstreamEvent::Content("a".into()),
                UpstreamEvent::Content("b".into()),
            ]
        );
    }

    #[test]
    fn multi_line_data_joined() {
        // Per SSE spec: one event = multiple data: lines (no blank line
        // between them); joined with \n the JSON parses.
        let ev = feed(&["data: {\"choices\":\ndata: [{\"delta\":{\"content\":\"x\"}}]}\n\n"]);
        assert_eq!(ev, vec![UpstreamEvent::Content("x".into())]);
    }

    #[test]
    fn comments_and_done() {
        let ev = feed(&[": keep-alive\n\n", "data: [DONE]\n\n"]);
        assert_eq!(ev, vec![UpstreamEvent::Done]);
    }

    #[test]
    fn reasoning_content_and_reasoning_keys() {
        let ev = feed(&[
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning\":\"also\"}}]}\n\n",
        ]);
        assert_eq!(
            ev,
            vec![
                UpstreamEvent::Reasoning("think".into()),
                UpstreamEvent::Reasoning("also".into()),
            ]
        );
    }

    #[test]
    fn tool_call_deltas_with_index() {
        let first = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\"}}]}}]}\n\n";
        let second = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\":\\\"a.rs\\\"\"}}]}}]}\n\n";
        let mut p = SseParser::new();
        let ev1 = p.push(first);
        let ev2 = p.push(second);
        assert!(ev1.iter().any(|e| matches!(e, UpstreamEvent::ToolDelta { name: Some(n), call_id: Some(id), .. } if n == "read_file" && id == "c1")), "{ev1:?}");
        assert!(ev2.iter().any(|e| matches!(e, UpstreamEvent::ToolDelta { index: 0, arguments, .. } if arguments.contains("a.rs"))), "{ev2:?}");
    }

    #[test]
    fn tool_call_fallback_index_counter() {
        let ev = feed(&[
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"name\":\"x\"}}]}}]}\n\n",
        ]);
        assert!(matches!(&ev[0], UpstreamEvent::ToolDelta { index: 0, .. }));
    }

    #[test]
    fn finish_reason_and_usage() {
        let ev = feed(&[
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":34}}\n\n",
        ]);
        assert_eq!(ev, vec![
            UpstreamEvent::Usage { prompt_tokens: 12, completion_tokens: 34, cached_tokens: 0 },
            UpstreamEvent::Finish("tool_calls".into()),
        ]);
    }

    #[test]
    fn trailing_block_without_blank_line() {
        let ev = feed(&[CONTENT_CHUNK]);
        assert_eq!(ev, vec![UpstreamEvent::Content("hi".into())]);
    }

    #[test]
    fn malformed_json_skipped_not_panicking() {
        let ev = feed(&["data: {not json\n\n", CONTENT_CHUNK, "\n\n"]);
        assert_eq!(ev, vec![UpstreamEvent::Content("hi".into())]);
    }

    #[test]
    fn crlf_normalization() {
        let ev = feed(&["data: {\"choices\":[{\"delta\":{\"content\":\"crlf\"}}]}\r\n\r\n"]);
        assert_eq!(ev, vec![UpstreamEvent::Content("crlf".into())]);
    }

    #[test]
    fn event_split_across_chunks() {
        let ev = feed(&["data: {\"choices\"", ":[{\"delta\":{\"content\":\"split\"}}]}\n", "\n"]);
        assert_eq!(ev, vec![UpstreamEvent::Content("split".into())]);
    }
}
