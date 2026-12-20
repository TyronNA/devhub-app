//! Bot chạy dài trong terminal: `make status|start|stop|logs` + đọc thread từ SQLite của bot.
//! Port `agentRunner.ts` + `agentThreads.ts`. Client chỉ gửi TÊN; lệnh luôn lấy từ config.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentSpec {
    pub name: String, pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub stop: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub logs: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub db: Option<String>,
    /// `http` = bot có API task loopback (planner) — chưa port; vẫn start/stop/status như thường.
    #[serde(skip_serializing_if = "Option::is_none")] pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub endpoint: Option<String>,
}
impl AgentSpec {
    pub fn dir(&self) -> PathBuf { crate::config::expand_home(&self.cwd) }
    /// Verb rỗng/sai kiểu thì rơi về `make <verb>` chứ không chạy chuỗi rỗng.
    pub fn cmd(&self, verb: &str) -> String {
        let v = match verb { "start" => &self.start, "stop" => &self.stop, "status" => &self.status, _ => &self.logs };
        v.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| format!("make {verb}"))
    }
}

/// Makefile của các bot in "running (pid=…)" hoặc "not running".
pub fn parse_status(out: &str) -> (bool, String) {
    let t = out.trim(); let low = t.to_lowercase();
    let running = low.split(|c: char| !c.is_alphanumeric()).any(|w| w == "running") && !low.contains("not running");
    let first: String = t.lines().next().unwrap_or("").chars().take(120).collect();
    (running, if first.is_empty() { (if running { "running" } else { "stopped" }).into() } else { first })
}

/// `/bin/sh -lc` (Windows: PowerShell) trong process group riêng: hết giờ thì giết cả nhóm (`make logs` thường là
/// `tail -f`). Trả (stdout+stderr, exit ok, hết giờ).
pub fn run_sh(cmd: &str, cwd: &Path, timeout: Duration) -> (String, bool, bool) {
    let mut c = crate::sys::sh(cmd); c.current_dir(cwd);
    run(c, timeout, true)
}
/// Bắn rồi quên (`open`): vẫn phải có người wait — Child bị drop không tự reap, mỗi lần mở link/file
/// là một zombie treo tới khi app tắt (app sống nhiều ngày).
pub fn spawn_reaped(mut c: Command) -> std::io::Result<()> { let mut ch = c.spawn()?; std::thread::spawn(move || { let _ = ch.wait(); }); Ok(()) }
/// Mọi lệnh ở đây đều phải có hạn: macOS chặn `open()` trong ~/Documents tới khi người dùng bấm
/// hộp thoại quyền (TCC) — màn hình khoá thì là mãi mãi.
/// `merge_err=false`: stderr bỏ đi — output là dữ liệu máy đọc (JSON, porcelain -z).
pub fn run(mut c: Command, timeout: Duration, merge_err: bool) -> (String, bool, bool) {
    #[cfg(unix)]
    { use std::os::unix::process::CommandExt; c.process_group(0); }
    let child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = match child { Ok(c) => c, Err(e) => return (format!("cannot run: {e}"), false, false) };
    let rd = |p: Option<Box<dyn Read + Send>>| std::thread::spawn(move || { let mut s = Vec::new(); if let Some(mut p) = p { let _ = p.by_ref().take(4 * 1024 * 1024).read_to_end(&mut s); } s });
    let (o, e) = (rd(child.stdout.take().map(|x| Box::new(x) as _)), rd(child.stderr.take().map(|x| Box::new(x) as _)));
    let deadline = Instant::now() + timeout;
    let (ok, timed) = loop {
        match child.try_wait() {
            Ok(Some(st)) => break (st.success(), false),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => { kill_group(child.id()); let _ = child.wait(); break (false, true); }
        }
    };
    let mut out = String::from_utf8_lossy(&o.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&e.join().unwrap_or_default()).into_owned();
    if merge_err && !err.trim().is_empty() { if !out.is_empty() && !out.ends_with('\n') { out.push('\n'); } out.push_str(&err); }
    (out, ok, timed)
}
#[cfg(unix)]
fn kill_group(pid: u32) { unsafe extern "C" { #[link_name = "kill"] fn libc_kill(pid: i32, sig: i32) -> i32; } unsafe { libc_kill(-(pid as i32), 9); } }
#[cfg(windows)]
fn kill_group(pid: u32) { crate::sys::kill_tree_now(pid) }

/// Timeout dưới ~/Documents|Desktop|Downloads gần như luôn là macOS đang chờ cấp quyền thư mục.
pub fn blocked_hint(cwd: &str) -> String {
    let p = crate::config::expand_home(cwd); let h = crate::config::home();
    if ["Documents", "Desktop", "Downloads"].iter().any(|d| p.starts_with(h.join(d))) { "timed out — macOS may be waiting for you to allow Dev Hub into this folder (System Settings › Privacy & Security › Files and Folders)".into() }
    else { "unavailable: timed out".into() }
}
pub fn status(a: &AgentSpec) -> Value {
    let (out, ok, timed) = run_sh(&a.cmd("status"), &a.dir(), Duration::from_secs(8));
    let (running, detail) = if timed { (false, blocked_hint(&a.cwd)) }
        else if !ok && out.trim().is_empty() { (false, "unavailable".into()) } else { parse_status(&out) };
    json!({"name":a.name,"cwd":a.cwd,"kind":a.kind,"running":running,"detail":detail})
}
/// Mọi bot song song: một bot treo 8 s không được kéo cả danh sách.
pub fn statuses(list: &[AgentSpec]) -> Vec<Value> {
    let hs: Vec<_> = list.iter().cloned().map(|a| std::thread::spawn(move || status(&a))).collect();
    hs.into_iter().map(|h| h.join().unwrap_or(Value::Null)).filter(|v| !v.is_null()).collect()
}

// ---------- thread trong SQLite ----------
/// Không khai báo `db` ⇒ `<tên thư mục>.db`, rồi file `.db` sửa gần nhất. "File .db đầu tiên" như
/// extension thì vớ phải bản backup (`agentic-bak-….db` đứng trước `agentic.db` theo thứ tự tên).
pub fn resolve_db(cwd: &Path, db: Option<&str>) -> Option<PathBuf> {
    if let Some(d) = db.filter(|d| !d.is_empty()) { let p = crate::config::expand_home(d); return Some(if p.is_absolute() { p } else { cwd.join(p) }); }
    let own = cwd.join(format!("{}.db", cwd.file_name()?.to_string_lossy()));
    if own.is_file() { return Some(own); }
    std::fs::read_dir(cwd).ok()?.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".db"))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok()).map(|e| e.path())
}
fn sqlite(db: &Path, sql: &str, json_mode: bool) -> Option<String> {
    let mut c = crate::sys::command("sqlite3"); c.arg("-readonly"); if json_mode { c.arg("-json"); }
    // -readonly: DB của bot ĐANG chạy, tuyệt đối không được giữ khoá ghi của nó.
    c.arg(db).arg(sql);
    let (out, ok, _) = run(c, Duration::from_secs(6), false);
    ok.then_some(out)
}
fn cols(db: &Path, table: &str) -> Option<Vec<String>> {
    let out = sqlite(db, &format!("pragma table_info({table});"), false)?;
    let v: Vec<String> = out.lines().filter_map(|l| l.split('|').nth(1).map(String::from)).collect();
    (!v.is_empty()).then_some(v)
}
/// Mỗi bot một schema `threads` ⇒ dò cột thay vì hardcode SQL.
pub fn thread_sql(t: &[String], msg: Option<&[String]>, run: Option<&[String]>, limit: usize, offset: usize) -> Option<String> {
    let has = |c: &str| t.iter().any(|x| x == c);
    let raw = if has("thread_ts") { "thread_ts".to_string() } else { t.first()?.clone() };
    // Tên cột thô từ pragma của DB lạ: quote lại, đừng để schema quyết định câu query.
    let id = format!("\"{}\"", raw.replace('"', "\"\""));
    let at = ["last_active_at", "updated_at", "created_at"].into_iter().find(|c| has(c));
    let inn = |cs: Option<&[String]>, c: &str| cs.map(|v| v.iter().any(|x| x == c)).unwrap_or(false);
    let msg_ok = inn(msg, "thread_ts") && inn(msg, "text");
    let run_ok = inn(run, "thread_ts");
    let pick = |col: &str| (run_ok && inn(run, col)).then(|| format!("(select r.{col} from runs r where r.thread_ts=t.{id} and coalesce(r.{col},'')<>'' order by r.rowid desc limit 1)"));
    let mut title: Vec<String> = vec![];
    if has("summary") { title.push("nullif(t.summary,'')".into()); }
    if msg_ok { title.push(format!("(select substr(m.text,1,70) from messages m where m.thread_ts=t.{id} and m.role='user' order by m.rowid limit 1)")); title.push(format!("(select substr(m.text,1,70) from messages m where m.thread_ts=t.{id} order by m.rowid limit 1)")); }
    if run_ok && inn(run, "input_preview") { title.push(format!("(select substr(r.input_preview,1,70) from runs r where r.thread_ts=t.{id} and coalesce(r.input_preview,'')<>'' order by r.rowid limit 1)")); }
    if has("active_ticket") { title.push("nullif(t.active_ticket,'')".into()); }
    title.push(format!("t.{id}"));
    let co = |v: Vec<String>| match v.len() { 0 => "null".to_string(), 1 => v[0].clone(), _ => format!("coalesce({})", v.join(",")) };
    let channel = co([has("channel").then(|| "nullif(t.channel,'')".to_string()), pick("channel")].into_iter().flatten().collect());
    let user = co([has("user_id").then(|| "nullif(t.user_id,'')".to_string()), pick("user_id")].into_iter().flatten().collect());
    Some(format!("select t.{id} as id, {} as title, {} as at, {channel} as channel, {user} as user from threads t{} limit {} offset {offset};",
        co(title), at.map(|a| format!("t.{a}")).unwrap_or("0".into()), at.map(|a| format!(" order by t.{a} desc")).unwrap_or_default(), limit.max(1)))
}
/// Slack ts là giây, chỗ khác là mili.
pub fn to_ms(v: &Value) -> f64 { let n = v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0); if !(n > 0.0) { 0.0 } else if n > 1e12 { n } else { n * 1000.0 } }
/// Bot kiểu review lưu input_preview là JSON (cắt cụt ở 70 ký tự): hiện `command` thay vì cả cục.
pub fn pretty_title(raw: &str) -> String {
    let mut t = raw.trim().to_string();
    if t.starts_with('{') {
        let full = if t.ends_with('}') { t.clone() } else { format!("{t}\"}}") };
        let parsed = serde_json::from_str::<Value>(&full).ok().or_else(|| serde_json::from_str::<Value>(&format!("{t}}}")).ok());
        if let Some(s) = parsed.and_then(|o| ["command", "prompt", "text", "input"].iter().find_map(|k| o[*k].as_str().map(String::from))) { t = s; }
        else if let Some(s) = ["\"command\"", "\"prompt\"", "\"text\""].iter().find_map(|k| { let r = &t[t.find(k)? + k.len()..]; let r = r.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?; Some(r.split('"').next()?.to_string()) }).filter(|s| s.chars().count() >= 2) { t = s; }
    }
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() { "(no title)".into() } else { t.chars().take(70).collect() }
}
pub fn threads(a: &AgentSpec, limit: usize, offset: usize) -> Vec<Value> {
    let Some(db) = resolve_db(&a.dir(), a.db.as_deref()).filter(|p| p.is_file()) else { return vec![] };
    let Some(t) = cols(&db, "threads") else { return vec![] };
    let Some(sql) = thread_sql(&t, cols(&db, "messages").as_deref(), cols(&db, "runs").as_deref(), limit, offset) else { return vec![] };
    let rows: Vec<Value> = sqlite(&db, &sql, true).and_then(|s| serde_json::from_str(if s.trim().is_empty() { "[]" } else { &s }).ok()).unwrap_or_default();
    rows.iter().filter_map(|r| {
        let id = match &r["id"] { Value::String(s) => s.clone(), Value::Null => return None, v => v.to_string() };
        let title = match &r["title"] { Value::String(s) => s.clone(), Value::Null => id.clone(), v => v.to_string() };
        Some(json!({"id":id,"title":pretty_title(&title),"at":to_ms(&r["at"]),"channel":r["channel"].as_str(),"user":r["user"].as_str()}))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn spawn_reaped_khong_de_zombie() {
        let me = std::process::id().to_string();
        spawn_reaped(Command::new("/usr/bin/true")).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let ps = String::from_utf8(Command::new("ps").args(["-axo", "ppid=,stat="]).output().unwrap().stdout).unwrap();
        assert!(!ps.lines().any(|l| { let mut it = l.split_whitespace(); it.next() == Some(me.as_str()) && it.next().map_or(false, |st| st.starts_with('Z')) }));
    }
    #[test]
    fn status_khong_nham_not_running() {
        assert_eq!(parse_status("running (pid=12)\n").0, true);
        assert_eq!(parse_status("bot not running").0, false);
        assert_eq!(parse_status("").1, "stopped");
    }
    #[test]
    fn sql_do_cot_va_quote_id() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let q = thread_sql(&s(&["weird\"id", "updated_at"]), None, None, 5, 0).unwrap();
        assert!(q.contains("t.\"weird\"\"id\"") && q.contains("order by t.updated_at desc") && q.contains("null as channel"));
        let q = thread_sql(&s(&["thread_ts", "summary", "channel"]), Some(&s(&["thread_ts", "text", "role"])), Some(&s(&["thread_ts", "user_id"])), 5, 10).unwrap();
        assert!(q.contains("coalesce(nullif(t.summary,'')") && q.contains("r.user_id") && q.ends_with("limit 5 offset 10;"));
    }
    #[test]
    fn title_json_cut() {
        assert_eq!(pretty_title(r#"{"command": "review PR 12", "x": 1}"#), "review PR 12");
        assert_eq!(pretty_title(r#"{"command": "review PR 12", "context": "very lo"#), "review PR 12");
        assert_eq!(to_ms(&json!("1700000000.123")), 1700000000123.0);
    }
    #[cfg(unix)]
    #[test]
    fn logs_tail_f_bi_cat() {
        let (out, ok, timed) = run_sh("echo hi; exec sleep 30", Path::new("/tmp"), Duration::from_millis(400));
        assert!(out.contains("hi") && !ok && timed);
    }
}
