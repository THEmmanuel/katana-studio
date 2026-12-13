"""Live-test setup: point the openrouter provider at the local mock (:8789),
back up original provider base_urls (NO keys), and set the architect node to
google/gemini-neon. Strata stays on localhost:8080 (mock listens there)."""
import sqlite3, json

DB = r"D:\experiments\orchestrator\src-tauri\target\release\data\katana.db"
BACKUP = r"D:\experiments\orchestrator\scripts\provider_urls_backup.json"

db = sqlite3.connect(DB)
cols = [c[1] for c in db.execute("pragma table_info(providers)")]
url_col = "base_url" if "base_url" in cols else ("url" if "url" in cols else cols[2])
print("provider cols:", cols, "| using:", url_col)

urls = {r[0]: r[1] for r in db.execute(f"select name, {url_col} from providers")}
json.dump(urls, open(BACKUP, "w"))
print("backed up base_urls (names only):", sorted(urls))

db.execute(f"update providers set {url_col}='http://127.0.0.1:8789/v1' where name='openrouter'")

g = json.loads(db.execute("select graph_json from crews where id=1").fetchone()[0])
for n in g["nodes"]:
    if n["data"].get("kind") == "architect":
        n["data"]["model"] = "google/gemini-neon"
        n["data"]["provider"] = "OpenRouter"
db.execute("update crews set graph_json=? where id=1", (json.dumps(g),))
db.commit()
print("openrouter -> mock :8789 ; architect -> google/gemini-neon")
db.close()