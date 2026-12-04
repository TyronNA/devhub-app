//! Một lượt Codex = một process `codex exec --json` (khác Claude: không có process sống lâu).
//! Nén context thật nằm ở `codex app-server` (`thread/compact/start`); gửi "/compact" làm prompt
//! chỉ là nhắn cho model một câu vô nghĩa. Port `codexProvider.ts` + `codexAppServer.ts`.
use super::{catalog, history, parser};
use crate::config::CodexConfig;
use crate::store::{now_ms, num};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::UnboundedSender;

pub enum CodexMsg {
    /// `thread.started`: id thật của session mới (Codex tự cấp, không cho Dev Hub mint).
    Thread { turn: u64, id: String },
    Event { turn: u64, event: Value },
    Done { turn: u64 },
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

pub fn exec_args(cfg: &CodexConfig, resume: Option<&str>, model: Option<&str>, effort: Option<&str>, images: &[String]) -> Vec<String> {
    let mut a: Vec<String> = ["exec", "--json", "--skip-git-repo-check", "-c", "model_reasoning_summary=\"detailed\""].iter().map(|s| s.to_string()).collect();
    let q = |s: &str| serde_json::to_string(s).unwrap();
    // `-s` KHÔNG có trên `exec resume`; `-c sandbox_mode` thì cả hai đều nhận.
    if !cfg.sandbox.is_empty() { a.extend(["-c".into(), format!("sandbox_mode={}", q(&cfg.sandbox))]); }
    // Giá trị `-c` parse như TOML; mảng JSON các chuỗi cũng là mảng TOML hợp lệ.
    let roots = writable_roots(&cfg.writable_roots);
    if !roots.is_empty() { a.extend(["-c".into(), format!("sandbox_workspace_write.writable_roots={}", serde_json::to_string(&roots).unwrap())]); }
    if let Some(m) = model { a.extend(["-m".into(), m.into()]); }
    if let Some(e) = effort { a.extend(["-c".into(), format!("model_reasoning_effort={}", q(e))]); }
    if !cfg.developer_instructions.is_empty() { a.extend(["-c".into(), format!("developer_instructions={}", q(&cfg.developer_instructions))]); }
    if let Some(id) = resume { a.extend(["resume".into(), id.into()]); }
    for i in images { a.extend(["-i".into(), i.clone()]); }
    // `-i` là variadic: không có `--` thì nó nuốt luôn resume/id/`-`. `-` = prompt qua stdin (khỏi lộ argv, khỏi ARG_MAX).
    a.extend(["--".into(), "-".into()]);
    a
}

fn command(cfg: &CodexConfig, home: &Path, args: &[String], cwd: &str) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(crate::config::expand_home(&cfg.executable));
    c.args(args).current_dir(cwd).env("CODEX_HOME", home).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    c
}

/// Spawn một lượt; trả pid để hub giết khi người dùng bấm dừng.
#[allow(clippy::too_many_arguments)]
pub fn spawn_exec(cfg: &CodexConfig, turn: u64, cwd: &str, prompt: String, resume: Option<String>, model: Option<String>, effort: Option<String>, images: &[String], max_history: usize, scan: Arc<history::ScanCache>, tx: UnboundedSender<CodexMsg>) -> std::io::Result<Option<u32>> {
    let home = cfg.home_dir();
    let args = exec_args(cfg, resume.as_deref(), model.as_deref(), effort.as_deref(), images);
    // Ảnh sinh trong lượt chỉ nằm trên đĩa: mốc TRƯỚC lượt, cuối lượt lấy phần chênh.
    let mut emitted: HashSet<PathBuf> = resume.as_deref().map(|id| history::list_images(id, &home).into_iter().collect()).unwrap_or_default();
    let window = catalog::context_window(model.as_deref(), &home);
    let mut child = command(cfg, &home, &args, cwd).spawn()?;
    let pid = child.id();
    let mut stdin = child.stdin.take().expect("stdin");
    tokio::spawn(async move { let _ = stdin.write_all(prompt.as_bytes()).await; let _ = stdin.shutdown().await; });
    let err = child.stderr.take().expect("stderr");
    let stderr = tokio::spawn(async move { let mut l = BufReader::new(err).lines(); let mut v: Vec<String> = vec![]; let mut n = 0; while let Ok(Some(x)) = l.next_line().await { if n < 65536 { n += x.len(); v.push(x); } } v });
    let out = child.stdout.take().expect("stdout");
    tokio::spawn(async move {
        let send = |e: Value| { let _ = tx.send(CodexMsg::Event { turn, event: e }); };
        let mut native = resume.clone();
        let new_images = |native: &Option<String>, emitted: &mut HashSet<PathBuf>| -> Vec<Value> {
            let Some(id) = native else { return vec![] };
            history::list_images(id, &home).into_iter().filter(|p| emitted.insert(p.clone())).map(|p| json!({"type":"assistant_image","path":p.to_string_lossy(),"alt":"Generated image","timestamp":num(now_ms())})).collect()
        };
        let (mut completed, mut failed, mut last_error) = (false, false, String::new());
        let mut lines = BufReader::new(out).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(raw) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(id) = parser::session_id_of(&raw) { if native.as_deref() != Some(id.as_str()) { native = Some(id.clone()); let _ = tx.send(CodexMsg::Thread { turn, id }); } }
            match raw["type"].as_str() { Some("turn.completed") => completed = true, Some("turn.failed") => failed = true, Some("error") => last_error = parser::error_text(&raw), _ => {} }
            // Trước `turn_done`: ảnh nằm đúng chỗ trong lượt như khi đọc lại transcript.
            if completed && raw["type"] == "turn.completed" { for e in new_images(&native, &mut emitted) { send(e); } }
            for mut e in parser::parse_event(&raw, &home) {
                if e["type"] == "usage" && e["usage"]["contextWindowTokens"].is_null() { if let Some(w) = window { e["usage"]["contextWindowTokens"] = num(w); } }
                send(e);
            }
        }
        let code = child.wait().await.ok().and_then(|s| s.code());
        let tail = stderr.await.unwrap_or_default();
        for e in new_images(&native, &mut emitted) { send(e); }
        // Thiếu rollout không được biến một lượt thành công thành thất bại.
        if let Some(id) = native.clone() {
            let h = home.clone();
            let ctx = tokio::task::spawn_blocking(move || history::find_transcript(&id, &h, max_history, &scan).and_then(|f| history::load_context(&f, &h))).await.ok().flatten();
            if let Some(u) = ctx { send(json!({"type":"usage","usage":u,"timestamp":num(now_ms())})); }
        }
        if code == Some(0) && !completed && !failed { send(json!({"type":"error","message":"Codex stream ended without turn.completed","timestamp":num(now_ms())})); }
        // `turn.failed` đã là lỗi của lượt; exit 1 ngay sau chỉ là hệ quả.
        if code != Some(0) && !failed {
            let joined = tail.join("\n"); let tail_s = if joined.len() > 4000 { let mut i = joined.len() - 4000; while !joined.is_char_boundary(i) { i += 1; } joined[i..].to_string() } else { joined };
            let mut text = if tail_s.is_empty() { last_error.clone() } else { tail_s.clone() };
            // stderr đôi khi là JSON một dòng: ưu tiên câu đọc được.
            for l in tail_s.lines().rev() { let t = l.trim(); if !t.starts_with('{') { continue; } if let Ok(j) = serde_json::from_str::<Value>(t) { let m = parser::error_text(&j); if m != "Codex turn failed" { text = m; break; } } }
            let code = code.map(|c| c.to_string()).unwrap_or("by signal".into());
            send(json!({"type":"error","message":format!("Codex exited {code}: {text}"),"timestamp":num(now_ms())}));
        }
        let _ = tx.send(CodexMsg::Done { turn });
    });
    Ok(pid)
}

fn rpc_error(e: &Value) -> String {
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
        let _ = tx.send(CodexMsg::Done { turn });
    });
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn args_dung_thu_tu() {
        let cfg = CodexConfig { sandbox: "workspace-write".into(), writable_roots: vec!["~/x".into(), "rel".into(), "/a/../b".into()], ..CodexConfig::default() };
        let a = exec_args(&cfg, Some("T1"), Some("gpt"), Some("high"), &["/i.png".into()]);
        let j = a.join(" ");
        assert!(j.contains("sandbox_mode=\"workspace-write\""));
        assert!(j.contains(&format!("writable_roots=[\"{}/x\",\"/b\"]", crate::config::home().display())));
        let n = a.len(); assert_eq!(&a[n - 6..], &["resume", "T1", "-i", "/i.png", "--", "-"]);
        assert!(j.contains("model_reasoning_effort=\"high\"") && j.contains("-m gpt"));
    }
}
