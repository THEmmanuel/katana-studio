import sqlite3, json, sys

DB = r"D:\experiments\orchestrator\src-tauri\target\release\data\katana.db"
SNAP = r"D:\experiments\orchestrator\crew1-snapshot.json"

if sys.argv[1] == "save":
    db = sqlite3.connect(DB)
    graph = db.execute("select graph_json from crews where id=1").fetchone()[0]
    roster = [list(r) for r in db.execute("select id,provider_id,model_slug,role_tag,enabled from roster_models")]
    json.dump({"graph_json": graph, "roster": roster}, open(SNAP, "w"))
    print("snapshot saved")
elif sys.argv[1] == "restore":
    snap = json.load(open(SNAP))
    db = sqlite3.connect(DB)
    db.execute("update crews set graph_json=? where id=1", (snap["graph_json"],))
    db.execute("delete from roster_models")
    db.executemany("insert into roster_models (id,provider_id,model_slug,role_tag,enabled) values (?,?,?,?,?)", snap["roster"])
    db.commit()
    g = json.loads(db.execute("select graph_json from crews where id=1").fetchone()[0])
    print("restored. nodes:", [n["id"] for n in g["nodes"]])
    print("roster rows:", db.execute("select count(*) from roster_models").fetchone()[0])