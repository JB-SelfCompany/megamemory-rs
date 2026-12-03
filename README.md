# megamemory-rs

A Rust port of [MegaMemory](https://github.com/0xK3vin/MegaMemory) by 0xK3vin.

It is an MCP server that keeps a knowledge graph of your project: the features, modules, patterns, configs and decisions, and how they connect. The agent fills the graph in while it works. Nothing parses your code. Everything lives in one SQLite file inside the project, and search runs on local embeddings.

This is a port, not a drop-in replacement. It was made for [Haico](https://github.com/Revertron/Haico) and local models up to about 35B, so the tool set was reworked for them (see [Differences from the original](#differences-from-the-original)). Databases created by the TypeScript version cannot be opened.

## Install

```bash
cargo install --git https://github.com/JB-SelfCompany/megamemory-rs --locked
```

You need a Rust toolchain and a C/C++ compiler: Visual Studio Build Tools with the C++ workload on Windows, `build-essential` on Linux, Xcode Command Line Tools on macOS. A build takes a couple of minutes. The Windows binary also needs the Visual C++ Redistributable 2015-2022 (x64) and Windows 10 1903 or newer.

## Connect it to an agent

Any MCP client can run it: the command is `megamemory`, no arguments, stdio transport.

For Haico, add an entry to `mcp.json`. The global file is `%LOCALAPPDATA%\Haico\mcp.json` on Windows, `~/Library/Application Support/Haico/mcp.json` on macOS and `~/.local/share/haico/mcp.json` on Linux. A `.haico/mcp.json` in the project directory is merged on top of it.

```json
{
  "mcpServers": {
    "megamemory": {
      "command": "megamemory",
      "args": [],
      "readOnly": ["search", "get", "overview"],
      "autoAllow": true,
      "timeout": 1800
    }
  }
}
```

If `megamemory` is not on your `PATH`, put the full path in `command`. The long `timeout` is for the first run, see below. The database goes to `.megamemory/knowledge.db` in the directory the agent was started in, so each project gets its own graph.

Haico has its own `remember` and `recall` for single standalone facts. megamemory holds the structure: what the parts of the project are and how they depend on each other. The tool descriptions say so, which helps the model pick the right one.

## Tools

| Tool | Parameters | What it does |
|------|------------|--------------|
| `search` | `query`, `limit?` (1-20, default 5) | Semantic search, one line per hit with a score |
| `get` | `id` | One concept in full: summary, why, files, parent, children, links |
| `add` | `name`, `kind`, `summary`, `why?`, `parent?`, `files?` | Create a concept. The id is a slug of the name, `parent/child` when nested |
| `update` | `id`, `name?`, `kind?`, `summary?`, `why?`, `files?` | Change fields of a concept |
| `link` | `from`, `to`, `relation`, `note?` | Relate two concepts |
| `remove` | `id`, `reason` | Remove a concept. History is kept. Refused while it has children |
| `overview` | none | Top-level concepts with their children. Call it at the start of a task |

Kinds: `feature`, `module`, `pattern`, `config`, `decision`, `component`.
Relations: `connects_to`, `depends_on`, `implements`, `calls`, `configured_by`.

Anywhere an id is expected you can pass a concept name instead. The server tries the exact id, then the slug of what you passed, then a case-insensitive name that matches exactly one concept. Synonyms such as `service` or `uses` are mapped to the real kind or relation. Anything else is rejected with the list of allowed values.

A search result looks like this:

```
модуль-авторизации [module] Модуль авторизации — Вход по паролю и JWT, src/auth.rs (score 0.83)
```

Errors tell the model how to fix the call. An unknown id gets the closest existing ids, a bad kind gets the allowed kinds, and adding an existing concept says to use `update`.

## First run

Search uses the multilingual-e5-small model, so Russian and English concepts can be found with either language. It is downloaded once, about 470 MB, into `<user cache dir>/megamemory/models`. Set `MEGAMEMORY_MODEL_DIR` to put it somewhere else.

The download starts on the first `add`, `update` or `search` and blocks the server until it ends. That is why the Haico example has a long timeout. If the model cannot be loaded, `add` and `update` still save the concept without an embedding, and only `search` fails, with the reason. A failed load is not remembered, so the next call tries again. Concepts saved without an embedding get one on the next successful search.

## Configuration

| Variable | Default |
|----------|---------|
| `MEGAMEMORY_DB_PATH` | `./.megamemory/knowledge.db` |
| `MEGAMEMORY_MODEL_DIR` | `<user cache dir>/megamemory/models` |

An empty value counts as unset. Logs go to stderr, stdout carries only JSON-RPC. Every tool call is also written to a `timeline` table in the database, which shows how a model actually used the tools:

```bash
sqlite3 .megamemory/knowledge.db "select tool, is_error, result_summary from timeline order by seq"
```

## Differences from the original

- 7 tools instead of 9: `understand`, `get_concept`, `create_concept`, `update_concept`, `remove_concept` and `list_roots` became `search`, `get`, `add`, `update`, `remove` and `overview`.
- Flat parameters. The original `create_concept` took a nested `edges[]` and `update_concept` a nested `changes{}`. Small models get those wrong often, so links go through `link` and `update` takes plain fields.
- Replies are short plain text, not indented JSON.
- Concept names with non-ASCII letters work. The original dropped everything outside `[a-z0-9-]` when building an id, so a Russian name produced an empty id.
- Embeddings use multilingual-e5-small instead of all-MiniLM-L6-v2, which is English only.
- No `install` command, plugin files or slash commands, no `serve` web explorer, no `stats`, and no merge, `conflicts` or `resolve` for combining databases from different branches.
- New database schema, not compatible with the original.

## Development

```bash
cargo test                # unit tests and whole-session tests over stdio
cargo test -- --ignored   # tests that load the real model (downloads it)
```

## License

MIT, the same as the original. See [LICENSE](LICENSE).
