//! Lượt chat dùng app-server giữ ấm; tác vụ nén dùng một kết nối riêng.
use super::parser;
use crate::config::CodexConfig;
use crate::store::{now_ms, num};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::UnboundedSender;

pub enum CodexMsg {
    /// `thread.started`: id thật của session mới (Codex tự cấp, không cho Dev Hub mint).
    Thread { turn: u64, id: String },
    Event { turn: u64, event: Value },
    Done { turn: u64, warm: Option<Box<super::server::Server>> },
}

/// Settings không nở `~`; đường tương đối bỏ — nó sẽ hiểu theo cwd từng chat, mỗi tab một rào khác.
pub fn writable_roots(input: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for raw in input {
        let p = raw.trim(); if p.is_empty() { continue; }
        let p = crate::config::expand_home(p); if !p.is_absolute() { continue; }
        let p = parser::normalize(&p).to_string_lossy().into_owned();
        if !out.contains(&p) { out.push(p); }
    }
    out.truncate(32); out
}

pub(super) fn command(cfg: &CodexConfig, home: &Path, args: &[String], cwd: &str) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(crate::config::expand_home(&cfg.executable));
    c.args(args).current_dir(cwd).env("CODEX_HOME", home).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    c
}

pub(super) fn rpc_error(e: &Value) -> String {
    if let Some(s) = e.as_str() { return s.into(); }
    let m = e["message"].as_str().unwrap_or("").trim(); let d = e["additionalDetails"].as_str().unwrap_or("").trim();
    if !m.is_empty() && !d.is_empty() { format!("{m} ({d})") } else if !m.is_empty() { m.into() } else { d.into() }
}

/// Nén qua app-server. Đo trên 0.153.4: request trả `{}` NGAY, nén chạy nền, xong thì
/// `thread/status/changed` về `idle` (22k token ≈ 110 s) ⇒ theo notification, có timeout.
pub fn spawn_compact(cfg: &CodexConfig, turn: u64, thread: String, cwd: &str, before: Option<f64>, tx: UnboundedSender<CodexMsg>) -> std::io::Result<Option<u32>> {
    let home = cfg.home_dir();
    let mut child = command(cfg, &home, &["app-server".to_string()], cwd).stderr(Stdio::null()).spawn()?;
    let pid = child.id();
    let mut stdin = child.stdin.take().expect("stdin");
    let out = child.stdout.take().expect("stdout");
    tokio::spawn(async move {
        let send = |e: Value| { let _ = tx.send(CodexMsg::Event { turn, event: e }); };
        send(json!({"type":"tool_started","tool":"Compact","label":"compacting the conversation…","timestamp":num(now_ms())}));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15 * 60);
        let mut lines = BufReader::new(out).lines();
        let (mut after, mut window): (Option<f64>, Option<f64>) = (None, None);
        let result: Result<(), String> = async {
            let mut id = 0u64; let mut requested = false; let mut saw_active = false;
            macro_rules! wr { ($v:expr) => { stdin.write_all(format!("{}\n", $v).as_bytes()).await.map_err(|_| "codex app-server is not accepting input".to_string())?; stdin.flush().await.ok(); } }
            // Một vòng đọc: chờ response `want` (Some) hoặc chờ nén xong (None).
            macro_rules! pump { ($want:expr) => { loop {
                let per = if $want.is_some() { tokio::time::Instant::now() + std::time::Duration::from_secs(60) } else { deadline };
                let line = match tokio::time::timeout_at(per.min(deadline), lines.next_line()).await {
                    Err(_) => break Err(if tokio::time::Instant::now() >= deadline { "codex compact timed out".to_string() } else { "Codex RPC timed out".to_string() }),
                    Ok(Ok(Some(l))) => l, _ => break Err("codex app-server closed".to_string()) };
                let Ok(m) = serde_json::from_str::<Value>(&line) else { break Err("Invalid Codex RPC message".into()) };
                let method = m["method"].as_str().unwrap_or("");
                // Không có UI duyệt nào cho compact: từ chối thẳng request từ server.
                if !m["id"].is_null() && !method.is_empty() { wr!(json!({"jsonrpc":"2.0","id":m["id"],"error":{"code":-32601,"message":"Unsupported server request during compact"}})); continue; }
                if !m["id"].is_null() { if Some(m["id"].as_u64().unwrap_or(0)) == $want { if !m["error"].is_null() { break Err(rpc_error(&m["error"])); } break Ok(()); } continue; }
                let p = &m["params"];
                if !requested || (p["threadId"].is_string() && p["threadId"] != thread.as_str()) { continue; }
                match method {
                    "thread/tokenUsage/updated" => { let u = &p["tokenUsage"]; if let Some(x) = u["last"]["totalTokens"].as_f64() { after = Some(x); } if let Some(w) = u["modelContextWindow"].as_f64().filter(|w| *w > 0.0) { window = Some(w); } }
                    "thread/status/changed" => match p["status"]["type"].as_str() {
                        Some("active") => saw_active = true,
                        // Xong = về idle SAU khi đã active; idle của lần resume thì bỏ qua.
                        Some("idle") if saw_active => if $want.is_none() { break Ok(()); },
                        Some("systemError") => break Err("codex compact failed: thread is in systemError".into()),
                        _ => {}
                    },
                    // Nén `failed` vẫn quay về idle; kết cục nằm ở `turn.status`.
                    "turn/completed" => { let st = p["turn"]["status"].as_str().unwrap_or(""); if st == "failed" || st == "interrupted" { let e = rpc_error(&p["turn"]["error"]); break Err(if e.is_empty() { format!("codex compact {st}") } else { e }); } }
                    // `willRetry` = server tự thử lại, lượt vẫn active.
                    "error" => if p["willRetry"] != true { let e = rpc_error(&p["error"]); break Err(if e.is_empty() { "codex compact failed".into() } else { e }); },
                    "thread/error" => break Err(p["message"].as_str().unwrap_or("codex compact failed").to_string()),
                    _ => {}
                }
            } } }
            id += 1; wr!(json!({"jsonrpc":"2.0","id":id,"method":"initialize","params":{"clientInfo":{"name":"devhub-app","title":"Dev Hub","version":"1"}}})); pump!(Some(id))?;
            wr!(json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
            id += 1; wr!(json!({"jsonrpc":"2.0","id":id,"method":"thread/resume","params":{"threadId":thread,"excludeTurns":true}})); pump!(Some(id))?;
            requested = true;
            id += 1; wr!(json!({"jsonrpc":"2.0","id":id,"method":"thread/compact/start","params":{"threadId":thread}})); pump!(Some(id))?;
            pump!(None::<u64>)
        }.await;
        drop(stdin);
        if let Some(p) = pid { crate::claude::process::kill_tree(p).await; }
        let _ = child.wait().await;
        match result {
            Ok(()) => {
                let summary = match (before, after) { (Some(b), Some(a)) => Some(format!("{b} → {a} tokens")), (None, Some(a)) => Some(format!("{a} tokens now")), _ => None };
                let mut e = json!({"type":"tool_completed","tool":"Compact","label":"compacted","timestamp":num(now_ms())}); if let Some(s) = summary { e["summary"] = json!(s); } send(e);
                if let Some(a) = after { let mut u = json!({"contextUsedTokens":num(a)}); if let Some(w) = window { u["contextWindowTokens"] = num(w); } send(json!({"type":"usage","usage":u,"timestamp":num(now_ms())})); }
            }
            Err(e) => send(json!({"type":"error","message":format!("Compact failed: {e}"),"timestamp":num(now_ms())})),
        }
        let _ = tx.send(CodexMsg::Done { turn, warm: None });
    });
    Ok(pid)
}
