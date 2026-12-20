//! Port `codexEventParser.ts` + `codexHistoryParser.ts`. Hai dạng KHÁC nhau hẳn:
//!   stdout `codex exec --json` -> {type:'item.completed', item:{type:'agent_message'}}
//!   rollout JSONL              -> {type:'event_msg', payload:{type:'item_completed', item:{type:'AgentMessage'}}}
//! Đưa rollout vào parser stdout thì không khớp nhánh nào (transcript chỉ còn câu người dùng).
use crate::claude::history::timestamp_of;
use crate::store::{now_ms, num};
use serde_json::{json, Map, Value};
use std::path::{Component, Path, PathBuf};

fn s(v: &Value) -> String { match v { Value::String(x) => x.clone(), Value::Null => String::new(), Value::Bool(b) => b.to_string(), Value::Number(n) => n.to_string(), o => o.to_string() } }
/// `a || b` của JS trên chuỗi: rỗng/thiếu thì lấy cái sau.
fn or(a: &Value, b: &Value) -> String { let x = s(a); if x.is_empty() { s(b) } else { x } }
fn ts(t: f64) -> Value { num(t) }
/// Field `undefined` của bản TS không đi vào JSON; ở đây là null ⇒ bỏ.
fn clean(mut v: Value) -> Value { if let Some(o) = v.as_object_mut() { o.retain(|_, x| !x.is_null()); } v }

/// CLI trả lỗi lồng nhiều tầng; lấy câu người đọc được thay vì phun cả cục JSON.
pub fn error_text(raw: &Value) -> String {
    let e = &raw["error"];
    for m in [&e["message"], &e["error"]["message"], &raw["message"]] { if let Some(x) = m.as_str().map(str::trim).filter(|x| !x.is_empty()) { return x.into(); } }
    if let Some(x) = e.as_str() {
        if let Ok(j) = serde_json::from_str::<Value>(x) { let m = or(&j["error"]["message"], &j["message"]); if !m.is_empty() { return m; } }
        return x.into();
    }
    "Codex turn failed".into()
}

pub fn image_root(home: &Path) -> PathBuf { home.join("generated_images") }
fn is_image_name(p: &str) -> bool { let l = p.to_lowercase(); [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|x| l.ends_with(x)) }
/// `path.resolve` thuần chữ: gỡ `.`/`..` mà không chạm đĩa.
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() { match c { Component::ParentDir => { out.pop(); } Component::CurDir => {} x => out.push(x.as_os_str()) } }
    out
}
/// Ảnh Codex đã nằm sẵn trên đĩa; chỉ nhận đường dẫn nằm trong đúng thư mục ảnh.
fn saved_image_path(item: &Value, home: &Path) -> Option<String> {
    let p = item["savedPath"].as_str()?.trim();
    if p.is_empty() || !Path::new(p).is_absolute() || !is_image_name(p) { return None; }
    let r = normalize(Path::new(p));
    r.starts_with(image_root(home)).then(|| r.to_string_lossy().into_owned())
}
fn image_mime(item: &Value) -> &'static str {
    let explicit = or(&item["mime_type"], &item["mime"]); let explicit = if explicit.is_empty() { s(&item["content_type"]) } else { explicit }.to_lowercase();
    for m in ["image/png", "image/jpeg", "image/gif", "image/webp"] { if explicit == m { return m; } }
    let t = or(&item["title"], &item["name"]).to_lowercase();
    if t.ends_with(".jpg") || t.ends_with(".jpeg") { "image/jpeg" } else if t.ends_with(".gif") { "image/gif" } else if t.ends_with(".webp") { "image/webp" } else { "image/png" }
}
fn b64ish(x: &str) -> bool { !x.is_empty() && x.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/' || c == b'=') }
/// Trần khớp đường dán ảnh của webview: cùng là bytes đi qua một ống.
const MAX_IMAGE_B64: usize = 12 * 1024 * 1024;

/// Ưu tiên `savedPath` (ảnh ~1,7 MB base64/tấm, không nhét vào cache); base64 chỉ là đường lùi.
pub fn image_event(item: &Value, t: f64, home: &Path) -> Option<Value> {
    let alt: String = { let a = or(&item["title"], &item["name"]); let a = if a.is_empty() { "Generated image".into() } else { a }; a.trim().chars().take(200).collect() };
    let alt = if alt.is_empty() { "Generated image".to_string() } else { alt };
    if let Some(p) = saved_image_path(item, home) { return Some(json!({"type":"assistant_image","path":p,"alt":alt,"timestamp":ts(t)})); }
    let raw = item["result"].as_str().map(str::trim).unwrap_or("");
    if raw.is_empty() || raw.len() > MAX_IMAGE_B64 { return None; }
    let low = raw.to_lowercase();
    let data = ["png", "jpeg", "gif", "webp"].iter().find_map(|m| { let pre = format!("data:image/{m};base64,"); low.starts_with(&pre).then(|| (format!("image/{m}"), &raw[pre.len()..])) });
    let (mime, enc) = match data { Some((m, e)) => (m, e), None => (image_mime(item).to_string(), raw) };
    if !b64ish(enc) { return None; }
    Some(json!({"type":"assistant_image","src":format!("data:{mime};base64,{enc}"),"alt":alt,"timestamp":ts(t)}))
}

/// `changes` thật là MAP `path -> {type}` (100% trên 157 record rollout); dạng phẳng chỉ ở fixture cũ.
pub fn file_change_events(item: &Value, t: f64) -> Vec<Value> {
    let change = |raw: &str| { let l = raw.to_lowercase(); if l.contains("add") || l.contains("create") { "add" } else if l.contains("delete") || l.contains("remove") { "delete" } else { "modify" } };
    let ch = &item["changes"];
    if let Some(m) = ch.as_object() {
        return m.iter().map(|(p, v)| { let k = or(&v["type"], &v["kind"]); let k = if k.is_empty() { s(&v["change"]) } else { k };
            json!({"type":"file_changed","path":p,"change":change(&k),"timestamp":ts(t)}) }).collect();
    }
    let list: Vec<&Value> = match ch.as_array() { Some(a) => a.iter().collect(), None => vec![item] };
    list.into_iter().map(|c| json!({"type":"file_changed","path":or(&c["path"], &c["file_path"]),"change":change(&or(&c["kind"], &c["change"])),"timestamp":ts(t)})).collect()
}

/// MCP tool: `result.content[].text` là thứ đáng hiện; `isError` mới là lỗi, `status` thì không.
pub fn mcp_tool_event(item: &Value, t: f64, call_id: Option<String>) -> Value {
    let body = match item["result"]["content"].as_array() {
        Some(a) => a.iter().map(|c| s(&c["text"])).filter(|x| !x.is_empty()).collect::<Vec<_>>().join("\n"),
        None => s(&item["result"]),
    };
    let failed = item["result"]["isError"] == true || item["status"] == "failed";
    let summary = if failed { let e = s(&item["error"]); if !e.is_empty() { e } else if !body.is_empty() { body } else { "failed".into() } } else { body };
    let summary: String = summary.trim().chars().take(65536).collect();
    let server = s(&item["server"]);
    clean(json!({"type":"tool_completed","tool":if server.is_empty() { "mcp".into() } else { server },"label":or(&item["tool"], &item["name"]),
        "summary":if summary.is_empty() { Value::Null } else { json!(summary) },"callId":call_id,"timestamp":ts(t)}))
}

/// Sub-agent của Codex là thread FORK trong chính process exec; không có item này thì suốt
/// `wait_agent` (đo: 22 phút) UI im lặng. Tên item khác nhau theo đường đọc ⇒ chuẩn hoá.
pub fn agent_item_kind(item: &Value) -> Option<&'static str> {
    let k = s(&item["type"]).to_lowercase().replace('_', "");
    match k.as_str() { "subagentactivity" => Some("subagent"), "collabagenttoolcall" | "collabtoolcall" => Some("collab"), _ => None }
}
const AGENT_RUNNING: [&str; 6] = ["started", "starting", "running", "in_progress", "inprogress", "pending"];
const AGENT_DONE: [&str; 7] = ["completed", "failed", "terminated", "aborted", "cancelled", "canceled", "yielded"];
pub fn agent_event(item: &Value, t: f64) -> Option<Value> {
    let kind = agent_item_kind(item)?;
    if kind == "subagent" {
        let thread = or(&item["agent_thread_id"], &item["agentThreadId"]);
        let state = s(&item["kind"]).to_lowercase();
        let label = { let l = or(&item["agent_path"], &item["agentPath"]); if !l.is_empty() { l } else if !thread.is_empty() { thread.clone() } else { "sub-agent".into() } };
        // `started` và `completed` mang id KHÁC nhau ⇒ ghép theo thread; chỉ các mốc vòng đời.
        let call_id = (!thread.is_empty() && (AGENT_RUNNING.contains(&state.as_str()) || AGENT_DONE.contains(&state.as_str()))).then(|| format!("subagent:{thread}"));
        let summary = [if state.is_empty() { "activity".to_string() } else { state.clone() }, thread.clone()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
        return Some(clean(if AGENT_RUNNING.contains(&state.as_str()) { json!({"type":"tool_started","tool":"Agent","label":label,"callId":call_id,"timestamp":ts(t)}) }
            else { json!({"type":"tool_completed","tool":"Agent","label":label,"summary":summary,"callId":call_id,"timestamp":ts(t)}) }));
    }
    let tool = { let x = or(&item["tool"], &item["name"]); if x.is_empty() { "collab".into() } else { x } };
    let status = s(&item["status"]).to_lowercase();
    let call_id = { let x = s(&item["id"]); (!x.is_empty()).then_some(x) };
    let mut label = vec![tool];
    for k in ["receiver_agents", "receiver_thread_ids"] {
        for x in item[k].as_array().map(|a| a.as_slice()).unwrap_or(&[]) { let v = if x.is_string() { s(x) } else { or(&x["agent_path"], &x["thread_id"]) }; if !v.is_empty() { label.push(v); } }
    }
    let label = label.join(" ");
    Some(clean(if status.is_empty() || AGENT_RUNNING.contains(&status.as_str()) { json!({"type":"tool_started","tool":"Agent","label":label,"callId":call_id,"timestamp":ts(t)}) }
        else { json!({"type":"tool_completed","tool":"Agent","label":label,"summary":status,"callId":call_id,"timestamp":ts(t)}) }))
}

/// Một dòng stdout của `codex exec --json` -> 0..n event.
pub fn parse_event(raw: &Value, home: &Path) -> Vec<Value> {
    let mut out = vec![]; let t = now_ms();
    if !raw.is_object() { return out; }
    let ty = s(&raw["type"]); let item = &raw["item"];
    let call_id = { let x = or(&item["id"], &item["item_id"]); (!x.is_empty()).then_some(x) };
    if item.is_object() && agent_item_kind(item).is_some() && ty.starts_with("item.") { out.extend(agent_event(item, t)); return out; }
    let it = s(&item["type"]);
    if ty == "item.started" && it == "command_execution" { out.push(clean(json!({"type":"command_started","command":or(&item["command"], &item["cmd"]),"callId":call_id,"timestamp":ts(t)}))); }
    else if ty == "item.started" && it == "mcp_tool_call" { let sv = s(&item["server"]); out.push(clean(json!({"type":"tool_started","tool":if sv.is_empty() { "mcp".into() } else { sv },"label":or(&item["tool"], &item["name"]),"callId":call_id,"timestamp":ts(t)}))); }
    else if ty == "item.completed" && item.is_object() {
        match it.as_str() {
            "agent_message" => out.push(json!({"type":"assistant_message","text":or(&item["text"], &item["message"]),"timestamp":ts(t)})),
            "reasoning" => if let Some(x) = item["text"].as_str().map(str::trim).filter(|x| !x.is_empty()) { out.push(json!({"type":"reasoning_summary","text":x,"timestamp":ts(t)})); },
            "command_execution" => { let ec = if item["exit_code"].is_null() { item["exitCode"].clone() } else { item["exit_code"].clone() };
                out.push(clean(json!({"type":"command_completed","command":or(&item["command"], &item["cmd"]),"exitCode":ec,"output":or(&item["aggregated_output"], &item["output"]).chars().take(65536).collect::<String>(),"callId":call_id,"timestamp":ts(t)}))); }
            "file_change" => out.extend(file_change_events(item, t)),
            "mcp_tool_call" => out.push(mcp_tool_event(item, t, call_id)),
            x if x.eq_ignore_ascii_case("extension") => out.extend(image_event(item, t, home)),
            _ => {}
        }
    } else if ty == "turn.completed" {
        let u = &raw["usage"];
        // exec báo TỔNG qua các lần gọi model trong lượt, không phải context đang dùng — context đọc từ rollout sau khi thoát.
        out.push(json!({"type":"usage","usage":clean(json!({"inputTokens":u["input_tokens"],"outputTokens":u["output_tokens"],"cachedInputTokens":u["cached_input_tokens"],"cacheWriteInputTokens":u["cache_write_input_tokens"],"reasoningOutputTokens":u["reasoning_output_tokens"]})),"timestamp":ts(t)}));
        out.push(json!({"type":"turn_done","timestamp":ts(t)}));
    } else if ty == "turn.failed" { out.push(json!({"type":"error","message":error_text(raw),"timestamp":ts(t)})); }
    // exec phát `error` cả cho lỗi sẽ tự thử lại (JSONL mất cờ willRetry); lỗi chết thật luôn kèm `turn.failed` + exit 1.
    else if ty == "error" { out.push(json!({"type":"warning","message":error_text(raw),"timestamp":ts(t)})); }
    out
}

// ---------- rollout ----------
fn text_of(content: &Value) -> String {
    if let Some(x) = content.as_str() { return x.into(); }
    // UserMessage dùng {type:'text'}, AgentMessage dùng {type:'Text'} — nhận cả hai.
    content.as_array().map(|a| a.iter().map(|c| if c.is_string() { s(c) } else { let t = s(&c["text"]); if t.is_empty() { s(&c["input_text"]) } else { t } }).collect::<String>()).unwrap_or_default()
}
const MAX_INLINE_IMAGE: usize = 12 * 1024 * 1024;
/// `local_image` là path (Dev Hub đính bằng `-i`); `image` là data URI do client khác dán — bản duy nhất.
fn user_images_of(content: &Value) -> Vec<String> {
    let mut out = vec![];
    for c in content.as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        if !c.is_object() { continue; }
        let ty = s(&c["type"]).to_lowercase();
        if ty == "local_image" || ty == "localimage" {
            // Rollout cũ có `local_image` là 'resume'/id/'-' (do `-i` ăn mất positional): chỉ path tuyệt đối + đuôi ảnh.
            let p = c["path"].as_str().map(str::trim).unwrap_or("");
            if !p.is_empty() && Path::new(p).is_absolute() && is_image_name(p) { out.push(p.to_string()); }
        } else if ty == "image" || ty == "input_image" {
            let src = { let a = or(&c["image_url"], &c["url"]); if a.is_empty() { s(&c["data"]) } else { a } }.trim().to_string();
            let low = src.to_lowercase();
            let ok = ["png", "jpeg", "gif", "webp"].iter().any(|m| { let pre = format!("data:image/{m};base64,"); low.starts_with(&pre) && b64ish(&src[pre.len()..]) });
            if ok && src.len() <= MAX_INLINE_IMAGE { out.push(src); }
        }
    }
    out
}
fn command_of(item: &Value) -> String {
    match &item["command"] {
        Value::Array(a) => a.iter().map(s).collect::<Vec<_>>().join(" "),
        Value::String(x) => x.clone(),
        _ => item["parsed_cmd"][0]["cmd"].as_str().unwrap_or("").into(),
    }
}
fn output_of(item: &Value) -> String {
    let raw = [&item["aggregated_output"], &item["stdout"], &item["output"]].into_iter().find(|x| !x.is_null()).map(s).unwrap_or_default();
    let err = item["stderr"].as_str().filter(|e| !e.trim().is_empty()).map(|e| format!("\n{e}")).unwrap_or_default();
    format!("{raw}{err}").chars().take(65536).collect()
}
pub fn is_history_item(r: &Value) -> bool { r["type"] == "event_msg" && r["payload"]["type"] == "item_completed" && r["payload"]["item"].is_object() }

/// Một record rollout -> 0..n event (giờ thật của record).
pub fn parse_history_record(r: &Value, home: &Path) -> Vec<Value> {
    let mut out = vec![]; let p = &r["payload"];
    if !p.is_object() { return out; }
    let t = timestamp_of(r, now_ms());
    let pt = s(&p["type"]);
    if pt == "item_completed" && p["item"].is_object() {
        let item = &p["item"]; let kind = s(&item["type"]);
        if agent_item_kind(item).is_some() { out.extend(agent_event(item, t)); return out; }
        match kind.as_str() {
            "UserMessage" => {
                let text = text_of(&item["content"]); let images = user_images_of(&item["content"]);
                // Tin chỉ có ảnh từng bị bỏ hẳn — mở lại transcript là mất dấu.
                if !text.trim().is_empty() || !images.is_empty() { let mut e = json!({"type":"user_message","text":text,"timestamp":ts(t)}); if !images.is_empty() { e["images"] = json!(images); } out.push(e); }
            }
            "AgentMessage" => { let text = text_of(&item["content"]); if !text.trim().is_empty() { out.push(json!({"type":"assistant_message","text":text,"timestamp":ts(t)})); } }
            "Reasoning" => {
                let text = item["summary_text"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).filter(|x| !x.trim().is_empty()).collect::<Vec<_>>().join("\n")).unwrap_or_default();
                if !text.trim().is_empty() { out.push(json!({"type":"reasoning_summary","text":text.trim(),"timestamp":ts(t)})); }
            }
            "CommandExecution" => { let ec = if item["exit_code"].is_null() { item["exitCode"].clone() } else { item["exit_code"].clone() };
                out.push(clean(json!({"type":"command_completed","command":command_of(item),"exitCode":ec,"output":output_of(item),"timestamp":ts(t)}))); }
            "FileChange" => out.extend(file_change_events(item, t)),
            "McpToolCall" => { let id = s(&item["id"]); out.push(mcp_tool_event(item, t, (!id.is_empty()).then_some(id))); }
            "Error" => { let m = s(&item["message"]); let m = if m.is_empty() { "Codex error".to_string() } else { m }; out.push(json!({"type":"error","message":m,"timestamp":ts(t)})); }
            k if k.eq_ignore_ascii_case("extension") => match image_event(item, t, home) {
                Some(e) => out.push(e),
                None => { let k2 = s(&item["kind"]); let q = or(&item["query"], &item["action"]["query"]); out.push(json!({"type":"tool_completed","tool":if k2.is_empty() { "extension".into() } else { k2 },"label":q,"timestamp":ts(t)})); }
            },
            _ => {} // ContextCompaction/TodoList… không có gì đáng hiện.
        }
        return out;
    }
    if pt == "token_count" {
        let info = &p["info"]; let mut u = Map::new();
        let total = &info["total_token_usage"];
        for (src, dst) in [("input_tokens", "inputTokens"), ("cached_input_tokens", "cachedInputTokens"), ("cache_write_input_tokens", "cacheWriteInputTokens"), ("output_tokens", "outputTokens"), ("reasoning_output_tokens", "reasoningOutputTokens")] {
            if let Some(x) = total[src].as_f64() { u.insert(dst.into(), num(x)); }
        }
        // Quota theo gói có thể đổi cửa sổ: không mặc định primary = 5 giờ.
        let limits = &p["rate_limits"];
        if limits.is_object() && (limits["limit_id"].is_null() || limits["limit_id"] == "" || limits["limit_id"] == "codex") {
            for w in [&limits["primary"], &limits["secondary"]] {
                let key = match w["window_minutes"].as_f64() { Some(x) if x == 300.0 => "quota5h", Some(x) if x == 10080.0 => "quota7d", _ => continue };
                let Some(pct) = w["used_percent"].as_f64().filter(|x| (0.0..=100.0).contains(x)) else { continue };
                u.insert(format!("{key}UsedPercentage"), num(pct)); u.insert(format!("{key}ObservedAt"), num(timestamp_of(r, 0.0))); u.insert(format!("{key}Authoritative"), json!(true));
                if let Some(rs) = w["resets_at"].as_f64().filter(|x| *x > 0.0) { u.insert(format!("{key}ResetsAt"), num(rs * 1000.0)); }
            }
        }
        // Lần gọi model cuối, không phải tổng (tổng lặp lại input qua mỗi lần gọi). 0 là thật ngay sau khi nén.
        if let Some(x) = info["last_token_usage"]["total_tokens"].as_f64().filter(|x| *x >= 0.0) { u.insert("contextUsedTokens".into(), num(x)); }
        if let Some(x) = info["model_context_window"].as_f64().filter(|x| *x > 0.0) { u.insert("contextWindowTokens".into(), num(x)); }
        if !u.is_empty() { out.push(json!({"type":"usage","usage":u,"timestamp":ts(t)})); }
        return out;
    }
    if pt == "task_complete" { out.push(json!({"type":"turn_done","timestamp":ts(t)})); }
    else if pt == "error" { let m = or(&p["message"], &p["error"]); out.push(json!({"type":"error","message":if m.is_empty() { "Codex error".into() } else { m },"timestamp":ts(t)})); }
    out
}

/// Chỉ khôi phục gauge (context/quota), không cộng lại bộ đếm khi mở lịch sử.
pub fn snapshot(events: &[Value]) -> Map<String, Value> {
    let mut u = Map::new();
    for e in events.iter().filter(|e| e["type"] == "usage") { if let Some(o) = e["usage"].as_object() { for (k, v) in o { if !v.is_null() && (k.starts_with("context") || k.starts_with("quota")) { u.insert(k.clone(), v.clone()); } } } }
    u
}
pub const COUNTERS: [&str; 5] = ["inputTokens", "cachedInputTokens", "cacheWriteInputTokens", "outputTokens", "reasoningOutputTokens"];
/// Bộ đếm tích luỹ trong rollout (giá trị cuối), để điền vào session chưa có — không merge.
pub fn history_counters(events: &[Value]) -> Map<String, Value> {
    let mut u = Map::new();
    for e in events.iter().filter(|e| e["type"] == "usage") { for k in COUNTERS { if let Some(v) = e["usage"].get(k).filter(|v| !v.is_null()) { u.insert(k.into(), v.clone()); } } }
    u
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Đường dẫn tuyệt đối theo nền tảng: trên Windows `/a` không tuyệt đối (thiếu ổ đĩa) nên parser từ chối đúng.
    fn abs(p: &str) -> String { if cfg!(windows) { format!("C:{p}") } else { p.to_string() } }
    fn home() -> PathBuf { PathBuf::from(abs("/h/.codex")) }
    #[test]
    fn error_cua_exec_chi_la_warning() {
        let e = parse_event(&json!({"type":"error","message":"Reconnecting… 1/5"}), &home());
        assert_eq!(e[0]["type"], "warning");
        let f = parse_event(&json!({"type":"turn.failed","error":{"message":"boom"}}), &home());
        assert_eq!(f[0]["type"], "error"); assert_eq!(f[0]["message"], "boom");
    }
    #[test]
    fn loi_json_long_trong_chuoi() { assert_eq!(error_text(&json!({"error":"{\"error\":{\"message\":\"quota\"}}"})), "quota"); }
    #[test]
    fn file_change_dang_map() {
        let e = file_change_events(&json!({"changes":{"/a.rs":{"type":"add"},"/b.rs":{"type":"update"}}}), 1.0);
        assert_eq!(e.len(), 2); assert_eq!(e[0]["change"], "add"); assert_eq!(e[1]["change"], "modify");
    }
    #[test]
    fn anh_ngoai_thu_muc_bi_tu_choi() {
        assert!(image_event(&json!({"savedPath":abs("/h/.codex/generated_images/t/a.png")}), 1.0, &home()).unwrap()["path"].is_string());
        assert!(image_event(&json!({"savedPath":abs("/h/.codex/generated_images/../auth.png")}), 1.0, &home()).is_none());
        assert!(image_event(&json!({"result":"iVBORw0KGgo="}), 1.0, &home()).unwrap()["src"].as_str().unwrap().starts_with("data:image/png;base64,"));
    }
    #[test]
    fn rollout_token_count() {
        let r = json!({"timestamp":"2026-12-04T10:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":0},"model_context_window":475000,"total_token_usage":{"input_tokens":10}},"rate_limits":{"primary":{"window_minutes":300,"used_percent":12.5,"resets_at":100}}}});
        let e = parse_history_record(&r, &home());
        let u = &e[0]["usage"];
        assert_eq!(u["contextUsedTokens"], 0); assert_eq!(u["quota5hUsedPercentage"], 12.5); assert_eq!(u["quota5hResetsAt"], 100000); assert_eq!(u["inputTokens"], 10);
        let snap = snapshot(&e); assert!(snap.get("inputTokens").is_none()); assert_eq!(snap["contextWindowTokens"], 475000);
    }
    #[test]
    fn rollout_user_local_image_loc_rac() {
        let r = json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":"hi"},{"type":"local_image","path":"resume"},{"type":"local_image","path":abs("/a/b.png")}]}}});
        let e = parse_history_record(&r, &home());
        assert_eq!(e[0]["images"], json!([abs("/a/b.png")])); assert_eq!(e[0]["text"], "hi");
    }
    #[test]
    fn subagent_ghep_theo_thread() {
        let a = agent_event(&json!({"type":"SubAgentActivity","kind":"started","agent_thread_id":"t1"}), 1.0).unwrap();
        let b = agent_event(&json!({"type":"sub_agent_activity","kind":"completed","agent_thread_id":"t1"}), 2.0).unwrap();
        assert_eq!(a["type"], "tool_started"); assert_eq!(b["type"], "tool_completed"); assert_eq!(a["callId"], b["callId"]);
    }
}
