//! MCP server: rmcp tool handlers and timeline logging.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{Instant, Sleep};

use rmcp::handler::server::{tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use serde::Serialize;

use crate::db::Db;
use crate::embed::Embedder;
use crate::graph::{
    self, AddParams, Embed, GetParams, LinkParams, RemoveParams, Reply, SearchParams, UpdateParams,
};

pub struct Server {
    db: Mutex<Db>,
    embedder: Embedder,
    tool_router: ToolRouter<Self>,
}

impl Server {
    pub fn new(db: Db) -> Server {
        Server {
            db: Mutex::new(db),
            embedder: Embedder::new(),
            tool_router: Self::tool_router(),
        }
    }

    /// Run one graph call against the db, log it to the timeline, and shape the MCP reply.
    fn run<P: Serialize>(
        &self,
        tool: &str,
        is_write: bool,
        params: P,
        f: impl FnOnce(&Db, Embed, P) -> anyhow::Result<Reply>,
    ) -> CallToolResult {
        // ponytail: sync work inside the async handler; calls are short, one request at a time.
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        let json = serde_json::to_string(&params).unwrap_or_default();
        let result = f(&db, &|t| self.embedder.embed(t), params);
        let (text, ids, is_error) = match result {
            Ok(r) => (r.text, r.ids, false),
            Err(e) => (format!("MEGAMEMORY_ERROR: {e}"), vec![], true),
        };
        let summary: String = text.chars().take(200).collect();
        if let Err(e) = db.log(tool, &json, &summary, is_write, is_error, &ids) {
            eprintln!("megamemory: timeline log failed: {e}");
        }
        let content = vec![ContentBlock::text(text)];
        if is_error {
            CallToolResult::error(content)
        } else {
            CallToolResult::success(content)
        }
    }
}

#[tool_router]
impl Server {
    #[tool(
        description = "Semantic search over the project architecture graph: features, modules, decisions and how they relate. For one standalone fact use remember/recall instead. Returns one line per concept: id [kind] name — summary (score).",
        annotations(read_only_hint = true)
    )]
    async fn search(&self, Parameters(p): Parameters<SearchParams>) -> CallToolResult {
        self.run("search", false, p, |db, e, p| graph::search(db, e, p))
    }

    #[tool(
        description = "Show one concept from the architecture graph in full: summary, why, files, parent, children and links. Accepts the id or the concept name.",
        annotations(read_only_hint = true)
    )]
    async fn get(&self, Parameters(p): Parameters<GetParams>) -> CallToolResult {
        self.run("get", false, p, |db, _, p| graph::get(db, p))
    }

    #[tool(
        description = "Add a concept to the project architecture graph after you build or discover a feature, module, pattern, config, decision or component. Be specific in summary: file paths, names, defaults. Connect it to others with link."
    )]
    async fn add(&self, Parameters(p): Parameters<AddParams>) -> CallToolResult {
        self.run("add", true, p, |db, e, p| graph::add(db, e, p))
    }

    #[tool(
        description = "Change fields of an existing concept in the architecture graph. Pass only the fields that changed."
    )]
    async fn update(&self, Parameters(p): Parameters<UpdateParams>) -> CallToolResult {
        self.run("update", true, p, |db, e, p| graph::update(db, e, p))
    }

    #[tool(
        description = "Record how two concepts in the architecture graph relate, e.g. auth depends_on db."
    )]
    async fn link(&self, Parameters(p): Parameters<LinkParams>) -> CallToolResult {
        self.run("link", true, p, |db, _, p| graph::link(db, p))
    }

    #[tool(description = "Remove a concept that no longer exists in the code. History is kept.")]
    async fn remove(&self, Parameters(p): Parameters<RemoveParams>) -> CallToolResult {
        self.run("remove", true, p, |db, _, p| graph::remove(db, p))
    }

    #[tool(
        description = "List the top-level concepts of the project architecture graph with their children. Call at the start of a task to get oriented.",
        annotations(read_only_hint = true)
    )]
    async fn overview(&self) -> CallToolResult {
        self.run("overview", false, serde_json::json!({}), |db, _, _| {
            graph::overview(db)
        })
    }
}

#[tool_handler(
    router = self.tool_router,
    name = "megamemory",
    instructions = "Project architecture graph. Start with overview or search; record what you build with add and link."
)]
impl ServerHandler for Server {}

/// Ids of requests read from stdin and not yet answered on stdout, oldest first.
struct Inflight {
    open: Vec<serde_json::Value>,
    last_activity: Instant,
    waker: Option<Waker>,
}

type Shared = Arc<Mutex<Inflight>>;

/// Release a withheld EOF once nothing was read or written for this long.
// ponytail: covers id-less error replies we could not match and oversized lines we dropped;
// 120s leaves room for a cold model download. Lower it if clients ever stall at EOF.
const EOF_BACKSTOP: Duration = Duration::from_secs(120);

/// A line longer than this is dropped uncounted (rmcp's own limit).
const MAX_LINE: usize = 16 * 1024 * 1024;

/// Feed bytes into a line splitter and call `f` for every complete JSON line.
fn each_line(buf: &mut Vec<u8>, bytes: &[u8], mut f: impl FnMut(serde_json::Value)) {
    buf.extend_from_slice(bytes);
    while let Some(i) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=i).collect();
        if let Ok(v) = serde_json::from_slice(&line) {
            f(v);
        }
    }
    if buf.len() > MAX_LINE {
        buf.clear();
    }
}

/// A line read from the client: a request opens an id, a cancel closes the cancelled one.
fn note_read(s: &mut Inflight, v: &serde_json::Value) {
    s.last_activity = Instant::now();
    match (v.get("method").and_then(|m| m.as_str()), v.get("id")) {
        (Some(_), Some(id)) if !id.is_null() => s.open.push(id.clone()),
        (Some("notifications/cancelled"), _) => {
            if let Some(id) = v.pointer("/params/requestId") {
                s.open.retain(|o| o != id);
            }
        }
        _ => {}
    }
}

/// A line written to the client: a response closes its id; an error without an id is
/// rmcp's reply to a malformed request, which closes the oldest open one.
fn note_write(s: &mut Inflight, v: &serde_json::Value) {
    if v.get("method").is_some() {
        return;
    }
    s.last_activity = Instant::now();
    match v.get("id") {
        Some(id) if !id.is_null() => s.open.retain(|o| o != id),
        _ if v.get("error").is_some() && !s.open.is_empty() => {
            s.open.remove(0);
        }
        _ => {}
    }
}

pub struct DrainReader<R> {
    inner: R,
    state: Shared,
    partial: Vec<u8>,
    backstop: Option<Pin<Box<Sleep>>>,
}

pub struct CountWriter<W> {
    inner: W,
    state: Shared,
    partial: Vec<u8>,
}

/// Stdin/stdout pair that keeps the server alive after stdin EOF until every request
/// read has been answered (rmcp's own drain gives up after 5s, shorter than a model load).
pub fn drain_stdio() -> (
    DrainReader<tokio::io::Stdin>,
    CountWriter<tokio::io::Stdout>,
) {
    let state = Arc::new(Mutex::new(Inflight {
        open: Vec::new(),
        last_activity: Instant::now(),
        waker: None,
    }));
    (
        DrainReader {
            inner: tokio::io::stdin(),
            state: state.clone(),
            partial: Vec::new(),
            backstop: None,
        },
        CountWriter {
            inner: tokio::io::stdout(),
            state,
            partial: Vec::new(),
        },
    )
}

impl<R: AsyncRead + Unpin> AsyncRead for DrainReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let this = &mut *self;
        ready!(Pin::new(&mut this.inner).poll_read(cx, buf))?;
        let mut state = this.state.lock().unwrap();
        if buf.filled().len() > before {
            each_line(&mut this.partial, &buf.filled()[before..], |v| {
                note_read(&mut state, &v)
            });
            return Poll::Ready(Ok(()));
        }
        // EOF. A last line without a newline would only be decoded at EOF, which we may
        // withhold, so terminate it ourselves first.
        if !this.partial.is_empty() {
            let nl = *b"\n";
            buf.put_slice(&nl);
            each_line(&mut this.partial, &nl, |v| note_read(&mut state, &v));
            return Poll::Ready(Ok(()));
        }
        if state.open.is_empty() {
            return Poll::Ready(Ok(()));
        }
        // Withhold EOF while requests are unanswered, until the backstop expires.
        let deadline = state.last_activity + EOF_BACKSTOP;
        let sleep = this
            .backstop
            .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(deadline)));
        sleep.as_mut().reset(deadline);
        if sleep.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Ok(()));
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for CountWriter<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let n = ready!(Pin::new(&mut this.inner).poll_write(cx, data))?;
        let mut state = this.state.lock().unwrap();
        each_line(&mut this.partial, &data[..n], |v| {
            note_write(&mut state, &v)
        });
        if state.open.is_empty()
            && let Some(w) = state.waker.take()
        {
            w.wake();
        }
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_seven_tools_with_read_only_hints() {
        let path = std::env::temp_dir().join(format!("mm-server-{}.db", std::process::id()));
        let server = Server::new(Db::open(&path).unwrap());
        let tools = server.tool_router.list_all();
        let mut names: Vec<&str> = tools.iter().map(|t| &*t.name).collect();
        names.sort();
        assert_eq!(
            names,
            [
                "add", "get", "link", "overview", "remove", "search", "update"
            ]
        );
        for t in &tools {
            let ro = t.annotations.as_ref().and_then(|a| a.read_only_hint);
            let expect = matches!(&*t.name, "search" | "get" | "overview");
            assert_eq!(ro == Some(true), expect, "{}", t.name);
        }
        drop(server);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }
}
