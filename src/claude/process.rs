//! Một process `claude` sống suốt session (port `claudeSession.ts`). Lượt sau đẩy JSON qua stdin
//! thay vì spawn lại (~1,2s/lượt) và nhờ đó có `--permission-prompt-tool stdio`.
//! Mọi thứ đọc từ stdout đi về hub qua MỘT kênh — hub là chủ duy nhất của trạng thái session.
use super::parser::Parser;
use crate::config::ClaudeConfig;
use crate::store::{now_ms, num};
use serde_json::{json, Value};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

pub enum ProcMsg {
    /// `in_turn=false`: lượt do CLI tự mở (báo cáo task nền xong) — không có lượt nào của ta.
    Event { key: String, event: Value, in_turn: bool },
    /// Lượt của ta kết thúc. `error` = chết giữa lượt / bị thu hồi, phải báo kèm lý do.
    TurnEnd { key: String, error: Option<String> },
    Permission { key: String, req: Value },
    Exited { key: String, generation: u64 },
}

#[derive(PartialEq, Clone, Copy)]
enum Closing { No, Interrupt, Reclaim }

struct Shared {
    in_turn: bool,
    closing: Closing,
    self_turn: bool,
    background_tasks: usize,
    slash: Vec<String>,
    usage_req: Option<String>,
    alive: bool,
}

pub struct ClaudeProc {
    pub key: String,
    pub cwd: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub pid: Option<u32>,
    pub generation: u64,
    pub last_used: f64,
    stdin: UnboundedSender<String>,
    shared: Arc<Mutex<Shared>>,
}

static INSIGHTS_AT: AtomicU64 = AtomicU64::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(1);

/// `rate_limit_event`: `unifiedWindows` là TOÀN BỘ trạng thái acc — window vắng phải ghi `null`,
/// không thì 7d=100% của acc cũ dính mãi trên session đã đổi acc.
pub fn quota_from_rate_limit(info: &Value, now: f64) -> Value {
    let Some(w) = info.get("unifiedWindows") else { return json!({}) };
    let mut out = serde_json::Map::new();
    for (win, k) in [("five_hour", "5h"), ("seven_day", "7d")] {
        if let Some(u) = w.get(win).and_then(|x| x.get("utilization")).and_then(|x| x.as_f64()) {
            out.insert(format!("quota{k}UsedPercentage"), num((u * 1000.0).round() / 10.0));
            out.insert(format!("quota{k}ObservedAt"), num(now)); out.insert(format!("quota{k}Authoritative"), json!(true));
            if let Some(r) = w[win].get("resetsAt").and_then(|x| x.as_f64()) { out.insert(format!("quota{k}ResetsAt"), num(r * 1000.0)); }
        }
    }
    if !out.is_empty() {
        for k in ["5h", "7d"] {
            if !out.contains_key(&format!("quota{k}ObservedAt")) {
                for f in ["UsedPercentage", "ResetsAt", "Authoritative"] { out.insert(format!("quota{k}{f}"), Value::Null); }
                out.insert(format!("quota{k}ObservedAt"), num(now));
            }
        }
    }
    Value::Object(out)
}
/// `get_usage`: chỉ giữ phần card cần (behaviors + top mỗi nhóm).
pub fn insights_from_usage(resp: &Value, now: f64) -> Option<Value> {
    let b = resp.get("behaviors").filter(|b| b.is_object())?;
    let win = |w: &Value| -> Option<Value> {
        if !w.is_object() { return None; }
        let behaviors: Vec<Value> = w.get("behaviors").and_then(|x| x.as_array()).map(|a| a.iter().filter(|x| x.get("key").map(|k| k.is_string()).unwrap_or(false) && x.get("pct").map(|p| p.is_number()).unwrap_or(false)).map(|x| json!({"key":x["key"],"pct":x["pct"]})).collect()).unwrap_or_default();
        let mut top = vec![];
        for g in ["agents", "skills", "plugins", "mcp_servers"] { if let Some(f) = w.get(g).and_then(|a| a.as_array()).and_then(|a| a.first()) { if f.get("name").map(|n| n.is_string()).unwrap_or(false) && f.get("pct").map(|p| p.is_number()).unwrap_or(false) { top.push(json!({"group":g,"name":f["name"],"pct":f["pct"]})); } } }
        let mut o = json!({"behaviors":behaviors,"top":top});
        if let Some(n) = w.get("request_count").filter(|x| x.is_number()) { o["requests"] = n.clone(); }
        if let Some(n) = w.get("session_count").filter(|x| x.is_number()) { o["sessions"] = n.clone(); }
        Some(o)
    };
    let (day, week) = (b.get("day").and_then(win), b.get("week").and_then(win));
    if day.is_none() && week.is_none() { return None; }
    let mut o = json!({"observedAt":num(now)}); if let Some(d) = day { o["day"] = d; } if let Some(w) = week { o["week"] = w; }
    Some(o)
}

/// Con cháu theo ppid. Không dùng process group: CLI chạy mỗi lệnh Bash trong group RIÊNG.
#[cfg(not(windows))]
fn descendants(root: u32) -> Vec<u32> {
    let Ok(o) = crate::sys::command("ps").args(["-axo", "pid=,ppid="]).output() else { return vec![] };
    let mut kids: std::collections::HashMap<u32, Vec<u32>> = Default::default();
    for l in String::from_utf8_lossy(&o.stdout).lines() {
        let mut it = l.split_whitespace();
        if let (Some(a), Some(b)) = (it.next().and_then(|x| x.parse().ok()), it.next().and_then(|x| x.parse().ok())) { kids.entry(b).or_default().push(a); }
    }
    let mut out = vec![]; let mut st = vec![root];
    while let Some(p) = st.pop() { for &c in kids.get(&p).map(|v| v.as_slice()).unwrap_or(&[]) { if c != p && !out.contains(&c) { out.push(c); st.push(c); } } }
    out
}
#[cfg(not(windows))]
fn signal(pids: &[u32], sig: &str) { let _ = crate::sys::signal(pids, sig); }
/// Windows: không có TERM cho process console ⇒ taskkill /T /F cả cây một lần.
#[cfg(windows)]
pub async fn kill_tree(pid: u32) { let _ = tokio::task::spawn_blocking(move || crate::sys::kill_tree_now(pid)).await; }
/// Chụp cây con TRƯỚC khi bố chết — bố chết rồi thì cháu về launchd, không lần ra nữa.
#[cfg(not(windows))]
pub async fn kill_tree(pid: u32) {
    let kids = tokio::task::spawn_blocking(move || descendants(pid)).await.unwrap_or_default();
    signal(&[pid], "TERM"); signal(&kids.iter().rev().copied().collect::<Vec<_>>(), "TERM");
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    let mut all = vec![pid]; all.extend(kids); signal(&all, "KILL");
}

/// Bản đầu có `--allow-account-switch`.
const ACCOUNT_SWITCH_SINCE: [u64; 3] = [2, 1, 341];

/// `"2.1.341 (Claude Code)"` → `[2,1,341]`.
fn parse_version(s: &str) -> Option<[u64; 3]> {
    let mut it = s.split_whitespace().next()?.split('.').map(|x| x.parse::<u64>().ok());
    Some([it.next()??, it.next()??, it.next()??])
}

/// Đường dẫn thật của executable (tên trần thì dò PATH — PATH của app đã nạp từ login shell, main.rs).
fn resolve_exe(exe: &str) -> Option<std::path::PathBuf> {
    let p = crate::config::expand_home(exe);
    // Tên trần không thấy trong PATH thì thôi — không được rơi về file trùng tên ở cwd của app.
    let found = if p.components().count() > 1 { Some(p) } else { Some(crate::sys::resolve(p.as_os_str())).filter(|c| c.components().count() > 1 && c.is_file()) };
    found.and_then(|f| std::fs::canonicalize(f).ok())
}

/// Hỏi `--version` một lần; cache theo (đường dẫn thật, mtime) vì cài lại bản khác thì đổi cả hai.
/// Dò hỏng ⇒ không truyền flag: thiếu flag chỉ hỏng resume khi đổi acc, thừa flag hỏng mọi resume.
fn allows_account_switch(exe: &str) -> bool {
    static CACHE: Mutex<Option<(std::path::PathBuf, Option<std::time::SystemTime>, bool)>> = Mutex::new(None);
    let Some(path) = resolve_exe(exe) else { return false };
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    if let Some((p, m, ok)) = &*CACHE.lock().unwrap() { if *p == path && *m == mtime { return *ok; } }
    let ok = probe_version(&path).map(|v| v >= ACCOUNT_SWITCH_SINCE).unwrap_or(false);
    *CACHE.lock().unwrap() = Some((path, mtime, ok)); ok
}

/// stdin null + hạn 5s: wrapper/CLI lạ có thể chờ stdin hoặc treo, không được kẹt hub.
fn probe_version(path: &std::path::Path) -> Option<[u64; 3]> {
    let mut c = crate::sys::command(path).arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while c.try_wait().ok()?.is_none() { if std::time::Instant::now() > until { let _ = c.kill(); let _ = c.wait(); return None; } std::thread::sleep(std::time::Duration::from_millis(10)); }
    let mut out = String::new(); std::io::Read::read_to_string(&mut c.stdout.take()?, &mut out).ok()?;
    parse_version(out.trim())
}

/// `autoCompact`: `"400k"` / `"1m"` / `"400000"` → số token; `auto`/rỗng/không hiểu ⇒ None (giữ cửa sổ CLI báo).
fn compact_window(v: &str) -> Option<f64> {
    let v = v.trim().to_ascii_lowercase();
    let (n, mul) = if let Some(n) = v.strip_suffix('k') { (n, 1e3) } else if let Some(n) = v.strip_suffix('m') { (n, 1e6) } else { (v.as_str(), 1.0) };
    n.trim().parse::<f64>().ok().map(|x| x * mul).filter(|x| *x > 0.0)
}

impl ClaudeProc {
    /// `resume`=Some ⇒ `--resume`, không thì `--session-id key` (Dev Hub tự mint id cho Claude).
    pub fn spawn(cfg: &ClaudeConfig, key: &str, cwd: &str, resume: bool, model: Option<String>, effort: Option<String>, hub: UnboundedSender<ProcMsg>) -> std::io::Result<ClaudeProc> {
        let mut args: Vec<String> = ["--print", "--output-format", "stream-json", "--input-format", "stream-json", "--verbose", "--include-partial-messages", "--replay-user-messages", "--permission-prompt-tool", "stdio"].iter().map(|s| s.to_string()).collect();
        // Acc theo project đổi được (account.rs) mà transcript dùng chung ~/.claude: từ 2.1.341 `-p --resume`
        // dừng khi session do acc khác mở. Đổi acc là ý owner ⇒ cho đi tiếp — nhưng CLI cũ hơn chết vì
        // `unknown option`, mà npm vẫn có lúc hạ bản dưới chân app ⇒ chỉ truyền khi CLI đủ mới.
        if resume { args.extend(["--resume".into(), key.into()]); if allows_account_switch(&cfg.executable) { args.push("--allow-account-switch".into()); } } else { args.extend(["--session-id".into(), key.into()]); }
        if !cfg.permission_mode.is_empty() { args.extend(["--permission-mode".into(), cfg.permission_mode.clone()]); }
        if let Some(m) = &model { args.extend(["--model".into(), m.clone()]); }
        if let Some(e) = &effort { args.extend(["--effort".into(), e.clone()]); }
        // `--system-prompt-snapshot on` giữ cho CLI cũ: ở đó append tự tắt snapshot (xem bản TS).
        if !cfg.append_system_prompt.is_empty() { args.extend(["--append-system-prompt".into(), cfg.append_system_prompt.clone(), "--system-prompt-snapshot".into(), "on".into()]); }
        if !cfg.auto_compact.is_empty() { args.extend(["--autocompact".into(), cfg.auto_compact.clone()]); }
        if cfg.mcp == "strict" { args.push("--strict-mcp-config".into()); }
        let mut cmd = crate::sys::tokio_command(crate::config::expand_home(&cfg.executable));
        cmd.args(&args).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        // CLI tự tắt Artifact khi thấy chạy dưới SDK; biến này là đường opt-in ngược lại.
        if cfg.artifacts { cmd.env("CLAUDE_CODE_ARTIFACT", "1"); }
        if !cfg.prompt_cache_ttl.is_empty() { cmd.env("CLAUDE_CODE_PROMPT_CACHE_TTL", &cfg.prompt_cache_ttl); }
        let mut child = cmd.spawn()?;
        let pid = child.id(); let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(Mutex::new(Shared { in_turn: false, closing: Closing::No, self_turn: false, background_tasks: 0, slash: vec![], usage_req: None, alive: true }));
        let (tx, mut rx) = unbounded_channel::<String>();
        let mut stdin = child.stdin.take().expect("stdin");
        tokio::spawn(async move { while let Some(line) = rx.recv().await { if stdin.write_all(line.as_bytes()).await.is_err() || stdin.write_all(b"\n").await.is_err() || stdin.flush().await.is_err() { break; } } });
        let tail = Arc::new(Mutex::new(std::collections::VecDeque::<String>::new()));
        if let Some(err) = child.stderr.take() {
            let tail = tail.clone();
            tokio::spawn(async move { let mut l = BufReader::new(err).lines(); while let Ok(Some(x)) = l.next_line().await { let mut t = tail.lock().unwrap(); t.push_back(x.chars().take(4000).collect()); if t.len() > 50 { t.pop_front(); } } });
        }
        let out = child.stdout.take().expect("stdout");
        let (sh, k, stdin_tx) = (shared.clone(), key.to_string(), tx.clone());
        let cap = compact_window(&cfg.auto_compact);
        tokio::spawn(async move {
            let mut parser = Parser::default(); let mut lines = BufReader::new(out).lines();
            let emit = |mut e: Value| {
                // CLI báo cửa sổ thật của model (opus 1M) dù `--autocompact` compact sớm hơn ⇒ vòng không bao giờ
                // xuống dưới ~60%. Mẫu số phải là chỗ thật sự bị compact.
                if e["type"] == "usage" { if let (Some(c), Some(w)) = (cap, e["usage"]["contextWindowTokens"].as_f64()) { if c < w { e["usage"]["contextWindowTokens"] = json!(c); } } }
                let mut s = sh.lock().unwrap(); let t = e["type"].as_str().unwrap_or("");
                if !s.in_turn && t != "usage" { s.self_turn = t != "turn_done" && t != "error"; }
                let in_turn = s.in_turn; drop(s); let _ = hub.send(ProcMsg::Event { key: k.clone(), event: e, in_turn }); };
            let mut read_err: Option<String> = None;
            loop {
                let line = match lines.next_line().await { Ok(Some(l)) => l, Ok(None) => break, Err(e) => { read_err = Some(e.to_string()); break; } };
                let Ok(raw) = serde_json::from_str::<Value>(&line) else { continue };
                let ty = raw["type"].as_str().unwrap_or(""); let sub = raw["subtype"].as_str().unwrap_or("");
                if ty == "system" && sub == "init" { if let Some(a) = raw["slash_commands"].as_array() { sh.lock().unwrap().slash = a.iter().filter_map(|x| x.as_str().map(String::from)).collect(); } }
                if ty == "control_request" && raw["request"]["subtype"] == "can_use_tool" {
                    let r = &raw["request"];
                    let req = json!({"requestId":crate::claude::parser_str(&raw["request_id"]),"toolName":r["tool_name"].as_str().unwrap_or("tool"),"displayName":r["display_name"],"description":r["description"],"input":r["input"],"requiresUserInteraction":r["requires_user_interaction"].as_bool().unwrap_or(false)});
                    let _ = hub.send(ProcMsg::Permission { key: k.clone(), req }); continue;
                }
                if ty == "system" && sub == "background_tasks_changed" { sh.lock().unwrap().background_tasks = raw["tasks"].as_array().map(|a| a.len()).unwrap_or(0); }
                if ty == "control_response" {
                    let mut s = sh.lock().unwrap();
                    if s.usage_req.is_some() && raw["response"]["request_id"].as_str() == s.usage_req.as_deref() {
                        s.usage_req = None; drop(s);
                        if raw["response"]["subtype"] == "success" { if let Some(ins) = insights_from_usage(&raw["response"]["response"], now_ms()) { emit(json!({"type":"usage","usage":{"usageInsights":ins},"timestamp":num(now_ms())})); } }
                        continue;
                    }
                }
                if ty == "rate_limit_event" { let q = quota_from_rate_limit(&raw["rate_limit_info"], now_ms()); if q.as_object().map(|o| !o.is_empty()).unwrap_or(false) { emit(json!({"type":"usage","usage":q,"timestamp":num(now_ms())})); } continue; }
                for e in parser.parse(&raw) { emit(e); }
                // `result` của lượt CLI tự mở không kết thúc lượt nào của ta.
                if ty == "result" {
                    let mut s = sh.lock().unwrap();
                    if s.in_turn {
                        s.in_turn = false;
                        // Hỏi usage SAU result: trả lời mất ~1,5s, chờ trong lượt là kéo dài lượt. Cả acc chung một nhịp 5 phút.
                        let now = now_ms() as u64;
                        if s.usage_req.is_none() && now.saturating_sub(INSIGHTS_AT.load(Ordering::Relaxed)) >= 300_000 {
                            INSIGHTS_AT.store(now, Ordering::Relaxed); let id = format!("devhub-usage-{now}"); s.usage_req = Some(id.clone());
                            let _ = stdin_tx.send(json!({"type":"control_request","request_id":id,"request":{"subtype":"get_usage"}}).to_string());
                        }
                        drop(s); let _ = hub.send(ProcMsg::TurnEnd { key: k.clone(), error: None });
                    }
                }
            }
            let stderr: String = tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
            let stderr = if stderr.len() > 2000 { stderr[stderr.len() - 2000..].to_string() } else { stderr };
            let (in_turn, closing, self_turn) = { let mut s = sh.lock().unwrap(); s.alive = false; let r = (s.in_turn, s.closing, s.self_turn); s.in_turn = false; s.self_turn = false; r };
            // stdout đóng mà chưa có `result` = chết giữa lượt; báo done là nói dối.
            if in_turn {
                let error = match closing {
                    Closing::Interrupt => None,
                    Closing::Reclaim => Some("Claude process was closed while the turn was still running (idle timeout or Dev Hub shutting down) — the turn did not finish.".to_string()),
                    Closing::No => Some(read_err.clone().unwrap_or_else(|| format!("Claude process exited before finishing the turn{}", if stderr.is_empty() { String::new() } else { format!(": {stderr}") }))),
                };
                let _ = hub.send(ProcMsg::TurnEnd { key: k.clone(), error });
            }
            // Chết giữa lượt CLI tự mở: không event nào đóng lượt thì session kẹt `running` mãi.
            if self_turn && closing != Closing::Interrupt {
                let m = if closing == Closing::Reclaim { "Claude process was closed while a turn it started on its own (background task report) was still running — that turn did not finish.".to_string() }
                    else { format!("Claude process exited during a turn it started on its own{}", if stderr.is_empty() { String::new() } else { format!(": {stderr}") }) };
                let _ = hub.send(ProcMsg::Event { key: k.clone(), event: json!({"type":"error","message":m,"timestamp":num(now_ms())}), in_turn: false });
            }
            let _ = child.wait().await;
            let _ = hub.send(ProcMsg::Exited { key: k, generation });
        });
        Ok(ClaudeProc { key: key.into(), cwd: cwd.into(), model, effort, pid, generation, last_used: now_ms(), stdin: tx, shared })
    }

    pub fn alive(&self) -> bool { self.shared.lock().unwrap().alive }
    pub fn busy_self(&self) -> bool { let s = self.shared.lock().unwrap(); s.background_tasks > 0 || s.self_turn }
    pub fn slash(&self) -> Vec<String> { self.shared.lock().unwrap().slash.clone() }
    pub fn send(&mut self, prompt: &str) -> bool {
        { let mut s = self.shared.lock().unwrap(); if !s.alive { return false; } s.in_turn = true; s.closing = Closing::No; }
        self.last_used = now_ms();
        let ok = self.stdin.send(json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":prompt}]}}).to_string()).is_ok();
        if !ok { self.shared.lock().unwrap().in_turn = false; }
        ok
    }
    pub fn respond(&self, request_id: &str, decision: Value) {
        let _ = self.stdin.send(json!({"type":"control_response","response":{"subtype":"success","request_id":request_id,"response":decision}}).to_string());
    }
    fn kill(&self, how: Closing) {
        self.shared.lock().unwrap().closing = how;
        if let Some(pid) = self.pid { tokio::spawn(kill_tree(pid)); }
    }
    /// Người dùng bấm dừng: lượt coi như xong (manager ghi `cancelled`).
    pub fn interrupt(&self) { self.kill(Closing::Interrupt); }
    /// Thu hồi (idle/đổi option/tắt app): lượt đang chạy phải FAIL kèm lý do, không được về `done` câm.
    pub fn close(&self) { self.kill(Closing::Reclaim); }
}

#[cfg(test)]
mod version_tests {
    use super::*;
    #[test]
    fn allow_account_switch_chi_khi_cli_du_moi() {
        assert_eq!(parse_version("2.1.341 (Claude Code)"), Some([2, 1, 341]));
        assert!(parse_version("2.1.325 (Claude Code)").unwrap() < ACCOUNT_SWITCH_SINCE);
        assert!(parse_version("2.2.0").unwrap() >= ACCOUNT_SWITCH_SINCE);
        assert_eq!(parse_version("echo: hi"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(compact_window("400k"), Some(400000.0)); assert_eq!(compact_window("1M"), Some(1e6));
        assert_eq!(compact_window("350000"), Some(350000.0)); assert_eq!(compact_window("auto"), None); assert_eq!(compact_window(""), None);
        // CLI thật đang cài trên máy (bỏ qua nếu không có).
        if let Some(p) = resolve_exe("claude") { eprintln!("claude {:?} → {}", p, allows_account_switch("claude")); }
    }
}
