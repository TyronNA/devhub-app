//! Quét `$CODEX_HOME/sessions/**/rollout-*.jsonl`, đọc transcript/context. Port `codexHistory.ts`.
use super::parser::{is_history_item, parse_event, parse_history_record, snapshot};
use crate::claude::history::{collect_files, project_for_cwd, read_json_lines, timestamp_of, truncate_title};
use crate::store::{now_ms, num, Project, Session};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Context tiêm dưới role=user (`<recommended_plugins>`…, AGENTS.md ~270 KB) không phải lời người dùng.
pub fn is_injected_context(t: &str) -> bool {
    let x = t.trim_start();
    if x.starts_with("# AGENTS.md instructions") { let rest = &x["# AGENTS.md instructions".len()..]; if !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') { return true; } }
    let Some(r) = x.strip_prefix('<') else { return false };
    let r = r.strip_prefix('/').unwrap_or(r);
    let n = r.bytes().take_while(|c| c.is_ascii_alphabetic() || *c == b'_').count();
    n > 0 && r.as_bytes().get(n) == Some(&b'>')
}
fn content_text(c: &Value, sep: &str) -> String {
    c.as_array().map(|a| a.iter().filter_map(|x| x["text"].as_str().or(x["input_text"].as_str())).filter(|x| !x.is_empty()).collect::<Vec<_>>().join(sep)).unwrap_or_default()
}
pub fn event_user_text(r: &Value) -> Option<String> {
    let p = &r["payload"];
    if r["type"] != "event_msg" || p["type"] != "user_message" { return None; }
    p["message"].as_str().or(p["message"]["text"].as_str()).filter(|t| !t.trim().is_empty()).map(String::from)
}
pub fn item_user_text(r: &Value) -> Option<String> {
    let p = &r["payload"];
    if r["type"] != "response_item" || p["role"] != "user" { return None; }
    Some(content_text(&p["content"], " ")).filter(|t| !t.is_empty() && !is_injected_context(t))
}
fn item_completed_user_text(r: &Value) -> Option<String> {
    if !is_history_item(r) || r["payload"]["item"]["type"] != "UserMessage" { return None; }
    Some(content_text(&r["payload"]["item"]["content"], "")).filter(|t| !t.trim().is_empty())
}
/// Tiêu đề: ưu tiên câu thật, không có mới lấy bản gửi model.
fn user_text(r: &Value) -> Option<String> { item_completed_user_text(r).or_else(|| event_user_text(r)).or_else(|| item_user_text(r)) }

#[derive(Clone)]
struct Facts { cwd: String, id: String, title: Option<String>, created: f64, mtime: f64 }
#[derive(Default)]
pub struct ScanCache { m: Mutex<HashMap<PathBuf, ((f64, u64), Option<Facts>)>>, index: Mutex<HashMap<String, PathBuf>> }

fn rollouts(home: &Path, max: usize) -> Vec<PathBuf> { collect_files(&home.join("sessions"), &|n| n.starts_with("rollout-") && n.ends_with(".jsonl"), max, 6) }
fn meta_id(p: &Value) -> Option<String> { [&p["id"], &p["session_id"], &p["thread_id"]].into_iter().find_map(|x| x.as_str().filter(|s| !s.is_empty()).map(String::from)) }

pub fn discover(projects: &[Project], home: &Path, max_files: usize, cache: &ScanCache, provider: &str) -> Vec<Session> {
    let mut out = vec![];
    for file in rollouts(home, max_files) {
        let Ok(md) = std::fs::metadata(&file) else { continue };
        let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
        let stamp = (mtime, md.len());
        let hit = cache.m.lock().unwrap().get(&file).filter(|(s, _)| *s == stamp).map(|(_, f)| f.clone());
        let facts = match hit {
            Some(f) => f,
            None => {
                let f = read_json_lines(&file, 64 * 1024, false).ok().and_then(|rows| {
                    let (mut cwd, mut id, mut title, mut created) = (None::<String>, None::<String>, None::<String>, 0.0);
                    for r in &rows {
                        if r["type"] == "session_meta" { let p = &r["payload"]; if cwd.is_none() { cwd = p["cwd"].as_str().map(String::from); } if id.is_none() { id = meta_id(p); } }
                        if title.is_none() { title = user_text(r).map(|t| truncate_title(&t)); }
                        let t = timestamp_of(r, 0.0); if t > 0.0 && created == 0.0 { created = t; }
                        if cwd.is_some() && id.is_some() && title.is_some() && created > 0.0 { break; }
                    }
                    // codex ≥0.17x ghi `additional_tools` (~110 KB) trước prompt đầu: 64 KB không chạm tới prompt.
                    if cwd.is_some() && id.is_some() && title.is_none() && stamp.1 > 64 * 1024 {
                        if let Ok(more) = read_json_lines(&file, 1024 * 1024, false) { title = more.iter().find_map(user_text).map(|t| truncate_title(&t)); }
                    }
                    Some(Facts { cwd: cwd?, id: id?, title, created, mtime })
                });
                cache.m.lock().unwrap().insert(file.clone(), (stamp, f.clone()));
                f
            }
        };
        let Some(f) = facts else { continue };
        cache.index.lock().unwrap().insert(f.id.clone(), file.clone());
        let Some(p) = project_for_cwd(projects, &f.cwd) else { continue };
        out.push(Session { provider: provider.into(), native_session_id: f.id, workspace_id: p.workspace_id.clone(), project_id: p.id.clone(), cwd: f.cwd,
            title: f.title.unwrap_or("Codex chat".into()), status: "imported".into(), created_at: if f.created > 0.0 { f.created } else { f.mtime }, updated_at: f.mtime,
            usage: None, model: None, effort: None, extra: Map::new() });
    }
    out
}

pub fn find_transcript(id: &str, home: &Path, max: usize, cache: &ScanCache) -> Option<PathBuf> {
    if let Some(p) = cache.index.lock().unwrap().get(id).cloned() { if p.exists() { return Some(p); } }
    // Tên file chứa thread id: thử khớp tên trước khi mở từng file.
    let files = rollouts(home, max);
    let hit = files.iter().find(|f| f.file_name().map(|n| n.to_string_lossy().contains(id)).unwrap_or(false)).cloned()
        .or_else(|| files.into_iter().find(|f| read_json_lines(f, 64 * 1024, false).map(|rows| rows.iter().any(|r| r["type"] == "session_meta" && meta_id(&r["payload"]).as_deref() == Some(id))).unwrap_or(false)))?;
    cache.index.lock().unwrap().insert(id.into(), hit.clone());
    Some(hit)
}

/// Đọc ĐUÔI 16 MiB như Claude.
pub fn load_transcript(file: &Path, home: &Path) -> std::io::Result<Vec<Value>> {
    let rows = read_json_lines(file, 16 * 1024 * 1024, true)?;
    if rows.iter().any(is_history_item) { return Ok(rows.iter().flat_map(|r| parse_history_record(r, home)).collect()); }
    // Rollout cũ: `event_msg/user_message`, không có mới rơi về response_item.
    let has_event_turns = rows.iter().any(|r| event_user_text(r).is_some());
    let mut out = vec![];
    for r in &rows {
        let tx = if has_event_turns { event_user_text(r) } else { item_user_text(r) };
        let t = timestamp_of(r, now_ms());
        if let Some(x) = tx { out.push(json!({"type":"user_message","text":x,"timestamp":num(t)})); }
        for mut e in parse_event(r, home) { e["timestamp"] = num(t); out.push(e); }
        out.extend(parse_history_record(r, home).into_iter().filter(|e| e["type"] == "usage"));
    }
    Ok(out)
}

/// Sau lượt exec chỉ cần số đo context cuối: đọc đuôi 512 KB.
pub fn load_context(file: &Path, home: &Path) -> Option<Map<String, Value>> {
    let rows = read_json_lines(file, 512 * 1024, true).ok()?;
    let ev: Vec<Value> = rows.iter().flat_map(|r| parse_history_record(r, home)).collect();
    Some(snapshot(&ev)).filter(|u| !u.is_empty())
}

/// exec --json không có item cho ảnh image_gen (chỉ rollout, ~3 MB base64/dòng) ⇒ soi thư mục ảnh của thread.
pub fn list_images(id: &str, home: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(super::parser::image_root(home).join(id)) else { return vec![] };
    let mut v: Vec<(f64, PathBuf)> = rd.filter_map(|e| e.ok()).map(|e| e.path())
        .filter(|p| p.extension().map(|x| ["png", "jpg", "jpeg", "gif", "webp"].contains(&x.to_string_lossy().to_lowercase().as_str())).unwrap_or(false))
        .filter_map(|p| { let m = std::fs::metadata(&p).ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64(); Some((m, p)) }).collect();
    v.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    v.into_iter().map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn context_tiem_vao() {
        assert!(is_injected_context("<environment_context>x")); assert!(is_injected_context("  </user_instructions>"));
        assert!(is_injected_context("# AGENTS.md instructions for /a")); assert!(!is_injected_context("<3 cảm ơn")); assert!(!is_injected_context("sửa lỗi"));
    }
}
