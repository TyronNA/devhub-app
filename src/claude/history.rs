//! Quét `~/.claude/projects` và đọc transcript. Port của `claudeHistory.ts` + `historyUtils.ts`.
use super::parser::{session_id_of, Parser};
use crate::store::{num, Project, Session};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub fn claude_root() -> PathBuf {
    std::env::var("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|_| crate::config::home().join(".claude"))
}

/// Khoá so sánh đường dẫn: macOS/Windows không phân biệt hoa thường; Windows coi `\` và `/` như nhau.
pub fn path_key(p: &str) -> String {
    let v = if cfg!(windows) { p.replace('\\', "/") } else { p.to_string() };
    let v = v.trim_end_matches('/').to_string();
    let v = if v.is_empty() { "/".into() } else { v };
    if cfg!(target_os = "macos") || cfg!(windows) { v.to_lowercase() } else { v }
}
/// Khớp DÀI NHẤT: repo con trong repo cha thuộc về repo con, không phụ thuộc thứ tự đăng ký.
pub fn project_for_cwd<'a>(projects: &'a [Project], cwd: &str) -> Option<&'a Project> {
    let ck = path_key(cwd);
    projects.iter().filter(|p| { let pk = path_key(&p.root_path); ck == pk || ck.starts_with(&(pk.clone() + "/")) })
        .max_by_key(|p| path_key(&p.root_path).len())
}
pub fn timestamp_of(v: &Value, fallback: f64) -> f64 {
    let raw = v.get("timestamp").or(v.get("created_at")).or(v.get("createdAt"));
    match raw {
        Some(Value::Number(n)) => { let x = n.as_f64().unwrap_or(fallback); if x > 1e12 { x } else { x * 1000.0 } }
        Some(Value::String(s)) => parse_iso(s).unwrap_or(fallback),
        _ => fallback,
    }
}
/// ISO-8601 dạng CLI ghi (`2026-12-04T10:01:02.123Z`). Không kéo crate thời gian chỉ cho việc này.
pub fn parse_iso(s: &str) -> Option<f64> {
    let b = s.as_bytes(); if b.len() < 19 { return None; }
    let n = |a: usize, l: usize| s.get(a..a + l)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0, 4)?, n(5, 2)?, n(8, 2)?, n(11, 2)?, n(14, 2)?, n(17, 2)?);
    let mut ms = 0.0; let mut i = 19;
    if b.get(19) == Some(&b'.') { let mut j = 20; while j < b.len() && b[j].is_ascii_digit() { j += 1; } ms = format!("0.{}", &s[20..j]).parse::<f64>().unwrap_or(0.0) * 1000.0; i = j; }
    let mut off = 0i64;
    if let Some(&c) = b.get(i) { if c == b'+' || c == b'-' { let oh = n(i + 1, 2)?; let om = n(i + 4, 2).unwrap_or(0); off = (oh * 60 + om) * if c == b'+' { 1 } else { -1 }; } }
    // Ngày → số ngày từ epoch (thuật toán của Howard Hinnant).
    let (y2, m2) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y2.div_euclid(400); let yoe = y2 - era * 400; let doy = (153 * m2 + 2) / 5 + d - 1; let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86400 + h * 3600 + mi * 60 + se - off * 60) as f64) * 1000.0 + ms)
}
pub fn truncate_title(s: &str) -> String {
    let t: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let t: String = t.chars().take(80).collect();
    if t.is_empty() { "Untitled chat".into() } else { t }
}

/// Đọc tối đa `max` byte, từ đầu hoặc từ cuối file. Đọc từ cuối thì bỏ dòng đầu (bị cắt giữa).
pub fn read_json_lines(file: &Path, max: u64, from_end: bool) -> std::io::Result<Vec<Value>> {
    let mut v = vec![]; each_json_line(file, max, from_end, |r| v.push(r))?; Ok(v)
}
/// Parse thẳng trên buffer byte, từng dòng một: không chép buffer sang String (tới 16 MB × 2 lần)
/// và người gọi không buộc phải giữ cả `Vec<Value>` của mọi dòng.
pub fn each_json_line(file: &Path, max: u64, from_end: bool, mut f: impl FnMut(Value)) -> std::io::Result<()> {
    let mut fh = std::fs::File::open(file)?; let size = fh.metadata()?.len(); let n = size.min(max);
    let off = if from_end { size - n } else { 0 };
    fh.seek(SeekFrom::Start(off))?; let mut buf = vec![0u8; n as usize]; fh.read_exact(&mut buf)?;
    // Đọc từ giữa file: dòng đầu là mảnh cụt.
    let body = if off > 0 { match buf.iter().position(|b| *b == b'\n') { Some(i) => &buf[i + 1..], None => &buf[..0] } } else { &buf[..] };
    for line in body.split(|b| *b == b'\n') {
        if line.is_empty() { continue; }
        match serde_json::from_slice::<Value>(line) { Ok(v) => f(v), Err(_) => if let Ok(v) = serde_json::from_str::<Value>(&String::from_utf8_lossy(line)) { f(v) } }
    }
    Ok(())
}

/// Tên transcript là UUID nên cắt theo tên ≈ cắt ngẫu nhiên; đo trên 1.954 file cap 1.500 chưa
/// bỏ session nào của project đã đăng ký (xem ghi chú ở bản TS).
pub fn collect_files(root: &Path, accept: &dyn Fn(&str) -> bool, max: usize, max_depth: usize) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, max_depth: usize, max: usize, accept: &dyn Fn(&str) -> bool, out: &mut Vec<PathBuf>) {
        if depth > max_depth || out.len() >= max { return; }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut es: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        es.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        for e in es {
            if out.len() >= max { break; }
            let p = e.path(); let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() { walk(&p, depth + 1, max_depth, max, accept, out); }
            else if ft.is_file() && accept(&e.file_name().to_string_lossy()) { out.push(p); }
        }
    }
    let mut out = vec![]; walk(root, 0, max_depth, max, accept, &mut out); out
}

fn user_text(raw: &Value) -> Option<String> {
    match raw.get("message")?.get("content")? {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => Some(a.iter().filter(|x| x.get("type").and_then(|t| t.as_str()) == Some("text")).filter_map(|x| x.get("text")?.as_str()).collect::<Vec<_>>().join(" ")),
        _ => None,
    }
}
/// Lượt user do CLI tự chèn (`<task-notification>`, "Continue from where you left off.") không
/// phải lời người dùng; vẽ ra là bịa câu người ta chưa nói. Hàng cũ không có `origin` ⇒ giữ.
pub fn is_injected_user_turn(raw: &Value) -> bool {
    if raw.get("isMeta") == Some(&Value::Bool(true)) || raw.get("isSidechain") == Some(&Value::Bool(true)) { return true; }
    if raw.get("parent_tool_use_id").map(|x| !x.is_null() && x != "").unwrap_or(false) { return true; }
    matches!(raw.get("origin").and_then(|o| o.get("kind")).and_then(|k| k.as_str()), Some(k) if k != "human")
}

#[derive(Clone)]
struct Facts { cwd: String, id: String, title: Option<String>, created: f64, mtime: f64 }
/// Cache theo (mtime,size): quét lại chỉ tốn stat. Không cache DevHubSession vì project đổi được.
#[derive(Default)]
pub struct ScanCache { m: Mutex<HashMap<PathBuf, ((f64, u64), Option<Facts>)>>, pub index: Mutex<HashMap<String, PathBuf>> }

fn mtime_ms(md: &std::fs::Metadata) -> f64 {
    md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

pub fn discover(projects: &[Project], max_files: usize, cache: &ScanCache) -> Vec<Session> {
    let root = claude_root().join("projects");
    let files = collect_files(&root, &|n| n.ends_with(".jsonl"), max_files, 3);
    let mut out = vec![];
    for file in files {
        if file.components().any(|c| c.as_os_str() == "subagents") { continue; }
        let Ok(md) = std::fs::metadata(&file) else { continue };
        let stamp = (mtime_ms(&md), md.len());
        let hit = cache.m.lock().unwrap().get(&file).filter(|(s, _)| *s == stamp).map(|(_, f)| f.clone());
        let facts = match hit {
            Some(f) => f,
            None => {
                let f = read_json_lines(&file, 64 * 1024, false).ok().and_then(|rows| {
                    let (mut cwd, mut id, mut title, mut created) = (None::<String>, None::<String>, None::<String>, 0.0);
                    for r in &rows {
                        if cwd.is_none() { cwd = r.get("cwd").or(r.get("message").and_then(|m| m.get("cwd"))).and_then(|x| x.as_str()).map(String::from); }
                        if id.is_none() { id = session_id_of(r); }
                        if title.is_none() && r.get("type").and_then(|t| t.as_str()) == Some("user") { if let Some(t) = user_text(r).filter(|t| !t.is_empty()) { title = Some(truncate_title(&t)); } }
                        let ts = timestamp_of(r, 0.0); if ts > 0.0 && created == 0.0 { created = ts; }
                        if cwd.is_some() && id.is_some() && title.is_some() && created > 0.0 { break; }
                    }
                    let id = id.unwrap_or_else(|| file.file_stem().unwrap_or_default().to_string_lossy().into_owned());
                    cwd.map(|cwd| Facts { cwd, id, title, created, mtime: stamp.0 })
                });
                cache.m.lock().unwrap().insert(file.clone(), (stamp, f.clone()));
                f
            }
        };
        let Some(f) = facts else { continue };
        let Some(p) = project_for_cwd(projects, &f.cwd) else { continue };
        cache.index.lock().unwrap().insert(f.id.clone(), file.clone());
        out.push(Session { provider: "claude".into(), native_session_id: f.id, workspace_id: p.workspace_id.clone(), project_id: p.id.clone(), cwd: p.root_path.clone(),
            title: f.title.unwrap_or("Claude chat".into()), status: "imported".into(), created_at: if f.created > 0.0 { f.created } else { f.mtime }, updated_at: f.mtime,
            usage: None, model: None, effort: None, extra: Map::new() });
    }
    out
}

pub fn find_transcript(id: &str, cache: &ScanCache) -> Option<PathBuf> {
    if let Some(p) = cache.index.lock().unwrap().get(id).cloned() { if p.exists() { return Some(p); } }
    let want = format!("{id}.jsonl");
    let f = collect_files(&claude_root().join("projects"), &|n| n == want, 2000, 3).into_iter().next()?;
    cache.index.lock().unwrap().insert(id.into(), f.clone());
    Some(f)
}

/// Đọc ĐUÔI 16 MiB: chat dài thì phần mới nhất mới là thứ cần hiện.
pub fn load_transcript(file: &Path) -> std::io::Result<Vec<Value>> {
    // Chỉ giữ `keep` event cuối: hub cắt về 1.500 sau đó, dựng đủ hàng chục nghìn event trước là đỉnh bộ nhớ vô ích.
    // Giữ 1 dư để `merge_transcript` vẫn biết là đã bị cắt.
    let keep = crate::hub::MAX_EVENTS + 1;
    let mut out: std::collections::VecDeque<Value> = Default::default(); let mut parser = Parser::default();
    let push = |e: Value, out: &mut std::collections::VecDeque<Value>| { out.push_back(e); if out.len() > keep { out.pop_front(); } };
    each_json_line(file, 16 * 1024 * 1024, true, |r| {
        if r.get("type").and_then(|t| t.as_str()) == Some("user") && !is_injected_user_turn(&r) {
            if let Some(t) = user_text(&r).filter(|t| !t.is_empty()) { push(json!({"type":"user_message","text":t,"timestamp":num(timestamp_of(&r, crate::store::now_ms()))}), &mut out); }
        }
        // Parser gắn timestamp = lúc đọc; transcript cũ phải mang giờ thật để merge cắt đúng mốc.
        let ts = timestamp_of(&r, 0.0);
        for mut e in parser.parse(&r) { if ts > 0.0 { e["timestamp"] = num(ts); } push(e, &mut out); }
    })?;
    Ok(out.into())
}

/// Nghịch đảo của việc nối path ảnh vào đầu prompt: tách lại để bong bóng vẽ ảnh.
pub fn recover_images(mut e: Value, roots: &[String]) -> Value {
    if e.get("type").and_then(|t| t.as_str()) != Some("user_message") || e.get("images").is_some() { return e; }
    let Some(text) = e.get("text").and_then(|t| t.as_str()).map(String::from) else { return e };
    let mut lines: Vec<&str> = text.split('\n').collect(); let mut imgs = vec![];
    while let Some(l) = lines.first() {
        let low = l.to_lowercase();
        if roots.iter().any(|r| l.starts_with(r.as_str())) && [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|x| low.ends_with(x)) { imgs.push(l.to_string()); lines.remove(0); } else { break; }
    }
    if !imgs.is_empty() { e["text"] = json!(lines.join("\n")); e["images"] = json!(imgs); }
    e
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn iso_dung_epoch() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(parse_iso("2026-12-04T10:00:00.500Z"), Some(1796378400500.0));
        assert_eq!(parse_iso("2026-12-04T17:00:00+07:00"), Some(1796378400000.0));
    }
    #[test]
    fn khop_project_dai_nhat() {
        let mk = |id: &str, r: &str| Project { id: id.into(), workspace_id: "w".into(), name: id.into(), root_path: r.into(), git_root: None, created_at: 0.0, updated_at: 0.0, chrome_profile: None };
        let ps = vec![mk("cha", "/a"), mk("con", "/a/b")];
        assert_eq!(project_for_cwd(&ps, "/a/b/c").unwrap().id, "con");
        assert!(project_for_cwd(&ps, "/ab").is_none());
    }
    #[test]
    fn luot_chen_khong_phai_nguoi_dung() {
        assert!(is_injected_user_turn(&json!({"origin":{"kind":"task-notification"}})));
        assert!(!is_injected_user_turn(&json!({"origin":{"kind":"human"}})));
        assert!(!is_injected_user_turn(&json!({})));
    }
}
