//! SQLite storage for the knowledge graph.

use anyhow::Result;
use rusqlite::types::Value;
use rusqlite::{Connection, Row, TransactionBehavior, params, params_from_iter};
use std::path::Path;

pub struct Db {
    conn: Connection,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub summary: String,
    pub why: Option<String>,
    pub files: Vec<String>,
    pub parent_id: Option<String>,
    pub removed_at: Option<String>,
}

pub struct Link {
    pub other_id: String,
    pub other_name: String,
    pub relation: String,
    pub note: Option<String>,
}

#[derive(Default)]
pub struct Changes {
    pub name: Option<String>,
    pub kind: Option<String>,
    pub summary: Option<String>,
    pub why: Option<String>,
    pub files: Option<Vec<String>>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS nodes (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL, summary TEXT NOT NULL,
  why TEXT, files TEXT, parent_id TEXT,
  created_at TEXT NOT NULL DEFAULT (datetime('now')), updated_at TEXT NOT NULL DEFAULT (datetime('now')),
  removed_at TEXT, removed_reason TEXT, embedding BLOB);
CREATE INDEX IF NOT EXISTS idx_nodes_parent ON nodes(parent_id);
CREATE TABLE IF NOT EXISTS edges (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  from_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
  to_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
  relation TEXT NOT NULL, note TEXT, created_at TEXT NOT NULL DEFAULT (datetime('now')),
  UNIQUE(from_id, to_id, relation));
CREATE INDEX IF NOT EXISTS idx_edges_to ON edges(to_id);
CREATE TABLE IF NOT EXISTS timeline (
  seq INTEGER PRIMARY KEY AUTOINCREMENT, ts TEXT NOT NULL DEFAULT (datetime('now')),
  tool TEXT NOT NULL, params TEXT NOT NULL, result_summary TEXT NOT NULL,
  is_write INTEGER NOT NULL, is_error INTEGER NOT NULL, affected_ids TEXT NOT NULL);
PRAGMA user_version = 1;
";

const COLS: &str = "id, name, kind, summary, why, files, parent_id, removed_at";

fn files_json(files: &[String]) -> Option<String> {
    (!files.is_empty()).then(|| serde_json::to_string(files).expect("Vec<String> serializes"))
}

fn to_blob(emb: &[f32]) -> Vec<u8> {
    emb.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn from_blob(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

fn row_node(r: &Row) -> rusqlite::Result<Node> {
    let files: Option<String> = r.get(5)?;
    Ok(Node {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        summary: r.get(3)?,
        why: r.get(4)?,
        files: files
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        parent_id: r.get(6)?,
        removed_at: r.get(7)?,
    })
}

fn row_link(r: &Row) -> rusqlite::Result<Link> {
    Ok(Link {
        other_id: r.get(0)?,
        other_name: r.get(1)?,
        relation: r.get(2)?,
        note: r.get(3)?,
    })
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut conn = Connection::open(path)?;
        // execute_batch discards the row journal_mode returns.
        conn.execute_batch(
            "PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;",
        )?;
        let version =
            |c: &Connection| c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0));
        if version(&conn)? < 1 {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Re-check under the lock: another process may have migrated meanwhile.
            if version(&tx)? < 1 {
                tx.execute_batch(SCHEMA)?;
            }
            tx.commit()?;
        }
        Ok(Db { conn })
    }

    fn query_nodes(&self, where_sql: &str, args: &[&str]) -> Result<Vec<Node>> {
        let mut st = self
            .conn
            .prepare(&format!("SELECT {COLS} FROM nodes WHERE {where_sql}"))?;
        let rows = st.query_map(params_from_iter(args), row_node)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn node(&self, id: &str) -> Result<Option<Node>> {
        Ok(self
            .query_nodes("id = ?1 AND removed_at IS NULL", &[id])?
            .pop())
    }

    pub fn node_any(&self, id: &str) -> Result<Option<Node>> {
        Ok(self.query_nodes("id = ?1", &[id])?.pop())
    }

    /// Drop a soft-deleted node (and its edges) so its id can be reused.
    pub fn purge_removed(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM nodes WHERE id = ?1 AND removed_at IS NOT NULL",
            params![id],
        )?;
        Ok(())
    }

    /// Live nodes whose name equals `name`, ignoring case (Unicode-aware, unlike SQL lower()).
    pub fn live_by_name(&self, name: &str) -> Result<Vec<Node>> {
        let want = name.to_lowercase();
        let mut v = self.query_nodes("removed_at IS NULL", &[])?;
        v.retain(|n| n.name.to_lowercase() == want);
        Ok(v)
    }

    pub fn insert_node(&self, n: &Node, emb: Option<&[f32]>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO nodes(id, name, kind, summary, why, files, parent_id, embedding)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                n.id,
                n.name,
                n.kind,
                n.summary,
                n.why,
                files_json(&n.files),
                n.parent_id,
                emb.map(to_blob)
            ],
        )?;
        Ok(())
    }

    pub fn update_node(&self, id: &str, c: &Changes, emb: Option<&[f32]>) -> Result<bool> {
        let text = |s: &Option<String>| s.clone().map_or(Value::Null, Value::Text);
        let blob = |e: &[f32]| Value::Blob(to_blob(e));
        let mut sets: Vec<(&str, Value)> = Vec::new();
        if c.name.is_some() {
            sets.push(("name", text(&c.name)));
        }
        if c.kind.is_some() {
            sets.push(("kind", text(&c.kind)));
        }
        if c.summary.is_some() {
            sets.push(("summary", text(&c.summary)));
        }
        if c.why.is_some() {
            sets.push(("why", text(&c.why)));
        }
        if let Some(f) = &c.files {
            sets.push(("files", files_json(f).map_or(Value::Null, Value::Text)));
        }
        if let Some(e) = emb {
            sets.push(("embedding", blob(e)));
        }
        if sets.is_empty() {
            return Ok(false);
        }
        let mut sql = String::from("UPDATE nodes SET ");
        for (i, (col, _)) in sets.iter().enumerate() {
            sql.push_str(&format!("{col} = ?{}, ", i + 1));
        }
        sql.push_str(&format!(
            "updated_at = datetime('now') WHERE id = ?{}",
            sets.len() + 1
        ));
        let mut args: Vec<Value> = sets.into_iter().map(|(_, v)| v).collect();
        args.push(Value::Text(id.into()));
        Ok(self.conn.execute(&sql, params_from_iter(args))? > 0)
    }

    pub fn soft_delete(&self, id: &str, reason: &str) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE nodes SET removed_at = datetime('now'), removed_reason = ?2 WHERE id = ?1 AND removed_at IS NULL",
            params![id, reason],
        )?;
        Ok(n > 0)
    }

    pub fn insert_edge(
        &self,
        from: &str,
        to: &str,
        relation: &str,
        note: Option<&str>,
    ) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT INTO edges(from_id, to_id, relation, note) VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
            params![from, to, relation, note],
        )?;
        Ok(n == 1)
    }

    pub fn children(&self, id: &str) -> Result<Vec<Node>> {
        self.query_nodes("parent_id = ?1 AND removed_at IS NULL ORDER BY name", &[id])
    }

    fn links(&self, own: &str, other: &str, id: &str) -> Result<Vec<Link>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT n.id, n.name, e.relation, e.note FROM edges e JOIN nodes n ON n.id = e.{other}_id
             WHERE e.{own}_id = ?1 AND n.removed_at IS NULL ORDER BY n.name, e.relation"
        ))?;
        let rows = st.query_map([id], row_link)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn links_out(&self, id: &str) -> Result<Vec<Link>> {
        self.links("from", "to", id)
    }

    pub fn links_in(&self, id: &str) -> Result<Vec<Link>> {
        self.links("to", "from", id)
    }

    pub fn roots(&self) -> Result<Vec<Node>> {
        self.query_nodes(
            "parent_id IS NULL AND removed_at IS NULL ORDER BY name",
            &[],
        )
    }

    pub fn live_ids(&self) -> Result<Vec<String>> {
        let mut st = self
            .conn
            .prepare("SELECT id FROM nodes WHERE removed_at IS NULL ORDER BY id")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn embeddings(&self) -> Result<Vec<(String, Vec<f32>)>> {
        let mut st = self.conn.prepare(
            "SELECT id, embedding FROM nodes WHERE removed_at IS NULL AND embedding IS NOT NULL",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, from_blob(&r.get::<_, Vec<u8>>(1)?))))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn missing_embeddings(&self) -> Result<Vec<Node>> {
        self.query_nodes("removed_at IS NULL AND embedding IS NULL", &[])
    }

    pub fn set_embedding(&self, id: &str, emb: &[f32]) -> Result<()> {
        self.conn.execute(
            "UPDATE nodes SET embedding = ?2 WHERE id = ?1",
            params![id, to_blob(emb)],
        )?;
        Ok(())
    }

    pub fn clear_embedding(&self, id: &str) -> Result<()> {
        self.conn
            .execute("UPDATE nodes SET embedding = NULL WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn log(
        &self,
        tool: &str,
        params: &str,
        summary: &str,
        is_write: bool,
        is_error: bool,
        ids: &[String],
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO timeline(tool, params, result_summary, is_write, is_error, affected_ids)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                tool,
                params,
                summary,
                is_write,
                is_error,
                serde_json::to_string(ids)?
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path() -> std::path::PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "mm-test-{}-{}-{}.db",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }
    fn tmp_db() -> Db {
        Db::open(&tmp_path()).unwrap()
    }
    fn node(id: &str, parent: Option<&str>) -> Node {
        Node {
            id: id.into(),
            name: id.into(),
            kind: "module".into(),
            summary: format!("{id} summary"),
            why: None,
            files: vec!["a.rs".into()],
            parent_id: parent.map(Into::into),
            removed_at: None,
        }
    }

    #[test]
    fn roundtrip() {
        let db = tmp_db();
        let n = node("a", None);
        db.insert_node(&n, None).unwrap();
        assert_eq!(db.node("a").unwrap(), Some(n));
        assert_eq!(db.node("zz").unwrap(), None);
    }

    #[test]
    fn children_and_roots() {
        let db = tmp_db();
        for (id, p) in [("r", None), ("b", Some("r")), ("a", Some("r"))] {
            db.insert_node(&node(id, p), None).unwrap();
        }
        let kids: Vec<_> = db
            .children("r")
            .unwrap()
            .into_iter()
            .map(|n| n.id)
            .collect();
        assert_eq!(kids, ["a", "b"]);
        assert_eq!(db.roots().unwrap().len(), 1);
    }

    #[test]
    fn soft_delete_hides() {
        let db = tmp_db();
        db.insert_node(&node("r", None), None).unwrap();
        db.insert_node(&node("c", Some("r")), None).unwrap();
        db.insert_node(&node("o", None), None).unwrap();
        db.insert_edge("o", "c", "calls", None).unwrap();
        db.insert_edge("c", "o", "calls", None).unwrap();
        assert!(db.soft_delete("c", "gone").unwrap());
        assert!(db.node("c").unwrap().is_none());
        assert!(db.children("r").unwrap().is_empty());
        assert_eq!(db.roots().unwrap().len(), 2);
        assert_eq!(db.live_ids().unwrap(), ["o", "r"]);
        assert!(db.links_in("o").unwrap().is_empty());
        assert!(db.links_out("o").unwrap().is_empty());
        assert!(db.node_any("c").unwrap().unwrap().removed_at.is_some());
    }

    #[test]
    fn edges() {
        let db = tmp_db();
        db.insert_node(&node("a", None), None).unwrap();
        db.insert_node(&node("b", None), None).unwrap();
        assert!(db.insert_edge("a", "b", "calls", Some("n")).unwrap());
        assert!(!db.insert_edge("a", "b", "calls", None).unwrap());
        let l = db.links_out("a").unwrap();
        assert_eq!(
            (l[0].other_id.as_str(), l[0].note.as_deref()),
            ("b", Some("n"))
        );
        assert_eq!(db.links_in("b").unwrap()[0].other_id, "a");
    }

    #[test]
    fn update() {
        let db = tmp_db();
        db.insert_node(&node("a", None), None).unwrap();
        assert!(!db.update_node("a", &Changes::default(), None).unwrap());
        let c = Changes {
            summary: Some("new".into()),
            ..Default::default()
        };
        assert!(db.update_node("a", &c, None).unwrap());
        assert_eq!(db.node("a").unwrap().unwrap().summary, "new");
    }

    #[test]
    fn embeddings_roundtrip() {
        let db = tmp_db();
        db.insert_node(&node("a", None), Some(&[0.1, -2.5, 3.0]))
            .unwrap();
        db.insert_node(&node("b", None), None).unwrap();
        assert_eq!(
            db.embeddings().unwrap(),
            [("a".to_string(), vec![0.1, -2.5, 3.0])]
        );
        assert_eq!(db.missing_embeddings().unwrap()[0].id, "b");
        db.set_embedding("b", &[1.0]).unwrap();
        assert!(db.missing_embeddings().unwrap().is_empty());
    }

    #[test]
    fn log_and_reopen() {
        let p = tmp_path();
        let db = Db::open(&p).unwrap();
        db.log("t", "{}", "ok", true, false, &["a".into()]).unwrap();
        Db::open(&p).unwrap();
    }
}
