"""Lightweight mock OpenRouter (localhost:8789) for live attribution tests.
Serves /v1/models (gemini-neon, claude-haiku, qwen3-coder) and /v1/chat/completions.
Architect system prompts get a 3-ticket blueprint assigning swarm-a/swarm-1/swarm-b;
worker prompts get streamed cloud output; reviewer prompts get APPROVE."""
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        if self.path.endswith("/models"):
            models = ["google/gemini-neon", "~anthropic/claude-haiku-latest", "qwen/qwen3-coder"]
            body = json.dumps({"object": "list", "data": [{"id": m, "object": "model", "owned_by": "openrouter"} for m in models]}).encode()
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
        model = body.get("model", "qwen/qwen3-coder")
        stream = bool(body.get("stream"))
        if "software architect" in system:
            tickets = [
                {"id": "T1", "title": "Design API schema", "worker_node_id": "swarm-a", "instructions": "Schema for users/tasks."},
                {"id": "T2", "title": "Implement auth endpoints", "worker_node_id": "swarm-1", "instructions": "JWT auth service."},
                {"id": "T3", "title": "Add rate limiting", "worker_node_id": "swarm-b", "instructions": "Redis rate limiter."},
            ]
            text = "Mock blueprint.\n```json\n" + json.dumps(tickets) + "\n```"
        elif "code reviewer" in system:
            text = "APPROVE: mock cloud review — output matches the blueprint"
        else:
            text = f"cloud haiku worker output (model {model})\nImplemented the ticket."
        if stream:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for i in range(0, len(text), 28):
                chunk = {"id": "mock-or", "object": "chat.completion.chunk",
                         "choices": [{"index": 0, "delta": {"role": "assistant", "content": text[i:i+28]}, "finish_reason": None}]}
                self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.write(b"data: [DONE]\n\n")
        else:
            resp = {"id": "mock-or", "object": "chat.completion", "model": model, "cost": 0.0,
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 20, "completion_tokens": len(text) // 4, "total_tokens": 20 + len(text) // 4}}
            body = json.dumps(resp).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", 8789), H).serve_forever()