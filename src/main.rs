use std::path::PathBuf;

use megamemory::db::Db;
use megamemory::server::{Server, drain_stdio};
use rmcp::ServiceExt;

const HELP: &str = "megamemory — project knowledge graph MCP server (stdio)

Usage:
  megamemory            Start the MCP stdio server (run by your agent)
  megamemory --version  Print version
  megamemory --help     Print this help

Env:
  MEGAMEMORY_DB_PATH    Database file (default ./.megamemory/knowledge.db)
  MEGAMEMORY_MODEL_DIR  Embedding model cache (default <user cache>/megamemory/models)";

// ponytail: current_thread + sync handlers = calls run one at a time in arrival order; no parallelism, fine for a local graph.
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let arg = std::env::args().nth(1);
    match arg.as_deref() {
        Some("--version" | "-v") => println!("megamemory {}", env!("CARGO_PKG_VERSION")),
        Some("--help" | "-h") => println!("{HELP}"),
        Some(other) => {
            eprintln!("Unknown argument '{other}'. Run megamemory --help.");
            std::process::exit(2);
        }
        None => {
            if let Err(e) = serve().await {
                eprintln!("MEGAMEMORY_ERROR: {e}");
                std::process::exit(1);
            }
        }
    }
}

async fn serve() -> anyhow::Result<()> {
    let path = std::env::var_os("MEGAMEMORY_DB_PATH")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./.megamemory/knowledge.db"));
    let db = Db::open(&path)?;
    eprintln!("megamemory MCP server started (db: {})", path.display());
    Server::new(db)
        .serve(drain_stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
