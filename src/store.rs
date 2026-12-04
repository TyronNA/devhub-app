//! Store JSON cùng định dạng với extension (`{version:1,…}`) để import thẳng file cũ.
//! Session giữ field lạ qua `extra` — file cũ có `name`, `plannerEndpoint`… không được rơi mất.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub provider: String,
    pub native_session_id: String,
    pub workspace_id: String,
    pub project_id: String,
    pub cwd: String,
    pub title: String,
    pub status: String,
    /// f64: extension cũ ghi `mtimeMs` (số lẻ) vào đây.
    pub created_at: f64,
    pub updated_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
impl Session { pub fn key(&self) -> String { skey(&self.provider, &self.native_session_id) } }
pub fn skey(provider: &str, id: &str) -> String { format!("{provider}\u{0}{id}") }

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Workspace { pub id: String, pub name: String, pub created_at: f64, pub updated_at: f64 }

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String, pub workspace_id: String, pub name: String, pub root_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_root: Option<String>,
    pub created_at: f64, pub updated_at: f64,
}

#[derive(Serialize, Deserialize, Default)]
struct SessionsFile { version: u32, sessions: Vec<Session> }
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct WorkspacesFile { pub version: u32, pub workspaces: Vec<Workspace>, pub projects: Vec<Project> }

pub fn now_ms() -> f64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0) }

/// tmp + rename: process khác (hoặc lần crash) không bao giờ thấy file ghi dở.
pub fn write_atomic(file: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(d) = file.parent() { std::fs::create_dir_all(d)?; }
    let tmp = file.with_extension(format!("{}.{}.tmp", std::process::id(), rand::random::<u32>()));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, file)
}

pub struct Store {
    dir: PathBuf,
    sessions: Vec<Session>,
    index: HashMap<String, usize>,
    pub workspaces: WorkspacesFile,
    dirty: bool,
}

impl Store {
    pub fn open(data: &Path) -> Store {
        let dir = data.join("devhub");
        let sf = dir.join("sessions.json"); let wf = dir.join("workspaces.json");
        // Lần đầu: chép từ extension. Chép chứ không trỏ: hai app cùng ghi một file là đè nhau.
        let old = crate::config::vscode_storage().join("devhub");
        for (mine, theirs) in [(&sf, old.join("sessions.json")), (&wf, old.join("workspaces.json"))] {
            if !mine.exists() && theirs.exists() {
                if let Ok(b) = std::fs::read(&theirs) { let _ = write_atomic(mine, &b); eprintln!("devhub: đã nhập {}", theirs.display()); }
            }
        }
        let sessions: SessionsFile = std::fs::read(&sf).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let workspaces: WorkspacesFile = std::fs::read(&wf).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(WorkspacesFile { version: 1, ..Default::default() });
        let mut s = Store { dir, sessions: vec![], index: HashMap::new(), workspaces, dirty: false };
        for x in sessions.sessions { s.put(x); }
        s.dirty = false;
        s
    }
    fn put(&mut self, x: Session) {
        let k = x.key();
        if let Some(&i) = self.index.get(&k) { self.sessions[i] = x; } else { self.index.insert(k, self.sessions.len()); self.sessions.push(x); }
        self.dirty = true;
    }
    pub fn get(&self, provider: &str, id: &str) -> Option<&Session> { self.index.get(&skey(provider, id)).map(|&i| &self.sessions[i]) }
    pub fn upsert(&mut self, x: Session) { self.put(x); }
    /// Rekey `pending:` → id thật của Codex.
    pub fn remove(&mut self, provider: &str, id: &str) {
        let Some(i) = self.index.remove(&skey(provider, id)) else { return };
        self.sessions.swap_remove(i);
        if i < self.sessions.len() { let k = self.sessions[i].key(); self.index.insert(k, i); }
        self.dirty = true;
    }
    pub fn all(&self) -> &[Session] { &self.sessions }
    pub fn project(&self, id: &str) -> Option<&Project> { self.workspaces.projects.iter().find(|p| p.id == id) }
    pub fn workspace(&self, id: &str) -> Option<&Workspace> { self.workspaces.workspaces.iter().find(|w| w.id == id) }

    /// Ghi gộp: usage tới theo từng event, ghi 2 MB JSON mỗi event là phí. Hub gọi theo nhịp.
    pub fn flush(&mut self) {
        if !self.dirty { return; }
        self.dirty = false;
        let file = SessionsFile { version: 1, sessions: self.sessions.clone() };
        match serde_json::to_vec(&file) {
            Ok(b) => if let Err(e) = write_atomic(&self.dir.join("sessions.json"), &b) { self.dirty = true; eprintln!("devhub: ghi sessions.json lỗi: {e}"); },
            Err(e) => eprintln!("devhub: serialize sessions lỗi: {e}"),
        }
    }

    /// Ghép kết quả quét lịch sử: chỉ đè session còn ở trạng thái `imported`/`unavailable` —
    /// session đã chạy trong app này giữ status, usage, title của nó.
    pub fn reconcile(&mut self, found: Vec<Session>) -> usize {
        let mut n = 0;
        for d in found {
            match self.get(&d.provider, &d.native_session_id).cloned() {
                None => { self.put(d); n += 1; }
                Some(old) if old.status == "imported" || old.status == "unavailable" => {
                    let mut next = d.clone();
                    next.title = if !old.title.is_empty() && old.title != "Codex chat" { old.title.clone() } else { d.title.clone() };
                    next.status = "imported".into();
                    next.created_at = old.created_at.min(d.created_at);
                    next.updated_at = old.updated_at.max(d.updated_at);
                    next.usage = old.usage.clone().or(d.usage.clone());
                    next.model = old.model.clone(); next.effort = old.effort.clone(); next.extra = old.extra.clone();
                    let changed = next.updated_at != old.updated_at || old.status != "imported" || next.workspace_id != old.workspace_id
                        || next.project_id != old.project_id || next.cwd != old.cwd || next.title != old.title;
                    if changed { self.put(next); n += 1; }
                }
                _ => {}
            }
        }
        n
    }
}

/// Gộp usage như `mergeSessionUsage`: bộ đếm CỘNG DỒN, còn lại GHI ĐÈ. `null` cũng là giá trị —
/// quota vắng của acc mới phải xoá được quota cũ.
pub fn merge_usage(prev: Option<&Value>, next: &Value) -> Value {
    const COUNTERS: [&str; 6] = ["inputTokens", "outputTokens", "cachedInputTokens", "cacheWriteInputTokens", "reasoningOutputTokens", "costUsd"];
    let mut out = prev.and_then(|p| p.as_object().cloned()).unwrap_or_default();
    if let Some(n) = next.as_object() {
        for (k, v) in n {
            if COUNTERS.contains(&k.as_str()) {
                if let Some(x) = v.as_f64() { let old = out.get(k).and_then(|o| o.as_f64()).unwrap_or(0.0); out.insert(k.clone(), num(old + x)); }
            } else { out.insert(k.clone(), v.clone()); }
        }
    }
    Value::Object(out)
}
pub fn num(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9e15 { Value::from(x as i64) } else { serde_json::Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn usage_cong_bo_dem_ghi_de_phan_con_lai() {
        let a = serde_json::json!({"inputTokens":10,"model":"x","quota5hUsedPercentage":50});
        let m = merge_usage(Some(&a), &serde_json::json!({"inputTokens":5,"model":"y","quota5hUsedPercentage":null}));
        assert_eq!(m["inputTokens"], 15); assert_eq!(m["model"], "y"); assert!(m["quota5hUsedPercentage"].is_null());
    }
    #[test]
    fn session_giu_field_la() {
        let s: Session = serde_json::from_value(serde_json::json!({"provider":"claude","nativeSessionId":"a","workspaceId":"w","projectId":"p","cwd":"/","title":"t","status":"done","createdAt":1.5,"updatedAt":2,"name":"tay"})).unwrap();
        assert_eq!(serde_json::to_value(&s).unwrap()["name"], "tay");
    }
}
