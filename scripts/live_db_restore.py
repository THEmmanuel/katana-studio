import sqlite3, json

DB = r"D:\experiments\orchestrator\src-tauri\target\release\data\katana.db"
SNAP = r"D:\experiments\orchestrator\crew1-snapshot.json"

snap = json.load(open(SNAP))
db = sqlite3.connect(DB)
db.execute("update crews set graph_json=? where id=1", (snap["graph_json"],))
db.execute("delete from roster_models")
db.executemany(
    "insert into roster_models (id,provider_id,model_slug,role_tag,enabled) values (?,?,?,?,?)",
    snap["roster"],
)
board = db.execute("select count(*) from board_tasks").fetchone()[0]
db.execute("delete from board_tasks")
db.execute("delete from settings where key='max_rounds'")
db.commit()
g = json.loads(db.execute("select graph_json from crews where id=1").fetchone()[0])
print("restored crew1 nodes:", [n["id"] for n in g["nodes"]])
print("breakpoints:", [e["id"] for e in g["edges"] if (e.get("meta") or {}).get("breakpoint")])
print("roster rows:", db.execute("select count(*) from roster_models").fetchone()[0])
print("board_tasks cleared:", board)
print("settings:", [(r[0], r[1]) for r in db.execute("select key,value from settings")])
db.close()