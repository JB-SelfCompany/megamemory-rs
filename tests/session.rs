use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
const OVERVIEW: &str =
    r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"overview","arguments":{}}}"#;

/// Run the binary on `lines` (no trailing newline), close stdin, return stdout lines.
/// Kills the child and fails if it has not exited within `limit`.
fn run(lines: &[&str], limit: Duration) -> Vec<serde_json::Value> {
    let db = std::env::temp_dir().join(format!(
        "mm-session-{}-{}.db",
        std::process::id(),
        lines.len()
    ));
    let mut child = Command::new(env!("CARGO_BIN_EXE_megamemory"))
        .env("MEGAMEMORY_DB_PATH", &db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Write everything, then drop stdin to send EOF.
    child
        .stdin
        .take()
        .unwrap()
        .write_all(lines.join("\n").as_bytes())
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        stdout.read_to_string(&mut out).unwrap();
        out
    });
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > limit {
            child.kill().unwrap();
            panic!("megamemory did not exit within {limit:?} after EOF");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{ext}", db.display()));
    }
    reader
        .join()
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn whole_session_then_eof_answers_all_requests_in_order() {
    let add = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"add","arguments":{"name":"Модуль авторизации","kind":"service","summary":"Вход по паролю, src/auth.rs"}}}"#;
    let list = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
    let overview = OVERVIEW.replace(r#""id":2"#, r#""id":4"#);
    let lines = run(
        &[INIT, INITIALIZED, list, add, &overview],
        Duration::from_secs(60),
    );
    let ids: Vec<_> = lines.iter().map(|v| v["id"].as_i64().unwrap()).collect();
    assert_eq!(ids, [1, 2, 3, 4]);
    let text = |i: usize| lines[i]["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(text(2), "Added модуль-авторизации");
    assert!(text(3).contains("[module]"), "{}", text(3));
}

#[test]
fn cancelled_request_does_not_hang_at_eof() {
    let cancel = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}"#;
    run(
        &[INIT, INITIALIZED, OVERVIEW, cancel],
        Duration::from_secs(10),
    );
}

#[test]
fn malformed_request_does_not_hang_at_eof() {
    let bad = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":"x"}"#;
    run(&[INIT, INITIALIZED, bad], Duration::from_secs(10));
}
