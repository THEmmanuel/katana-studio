"""Live-test restore: put provider base_urls back, remove the haiku roster row,
clear the board, and reset the crew graph to seeded defaults (architect opus,
swarm-a local qwen4, swarm-b local deepseek, swarm-c qwen3-coder, reviewer sonnet,
no swarm-1, no breakpoints)."""
import sqlite3, json

DB = r"D:\experiments\orchestrator\src-tauri\target\release\data\katana.db"
BACKUP = r"D:\experiments\orchestrator\scripts\provider_urls_backup.json"

db = sqlite3.connect(DB)
cols = [c[1] for c in db.execute("pragma table_info(providers)")]
url_col = "base_url" if "base_url" in cols else ("url" if "url" in cols else cols[2])
urls = json.load(open(BACKUP))
for name, url in urls.items():
    db.execute(f"update providers set {url_col}=? where name=?", (url, name))

g = json.loads(db.execute("select graph_json from crews where id=1").fetchone()[0])
defaults = {
    "architect": ("~anthropic/claude-opus-latest", "OpenRouter"),
    "swarm-a": ("qwen4-35b-a3b-ud-iq4_xs", "Strata Local"),
    "swarm-b": ("deepseek-v3.2-moe", "Strata Local"),
    "swarm-c": ("qwen/qwen3-coder", "OpenRouter"),
    "reviewer": ("~anthropic/claude-sonnet-latest", "OpenRouter"),
}
g["nodes"] = [n for n in g["nodes"] if n["id"] != "swarm-1"]
for n in g["nodes"]:
    if n["id"] in defaults:
        n["data"]["model"], n["data"]["provider"] = defaults[n["id"]]
for e in g["edges"]:
    if e.get("source") == "swarm-1" or e.get("target") == "swarm-1":
        g["edges"].remove(e)
    (e.get("meta") or {}).pop("breakpoint", None)
db.execute("update crews set graph_json=? where id=1", (json.dumps(g),))

cur = db.execute("delete from roster_models where model_slug like '%claude-haiku%'")
board = db.execute("select count(*) from board_tasks").fetchone()[0]
db.execute("delete from board_tasks")
db.execute("delete from settings where key='max_rounds'")
db.commit()
g2 = json.loads(db.execute("select graph_json from crews where id=1").fetchone()[0])
print("restored urls:", sorted(urls))
print("crew nodes:", [n["id"] for n in g2["nodes"]])
print("breakpoints:", [e["id"] for e in g2["edges"] if (e.get("meta") or {}).get("breakpoint")])
print("haiku roster rows deleted:", cur.rowcount, "| board cleared:", board)
db.close()