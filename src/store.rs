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
    /// Thư mục profile Chrome ("Profile 1") để mở link từ chat của project này; None = trình duyệt mặc định.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chrome_profile: Option<String>,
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
    /// Chỉ usage/giờ sửa đổi: ghi gộp tối đa LAZY_SECS/lần. Một giờ bận ~1000 tin assistant, mỗi tin
    /// một event usage ⇒ ghi lại cả file 3–4 MB gần như mỗi giây.
    lazy: bool,
    last_flush: std::time::Instant,
    /// Nóng/lạnh: session im quá COLD_DAYS nằm ở `sessions-archive.json` (chỉ ghi lúc dọn, ~6 giờ/lần),
    /// `sessions.json` chỉ còn ~200 KB nên mỗi lần đổi status không ghi lại cả 2.7 MB.
    /// `cold` = bản chuẩn đang ở archive; `archived` = key có mặt trong file archive (kể cả bản cũ
    /// của session đã được kéo về nóng — lúc nạp, sessions.json đọc SAU nên đè bản cũ đó).
    cold: std::collections::HashSet<String>,
    archived: std::collections::HashSet<String>,
    archive_dirty: bool,
    last_compact: std::time::Instant,
}
const LAZY_SECS: u64 = 60;
const COLD_DAYS: f64 = 7.0;
const COMPACT_SECS: u64 = 6 * 3600;
#[derive(Serialize)]
struct SessionsRef<'a> { version: u32, sessions: List<'a> }
struct List<'a>(Vec<&'a Session>);
impl Serialize for List<'_> { fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.collect_seq(self.0.iter().map(|x| Slim(x))) } }
/// `usageInsights` là số liệu cấp TÀI KHOẢN (CLI hỏi lại 5 phút/lần) bị chép vào usage của từng
/// session: ~1/3 dung lượng file. Chỉ giữ trong RAM, không ghi xuống đĩa.
struct Slim<'a>(&'a Session);
impl Serialize for Slim<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.0.usage.as_ref().and_then(|u| u.get("usageInsights")).is_none() { return self.0.serialize(s); }
        let mut c = self.0.clone(); if let Some(Value::Object(m)) = c.usage.as_mut() { m.remove("usageInsights"); } c.serialize(s)
    }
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
        let read = |f: &Path| -> SessionsFile { std::fs::read(f).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() };
        let archive = read(&dir.join("sessions-archive.json")); let sessions = read(&sf);
        let workspaces: WorkspacesFile = std::fs::read(&wf).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(WorkspacesFile { version: 1, ..Default::default() });
        let now = std::time::Instant::now();
        let mut s = Store { dir, sessions: vec![], index: HashMap::new(), workspaces, dirty: false, lazy: false, last_flush: now,
            cold: Default::default(), archived: Default::default(), archive_dirty: false, last_compact: now };
        for x in archive.sessions { let k = x.key(); s.put(x); s.cold.insert(k.clone()); s.archived.insert(k); }
        for x in sessions.sessions { s.put(x); }
        s.dirty = false;
        // Lần đầu (file cũ chứa hết) thì đây là lúc tách: ghi cả hai file ngay nhịp flush đầu.
        s.compact();
        s
    }
    /// Đẩy session im quá COLD_DAYS sang archive. Chỉ đánh dấu; `write` ghi archive TRƯỚC rồi mới
    /// ghi sessions.json — crash giữa chừng thì session có ở cả hai file, không mất.
    fn compact(&mut self) {
        self.last_compact = std::time::Instant::now();
        let cut = now_ms() - COLD_DAYS * 86_400_000.0;
        let old: Vec<String> = self.sessions.iter().filter(|x| x.updated_at < cut && x.status != "running").map(|x| x.key()).filter(|k| !self.cold.contains(k)).collect();
        // Bản cũ của session đã về nóng vẫn nằm trong archive: dọn luôn ở đây cho file khỏi phình.
        let stale = self.archived.iter().any(|k| !self.cold.contains(k));
        if old.is_empty() && !stale { return; }
        self.cold.extend(old); self.archive_dirty = true; self.dirty = true;
    }
    fn put(&mut self, mut x: Session) {
        let k = x.key();
        // `note` (label.rs) chỉ `set_note`/`clear_need` ghi, và `name` chỉ `rename` ghi: lượt đang chạy upsert bản chụp trước khi đổi tên, ghi thẳng là lật tên về cũ.
        // Session lạnh bị đụng tới thì về nóng; bản cũ ở archive được sessions.json đè lúc nạp.
        self.cold.remove(&k);
        if let Some(&i) = self.index.get(&k) { for f in ["name", "note"] { match self.sessions[i].extra.get(f) { Some(n) => { x.extra.insert(f.into(), n.clone()); } None => { x.extra.remove(f); } } } self.sessions[i] = x; } else { self.index.insert(k, self.sessions.len()); self.sessions.push(x); }
        self.dirty = true;
    }
    pub fn get(&self, provider: &str, id: &str) -> Option<&Session> { self.index.get(&skey(provider, id)).map(|&i| &self.sessions[i]) }
    pub fn upsert(&mut self, x: Session) { self.put(x); }
    /// Như upsert nhưng không ép ghi ngay — cho usage giữa lượt; mất khi crash thì chỉ mất số token.
    pub fn upsert_lazy(&mut self, x: Session) { let was = self.dirty; self.put(x); self.dirty = was; self.lazy = true; }
    /// Tên rỗng = quay về tiêu đề lấy từ prompt đầu.
    pub fn rename(&mut self, provider: &str, id: &str, name: &str) -> Option<Session> {
        let &i = self.index.get(&skey(provider, id))?;
        if name.is_empty() { self.sessions[i].extra.remove("name"); } else { self.sessions[i].extra.insert("name".into(), Value::String(name.into())); }
        self.cold.remove(&skey(provider, id)); self.dirty = true; Some(self.sessions[i].clone())
    }
    /// Không đụng `updated_at`: danh sách xếp theo lần chat, không theo lần đặt tên.
    pub fn set_note(&mut self, provider: &str, id: &str, note: Value) -> bool {
        let Some(&i) = self.index.get(&skey(provider, id)) else { return false };
        self.sessions[i].extra.insert("note".into(), note); self.cold.remove(&skey(provider, id)); self.dirty = true; true
    }
    /// Lượt mới bắt đầu: câu hỏi và tóm tắt là của lượt trước. Giữ tên và dòng tình trạng tới khi có bản mới.
    pub fn expire_note(&mut self, provider: &str, id: &str) {
        let Some(&i) = self.index.get(&skey(provider, id)) else { return };
        if let Some(Value::Object(n)) = self.sessions[i].extra.get_mut("note") { n.insert("need".into(), Value::Bool(false)); for k in ["done", "left", "reply"] { n.remove(k); } self.dirty = true; }
    }
    pub fn clear_need(&mut self, provider: &str, id: &str) -> bool {
        let Some(&i) = self.index.get(&skey(provider, id)) else { return false };
        let Some(n) = self.sessions[i].extra.get_mut("note").filter(|n| n["need"] == true) else { return false };
        n["need"] = Value::Bool(false); self.dirty = true; true
    }
    fn save_workspaces(&mut self) {
        match serde_json::to_vec(&self.workspaces) { Ok(b) => { if let Err(e) = write_atomic(&self.dir.join("workspaces.json"), &b) { eprintln!("devhub: ghi workspaces.json lỗi: {e}"); } } Err(e) => eprintln!("devhub: serialize workspaces lỗi: {e}") }
    }
    pub fn add_workspace(&mut self, name: &str) -> Workspace {
        let now = now_ms(); let w = Workspace { id: uuid::Uuid::new_v4().to_string(), name: name.into(), created_at: now, updated_at: now };
        self.workspaces.workspaces.push(w.clone()); self.save_workspaces(); w
    }
    pub fn rename_workspace(&mut self, id: &str, name: &str) -> Option<()> {
        let w = self.workspaces.workspaces.iter_mut().find(|w| w.id == id)?; w.name = name.into(); w.updated_at = now_ms(); self.save_workspaces(); Some(())
    }
    pub fn add_project(&mut self, workspace_id: &str, name: String, root: String, git_root: Option<String>) -> Result<Project, String> {
        if !self.workspaces.workspaces.iter().any(|w| w.id == workspace_id) { return Err("Workspace not found".into()); }
        let key = crate::claude::history::path_key(&root);
        if self.workspaces.projects.iter().any(|p| p.workspace_id == workspace_id && crate::claude::history::path_key(&p.root_path) == key) { return Err("Project already exists in workspace".into()); }
        let now = now_ms(); let p = Project { id: uuid::Uuid::new_v4().to_string(), workspace_id: workspace_id.into(), name, root_path: root, git_root, created_at: now, updated_at: now, chrome_profile: None };
        self.workspaces.projects.push(p.clone()); self.save_workspaces(); Ok(p)
    }
    pub fn set_chrome_profile(&mut self, id: &str, profile: Option<String>) -> Option<()> {
        let p = self.workspaces.projects.iter_mut().find(|p| p.id == id)?; p.chrome_profile = profile; p.updated_at = now_ms(); self.save_workspaces(); Some(())
    }
    /// Chỉ gỡ khỏi Dev Hub; lịch sử gốc của Claude/Codex không bị đụng.
    pub fn remove_project(&mut self, id: &str) -> Option<()> {
        let n = self.workspaces.projects.len(); self.workspaces.projects.retain(|p| p.id != id);
        if self.workspaces.projects.len() == n { return None; } self.save_workspaces(); Some(())
    }
    /// Rekey `pending:` → id thật của Codex.
    pub fn remove(&mut self, provider: &str, id: &str) {
        let k = skey(provider, id); let Some(i) = self.index.remove(&k) else { return };
        // Còn bản trong archive thì phải ghi lại archive, không lần nạp sau session sống lại.
        self.cold.remove(&k); if self.archived.contains(&k) { self.archive_dirty = true; }
        self.sessions.swap_remove(i);
        if i < self.sessions.len() { let k = self.sessions[i].key(); self.index.insert(k, i); }
        self.dirty = true;
    }
    pub fn all(&self) -> &[Session] { &self.sessions }
    pub fn project(&self, id: &str) -> Option<&Project> { self.workspaces.projects.iter().find(|p| p.id == id) }
    pub fn workspace(&self, id: &str) -> Option<&Workspace> { self.workspaces.workspaces.iter().find(|w| w.id == id) }

    /// Ghi gộp, hub gọi mỗi giây: thay đổi thật ghi ngay nhịp đó, usage thì đợi tới LAZY_SECS.
    pub fn flush(&mut self) { if self.last_compact.elapsed().as_secs() >= COMPACT_SECS { self.compact(); } if self.dirty || (self.lazy && self.last_flush.elapsed().as_secs() >= LAZY_SECS) { self.write(); } }
    /// Tắt app: ghi luôn cả phần usage đang gộp.
    pub fn flush_all(&mut self) { if self.dirty || self.lazy { self.write(); } }
    fn write(&mut self) {
        self.dirty = false; self.lazy = false; self.last_flush = std::time::Instant::now();
        if self.archive_dirty {
            let cold: Vec<&Session> = self.sessions.iter().filter(|x| self.cold.contains(&x.key())).collect();
            match serde_json::to_vec(&SessionsRef { version: 1, sessions: List(cold) }) {
                Ok(b) => match write_atomic(&self.dir.join("sessions-archive.json"), &b) {
                    Ok(()) => { self.archive_dirty = false; self.archived = self.cold.clone(); }
                    // Archive chưa ghi được thì sessions.json phải giữ đủ: ghi tất cả vào đó như bản cũ.
                    Err(e) => { eprintln!("devhub: ghi sessions-archive.json lỗi: {e}"); self.cold.clear(); }
                },
                Err(e) => eprintln!("devhub: serialize archive lỗi: {e}"),
            }
        }
        let hot: Vec<&Session> = self.sessions.iter().filter(|x| !self.cold.contains(&x.key())).collect();
        match serde_json::to_vec(&SessionsRef { version: 1, sessions: List(hot) }) {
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
/// Như `ProjectResolver`: thư mục con của repo thì gắn vào gốc git, không thì giữ nguyên thư mục.
pub fn resolve_project(input: &str) -> Result<(String, String, Option<String>), String> {
    let p = crate::config::expand_home(input);
    let real = crate::sys::canonicalize(&p).map_err(|_| format!("Folder does not exist: {input}"))?;
    if !real.is_dir() { return Err(format!("Not a folder: {input}")); }
    let git = crate::sys::command("git").arg("-C").arg(&real).args(["rev-parse", "--show-toplevel"]).stderr(std::process::Stdio::null()).output().ok()
        .filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
        .and_then(|g| crate::sys::canonicalize(g).ok());
    let root = git.clone().unwrap_or(real);
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.to_string_lossy().into_owned());
    Ok((name, root.to_string_lossy().into_owned(), git.map(|g| g.to_string_lossy().into_owned())))
}
/// Gợi ý cho "Add project": thư mục có `.git` dưới ~/Projects, không đi vào bên trong repo.
pub fn repo_candidates(root: &Path, depth: usize) -> Vec<String> {
    fn walk(d: &Path, left: usize, out: &mut Vec<String>) {
        if out.len() >= 300 { return; }
        if d.join(".git").exists() { out.push(d.to_string_lossy().into_owned()); return; }
        if left == 0 { return; }
        let Ok(rd) = std::fs::read_dir(d) else { return };
        let mut v: Vec<PathBuf> = rd.filter_map(|e| e.ok()).filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false)).map(|e| e.path())
            .filter(|p| !p.file_name().map(|n| { let n = n.to_string_lossy(); n.starts_with('.') || n == "node_modules" || n == "target" }).unwrap_or(true)).collect();
        v.sort();
        for p in v { walk(&p, left - 1, out); }
    }
    let mut out = vec![]; walk(root, depth, &mut out); out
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
    #[test]
    fn note_song_qua_upsert_ban_chup_cu() {
        let d = std::env::temp_dir().join(format!("dh-note-{}", std::process::id())); std::fs::create_dir_all(d.join("devhub")).unwrap();
        std::fs::write(d.join("devhub/workspaces.json"), b"{\"version\":1,\"workspaces\":[],\"projects\":[]}").unwrap(); std::fs::write(d.join("devhub/sessions.json"), b"{\"version\":1,\"sessions\":[]}").unwrap();
        let mut st = Store::open(&d);
        let snap: Session = serde_json::from_value(serde_json::json!({"provider":"claude","nativeSessionId":"a","workspaceId":"w","projectId":"p","cwd":"/","title":"t","status":"done","createdAt":1,"updatedAt":now_ms()})).unwrap();
        st.upsert(snap.clone()); assert!(st.set_note("claude", "a", serde_json::json!({"name":"N","line":"L","need":true})));
        st.upsert(snap); assert_eq!(st.get("claude", "a").unwrap().extra["note"]["need"], true);
        assert!(st.clear_need("claude", "a") && !st.clear_need("claude", "a") && !st.clear_need("claude", "zz"));
        assert!(st.set_note("claude", "a", serde_json::json!({"name":"N","need":true,"done":"x","left":"y"}))); st.expire_note("claude", "a");
        assert_eq!(st.get("claude", "a").unwrap().extra["note"], serde_json::json!({"name":"N","need":false}));
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn usage_ghi_gop_con_doi_status_ghi_ngay() {
        let d = std::env::temp_dir().join(format!("devhub-store-{}", rand::random::<u32>()));
        // Tạo sẵn file: thiếu thì `open` chép từ store thật của extension.
        std::fs::create_dir_all(d.join("devhub")).unwrap();
        std::fs::write(d.join("devhub/workspaces.json"), r#"{"version":1,"workspaces":[],"projects":[]}"#).unwrap();
        let s0: Session = serde_json::from_value(serde_json::json!({"provider":"claude","nativeSessionId":"a","workspaceId":"w","projectId":"p","cwd":"/","title":"t","status":"running","createdAt":1,"updatedAt":1})).unwrap();
        std::fs::write(d.join("devhub/sessions.json"), serde_json::to_vec(&serde_json::json!({"version":1,"sessions":[s0]})).unwrap()).unwrap();
        let read = || std::fs::read_to_string(d.join("devhub/sessions.json")).unwrap();
        let mut st = Store::open(&d);
        let mut x = st.get("claude", "a").cloned().unwrap(); x.usage = Some(serde_json::json!({"inputTokens":7}));
        st.upsert_lazy(x.clone()); st.flush();
        assert!(!read().contains("inputTokens"), "usage giữa lượt không ghi ngay");
        x.status = "done".into(); st.upsert(x); st.flush();
        let t = read(); assert!(t.contains("\"done\"") && t.contains("inputTokens"), "đổi status ghi ngay, kéo theo usage đang gộp");
        let mut y = st.get("claude", "a").cloned().unwrap(); y.usage = Some(serde_json::json!({"inputTokens":99}));
        st.upsert_lazy(y); st.flush_all();
        assert!(read().contains("99"), "tắt app ghi hết phần gộp");
        let mut z = st.get("claude", "a").cloned().unwrap(); z.usage = Some(serde_json::json!({"inputTokens":5,"usageInsights":{"big":1}}));
        st.upsert(z); st.flush_all();
        assert!(!read().contains("usageInsights") && st.get("claude", "a").unwrap().usage.as_ref().unwrap().get("usageInsights").is_some(), "insights chỉ ở RAM");
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn tach_nong_lanh_khong_mat_session() {
        let d = std::env::temp_dir().join(format!("devhub-store-{}", rand::random::<u32>()));
        std::fs::create_dir_all(d.join("devhub")).unwrap();
        std::fs::write(d.join("devhub/workspaces.json"), r#"{"version":1,"workspaces":[],"projects":[]}"#).unwrap();
        let mk = |id: &str, t: f64| serde_json::json!({"provider":"claude","nativeSessionId":id,"workspaceId":"w","projectId":"p","cwd":"/","title":id,"status":"done","createdAt":t,"updatedAt":t});
        let old = now_ms() - 30.0 * 86_400_000.0;
        std::fs::write(d.join("devhub/sessions.json"), serde_json::to_vec(&serde_json::json!({"version":1,"sessions":[mk("cu",old),mk("cu2",old),mk("moi",now_ms())]})).unwrap()).unwrap();
        let hot = || std::fs::read_to_string(d.join("devhub/sessions.json")).unwrap();
        let arc = || std::fs::read_to_string(d.join("devhub/sessions-archive.json")).unwrap_or_default();
        let mut st = Store::open(&d); st.flush();
        assert!(hot().contains("moi") && !hot().contains("\"cu") && arc().contains("\"cu\"") && arc().contains("cu2"), "file cũ tách ngay lần đầu");
        let a0 = arc();
        let mut x = st.get("claude", "cu").cloned().unwrap(); x.title = "doi".into(); st.upsert(x); st.flush();
        assert!(hot().contains("doi") && arc() == a0, "đụng session lạnh: chỉ ghi sessions.json");
        st.remove("claude", "cu2"); st.flush();
        assert!(!arc().contains("cu2"), "xoá session lạnh phải ghi lại archive");
        drop(st);
        let st = Store::open(&d);
        assert_eq!(st.get("claude", "cu").unwrap().title, "doi", "sessions.json đè bản cũ trong archive");
        assert!(st.get("claude", "cu2").is_none() && st.get("claude", "moi").is_some() && st.all().len() == 2);
        let _ = std::fs::remove_dir_all(&d);
    }
}
