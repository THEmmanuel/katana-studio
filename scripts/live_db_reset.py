import sqlite3, json, sys

DB = r"D:\experiments\orchestrator\src-tauri\target\release\data\katana.db"

def clean():
    db = sqlite3.connect(DB)
    g = db.execute("select graph_json from crews where id=1").fetchone()[0]
    graph = json.loads(g)
    before_nodes = len(graph["nodes"])
    # remove swarm-1 (haiku) node added by previous control-plane test
    graph["nodes"] = [n for n in graph["nodes"] if n["id"] != "swarm-1"]
    graph["edges"] = [e for e in graph["edges"]
                      if e.get("source") != "swarm-1" and e.get("target") != "swarm-1"
                      and e["id"] not in ("e-architect-swarm-1", "e-swarm-1-rev")]
    # strip breakpoint gating added by previous 'pause before swarm'
    stripped = 0
    for e in graph["edges"]:
        meta = e.get("meta") or {}
        if meta.pop("breakpoint", None):
            stripped += 1
            if not meta:
                e.pop("meta", None)
    db.execute("update crews set graph_json=? where id=1", (json.dumps(graph),))
    # remove haiku roster rows added by control plane
    cur = db.execute("delete from roster_models where model_slug like '%claude-haiku%'")
    db.commit()
    print(f"cleaned: nodes {before_nodes}->{len(graph['nodes'])}, breakpoints stripped={stripped}, roster rows deleted={cur.rowcount}")
    # verify
    g2 = json.loads(db.execute("select graph_json from crews where id=1").fetchone()[0])
    print("nodes now:", [n["id"] for n in g2["nodes"]])
    print("breakpoints now:", [e["id"] for e in g2["edges"] if (e.get("meta") or {}).get("breakpoint")])
    db.close()

if __name__ == "__main__":
    clean()