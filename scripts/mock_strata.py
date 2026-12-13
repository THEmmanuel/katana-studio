"""Lightweight mock Strata (localhost:8080) for live attribution tests.
Serves /v1/models and /v1/chat/completions (stream + non-stream).
Reviewer system prompts get APPROVE so the pipeline completes."""
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODEL = "qwen4-35b-a3b-ud-iq4_xs"

class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        if self.path.endswith("/models"):
            body = json.dumps({"object": "list", "data": [{"id": MODEL, "object": "model", "owned_by": "strata"}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_error(404)

    def do_POST(self):
        n = int(self.headers.get("Content-Length", 0))
        body = json.loads(self.rfile.read(n) or b"{}")
        msgs = body.get("messages", [])
        system = next((m.get("content", "") for m in msgs if m.get("role") == "system"), "")
        stream = bool(body.get("stream"))
        if "code reviewer" in system:
            text = "APPROVE: local qwen review — diff matches the blueprint"
        elif "software architect" in system:
            text = "Blueprint ready (mock local architect)."
        else:
            text = "local qwen worker output\n```rust:src/worker.rs\nfn main() { println!(\"local\"); }\n```"
        if stream:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for i in range(0, len(text), 24):
                chunk = {"id": "mock-strata", "object": "chat.completion.chunk",
                         "choices": [{"index": 0, "delta": {"role": "assistant", "content": text[i:i+24]}, "finish_reason": None}]}
                self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.write(b"data: [DONE]\n\n")
        else:
            resp = {"id": "mock-strata", "object": "chat.completion", "model": MODEL,
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": len(text) // 4, "total_tokens": 10 + len(text) // 4}}
            body = json.dumps(resp).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", 8080), H).serve_forever()