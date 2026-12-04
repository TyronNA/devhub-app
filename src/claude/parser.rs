//! Port 1:1 của `claudeEventParser.ts`. Lý do của từng nhánh ghi ở bản TS; ở đây chỉ nhắc chỗ dễ sai.
use crate::store::{now_ms, num};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

const MAX_IMAGE_B64: usize = 12 * 1024 * 1024;

pub fn tool_image_dir() -> PathBuf { std::env::temp_dir().join("devhub-tool-images") }

fn s(v: &Value) -> String { match v { Value::String(x) => x.clone(), Value::Null => String::new(), o => o.to_string() } }
fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> { v.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty()) }

fn label_tool(name: &str, input: &Value) -> String {
    if input.is_null() { return name.into(); }
    if name == "Agent" || name == "Task" {
        let what = str_of(input, "description").unwrap_or("").trim().to_string();
        let kind = str_of(input, "subagent_type").unwrap_or("").trim().to_string();
        let parts: Vec<String> = [what, if kind.is_empty() { String::new() } else { format!("({kind})") }].into_iter().filter(|x| !x.is_empty()).collect();
        return if parts.is_empty() { name.into() } else { parts.join(" ") };
    }
    for k in ["file_path", "path", "command", "query"] { if let Some(x) = str_of(input, k) { return x.into(); } }
    name.into()
}
fn cut(t: String) -> String { if t.len() <= 65536 { t } else { let mut i = 65536; while !t.is_char_boundary(i) { i -= 1; } t[..i].to_string() } }
fn result_text(c: &Value) -> Option<String> {
    match c {
        Value::String(x) => Some(cut(x.clone())),
        Value::Array(a) => {
            let t: Vec<String> = a.iter().map(|x| match x { Value::String(s) => s.clone(), o => o.get("text").or(o.get("content")).map(s).unwrap_or_default() }).filter(|x| !x.is_empty()).collect();
            if t.is_empty() { None } else { Some(cut(t.join("\n"))) }
        }
        Value::Object(_) => Some(cut(c.to_string())),
        _ => None,
    }
}
fn ext_for(mime: &str) -> Option<&'static str> { match mime { "image/png" => Some(".png"), "image/jpeg" => Some(".jpg"), "image/gif" => Some(".gif"), "image/webp" => Some(".webp"), _ => None } }
/// Tên = sha1 nội dung (cùng cách với extension ⇒ dùng chung thư mục cache ảnh).
fn spill(dir: &Option<PathBuf>, mime: &str, data: &str) -> Option<String> {
    use base64::Engine;
    let dir = dir.as_ref()?;
    let file = dir.join(format!("{}{}", sha1_smol::Sha1::from(data.as_bytes()).digest().to_string(), ext_for(mime)?));
    if !file.exists() {
        std::fs::create_dir_all(dir).ok()?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
        let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, bytes).ok()?; std::fs::rename(&tmp, &file).ok()?;
    }
    Some(file.to_string_lossy().into_owned())
}
fn result_images(c: &Value, dir: &Option<PathBuf>) -> Vec<Value> {
    let Some(a) = c.as_array() else { return vec![] };
    a.iter().filter_map(|x| {
        if x.get("type")?.as_str()? != "image" { return None; }
        let src = x.get("source")?; let mime = src.get("media_type")?.as_str()?.to_lowercase();
        if src.get("type")?.as_str()? != "base64" || ext_for(&mime).is_none() { return None; }
        let data = src.get("data")?.as_str()?;
        if data.is_empty() || data.len() > MAX_IMAGE_B64 || !data.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=') { return None; }
        Some(match spill(dir, &mime, data) { Some(p) => json!({"path":p}), None => json!({"src":format!("data:{mime};base64,{data}")}) })
    }).collect()
}
fn is_shell(n: &str) -> bool { let n = n.to_lowercase(); n == "bash" || n.contains("shell") }
fn exit_code(t: &Option<String>) -> i64 {
    let t = t.as_deref().unwrap_or("");
    for line in t.lines() { if let Some(r) = line.strip_prefix("Exit code ") { if let Ok(n) = r.split_whitespace().next().unwrap_or("").parse() { return n; } } }
    1
}
fn change_for(n: &str) -> Option<&'static str> {
    let n = n.to_lowercase();
    if n == "write" || n.contains("create") { Some("add") } else if n == "edit" || n.contains("patch") || n.contains("replace") { Some("modify") }
    else if n.contains("delete") || n.contains("remove") { Some("delete") } else { None }
}
pub fn task_progress(raw: &Value) -> Option<String> {
    let u = raw.get("usage").cloned().unwrap_or(Value::Null); let mut bits = vec![];
    if let Some(x) = str_of(raw, "subagent_type") { bits.push(x.to_string()); }
    if let Some(n) = u.get("tool_uses").and_then(|x| x.as_f64()) { if n > 0.0 { bits.push(format!("{} tool call{}", n as i64, if n > 1.0 { "s" } else { "" })); } }
    if let Some(x) = str_of(raw, "last_tool_name") { bits.push(format!("last: {x}")); }
    if let Some(ms) = u.get("duration_ms").and_then(|x| x.as_f64()) { if ms > 0.0 { bits.push(format!("{}s", (ms / 1000.0).round() as i64)); } }
    if bits.is_empty() { None } else { Some(bits.join(" \u{b7} ")) }
}
pub fn session_id_of(raw: &Value) -> Option<String> {
    str_of(raw, "session_id").or(str_of(raw, "sessionId")).or(raw.get("message").and_then(|m| str_of(m, "session_id"))).map(String::from)
}
fn ghost(c: &Value) -> bool {
    let one = |x: &Value| x.get("type").and_then(|t| t.as_str()) == Some("text") && x.get("text").map(s).unwrap_or_default().trim() == "No response requested.";
    match c { Value::Array(a) => a.iter().all(one), Value::String(t) => t.trim() == "No response requested.", _ => false }
}
pub fn derive_context(raw: &Value) -> (Option<f64>, Option<f64>) {
    let Some(mu) = raw.get("modelUsage").and_then(|m| m.as_object()) else { return (None, None) };
    let mut best: Option<&Value> = None; let mut window = 0.0;
    for m in mu.values() { let w = m.get("contextWindow").and_then(|x| x.as_f64()).unwrap_or(0.0); if w > window { window = w; best = Some(m); } }
    let Some(best) = best else { return (None, None) };
    let f = |v: Option<&Value>| v.and_then(|x| x.as_f64()).unwrap_or(0.0);
    let last = raw.get("usage").and_then(|u| u.get("iterations")).and_then(|i| i.as_array()).and_then(|a| a.last());
    let mut used = match last {
        Some(l) => f(l.get("input_tokens")) + f(l.get("cache_read_input_tokens")) + f(l.get("cache_creation_input_tokens")),
        None => f(best.get("inputTokens")) + f(best.get("cacheReadInputTokens")) + f(best.get("cacheCreationInputTokens")),
    };
    if used > window { used = window; }
    (if used > 0.0 { Some(used) } else { None }, Some(window))
}

struct Pending { name: String, label: String, command: Option<String>, file_path: Option<String>, change: Option<&'static str> }

pub struct Parser {
    image_dir: Option<PathBuf>,
    pending: HashMap<String, Pending>,
    saw_delta: bool,
    announced: HashSet<String>,
    backgrounded: HashSet<String>,
    cache_msg: Option<String>,
}
impl Default for Parser { fn default() -> Self { Parser::new(Some(tool_image_dir())) } }

impl Parser {
    pub fn new(image_dir: Option<PathBuf>) -> Self { Parser { image_dir, pending: HashMap::new(), saw_delta: false, announced: HashSet::new(), backgrounded: HashSet::new(), cache_msg: None } }

    fn cache_mark(&mut self, id: Option<&Value>, u: Option<&Value>, t: f64, out: &mut Vec<Value>) {
        let Some(u) = u.filter(|u| u.is_object()) else { return };
        let key = id.map(s).filter(|k| !k.is_empty());
        if key.is_some() && key == self.cache_msg { return; }
        let g = |k: &str| u.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
        let (read, write) = (g("cache_read_input_tokens"), g("cache_creation_input_tokens"));
        if read + write <= 0.0 { return; }
        self.cache_msg = key;
        let cc = u.get("cache_creation").cloned().unwrap_or(Value::Null);
        let h = |k: &str| cc.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
        let mut usage = json!({"cacheAnchorAt":num(t),"cacheTokens":num(g("input_tokens")+read+write)});
        // Không gửi key rỗng: webview gộp bằng Object.assign, key undefined xoá TTL đã biết.
        if h("ephemeral_1h_input_tokens") > 0.0 { usage["cacheTtlMs"] = json!(3600000); } else if h("ephemeral_5m_input_tokens") > 0.0 { usage["cacheTtlMs"] = json!(300000); }
        out.push(json!({"type":"usage","usage":usage,"timestamp":num(t)}));
    }

    pub fn parse(&mut self, raw: &Value) -> Vec<Value> {
        let mut out = vec![]; let t = now_ms(); let ts = num(t);
        if !raw.is_object() { return out; }
        if raw.get("parent_tool_use_id").map(|x| !x.is_null() && x != "").unwrap_or(false) { return out; }
        let ty = raw.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let msg = raw.get("message").cloned().unwrap_or(Value::Null);
        if ty == "assistant" && msg.get("model").and_then(|x| x.as_str()) == Some("<synthetic>") && raw.get("isApiErrorMessage") != Some(&Value::Bool(true)) && ghost(msg.get("content").unwrap_or(&Value::Null)) { return out; }
        match ty {
            "assistant" => {
                self.cache_mark(msg.get("id"), msg.get("usage"), t, &mut out);
                if let Some(c) = msg.get("content").and_then(|c| c.as_array()) {
                    for part in c {
                        let pt = part.get("type").and_then(|x| x.as_str()).unwrap_or("");
                        if pt == "thinking" { if let Some(th) = part.get("thinking").and_then(|x| x.as_str()) { if !th.trim().is_empty() { out.push(json!({"type":"assistant_message","text":th.trim(),"timestamp":ts})); } } }
                        if pt == "text" { if let Some(tx) = str_of(part, "text") { if !self.saw_delta { out.push(json!({"type":"assistant_message","text":tx,"timestamp":ts})); } } }
                        if pt == "tool_use" {
                            let name = str_of(part, "name").unwrap_or("tool").to_string(); let input = part.get("input").cloned().unwrap_or(Value::Null);
                            let label = label_tool(&name, &input);
                            let id = str_of(part, "id").or(str_of(part, "tool_use_id")).unwrap_or("").to_string();
                            let p = Pending { name: name.clone(), label: label.clone(), command: str_of(&input, "command").map(String::from),
                                file_path: str_of(&input, "file_path").or(str_of(&input, "path")).map(String::from), change: change_for(&name) };
                            let cmd = p.command.clone();
                            if !id.is_empty() { self.pending.insert(id.clone(), p); }
                            let call = if id.is_empty() { Value::Null } else { json!(id) };
                            if is_shell(&name) { out.push(json!({"type":"command_started","command":cmd.unwrap_or(label),"callId":call,"timestamp":ts})); }
                            else { out.push(json!({"type":"tool_started","tool":name,"label":label,"callId":call,"timestamp":ts})); }
                        }
                    }
                }
                self.saw_delta = false;
            }
            "stream_event" => {
                let ev = raw.get("event").cloned().unwrap_or(Value::Null);
                let et = ev.get("type").and_then(|x| x.as_str()).unwrap_or("");
                if et == "message_start" { let m = ev.get("message").cloned().unwrap_or(Value::Null); self.cache_mark(m.get("id"), m.get("usage"), t, &mut out); }
                if let Some(d) = ev.get("delta") { if d.get("type").and_then(|x| x.as_str()) == Some("text_delta") { if let Some(tx) = str_of(d, "text") { self.saw_delta = true; out.push(json!({"type":"assistant_delta","text":tx,"timestamp":ts})); } } }
                if et == "content_block_start" {
                    if let Some(cb) = ev.get("content_block") {
                        if cb.get("type").and_then(|x| x.as_str()) == Some("tool_use") {
                            if let Some(id) = str_of(cb, "id") {
                                if self.announced.insert(id.to_string()) {
                                    let name = str_of(cb, "name").unwrap_or("tool");
                                    if is_shell(name) { out.push(json!({"type":"command_started","command":"","callId":id,"timestamp":ts})); }
                                    else { out.push(json!({"type":"tool_started","tool":name,"label":"","callId":id,"timestamp":ts})); }
                                }
                            }
                        }
                    }
                }
            }
            "user" => {
                if let Some(c) = msg.get("content").and_then(|c| c.as_array()) {
                    for part in c {
                        if part.get("type").and_then(|x| x.as_str()) != Some("tool_result") { continue; }
                        let id = str_of(part, "tool_use_id").or(str_of(part, "id")).unwrap_or("").to_string();
                        if !id.is_empty() && self.backgrounded.contains(&id) { continue; }
                        let pending = self.pending.remove(&id);
                        let content = part.get("content").cloned().unwrap_or(Value::Null);
                        let summary = result_text(&content); let is_err = part.get("is_error") == Some(&Value::Bool(true));
                        let call = if id.is_empty() { Value::Null } else { json!(id) };
                        match &pending {
                            Some(p) if p.command.is_some() => {
                                let mut e = json!({"type":"command_completed","command":p.command,"output":summary,"callId":call,"timestamp":ts});
                                if is_err { e["exitCode"] = json!(exit_code(&summary)); }
                                out.push(e);
                            }
                            _ => {
                                out.push(json!({"type":"tool_completed","tool":pending.as_ref().map(|p| p.name.clone()).unwrap_or("tool".into()),
                                    "label":pending.as_ref().map(|p| p.label.clone()).unwrap_or("Tool result".into()),"summary":summary,"callId":call,"timestamp":ts}));
                                if let Some(p) = &pending { if let (Some(fp), Some(ch)) = (&p.file_path, p.change) { if !is_err { out.push(json!({"type":"file_changed","path":fp,"change":ch,"timestamp":ts})); } } }
                            }
                        }
                        let alt = pending.as_ref().map(|p| if p.label.is_empty() { p.name.clone() } else { p.label.clone() }).unwrap_or("Tool image".into());
                        for mut img in result_images(&content, &self.image_dir) { img["type"] = json!("assistant_image"); img["alt"] = json!(alt); img["timestamp"] = ts.clone(); out.push(img); }
                        if !id.is_empty() { self.announced.remove(&id); }
                    }
                }
            }
            "system" => {
                let sub = raw.get("subtype").and_then(|x| x.as_str()).unwrap_or("");
                match sub {
                    "init" => if let Some(m) = str_of(raw, "model") { out.push(json!({"type":"usage","usage":{"model":m},"timestamp":ts})); },
                    "thinking_tokens" => if let Some(n) = raw.get("estimated_tokens").and_then(|x| x.as_f64()) { if n > 0.0 { out.push(json!({"type":"thinking","tokens":num(n),"timestamp":ts})); } },
                    "status" => {
                        let cr = raw.get("compact_result").and_then(|x| x.as_str()).unwrap_or("");
                        if raw.get("status").and_then(|x| x.as_str()) == Some("compacting") { out.push(json!({"type":"tool_started","tool":"Compact","label":"compacting the conversation\u{2026}","timestamp":ts})); }
                        else if cr == "failed" { out.push(json!({"type":"error","message":format!("Compact failed: {}", str_of(raw, "compact_error").unwrap_or("unknown reason")),"timestamp":ts})); }
                        else if !cr.is_empty() {
                            let summary = match (raw.get("pre_tokens"), raw.get("post_tokens")) { (Some(a), Some(b)) if !a.is_null() && !b.is_null() => json!(format!("{} \u{2192} {} tokens", s(a), s(b))), _ => Value::Null };
                            out.push(json!({"type":"tool_completed","tool":"Compact","label":cr,"summary":summary,"timestamp":ts}));
                            if cr == "success" { self.cache_msg = None; out.push(json!({"type":"usage","usage":{"cacheAnchorAt":0},"timestamp":ts})); }
                        }
                    }
                    "task_started" | "task_progress" | "task_notification" => {
                        let id = str_of(raw, "tool_use_id").unwrap_or("").to_string();
                        if id.is_empty() || !(self.pending.contains_key(&id) || self.backgrounded.contains(&id)) { return out; }
                        let p = self.pending.get(&id);
                        let tool = p.map(|p| p.name.clone()).unwrap_or_else(|| if str_of(raw, "task_type") == Some("local_agent") { "Agent".into() } else { "Task".into() });
                        let label = str_of(raw, "description").map(String::from).or(p.map(|p| p.label.clone()).filter(|l| !l.is_empty())).unwrap_or(tool.clone());
                        if sub == "task_notification" {
                            self.backgrounded.remove(&id); self.pending.remove(&id); self.announced.remove(&id);
                            let status = str_of(raw, "status").unwrap_or("");
                            let parts: Vec<String> = [if !status.is_empty() && status != "completed" { format!("[{status}]") } else { String::new() },
                                str_of(raw, "summary").unwrap_or("").trim().to_string(),
                                str_of(raw, "output_file").map(|f| format!("(full output: {f})")).unwrap_or_default()].into_iter().filter(|x| !x.is_empty()).collect();
                            out.push(json!({"type":"tool_completed","tool":tool,"label":label,"summary":if parts.is_empty() { Value::Null } else { json!(parts.join("\n\n")) },"callId":id,"timestamp":ts}));
                            return out;
                        }
                        self.backgrounded.insert(id.clone());
                        out.push(json!({"type":"tool_started","tool":tool,"label":label,"summary":task_progress(raw),"callId":id,"timestamp":ts}));
                    }
                    _ => {}
                }
            }
            "result" => {
                self.announced.clear();
                let usage = raw.get("usage").or(msg.get("usage")).cloned();
                let cost = raw.get("total_cost_usd").cloned();
                if usage.is_some() || cost.is_some() {
                    let u = usage.unwrap_or(Value::Null); let (cu, cw) = derive_context(raw);
                    let pick = |a: &str, b: &str| u.get(a).filter(|x| !x.is_null()).or(u.get(b)).cloned().unwrap_or(Value::Null);
                    let mut usage = json!({"inputTokens":u.get("input_tokens"),"outputTokens":u.get("output_tokens"),
                        "cachedInputTokens":pick("cached_input_tokens","cache_read_input_tokens"),"cacheWriteInputTokens":pick("cache_write_input_tokens","cache_creation_input_tokens"),
                        "reasoningOutputTokens":u.get("reasoning_output_tokens"),
                        "contextUsedTokens":u.get("context_used_tokens").filter(|x| !x.is_null()).cloned().unwrap_or(cu.map(num).unwrap_or(Value::Null)),
                        "contextWindowTokens":u.get("context_window_tokens").filter(|x| !x.is_null()).cloned().unwrap_or(cw.map(num).unwrap_or(Value::Null)),
                        "costUsd":cost});
                    // JS bỏ key undefined khi serialize; ở đây null phải bỏ, nếu không merge ghi đè số cũ bằng null.
                    if let Some(o) = usage.as_object_mut() { o.retain(|_, v| !v.is_null()); }
                    out.push(json!({"type":"usage","usage":usage,"timestamp":ts}));
                }
                if raw.get("is_error") == Some(&Value::Bool(true)) || raw.get("subtype").and_then(|x| x.as_str()) == Some("error") {
                    let m = str_of(raw, "error").or(str_of(raw, "result")).unwrap_or("Claude turn failed");
                    out.push(json!({"type":"error","message":m,"timestamp":ts}));
                } else { out.push(json!({"type":"turn_done","timestamp":ts})); }
            }
            "error" => {
                let m = raw.get("error").and_then(|e| str_of(e, "message")).or(str_of(raw, "message")).unwrap_or("Claude error");
                out.push(json!({"type":"error","message":m,"timestamp":ts}));
            }
            _ => {}
        }
        // `callId: undefined` của JS không ra JSON; null ra thì chat.js so `=== undefined` hỏng.
        for e in out.iter_mut() { if let Some(o) = e.as_object_mut() { o.retain(|k, v| !(v.is_null() && (k == "callId" || k == "summary" || k == "output"))); } }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p() -> Parser { Parser::new(None) }
    #[test]
    fn delta_roi_assistant_khong_in_hai_lan() {
        let mut x = p();
        let a = x.parse(&json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hi"}}}));
        assert_eq!(a[0]["type"], "assistant_delta");
        let b = x.parse(&json!({"type":"assistant","message":{"content":[{"type":"text","text":"Hi"}]}}));
        assert!(b.is_empty(), "{b:?}");
    }
    #[test]
    fn bash_fail_co_exit_code() {
        let mut x = p();
        x.parse(&json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"false"}}]}}));
        let r = x.parse(&json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"Exit code 2\nboom"}]}}));
        assert_eq!(r[0]["type"], "command_completed"); assert_eq!(r[0]["exitCode"], 2); assert_eq!(r[0]["callId"], "t1");
    }
    #[test]
    fn edit_phat_file_changed() {
        let mut x = p();
        x.parse(&json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"e","name":"Edit","input":{"file_path":"/a.rs"}}]}}));
        let r = x.parse(&json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"e","content":"ok"}]}}));
        assert_eq!(r[1]["type"], "file_changed"); assert_eq!(r[1]["change"], "modify");
    }
    #[test]
    fn ghost_bi_loai_loi_that_thi_khong() {
        let mut x = p();
        assert!(x.parse(&json!({"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":"No response requested."}]}})).is_empty());
        let r = x.parse(&json!({"type":"assistant","isApiErrorMessage":true,"message":{"model":"<synthetic>","content":[{"type":"text","text":"No response requested."}]}}));
        assert_eq!(r.len(), 1);
    }
    #[test]
    fn subagent_bi_bo_qua() {
        assert!(p().parse(&json!({"type":"assistant","parent_tool_use_id":"x","message":{"content":[{"type":"text","text":"con"}]}})).is_empty());
    }
    #[test]
    fn result_usage_va_context() {
        let r = p().parse(&json!({"type":"result","usage":{"input_tokens":3,"output_tokens":4,"cache_read_input_tokens":10,"iterations":[{"input_tokens":1,"cache_read_input_tokens":2,"cache_creation_input_tokens":3}]},"modelUsage":{"m":{"contextWindow":200000}},"total_cost_usd":0.5}));
        assert_eq!(r[0]["usage"]["cachedInputTokens"], 10); assert_eq!(r[0]["usage"]["contextUsedTokens"], 6); assert_eq!(r[0]["usage"]["contextWindowTokens"], 200000);
        assert!(r[0]["usage"].get("reasoningOutputTokens").is_none());
        assert_eq!(r[1]["type"], "turn_done");
    }
    #[test]
    fn task_nen_dong_bang_notification() {
        let mut x = p();
        x.parse(&json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Agent","input":{"description":"soát","subagent_type":"Explore"}}]}}));
        let s = x.parse(&json!({"type":"system","subtype":"task_started","tool_use_id":"a"}));
        assert_eq!(s[0]["label"], "soát (Explore)");
        assert!(x.parse(&json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"Async agent launched"}]}})).is_empty());
        let n = x.parse(&json!({"type":"system","subtype":"task_notification","tool_use_id":"a","status":"completed","summary":"xong"}));
        assert_eq!(n[0]["type"], "tool_completed"); assert_eq!(n[0]["summary"], "xong");
    }
}
