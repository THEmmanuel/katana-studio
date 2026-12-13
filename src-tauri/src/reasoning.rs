//! Stateful reasoning-stream parser (zero-latency thought extraction).
//!
//! Splits `delta.content` into thought / visible-content / raw tool-call
//! segments while tolerating tags split across arbitrary chunk boundaries
//! (`"<thi" + "nk>"`, one char per TCP packet, multi-byte UTF-8 splits).
//! Also understands Qwen pre-filled thinking templates via
//! [`ReasoningStreamParser::starting_in_think`], and parses raw
//! `<tool_call>{...}<tool_call>
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReasoningEvent {
    /// Text inside `<think>...</think>` (reasoning telemetry).
    Thought(String),
    /// Visible assistant text.
    Content(String),
    /// Raw JSON text of a `<tool_call>...}` block.
    ToolCall(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Text,
    Think,
    ToolCall,
}

const OPEN_THINK: &str = "<think>";
const CLOSE_THINK: &str = "</think>";
const OPEN_TOOL: &str = "<tool_call>";
const CLOSE_TOOL: &str = "</tool_call>";

/// Length of the longest suffix of `s` that is a *proper* prefix of any tag
/// in `tags` (so partial tags at chunk ends are held back, not leaked).
fn partial_tag_len(s: &str, tags: &[&str]) -> usize {
    let max = tags.iter().map(|t| t.chars().count()).max().unwrap_or(0);
    let chars: Vec<char> = s.chars().collect();
    for k in (1..=max.min(chars.len())).rev() {
        let suffix: String = chars[chars.len() - k..].iter().collect();
        for tag in tags {
            if tag.starts_with(&suffix) && suffix.len() < tag.len() {
                return k;
            }
        }
    }
    0
}

/// Feed-driven state machine. Push text chunks as they arrive; classified
/// events come back immediately (no buffering beyond a partial-tag tail).
#[derive(Debug, Clone)]
pub struct ReasoningStreamParser {
    mode: Mode,
    /// Un-flushed tail (partial tag or unterminated segment).
    pending: String,
}

impl Default for ReasoningStreamParser {
    fn default() -> Self {
        Self::new()
    }
}

impl ReasoningStreamParser {
    pub fn new() -> Self {
        Self {
            mode: Mode::Text,
            pending: String::new(),
        }
    }

    /// Qwen servers with `--reasoning-format` pre-fill the assistant turn
    /// with `<think>`; call this with the pre-filled prefix so the leading
    /// reasoning is classified as thought instead of content.
    pub fn starting_in_think(&mut self, initial: &str) {
        if initial.contains(OPEN_THINK) && !initial.contains(CLOSE_THINK) {
            self.mode = Mode::Think;
        }
    }

    /// Classify one chunk. Returns events in order; anything that could be
    /// the start of a tag is held back until the next chunk.
    pub fn push(&mut self, chunk: &str) -> Vec<ReasoningEvent> {
        self.pending.push_str(chunk);
        let mut out = Vec::new();
        loop {
            match self.mode {
                Mode::Text => {
                    let mut best: Option<(usize, Mode, usize)> = None;
                    for (tag, mode) in [(OPEN_THINK, Mode::Think), (OPEN_TOOL, Mode::ToolCall)] {
                        if let Some(pos) = self.pending.find(tag) {
                            if best.map(|(p, _, _)| pos < p).unwrap_or(true) {
                                best = Some((pos, mode, tag.chars().count()));
                            }
                        }
                    }
                    match best {
                        Some((pos, mode, tag_len)) => {
                            if pos > 0 {
                                let head: String = self.pending.chars().take(pos).collect();
                                out.push(ReasoningEvent::Content(head));
                            }
                            self.pending = self.pending.chars().skip(pos + tag_len).collect();
                            self.mode = mode;
                        }
                        None => {
                            let hold = partial_tag_len(&self.pending, &[OPEN_THINK, OPEN_TOOL]);
                            let cut = self.pending.chars().count() - hold;
                            if cut > 0 {
                                let head: String = self.pending.chars().take(cut).collect();
                                self.pending = self.pending.chars().skip(cut).collect();
                                out.push(ReasoningEvent::Content(head));
                            }
                            break;
                        }
                    }
                }
                Mode::Think => {
                    if let Some(pos) = self.pending.find(CLOSE_THINK) {
                        if pos > 0 {
                            let head: String = self.pending.chars().take(pos).collect();
                            out.push(ReasoningEvent::Thought(head));
                        }
                        self.pending = self
                            .pending
                            .chars()
                            .skip(pos + CLOSE_THINK.chars().count())
                            .collect();
                        self.mode = Mode::Text;
                    } else {
                        let hold = partial_tag_len(&self.pending, &[CLOSE_THINK]);
                        let cut = self.pending.chars().count() - hold;
                        if cut > 0 {
                            let head: String = self.pending.chars().take(cut).collect();
                            self.pending = self.pending.chars().skip(cut).collect();
                            out.push(ReasoningEvent::Thought(head));
                        }
                        break;
                    }
                }
                Mode::ToolCall => {
                    if let Some(pos) = self.pending.find(CLOSE_TOOL) {
                        if pos > 0 {
                            let inner: String = self.pending.chars().take(pos).collect();
                            out.push(ReasoningEvent::ToolCall(inner));
                        }
                        self.pending = self
                            .pending
                            .chars()
                            .skip(pos + CLOSE_TOOL.chars().count())
                            .collect();
                        self.mode = Mode::Text;
                    } else {
                        break; // buffer until the close tag arrives
                    }
                }
            }
        }
        out
    }

    /// End of stream: flush whatever remains (an unclosed `<think>` becomes
    /// thought text; an unclosed `<tool_call>` degrades to visible content so
    /// malformed blocks are never executed).
    pub fn finish(&mut self) -> Vec<ReasoningEvent> {
        let mut out = Vec::new();
        if !self.pending.is_empty() {
            match self.mode {
                Mode::Think => {
                    out.push(ReasoningEvent::Thought(std::mem::take(&mut self.pending)))
                }
                Mode::ToolCall => out.push(ReasoningEvent::Content(format!(
                    "{OPEN_TOOL}{}",
                    std::mem::take(&mut self.pending)
                ))),
                Mode::Text => {
                    out.push(ReasoningEvent::Content(std::mem::take(&mut self.pending)))
                }
            }
        }
        self.mode = Mode::Text;
        out
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }
}

/// Parse the JSON inside a raw `<tool_call> block:
/// `{"name": "...", "arguments": {...} | "..."}`.
pub fn parse_xml_tool_call(raw: &str) -> Option<serde_json::Value> {
    let v: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    let name = v.get("name")?.as_str()?.to_string();
    let arguments = match v.get("arguments") {
        Some(a @ serde_json::Value::Object(_)) => a.clone(),
        Some(serde_json::Value::String(s)) => {
            serde_json::from_str(s).unwrap_or_else(|_| serde_json::json!({ "raw": s }))
        }
        Some(other) => other.clone(),
        None => serde_json::json!({}),
    };
    Some(serde_json::json!({ "name": name, "arguments": arguments }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(pieces: &[String]) -> Vec<ReasoningEvent> {
        let mut p = ReasoningStreamParser::new();
        let mut out = Vec::new();
        for c in pieces {
            out.extend(p.push(c));
        }
        out.extend(p.finish());
        out
    }

    fn feed_chars(s: &str) -> Vec<ReasoningEvent> {
        feed(&s.chars().map(|c| c.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn think_tags_split_across_chunks() {
        let ev = feed(&["<thi".to_string(), "nk>plan".to_string(), "</th".to_string(), "ink>answer".to_string()]);
        assert_eq!(
            ev,
            vec![
                ReasoningEvent::Thought("plan".into()),
                ReasoningEvent::Content("answer".into()),
            ]
        );
    }

    #[test]
    fn one_char_at_a_time_with_multibyte() {
        // \u escapes keep this test encoding-proof across editors/OSes.
        let mut full = String::from("pre");
        full.push('\u{3c}');
        full.push_str("think");
        full.push('\u{3e}');
        for c in ['\u{3b1}', '\u{3b2}', '\u{3b3}'] {
            full.push(c);
        }
        full.push('\u{3c}');
        full.push_str("/think");
        full.push('\u{3e}');
        full.push_str("post");
        let ev = feed_chars(&full);
        let thoughts: String = ev
            .iter()
            .filter_map(|e| match e {
                ReasoningEvent::Thought(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        let contents: String = ev
            .iter()
            .filter_map(|e| match e {
                ReasoningEvent::Content(c) => Some(c.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(thoughts, "\u{3b1}\u{3b2}\u{3b3}");
        assert_eq!(contents, "prepost");
        assert!(!ev.iter().any(|e| matches!(e, ReasoningEvent::ToolCall(_))));
    }

    #[test]
    fn unclosed_think_flushes_as_thought() {
        let ev = feed(&["<think>".to_string(), "reason".to_string()]);
        assert_eq!(ev, vec![ReasoningEvent::Thought("reason".into())]);
    }

    #[test]
    fn starting_in_think_prefill() {
        let mut p = ReasoningStreamParser::new();
        p.starting_in_think("<think>");
        let mut out = p.push("partial");
        out.extend(p.push("rest</think>ans"));
        out.extend(p.finish());
        assert_eq!(
            out,
            vec![
                ReasoningEvent::Thought("partial".into()),
                ReasoningEvent::Thought("rest".into()),
                ReasoningEvent::Content("ans".into()),
            ]
        );
    }

    #[test]
    fn split_tool_call_extracted_not_leaked() {
        let raw = r#"{"name":"read_file","arguments":{"path":"a.rs"}}"#;
        let block = format!("<tool_call>{raw}</tool_call>tail");
        let mid = block.chars().count() / 2;
        let pieces: Vec<String> =
            vec![block.chars().take(mid).collect(), block.chars().skip(mid).collect()];
        let ev = feed(&pieces);
        assert!(matches!(&ev[0], ReasoningEvent::ToolCall(r) if r == raw), "{ev:?}");
        assert!(matches!(&ev[1], ReasoningEvent::Content(c) if c == "tail"), "{ev:?}");
        let parsed = parse_xml_tool_call(raw).unwrap();
        assert_eq!(parsed["name"], "read_file");
        assert_eq!(parsed["arguments"]["path"], "a.rs");
    }

    #[test]
    fn tool_call_with_string_arguments() {
        let raw = r#"{"name":"grep_files","arguments":"{\"pattern\":\"fn\"}"}"#;
        let parsed = parse_xml_tool_call(raw).unwrap();
        assert_eq!(parsed["arguments"]["pattern"], "fn");
    }

    #[test]
    fn plain_text_passes_through() {
        // Zero-latency: each push flushes immediately (no merging across chunks).
        let ev = feed(&["hello ".to_string(), "world".to_string()]);
        assert_eq!(
            ev,
            vec![
                ReasoningEvent::Content("hello ".into()),
                ReasoningEvent::Content("world".into()),
            ]
        );
    }

    #[test]
    fn unclosed_tool_call_degrades_to_content() {
        let mut p = ReasoningStreamParser::new();
        let mut out = p.push("hello ouch");
        out.extend(p.push(r#" <tool_call>{"name":"x""#));
        out.extend(p.finish());
        assert!(out.iter().any(|e| matches!(e, ReasoningEvent::Content(c) if c.contains("ouch"))), "{out:?}");
        assert!(!out.iter().any(|e| matches!(e, ReasoningEvent::ToolCall(_))), "{out:?}");
    }
}
