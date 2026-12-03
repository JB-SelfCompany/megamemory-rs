//! Tool logic: ids, normalization, suggestions, text formatting.

use crate::db::{Changes, Db, Node};
use crate::embed::top_k;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const KINDS: [&str; 6] = [
    "feature",
    "module",
    "pattern",
    "config",
    "decision",
    "component",
];
pub const RELATIONS: [&str; 5] = [
    "connects_to",
    "depends_on",
    "implements",
    "calls",
    "configured_by",
];

pub fn make_id(name: &str, parent: Option<&str>) -> anyhow::Result<String> {
    let s = slug(name);
    anyhow::ensure!(
        !s.is_empty(),
        "name '{name}' has no letters or digits to build an id from"
    );
    Ok(match parent.filter(|p| !p.is_empty()) {
        Some(p) => format!("{p}/{s}"),
        None => s,
    })
}

pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_alphanumeric() {
            out.push(c)
        } else if (matches!(c, '-' | '_' | '/') || c.is_whitespace()) && !out.ends_with('-') {
            out.push('-')
        }
    }
    out.trim_matches('-').to_string()
}

fn key(raw: &str) -> String {
    raw.to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .collect()
}

pub fn normalize_kind(raw: &str) -> anyhow::Result<&'static str> {
    Ok(match key(raw).as_str() {
        "feature" | "capability" | "function" | "functionality" => "feature",
        "module" | "service" | "library" | "lib" | "package" | "crate" => "module",
        "pattern" | "convention" | "practice" | "approach" => "pattern",
        "config" | "setting" | "settings" | "configuration" | "env" => "config",
        "decision" | "adr" | "choice" => "decision",
        "component" | "ui" | "widget" => "component",
        _ => anyhow::bail!("unknown kind '{raw}'. Use one of: {}", KINDS.join(", ")),
    })
}

pub fn normalize_relation(raw: &str) -> anyhow::Result<&'static str> {
    Ok(match key(raw).as_str() {
        "connectsto" | "connects" | "related" | "relatesto" | "linksto" => "connects_to",
        "dependson" | "uses" | "requires" | "needs" | "depends" | "imports" => "depends_on",
        "implements" | "implement" | "realizes" => "implements",
        "calls" | "call" | "invokes" => "calls",
        "configuredby" | "configured" | "configures" | "config" => "configured_by",
        _ => anyhow::bail!(
            "unknown relation '{raw}'. Use one of: {}",
            RELATIONS.join(", ")
        ),
    })
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push(
                (prev[j] + (ca != *cb) as usize)
                    .min(prev[j + 1] + 1)
                    .min(cur[j] + 1),
            );
        }
        prev = cur;
    }
    prev[b.len()]
}

pub fn closest<'a>(input: &str, candidates: &'a [String], n: usize) -> Vec<&'a str> {
    let mut v: Vec<(usize, &str)> = candidates
        .iter()
        .map(|c| (edit_distance(input, c), c.as_str()))
        .collect();
    v.sort();
    v.into_iter().take(n).map(|(_, c)| c).collect()
}

pub fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max_chars - 1).collect();
    t.push('…');
    t
}

pub type Embed<'a> = &'a dyn Fn(&str) -> anyhow::Result<Vec<f32>>;

#[derive(Debug)]
pub struct Reply {
    pub text: String,
    pub ids: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct SearchParams {
    #[schemars(description = "What you are looking for, in plain words.")]
    pub query: String,
    #[schemars(
        description = "Max results, 1-20. Default 5.",
        range(min = 1, max = 20)
    )]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GetParams {
    #[schemars(description = "Id or name of the concept.")]
    pub id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct AddParams {
    #[schemars(description = "Short name of the concept, e.g. 'Auth module'.")]
    pub name: String,
    #[schemars(description = "What kind of concept this is.")]
    #[schemars(extend("enum" = ["feature", "module", "pattern", "config", "decision", "component"]))]
    pub kind: String,
    #[schemars(description = "One or two sentences: what it is and does.")]
    pub summary: String,
    #[schemars(description = "Why it exists or why it was built this way. Optional.")]
    pub why: Option<String>,
    #[schemars(
        description = "Id or name of the parent concept. Omit or empty for a top-level concept."
    )]
    pub parent: Option<String>,
    #[schemars(description = "Source files that implement it. Optional.")]
    pub files: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct UpdateParams {
    #[schemars(description = "Id or name of the concept to change.")]
    pub id: String,
    #[schemars(description = "New name. Omit to keep.")]
    pub name: Option<String>,
    #[schemars(
        description = "New kind: feature, module, pattern, config, decision or component. Omit to keep."
    )]
    pub kind: Option<String>,
    #[schemars(description = "New summary. Omit to keep.")]
    pub summary: Option<String>,
    #[schemars(description = "New reason. Omit to keep.")]
    pub why: Option<String>,
    #[schemars(description = "New file list (replaces the old one). Omit to keep.")]
    pub files: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct LinkParams {
    #[schemars(description = "Id or name of the source concept.")]
    pub from: String,
    #[schemars(description = "Id or name of the target concept.")]
    pub to: String,
    #[schemars(description = "Type of the link.")]
    #[schemars(extend("enum" = ["connects_to", "depends_on", "implements", "calls", "configured_by"]))]
    pub relation: String,
    #[schemars(description = "Short note about the link. Optional.")]
    pub note: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct RemoveParams {
    #[schemars(description = "Id or name of the concept to remove.")]
    pub id: String,
    #[schemars(description = "Why it is being removed.")]
    pub reason: String,
}

fn reply(text: String, ids: Vec<String>) -> anyhow::Result<Reply> {
    Ok(Reply { text, ids })
}

fn slug_path(input: &str) -> String {
    input.split('/').map(slug).collect::<Vec<_>>().join("/")
}

fn not_found(db: &Db, input: &str) -> anyhow::Error {
    let ids = db.live_ids().unwrap_or_default();
    if ids.is_empty() {
        return anyhow::anyhow!("concept '{input}' not found. The graph is empty.");
    }
    let near = closest(&slug_path(input), &ids, 3).join(", ");
    anyhow::anyhow!("concept '{input}' not found. Closest ids: {near}")
}

/// Exact id, then the slugged form of a name or path, then a unique case-insensitive name match; live nodes only.
pub fn resolve_id(db: &Db, input: &str) -> anyhow::Result<String> {
    if db.node(input)?.is_some() {
        return Ok(input.to_string());
    }
    let cand = slug_path(input);
    if db.node(&cand)?.is_some() {
        return Ok(cand);
    }
    // ponytail: scans live nodes; fine for a local graph.
    let mut named = db.live_by_name(input.trim())?;
    if named.len() == 1 {
        return Ok(named.remove(0).id);
    }
    Err(not_found(db, input))
}

/// e5 models expect the `passage: ` prefix on stored text.
fn node_text(kind: &str, name: &str, summary: &str) -> String {
    format!("passage: {kind}: {name} — {summary}")
}

fn live(db: &Db, id: &str) -> anyhow::Result<Node> {
    db.node(id)?
        .ok_or_else(|| anyhow::anyhow!("concept '{id}' not found"))
}

pub fn search(db: &Db, embed: Embed, p: SearchParams) -> anyhow::Result<Reply> {
    let unavailable = |e: anyhow::Error| anyhow::anyhow!("search unavailable: {e}");
    let limit = p.limit.unwrap_or(5).clamp(1, 20) as usize;
    for n in db.missing_embeddings()? {
        let e = embed(&node_text(&n.kind, &n.name, &n.summary)).map_err(unavailable)?;
        db.set_embedding(&n.id, &e)?;
    }
    let q = embed(&format!("query: {}", p.query)).map_err(unavailable)?;
    let mut lines = Vec::new();
    let mut ids = Vec::new();
    for (id, score) in top_k(&q, &db.embeddings()?, limit) {
        let n = live(db, &id)?;
        lines.push(format!(
            "{id} [{}] {} — {} (score {score:.2})",
            n.kind,
            n.name,
            truncate(&n.summary, 160)
        ));
        ids.push(id);
    }
    if lines.is_empty() {
        return reply("No concepts yet. Add them with add.".into(), ids);
    }
    reply(lines.join("\n"), ids)
}

pub fn get(db: &Db, p: GetParams) -> anyhow::Result<Reply> {
    let id = resolve_id(db, &p.id)?;
    let n = live(db, &id)?;
    let mut out = vec![
        format!("{} ({id}) [{}]", n.name, n.kind),
        format!("summary: {}", n.summary),
    ];
    if let Some(w) = n.why.filter(|w| !w.is_empty()) {
        out.push(format!("why: {w}"));
    }
    if !n.files.is_empty() {
        out.push(format!("files: {}", n.files.join(", ")));
    }
    if let Some(pid) = &n.parent_id {
        let pname = db.node(pid)?.map(|p| p.name).unwrap_or_default();
        out.push(format!("parent: {pid} ({pname})"));
    }
    let kids: Vec<String> = db
        .children(&id)?
        .iter()
        .map(|c| format!("{} ({})", c.id, c.name))
        .collect();
    if !kids.is_empty() {
        out.push(format!("children: {}", kids.join(", ")));
    }
    let outs: Vec<String> = db
        .links_out(&id)?
        .iter()
        .map(|l| {
            let note = l.note.as_deref().filter(|n| !n.is_empty());
            let note = note.map(|n| format!(": {n}")).unwrap_or_default();
            format!("{} -> {} ({}){note}", l.relation, l.other_id, l.other_name)
        })
        .collect();
    if !outs.is_empty() {
        out.push(format!("links out: {}", outs.join("; ")));
    }
    let ins: Vec<String> = db
        .links_in(&id)?
        .iter()
        .map(|l| format!("{} ({}) {} ->", l.other_id, l.other_name, l.relation))
        .collect();
    if !ins.is_empty() {
        out.push(format!("links in: {}", ins.join("; ")));
    }
    reply(out.join("\n"), vec![id])
}

pub fn add(db: &Db, embed: Embed, p: AddParams) -> anyhow::Result<Reply> {
    let kind = normalize_kind(&p.kind)?;
    let parent = match p.parent.filter(|s| !s.is_empty()) {
        Some(s) => Some(resolve_id(db, &s)?),
        None => None,
    };
    let id = make_id(&p.name, parent.as_deref())?;
    anyhow::ensure!(
        db.node(&id)?.is_none(),
        "concept '{id}' already exists. Use update to change it."
    );
    db.purge_removed(&id)?;
    let emb = embed(&node_text(kind, &p.name, &p.summary))
        .map_err(|e| eprintln!("embedding failed for {id}: {e}"))
        .ok();
    let node = Node {
        id: id.clone(),
        name: p.name,
        kind: kind.into(),
        summary: p.summary,
        why: p.why,
        files: p.files.unwrap_or_default(),
        parent_id: parent,
        removed_at: None,
    };
    db.insert_node(&node, emb.as_deref())?;
    reply(format!("Added {id}"), vec![id])
}

pub fn update(db: &Db, embed: Embed, p: UpdateParams) -> anyhow::Result<Reply> {
    let id = resolve_id(db, &p.id)?;
    let old = live(db, &id)?;
    let kind = p.kind.as_deref().map(normalize_kind).transpose()?;
    let retext = p.name.is_some() || p.summary.is_some() || kind.is_some();
    let emb = if retext {
        let text = node_text(
            kind.unwrap_or(&old.kind),
            p.name.as_deref().unwrap_or(&old.name),
            p.summary.as_deref().unwrap_or(&old.summary),
        );
        embed(&text)
            .map_err(|e| eprintln!("embedding failed for {id}: {e}"))
            .ok()
    } else {
        None
    };
    let changes = Changes {
        name: p.name,
        kind: kind.map(Into::into),
        summary: p.summary,
        why: p.why,
        files: p.files,
    };
    if retext && emb.is_none() {
        // The old vector describes the old text; NULL lets search backfill repair it.
        db.clear_embedding(&id)?;
    }
    let text = if db.update_node(&id, &changes, emb.as_deref())? {
        format!("Updated {id}")
    } else {
        format!("No changes to {id}")
    };
    reply(text, vec![id])
}

pub fn link(db: &Db, p: LinkParams) -> anyhow::Result<Reply> {
    let (from, to) = (resolve_id(db, &p.from)?, resolve_id(db, &p.to)?);
    let rel = normalize_relation(&p.relation)?;
    let desc = format!("{from} -{rel}-> {to}");
    let text = if db.insert_edge(&from, &to, rel, p.note.as_deref())? {
        format!("Linked {desc}")
    } else {
        format!("Link {desc} already exists")
    };
    reply(text, vec![from, to])
}

pub fn remove(db: &Db, p: RemoveParams) -> anyhow::Result<Reply> {
    let node = match db.node_any(&p.id)? {
        Some(n) => Some(n),
        None => db.node_any(&slug_path(&p.id))?,
    };
    let node = match node {
        Some(n) => n,
        None => live(db, &resolve_id(db, &p.id)?)?,
    };
    let id = node.id;
    anyhow::ensure!(
        node.removed_at.is_none(),
        "concept '{id}' was already removed"
    );
    let kids: Vec<String> = db.children(&id)?.into_iter().map(|c| c.id).collect();
    anyhow::ensure!(
        kids.is_empty(),
        "concept '{id}' has children: {}. Remove them first.",
        kids.join(", ")
    );
    db.soft_delete(&id, &p.reason)?;
    reply(format!("Removed {id}"), vec![id])
}

pub fn overview(db: &Db) -> anyhow::Result<Reply> {
    let roots = db.roots()?;
    if roots.is_empty() {
        return reply(
            "Graph is empty. Add concepts with add as you learn the project.".into(),
            vec![],
        );
    }
    let mut out = Vec::new();
    for r in &roots {
        out.push(format!(
            "{} [{}] {} — {}",
            r.id,
            r.kind,
            r.name,
            truncate(&r.summary, 120)
        ));
        let kids: Vec<String> = db.children(&r.id)?.into_iter().map(|c| c.name).collect();
        if !kids.is_empty() {
            out.push(format!("  children: {}", kids.join(", ")));
        }
    }
    out.push(format!("concepts: {}", db.live_ids()?.len()));
    reply(out.join("\n"), roots.into_iter().map(|r| r.id).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn slug_ascii() {
        assert_eq!(make_id("Auth Module_v2!", None).unwrap(), "auth-module-v2");
    }

    #[test]
    fn slug_cyrillic() {
        assert_eq!(
            make_id("Модуль  авторизации", None).unwrap(),
            "модуль-авторизации"
        );
    }

    #[test]
    fn slug_parent() {
        assert_eq!(make_id("Login", Some("auth")).unwrap(), "auth/login");
    }

    #[test]
    fn slug_empty_is_error() {
        assert!(make_id("!!!", None).is_err());
    }

    #[test]
    fn slug_trims_and_collapses() {
        assert_eq!(slug("--a -- b--"), "a-b");
        assert_eq!(slug("Auth/Login"), "auth-login");
    }

    #[test]
    fn kind_synonyms() {
        assert_eq!(normalize_kind("Service").unwrap(), "module");
        assert_eq!(normalize_kind("feature").unwrap(), "feature");
        let e = normalize_kind("banana").unwrap_err().to_string();
        assert!(e.contains("feature, module, pattern, config, decision, component"));
    }

    #[test]
    fn relation_synonyms() {
        assert_eq!(normalize_relation("uses").unwrap(), "depends_on");
        assert_eq!(normalize_relation("Depends-On").unwrap(), "depends_on");
        assert_eq!(
            normalize_relation("configured by").unwrap(),
            "configured_by"
        );
        assert!(normalize_relation("loves").is_err());
    }

    #[test]
    fn closest_ranks_by_edit_distance() {
        let c = vec![
            "auth-module".to_string(),
            "db".to_string(),
            "auth-modle".to_string(),
        ];
        assert_eq!(
            closest("auth-modul", &c, 2),
            vec!["auth-module", "auth-modle"]
        );
    }

    #[test]
    fn truncate_marks_cut() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("ab", 4), "ab");
    }

    fn fake(t: &str) -> anyhow::Result<Vec<f32>> {
        Ok(vec![t.len() as f32, 1.0])
    }
    fn broken(_: &str) -> anyhow::Result<Vec<f32>> {
        anyhow::bail!("no model")
    }

    fn tmp_db() -> Db {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "mm-graph-{}-{}.db",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_file(&p);
        Db::open(&p).unwrap()
    }

    fn add_p(name: &str, kind: &str, parent: Option<&str>) -> AddParams {
        AddParams {
            name: name.into(),
            kind: kind.into(),
            summary: format!("{name} summary"),
            why: None,
            parent: parent.map(Into::into),
            files: None,
        }
    }

    fn err(r: anyhow::Result<Reply>) -> String {
        r.unwrap_err().to_string()
    }

    #[test]
    fn add_top_and_child() {
        let db = tmp_db();
        assert_eq!(
            add(&db, &fake, add_p("Auth", "module", None)).unwrap().ids,
            ["auth"]
        );
        let r = add(&db, &fake, add_p("Login", "feature", Some("Auth"))).unwrap();
        assert_eq!(r.ids, ["auth/login"]);
        assert_eq!(r.text, "Added auth/login");
        assert!(add(&db, &fake, add_p("X", "feature", Some(""))).is_ok());
    }

    #[test]
    fn add_duplicate_and_kinds() {
        let db = tmp_db();
        add(&db, &fake, add_p("Auth", "service", None)).unwrap();
        assert_eq!(db.node("auth").unwrap().unwrap().kind, "module");
        assert!(err(add(&db, &fake, add_p("Auth", "module", None))).contains("Use update"));
        assert!(err(add(&db, &fake, add_p("B", "banana", None))).contains("feature, module"));
        remove(
            &db,
            RemoveParams {
                id: "auth".into(),
                reason: "x".into(),
            },
        )
        .unwrap();
        assert!(add(&db, &fake, add_p("Auth", "module", None)).is_ok());
    }

    #[test]
    fn readd_after_remove_shows_new_summary() {
        let db = tmp_db();
        add(&db, &fake, add_p("Auth", "module", None)).unwrap();
        let rp = || RemoveParams {
            id: "auth".into(),
            reason: "x".into(),
        };
        remove(&db, rp()).unwrap();
        let mut p = add_p("Auth", "module", None);
        p.summary = "fresh".into();
        add(&db, &fake, p).unwrap();
        let t = get(&db, GetParams { id: "auth".into() }).unwrap().text;
        assert!(t.contains("summary: fresh"), "{t}");
    }

    #[test]
    fn resolve_by_name_nested_and_renamed() {
        let db = tmp_db();
        add(&db, &fake, add_p("Auth", "module", None)).unwrap();
        add(&db, &fake, add_p("Login", "feature", Some("auth"))).unwrap();
        let g = |id: &str| get(&db, GetParams { id: id.into() }).map(|r| r.ids[0].clone());
        assert_eq!(g("login").unwrap(), "auth/login");
        let up = UpdateParams {
            id: "auth".into(),
            name: Some("Identity".into()),
            kind: None,
            summary: None,
            why: None,
            files: None,
        };
        update(&db, &fake, up).unwrap();
        assert_eq!(g("identity").unwrap(), "auth");
        assert!(g("auth-nope").is_err());
    }

    #[test]
    fn broken_embed_add_ok_search_fails_then_backfills() {
        let db = tmp_db();
        add(&db, &broken, add_p("Auth", "module", None)).unwrap();
        add(&db, &broken, add_p("Billing", "module", None)).unwrap();
        let sp = || SearchParams {
            query: "auth".into(),
            limit: None,
        };
        assert!(err(search(&db, &broken, sp())).contains("search unavailable"));
        let r = search(&db, &fake, sp()).unwrap();
        assert_eq!(r.text.lines().count(), 2);
        assert!(db.missing_embeddings().unwrap().is_empty());
    }

    #[test]
    fn failed_reembed_clears_stale_vector() {
        let db = tmp_db();
        add(&db, &fake, add_p("Auth", "module", None)).unwrap();
        assert!(db.missing_embeddings().unwrap().is_empty());
        let up = UpdateParams {
            id: "auth".into(),
            name: None,
            kind: None,
            summary: Some("new".into()),
            why: None,
            files: None,
        };
        update(&db, &broken, up).unwrap();
        let missing = db.missing_embeddings().unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].id, "auth");
    }

    #[test]
    fn search_ranks_best_match_first() {
        let db = tmp_db();
        let topical = |t: &str| -> anyhow::Result<Vec<f32>> {
            Ok(if t.to_lowercase().contains("alpha") {
                vec![1.0, 0.0]
            } else {
                vec![0.0, 1.0]
            })
        };
        add(&db, &topical, add_p("Beta", "module", None)).unwrap();
        add(&db, &topical, add_p("Alpha", "module", None)).unwrap();
        let sp = SearchParams {
            query: "alpha".into(),
            limit: None,
        };
        let r = search(&db, &topical, sp).unwrap();
        assert_eq!(r.ids, ["alpha", "beta"]);
        assert!(
            r.text.lines().next().unwrap().contains("(score 1.00)"),
            "{}",
            r.text
        );
    }

    #[test]
    fn search_limit_and_empty() {
        let db = tmp_db();
        let sp = |l| SearchParams {
            query: "q".into(),
            limit: l,
        };
        assert!(
            search(&db, &fake, sp(None))
                .unwrap()
                .text
                .contains("No concepts yet")
        );
        for n in ["a", "bb", "ccc"] {
            add(&db, &fake, add_p(n, "module", None)).unwrap();
        }
        let r = search(&db, &fake, sp(Some(2))).unwrap();
        assert_eq!(r.text.lines().count(), 2);
        assert!(r.text.lines().next().unwrap().contains("[module]"));
        assert_eq!(r.ids.len(), 2);
    }

    #[test]
    fn get_by_name_and_suggest() {
        let db = tmp_db();
        add(&db, &fake, add_p("Auth", "module", None)).unwrap();
        let t = get(&db, GetParams { id: "Auth".into() }).unwrap().text;
        assert!(t.starts_with("Auth (auth) [module]"));
        add(&db, &fake, add_p("Auth Module", "module", None)).unwrap();
        let e = err(get(
            &db,
            GetParams {
                id: "auth-modle".into(),
            },
        ));
        assert!(e.contains("auth-module"), "{e}");
    }

    #[test]
    fn update_flow() {
        let db = tmp_db();
        add(&db, &fake, add_p("Auth", "module", None)).unwrap();
        let up = |summary: Option<&str>| UpdateParams {
            id: "Auth".into(),
            name: None,
            kind: None,
            summary: summary.map(Into::into),
            why: None,
            files: None,
        };
        assert_eq!(
            update(&db, &fake, up(None)).unwrap().text,
            "No changes to auth"
        );
        assert_eq!(
            update(&db, &fake, up(Some("new"))).unwrap().text,
            "Updated auth"
        );
        assert_eq!(db.node("auth").unwrap().unwrap().summary, "new");
        remove(
            &db,
            RemoveParams {
                id: "auth".into(),
                reason: "x".into(),
            },
        )
        .unwrap();
        assert!(update(&db, &fake, up(Some("z"))).is_err());
    }

    #[test]
    fn link_flow() {
        let db = tmp_db();
        add(&db, &fake, add_p("A", "module", None)).unwrap();
        add(&db, &fake, add_p("B", "module", None)).unwrap();
        let lp = || LinkParams {
            from: "A".into(),
            to: "b".into(),
            relation: "uses".into(),
            note: Some("n".into()),
        };
        let r = link(&db, lp()).unwrap();
        assert_eq!(r.text, "Linked a -depends_on-> b");
        assert_eq!(r.ids, ["a", "b"]);
        assert!(link(&db, lp()).unwrap().text.contains("already exists"));
        assert!(
            get(&db, GetParams { id: "a".into() })
                .unwrap()
                .text
                .contains("links out: depends_on -> b (B): n")
        );
        assert!(
            get(&db, GetParams { id: "b".into() })
                .unwrap()
                .text
                .contains("links in: a (A) depends_on ->")
        );
    }

    #[test]
    fn remove_flow_and_children_guard() {
        let db = tmp_db();
        add(&db, &fake, add_p("Auth", "module", None)).unwrap();
        add(&db, &fake, add_p("Login", "feature", Some("auth"))).unwrap();
        let rp = |id: &str| RemoveParams {
            id: id.into(),
            reason: "gone".into(),
        };
        let e = err(remove(&db, rp("auth")));
        assert_eq!(
            e,
            "concept 'auth' has children: auth/login. Remove them first."
        );
        assert_eq!(
            remove(&db, rp("auth/login")).unwrap().text,
            "Removed auth/login"
        );
        assert!(remove(&db, rp("Auth")).unwrap().text.contains("Removed"));
        assert!(err(remove(&db, rp("auth"))).contains("already removed"));
        assert!(!overview(&db).unwrap().text.contains("auth"));
        assert!(err(remove(&db, rp("nope"))).contains("not found"));
    }

    #[test]
    fn overview_format() {
        let db = tmp_db();
        assert!(overview(&db).unwrap().text.starts_with("Graph is empty"));
        add(&db, &fake, add_p("Auth", "module", None)).unwrap();
        add(&db, &fake, add_p("Login", "feature", Some("auth"))).unwrap();
        assert_eq!(
            overview(&db).unwrap().text,
            "auth [module] Auth — Auth summary
  children: Login
concepts: 2"
        );
    }

    #[test]
    fn schema_has_kind_enum() {
        let s = serde_json::to_string(&schemars::schema_for!(AddParams)).unwrap();
        assert!(
            s.contains(r#""enum":["feature","module","pattern","config","decision","component"]"#),
            "{s}"
        );
        let s = serde_json::to_string(&schemars::schema_for!(LinkParams)).unwrap();
        assert!(
            s.contains(
                r#""enum":["connects_to","depends_on","implements","calls","configured_by"]"#
            ),
            "{s}"
        );
    }
}
