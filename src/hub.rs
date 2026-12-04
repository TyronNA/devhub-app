//! Hub = một actor sở hữu MỌI trạng thái: store, client SSE, buffer event, process, hàng chờ,
//! permission. HTTP handler và process chỉ gửi `Cmd` vào đây, nên không có khoá nào bị giữ qua
//! `await` và không có hai đường ghi đua nhau — thứ mà bản TS phải vá bằng `claim()`/`chain`.
//! Hành vi port từ `mobileServer.ts` + `sessionManager.ts`; lý do từng chỗ ghi ở bản đó.
use crate::claude::{account, history, process::{ClaudeProc, ProcMsg}};
use crate::config::Config;
use crate::store::{merge_usage, now_ms, num, skey, Project, Session, Store, Workspace};
use base64::Engine;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

const PERM_TIMEOUT_MS: u64 = 5 * 60 * 1000;
const ASK_TIMEOUT_MS: u64 = 60 * 60 * 1000;
/// Mở session chỉ gửi đuôi: 1.500 dòng DOM vẽ lại từ đầu là thứ làm điện thoại khựng.
const PAGE: usize = 200;
const MAX_EVENTS: usize = 1500;
const MAX_BUFFERED_SESSIONS: usize = 12;

pub enum Cmd {
    Connect { tx: UnboundedSender<String>, reply: oneshot::Sender<String> },
    Disconnect { id: String },
    Msg { client: String, body: Value, reply: oneshot::Sender<bool> },
    Sessions { reply: oneshot::Sender<Value> },
    Choices { client: String, kind: String, reply: oneshot::Sender<Value> },
    Proc(ProcMsg),
    Loaded { key: String, result: Result<Vec<Value>, String> },
    History(Vec<Session>),
    PermTimeout { id: String },
    Tick,
    Shutdown { reply: oneshot::Sender<()> },
}

#[derive(Clone)]
struct Draft { workspace: Workspace, project: Project, provider: String }
struct Client {
    tx: UnboundedSender<String>,
    session: Option<Session>, draft: Option<Draft>, workspace: Option<Workspace>, project: Option<Project>,
    model: Option<String>, effort: Option<String>, shown: Option<(String, usize)>,
}
#[derive(Clone)]
struct Queued { text: String, images: Vec<String> }
struct Perm { provider: String, sid: String, input: Value, req: Value }

/// LRU nhỏ: 12 session × 1.500 event. Session nằm ngoài thì mở lại đọc từ transcript.
#[derive(Default)]
struct Buffers { m: HashMap<String, Vec<Value>>, order: VecDeque<String> }
impl Buffers {
    fn touch(&mut self, k: &str) { self.order.retain(|x| x != k); self.order.push_back(k.into()); while self.order.len() > MAX_BUFFERED_SESSIONS { if let Some(o) = self.order.pop_front() { self.m.remove(&o); } } }
    fn get(&mut self, k: &str) -> Option<&Vec<Value>> { if self.m.contains_key(k) { self.touch(k); } self.m.get(k) }
    fn set(&mut self, k: &str, mut v: Vec<Value>) { if v.len() > MAX_EVENTS { v.drain(..v.len() - MAX_EVENTS); } self.m.insert(k.into(), v); self.touch(k); }
    /// Delta liền nhau gộp thành một; `assistant_view` sau chứa trọn cái trước nên thay thế.
    fn append(&mut self, k: &str, e: Value) {
        let cur = self.m.entry(k.into()).or_default();
        let t = e["type"].as_str().unwrap_or("");
        if let Some(last) = cur.last_mut() {
            let lt = last["type"].as_str().unwrap_or("").to_string();
            if lt == "assistant_delta" && t == "assistant_delta" { let txt = format!("{}{}", last["text"].as_str().unwrap_or(""), e["text"].as_str().unwrap_or("")); *last = e; last["text"] = json!(txt); self.touch(k); return; }
            if lt == "assistant_view" && t == "assistant_view" { *last = e; self.touch(k); return; }
        }
        cur.push(e); if cur.len() > MAX_EVENTS { let n = cur.len() - MAX_EVENTS; cur.drain(..n); }
        self.touch(k);
    }
}

/// Ghép transcript vừa đọc với buffer live. Event live tới trong lúc đọc có thể đã nằm trong file
/// (CLI ghi file khi đang chạy) ⇒ cắt lịch sử theo mốc event live đầu tiên.
pub fn merge_transcript(loaded: Vec<Value>, buffered: &[Value]) -> Vec<Value> {
    let head: Vec<Value> = if loaded.len() > MAX_EVENTS {
        let mut v = vec![json!({"type":"warning","message":"Showing the most recent 1,500 transcript events to keep Dev Hub responsive.","timestamp":num(now_ms())})];
        v.extend(loaded[loaded.len() - (MAX_EVENTS - 1)..].iter().cloned()); v
    } else { loaded };
    let ts = |e: &Value| e["timestamp"].as_f64().unwrap_or(0.0);
    let mut out: Vec<Value> = match buffered.first() { Some(first) => head.into_iter().filter(|e| ts(e) < ts(first)).collect(), None => head };
    out.extend(buffered.iter().cloned());
    out
}

fn b64url(s: &str) -> String { base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s.as_bytes()) }
/// Ảnh đi trong event dưới dạng ĐƯỜNG DẪN; chỉ lúc gửi mới đổi sang URL của server.
fn for_web(e: &Value) -> Value {
    let uri = |p: &str| if p.starts_with("data:") { p.to_string() } else { format!("/api/file?p={}", b64url(p)) };
    let t = e["type"].as_str().unwrap_or("");
    if t == "assistant_image" { if let Some(p) = e["path"].as_str() { let mut x = e.clone(); x["src"] = json!(uri(p)); return x; } }
    if t == "user_message" { if let Some(a) = e["images"].as_array().filter(|a| !a.is_empty()) { let mut x = e.clone(); x["imageSrcs"] = json!(a.iter().filter_map(|p| p.as_str()).map(uri).collect::<Vec<_>>()); return x; } }
    e.clone()
}
/// Claude không có cờ ảnh cho stream-json; nó đọc file bằng tool Read ⇒ path đi kèm prompt.
fn with_images(prompt: &str, images: &[String]) -> String {
    if images.is_empty() { return prompt.into(); }
    let mut v: Vec<&str> = images.iter().map(|s| s.as_str()).collect(); if !prompt.is_empty() { v.push(prompt); } v.join("\n")
}

pub struct Hub {
    cfg: Config,
    data: PathBuf,
    store: Store,
    clients: HashMap<String, Client>,
    buffers: Buffers,
    loading: HashMap<String, Vec<(String, bool)>>,
    perms: HashMap<String, Perm>,
    procs: HashMap<String, ClaudeProc>,
    active: HashSet<String>,
    out_of_turn: HashSet<String>,
    saw_error: HashSet<String>,
    cancelled: HashSet<String>,
    retired: HashSet<String>,
    queues: HashMap<String, Vec<Queued>>,
    seen: VecDeque<String>,
    known_slash: Vec<String>,
    scan: Arc<history::ScanCache>,
    tx: UnboundedSender<Cmd>,
    proc_tx: UnboundedSender<ProcMsg>,
    ticks: u64,
    scanning: bool,
}

pub fn attachment_dir(data: &std::path::Path) -> PathBuf { data.join("devhub").join("attachments") }

pub fn start(cfg: Config, data: PathBuf) -> UnboundedSender<Cmd> {
    let (tx, rx) = unbounded_channel::<Cmd>();
    let (proc_tx, mut proc_rx) = unbounded_channel::<ProcMsg>();
    let fwd = tx.clone();
    tokio::spawn(async move { while let Some(m) = proc_rx.recv().await { if fwd.send(Cmd::Proc(m)).is_err() { break; } } });
    let mut store = Store::open(&data);
    // Session `running` trong file = lần chạy trước chết giữa lượt (hoặc bản chép từ VS Code đang chạy dở).
    let stale: Vec<Session> = store.all().iter().filter(|s| s.status == "running").cloned().collect();
    for mut s in stale { s.status = "imported".into(); store.upsert(s); }
    let known_slash = std::fs::read(data.join("devhub").join("slash.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let hub = Hub { cfg, data, store, clients: HashMap::new(), buffers: Buffers::default(), loading: HashMap::new(), perms: HashMap::new(), procs: HashMap::new(),
        active: HashSet::new(), out_of_turn: HashSet::new(), saw_error: HashSet::new(), cancelled: HashSet::new(), retired: HashSet::new(), queues: HashMap::new(),
        seen: VecDeque::new(), known_slash, scan: Arc::new(history::ScanCache::default()), tx: tx.clone(), proc_tx, ticks: 0, scanning: false };
    tokio::spawn(hub.run(rx));
    let t = tx.clone();
    tokio::spawn(async move { let mut iv = tokio::time::interval(std::time::Duration::from_secs(1)); loop { iv.tick().await; if t.send(Cmd::Tick).is_err() { break; } } });
    tx
}

impl Hub {
    async fn run(mut self, mut rx: UnboundedReceiver<Cmd>) {
        self.scan_history();
        while let Some(cmd) = rx.recv().await {
            match cmd {
                Cmd::Connect { tx, reply } => {
                    let id = uuid::Uuid::new_v4().to_string();
                    let c = Client { tx, session: None, draft: None, workspace: None, project: None, model: None, effort: None, shown: None };
                    self.clients.insert(id.clone(), c);
                    self.post(&id, json!({"type":"hello","clientId":id,"build":crate::server::build_id()}));
                    self.post(&id, json!({"type":"mediaBase","base":"/api/file?f="}));
                    let _ = reply.send(id);
                }
                Cmd::Disconnect { id } => {
                    if let Some(c) = self.clients.remove(&id) {
                        // CLI chặn tới khi có control_response: tab đóng mà không deny thì lượt treo.
                        if let Some(s) = c.session { self.deny_orphan_perms(&s.provider, &s.native_session_id); }
                    }
                }
                Cmd::Msg { client, body, reply } => {
                    if !self.clients.contains_key(&client) { let _ = reply.send(false); continue; }
                    let _ = reply.send(true);
                    if self.duplicate(&body) { continue; }
                    if let Err(e) = self.handle(&client, body) { self.post(&client, json!({"type":"error","message":e})); }
                }
                Cmd::Sessions { reply } => { let _ = reply.send(self.session_list()); }
                Cmd::Choices { client, kind, reply } => { let _ = reply.send(self.choices(&client, &kind)); }
                Cmd::Proc(m) => self.on_proc(m),
                Cmd::Loaded { key, result } => self.on_loaded(key, result),
                Cmd::History(found) => { self.scanning = false; self.store.reconcile(found); }
                Cmd::PermTimeout { id } => {
                    if let Some(p) = self.perms.get(&id) { let (pr, sid) = (p.provider.clone(), p.sid.clone()); self.close_card(&pr, &sid, &id, "expired"); }
                    self.settle(&id, false, None, true, None);
                }
                Cmd::Tick => self.tick(),
                Cmd::Shutdown { reply } => {
                    for id in self.perms.keys().cloned().collect::<Vec<_>>() { self.settle(&id, false, None, false, None); }
                    for p in self.procs.values() { p.close(); }
                    self.store.flush();
                    let _ = reply.send(());
                }
            }
        }
    }

    // ---------- tiện ích ----------
    fn post(&self, client: &str, msg: Value) { if let Some(c) = self.clients.get(client) { let _ = c.tx.send(msg.to_string()); } }
    fn viewers(&self, provider: &str, sid: &str) -> Vec<String> {
        self.clients.iter().filter(|(_, c)| c.session.as_ref().map(|s| s.provider == provider && s.native_session_id == sid).unwrap_or(false)).map(|(k, _)| k.clone()).collect()
    }
    fn duplicate(&mut self, body: &Value) -> bool {
        let Some(id) = body["__id"].as_str().filter(|x| x.len() <= 64) else { return false };
        if self.seen.iter().any(|x| x == id) { return true; }
        self.seen.push_back(id.into()); if self.seen.len() > 500 { self.seen.pop_front(); }
        false
    }
    fn is_busy(&self, provider: &str, sid: &str) -> bool { let k = skey(provider, sid); self.active.contains(&k) || self.out_of_turn.contains(&k) }
    fn defaults(&self) -> (Option<String>, Option<String>) {
        let c = &self.cfg.claude; (Some(c.model.clone()).filter(|x| !x.is_empty()), Some(c.effort.clone()).filter(|x| !x.is_empty()))
    }
    fn slash(&mut self, sid: Option<&str>) -> Vec<String> {
        let live = sid.and_then(|s| self.procs.get(s)).map(|p| p.slash()).filter(|v| !v.is_empty())
            .or_else(|| self.procs.values().map(|p| p.slash()).find(|v| !v.is_empty()));
        if let Some(found) = live { if found != self.known_slash {
            self.known_slash = found;
            let _ = crate::store::write_atomic(&self.data.join("devhub").join("slash.json"), serde_json::to_string(&self.known_slash).unwrap_or_default().as_bytes());
        } }
        self.known_slash.clone()
    }
    fn queue_key(&self, client: &str) -> String {
        match self.clients.get(client).and_then(|c| c.session.as_ref()) { Some(s) => s.key(), None => format!("draft:{client}") }
    }
    fn post_queue(&self, client: &str) {
        let q = self.queues.get(&self.queue_key(client)).cloned().unwrap_or_default();
        self.post(client, json!({"type":"queue","items":q.iter().map(|x| json!({"text":x.text,"images":x.images.len()})).collect::<Vec<_>>()}));
    }
    fn post_queue_for(&self, key: &str) {
        for (id, c) in &self.clients { if c.session.as_ref().map(|s| s.key()) .as_deref() == Some(key) { self.post_queue(id); } }
    }
    fn post_options(&mut self, client: &str) {
        let sid = self.clients.get(client).and_then(|c| c.session.as_ref().map(|s| s.native_session_id.clone()));
        let slash = !self.slash(sid.as_deref()).is_empty();
        let Some(c) = self.clients.get(client) else { return };
        let provider = c.draft.as_ref().map(|d| d.provider.clone()).or(c.session.as_ref().map(|s| s.provider.clone())).unwrap_or("claude".into());
        self.post(client, json!({"type":"optionsChanged","model":c.model,"effort":c.effort,"provider":provider,"slash":slash}));
    }

    fn emit(&mut self, provider: &str, sid: &str, event: Value) {
        if event["type"] != "thinking" { self.buffers.append(&skey(provider, sid), event.clone()); }
        let msg = json!({"type":"event","sessionId":sid,"event":for_web(&event)}).to_string();
        for v in self.viewers(provider, sid) { if let Some(c) = self.clients.get(&v) { let _ = c.tx.send(msg.clone()); } }
    }
    /// Ghi session + báo mọi tab đang xem. Lượt xong thì đóng permission còn treo và xả hàng chờ.
    fn set_session(&mut self, s: Session) {
        self.store.upsert(s.clone());
        for v in self.viewers(&s.provider, &s.native_session_id) {
            if let Some(c) = self.clients.get_mut(&v) { c.session = Some(s.clone()); }
            self.post(&v, json!({"type":"sessionUpdated","session":s}));
        }
        if s.status != "running" { self.close_perms(&s.provider, &s.native_session_id, "the turn ended"); self.flush_queue(&s.key()); }
    }

    // ---------- lượt ----------
    fn start_turn(&mut self, client: &str, text: String, images: Vec<String>) -> Result<Session, String> {
        let c = self.clients.get(client).ok_or("client gone")?;
        let d = c.draft.clone().ok_or("Pick a session or a project first.")?;
        let (model, effort) = (c.model.clone(), c.effort.clone());
        if d.provider != "claude" { return Err("Only Claude is available in this build — Codex is next.".into()); }
        if self.active.len() >= self.cfg.max_concurrent_turns { return Err(format!("Dev Hub is already running {} turns", self.cfg.max_concurrent_turns)); }
        let id = uuid::Uuid::new_v4().to_string();
        let mut proc = ClaudeProc::spawn(&self.cfg.claude, &id, &d.project.root_path, false, model.clone(), effort.clone(), self.proc_tx.clone())
            .map_err(|e| format!("Could not start {}: {e}", self.cfg.claude.executable))?;
        let now = now_ms();
        let session = Session { provider: "claude".into(), native_session_id: id.clone(), workspace_id: d.workspace.id.clone(), project_id: d.project.id.clone(), cwd: d.project.root_path.clone(),
            title: history::truncate_title(&text).replace("Untitled chat", "claude chat"), status: "running".into(), created_at: now, updated_at: now, usage: None, model, effort, extra: Map::new() };
        self.store.upsert(session.clone());
        self.active.insert(session.key());
        let mut ev = json!({"type":"user_message","text":text,"timestamp":num(now)}); if !images.is_empty() { ev["images"] = json!(images); }
        if !proc.send(&with_images(&text, &images)) { self.active.remove(&session.key()); proc.close(); return Err("Claude session is not accepting input".into()); }
        self.procs.insert(id.clone(), proc);
        self.emit("claude", &id, ev);
        Ok(session)
    }
    fn resume_turn(&mut self, session: &Session, text: &str, images: &[String], model: Option<String>, effort: Option<String>) -> Result<Session, String> {
        if session.provider != "claude" { return Err("Only Claude is available in this build — Codex is next.".into()); }
        if self.is_busy(&session.provider, &session.native_session_id) { return Err("That session is already running a turn".into()); }
        if self.active.len() >= self.cfg.max_concurrent_turns { return Err(format!("Dev Hub is already running {} turns", self.cfg.max_concurrent_turns)); }
        let id = session.native_session_id.clone();
        // Đổi model/effort hoặc đổi acc: process đang giữ cờ/token lúc spawn ⇒ đóng rồi `--resume`.
        let stale = self.procs.get(&id).map(|p| p.model != model || p.effort != effort || self.retired.contains(&id) || !p.alive()).unwrap_or(false);
        if stale { if let Some(p) = self.procs.remove(&id) { p.close(); } self.retired.remove(&id); }
        if !self.procs.contains_key(&id) {
            let p = ClaudeProc::spawn(&self.cfg.claude, &id, &session.cwd, true, model.clone(), effort.clone(), self.proc_tx.clone())
                .map_err(|e| format!("Could not start {}: {e}", self.cfg.claude.executable))?;
            self.procs.insert(id.clone(), p);
        }
        if !self.procs.get_mut(&id).unwrap().send(&with_images(text, images)) { return Err("Claude session is not accepting input".into()); }
        let next = Session { model, effort, status: "running".into(), updated_at: now_ms(), ..session.clone() };
        self.active.insert(next.key());
        self.set_session(next.clone());
        let mut ev = json!({"type":"user_message","text":text,"timestamp":num(now_ms())}); if !images.is_empty() { ev["images"] = json!(images); }
        self.emit("claude", &id, ev);
        Ok(next)
    }
    /// Hàng chờ thuộc về SESSION: rớt mạng không làm mất tin đã gõ, và xả kể cả khi không ai đang xem.
    fn flush_queue(&mut self, key: &str) {
        let Some(q) = self.queues.get_mut(key) else { return };
        if q.is_empty() { return; }
        let Some((provider, sid)) = key.split_once('\u{0}') else { return };
        if self.is_busy(provider, sid) { return; }
        let Some(s) = self.store.get(provider, sid).cloned() else { return };
        let next = self.queues.get_mut(key).unwrap().remove(0);
        self.post_queue_for(key);
        if let Err(e) = self.resume_turn(&s, &next.text, &next.images, s.model.clone(), s.effort.clone()) {
            self.queues.entry(key.into()).or_default().insert(0, next); self.post_queue_for(key);
            for v in self.viewers(provider, sid) { self.post(&v, json!({"type":"error","message":e})); }
        }
    }

    fn on_proc(&mut self, m: ProcMsg) {
        match m {
            ProcMsg::Event { key, event, in_turn } => {
                let k = skey("claude", &key); let t = event["type"].as_str().unwrap_or("").to_string();
                if in_turn && self.active.contains(&k) {
                    if t == "usage" { if let Some(mut s) = self.store.get("claude", &key).cloned() { s.usage = Some(merge_usage(s.usage.as_ref(), &event["usage"])); s.updated_at = now_ms(); self.store.upsert(s.clone()); for v in self.viewers("claude", &key) { if let Some(c) = self.clients.get_mut(&v) { c.session = Some(s.clone()); } } } }
                    if t == "error" { self.saw_error.insert(k.clone()); }
                    self.emit("claude", &key, event);
                    return;
                }
                self.emit("claude", &key, event.clone());
                if self.active.contains(&k) { return; }
                // `usage` lẻ ngoài lượt (trả lời get_usage) không mở lượt nào.
                let began = !self.out_of_turn.contains(&k) && t != "usage";
                let ended = t == "turn_done" || t == "error";
                if ended { self.out_of_turn.remove(&k); } else if began { self.out_of_turn.insert(k.clone()); }
                if !began && !ended && t != "usage" { return; }
                let Some(mut s) = self.store.get("claude", &key).cloned() else { return };
                s.updated_at = now_ms();
                if t == "usage" { s.usage = Some(merge_usage(s.usage.as_ref(), &event["usage"])); }
                if ended { s.status = if t == "error" { "failed".into() } else { "done".into() }; } else if began { s.status = "running".into(); }
                self.set_session(s);
            }
            ProcMsg::TurnEnd { key, error } => {
                let k = skey("claude", &key);
                if !self.active.remove(&k) { return; }
                if let Some(e) = error { self.emit("claude", &key, json!({"type":"error","message":format!("Claude failed: {e}"),"timestamp":num(now_ms())})); self.saw_error.insert(k.clone()); }
                let status = if self.cancelled.remove(&k) { "cancelled" } else if self.saw_error.contains(&k) { "failed" } else { "done" };
                self.saw_error.remove(&k);
                if let Some(p) = self.procs.get_mut(&key) { p.last_used = now_ms(); }
                if let Some(mut s) = self.store.get("claude", &key).cloned() { s.status = status.into(); s.updated_at = now_ms(); self.set_session(s); }
            }
            ProcMsg::Permission { key, req } => self.show_permission("claude", &key, req),
            ProcMsg::Exited { key, generation } => { if self.procs.get(&key).map(|p| p.generation == generation).unwrap_or(false) { self.procs.remove(&key); } }
        }
    }

    fn cancel(&mut self, s: &Session) {
        let k = s.key();
        if self.active.contains(&k) {
            self.cancelled.insert(k);
            if let Some(p) = self.procs.get(&s.native_session_id) { p.interrupt(); }
            let mut n = s.clone(); n.status = "cancelled".into(); n.updated_at = now_ms(); self.set_session(n);
        } else if self.out_of_turn.remove(&k) {
            if let Some(p) = self.procs.get(&s.native_session_id) { p.interrupt(); }
            let mut n = s.clone(); n.status = "cancelled".into(); n.updated_at = now_ms(); self.set_session(n);
        }
    }

    // ---------- permission ----------
    fn show_permission(&mut self, provider: &str, sid: &str, req: Value) {
        let id = req["requestId"].as_str().unwrap_or("").to_string();
        if id.is_empty() { return; }
        let ask = req["requiresUserInteraction"] == true || req["toolName"] == "AskUserQuestion";
        let ms = if ask { ASK_TIMEOUT_MS } else { PERM_TIMEOUT_MS };
        let tx = self.tx.clone(); let tid = id.clone();
        tokio::spawn(async move { tokio::time::sleep(std::time::Duration::from_millis(ms)).await; let _ = tx.send(Cmd::PermTimeout { id: tid }); });
        self.perms.insert(id, Perm { provider: provider.into(), sid: sid.into(), input: req["input"].clone(), req: req.clone() });
        for v in self.viewers(provider, sid) { self.post(&v, json!({"type":"permission","request":req})); }
    }
    fn settle(&mut self, id: &str, allow: bool, answers: Option<Value>, expired: bool, from: Option<&str>) {
        let Some(p) = self.perms.remove(id) else { return };
        // Cùng session mở trên nhiều máy: ai bấm trước thì thẻ ở máy kia phải đóng theo.
        if !expired { for v in self.viewers(&p.provider, &p.sid) { if Some(v.as_str()) != from { self.post(&v, json!({"type":"permissionClosed","requestId":id,"note":if allow { "allowed on another device" } else { "denied on another device" }})); } } }
        if expired {
            let what = p.req["displayName"].as_str().or(p.req["toolName"].as_str()).unwrap_or("A tool").to_string();
            self.emit(&p.provider, &p.sid, json!({"type":"warning","message":format!("{what} request expired without an answer and was denied."),"timestamp":num(now_ms())}));
        }
        let decision = if allow {
            match answers { Some(a) => { let mut inp = if p.input.is_object() { p.input.clone() } else { json!({}) }; inp["answers"] = a; json!({"behavior":"allow","updatedInput":inp}) }, None => json!({"behavior":"allow"}) }
        } else { json!({"behavior":"deny","message":"Denied in Dev Hub"}) };
        if let Some(proc) = self.procs.get(&p.sid) { proc.respond(id, decision); }
    }
    fn close_card(&self, provider: &str, sid: &str, id: &str, note: &str) { for v in self.viewers(provider, sid) { self.post(&v, json!({"type":"permissionClosed","requestId":id,"note":note})); } }
    fn close_perms(&mut self, provider: &str, sid: &str, note: &str) {
        let ids: Vec<String> = self.perms.iter().filter(|(_, p)| p.provider == provider && p.sid == sid).map(|(k, _)| k.clone()).collect();
        for id in ids { self.close_card(provider, sid, &id, note); self.settle(&id, false, None, false, None); }
    }
    fn deny_orphan_perms(&mut self, provider: &str, sid: &str) {
        if !self.viewers(provider, sid).is_empty() { return; }
        let ids: Vec<String> = self.perms.iter().filter(|(_, p)| p.provider == provider && p.sid == sid).map(|(k, _)| k.clone()).collect();
        for id in ids { self.settle(&id, false, None, false, None); }
    }
    fn replay_perms(&self, client: &str) {
        let Some(s) = self.clients.get(client).and_then(|c| c.session.as_ref()) else { return };
        for p in self.perms.values() { if p.provider == s.provider && p.sid == s.native_session_id { self.post(client, json!({"type":"permission","request":p.req})); } }
    }

    // ---------- transcript ----------
    fn push_session(&mut self, client: &str, keep_scroll: bool) {
        let Some(s) = self.clients.get(client).and_then(|c| c.session.clone()) else { return };
        let k = s.key();
        if self.buffers.get(&k).map(|b| !b.is_empty()).unwrap_or(false) { self.send_selected(client, keep_scroll); return; }
        let waiters = self.loading.entry(k.clone()).or_default();
        waiters.push((client.into(), keep_scroll));
        if waiters.len() > 1 { return; }
        let (scan, tx, id, roots) = (self.scan.clone(), self.tx.clone(), s.native_session_id.clone(), self.attachment_roots());
        tokio::task::spawn_blocking(move || {
            let result = history::find_transcript(&id, &scan).ok_or_else(|| "Claude transcript not found".to_string())
                .and_then(|f| history::load_transcript(&f).map_err(|e| e.to_string()))
                .map(|v| v.into_iter().map(|e| history::recover_images(e, &roots)).collect());
            let _ = tx.send(Cmd::Loaded { key: k, result });
        });
    }
    fn on_loaded(&mut self, key: String, result: Result<Vec<Value>, String>) {
        let waiters = self.loading.remove(&key).unwrap_or_default();
        match result {
            Ok(events) => { let live = self.buffers.get(&key).cloned().unwrap_or_default(); self.buffers.set(&key, merge_transcript(events, &live)); }
            Err(e) => for (c, _) in &waiters { self.post(c, json!({"type":"error","message":format!("Transcript unavailable: {e}")})); },
        }
        for (c, keep) in waiters {
            if self.clients.get(&c).and_then(|x| x.session.as_ref()).map(|s| s.key() == key).unwrap_or(false) { self.send_selected(&c, keep); }
        }
    }
    fn send_selected(&mut self, client: &str, keep_scroll: bool) {
        let Some(c) = self.clients.get(client) else { return };
        let Some(s) = c.session.clone() else { return };
        let k = s.key();
        let n = match &c.shown { Some((sk, n)) if *sk == k => *n, _ => PAGE };
        let all = self.buffers.get(&k).cloned().unwrap_or_default();
        let tail: Vec<Value> = all[all.len().saturating_sub(n)..].iter().map(for_web).collect();
        let c = self.clients.get_mut(client).unwrap(); c.shown = Some((k, n));
        let mut msg = json!({"type":"sessionSelected","session":s,"events":tail,"workspace":c.workspace,"project":c.project,"older":all.len().saturating_sub(n)});
        if keep_scroll { msg["keepScroll"] = json!(true); }
        self.post(client, msg);
        self.post_options(client); self.post_queue(client);
        self.post(client, json!({"type":"scm"}));
        self.replay_perms(client);
    }
    fn attachment_roots(&self) -> Vec<String> {
        // Gồm cả thư mục của extension cũ: transcript cũ mang path ảnh dưới đó.
        [attachment_dir(&self.data), crate::config::vscode_storage().join("devhub").join("attachments")].iter().map(|p| format!("{}/", p.display())).collect()
    }

    // ---------- message từ client ----------
    fn new_draft(&mut self, client: &str, workspace: Workspace, project: Project, provider: String) {
        let (model, effort) = self.defaults();
        let draft = Draft { workspace: workspace.clone(), project: project.clone(), provider: provider.clone() };
        if let Some(c) = self.clients.get_mut(client) { *c = Client { tx: c.tx.clone(), session: None, draft: Some(draft), workspace: Some(workspace.clone()), project: Some(project.clone()), model, effort, shown: None }; }
        self.queues.remove(&format!("draft:{client}"));
        self.post(client, json!({"type":"draftSelected","draft":{"workspace":workspace,"project":project,"provider":provider},"events":[]}));
        self.post_options(client); self.post_queue(client); self.post(client, json!({"type":"scm"}));
    }
    fn handle(&mut self, client: &str, m: Value) -> Result<(), String> {
        let ty = m["type"].as_str().unwrap_or("").to_string();
        let id_ok = |v: &Value| v.as_str().filter(|s| !s.is_empty() && s.len() <= 400).map(String::from);
        match ty.as_str() {
            "ready" => {
                if self.clients.get(client).and_then(|c| c.session.as_ref()).is_some() { self.push_session(client, false); } else { self.post(client, json!({"type":"empty"})); }
                self.post_options(client); self.post_queue(client);
            }
            "openSession" => {
                let (Some(p), Some(id)) = (id_ok(&m["provider"]), id_ok(&m["id"])) else { return Ok(()) };
                let Some(s) = self.store.get(&p, &id).cloned() else { return Err("That session is gone.".into()) };
                if s.provider != "claude" { return Err(format!("{} sessions are not available in this build yet.", s.provider)); }
                let (dm, de) = self.defaults();
                let (ws, pr) = (self.store.workspace(&s.workspace_id).cloned(), self.store.project(&s.project_id).cloned());
                let c = self.clients.get_mut(client).ok_or("client gone")?;
                let same = c.draft.as_ref().map(|d| d.provider.clone()).or(c.session.as_ref().map(|x| x.provider.clone())).as_deref() == Some(s.provider.as_str());
                c.model = s.model.clone().or(if same { c.model.clone().or(dm) } else { dm });
                c.effort = s.effort.clone().or(if same { c.effort.clone().or(de) } else { de });
                c.session = Some(s); c.draft = None; c.workspace = ws; c.project = pr;
                self.push_session(client, false);
            }
            "loadOlder" => {
                let Some(c) = self.clients.get_mut(client) else { return Ok(()) };
                if c.session.is_none() { return Ok(()); }
                if let Some((_, n)) = c.shown.as_mut() { *n += PAGE; }
                self.push_session(client, true);
            }
            "openProject" => {
                let pid = id_ok(&m["projectId"]).unwrap_or_default();
                let pr = self.store.project(&pid).cloned().ok_or("That project is gone.")?;
                let ws = self.store.workspace(&pr.workspace_id).cloned().ok_or("That project is gone.")?;
                self.new_draft(client, ws, pr, "claude".into());
            }
            "newTab" | "setProvider" => {
                let provider = if ty == "setProvider" { m["provider"].as_str().unwrap_or("").to_string() } else { "claude".into() };
                if provider != "claude" { return Err("Only Claude is available in this build — Codex is next.".into()); }
                let c = self.clients.get(client).ok_or("client gone")?;
                match (c.workspace.clone(), c.project.clone()) { (Some(w), Some(p)) => self.new_draft(client, w, p, provider), _ => return Err("Pick a project first.".into()) }
            }
            "switchAccount" => {
                let pid = id_ok(&m["projectId"]).unwrap_or_default();
                let pr = self.store.project(&pid).cloned().ok_or("That project is gone.")?;
                let file = self.cfg.claude.alt_account_file.clone();
                if file.is_empty() { return Err("Set claude.altAccountFile in config.json first.".into()); }
                let (alt, inherited) = account::toggle(&file, &pr.root_path).map_err(|e| e.to_string())?;
                let name = if alt { &self.cfg.claude.alt_account_name } else { &self.cfg.claude.default_account_name };
                if let (true, Some(parent)) = (alt, inherited) { return Err(format!("{} runs on {name} through {} — change that line instead.", pr.name, parent.display())); }
                // Process đang sống giữ token lúc spawn: đánh dấu, lượt kế đóng rồi spawn lại qua wrapper.
                let ids: Vec<String> = self.procs.values().filter(|p| account::is_under(&p.cwd, &pr.root_path)).map(|p| p.key.clone()).collect();
                self.retired.extend(ids);
                self.post(client, json!({"type":"accountSwitched","projectId":pr.id,"message":format!("{} now uses {name}", pr.name)}));
            }
            "setOption" => {
                let v = m["value"].as_str().map(|s| s.trim().chars().take(200).collect::<String>()).filter(|s| !s.is_empty());
                let c = self.clients.get_mut(client).ok_or("client gone")?;
                match m["kind"].as_str() { Some("model") => c.model = v, Some("effort") => c.effort = v, _ => return Ok(()) }
                let (model, effort, s) = (c.model.clone(), c.effort.clone(), c.session.clone());
                // Lựa chọn gắn với session: mở lại ở đâu cũng thấy. Giữ `updatedAt` để danh sách khỏi nhảy.
                if let Some(s) = s { if let Some(mut cur) = self.store.get(&s.provider, &s.native_session_id).cloned() { cur.model = model; cur.effort = effort; self.store.upsert(cur.clone()); self.clients.get_mut(client).unwrap().session = Some(cur); } }
                self.post_options(client);
            }
            "dequeue" => {
                let i = m["index"].as_u64().unwrap_or(u64::MAX) as usize; let k = self.queue_key(client);
                if let Some(q) = self.queues.get_mut(&k) { if i < q.len() { q.remove(i); } }
                self.post_queue(client);
            }
            "permissionResponse" => {
                let rid = m["requestId"].as_str().filter(|s| s.len() <= 200).unwrap_or("").to_string();
                let allow = m["allow"].as_bool().unwrap_or(false);
                let answers = m["answers"].as_object().map(|o| Value::Object(o.iter().filter(|(k, v)| k.len() <= 2000 && v.as_str().map(|s| s.len() <= 2000).unwrap_or(false)).map(|(k, v)| (k.clone(), v.clone())).collect())).filter(|v: &Value| v.as_object().map(|o| !o.is_empty()).unwrap_or(false));
                self.settle(&rid, allow, answers, false, Some(client));
            }
            "pasteImage" => {
                let rid = m["requestId"].as_str().filter(|s| s.len() <= 200).map(String::from);
                let ext = match m["mime"].as_str() { Some("image/png") => "png", Some("image/jpeg") => "jpg", Some("image/gif") => "gif", Some("image/webp") => "webp", _ => "" };
                let data = m["data"].as_str().unwrap_or("");
                let bytes = if ext.is_empty() || data.is_empty() || data.len() > 12 * 1024 * 1024 { None } else { base64::engine::general_purpose::STANDARD.decode(data).ok() };
                let Some(bytes) = bytes else { self.post(client, json!({"type":"attachmentError","requestId":rid,"message":"Ảnh không hợp lệ hoặc vượt giới hạn 9 MiB."})); return Ok(()) };
                let dir = attachment_dir(&self.data);
                let file = dir.join(format!("{}-{}.{ext}", now_ms() as u64, &uuid::Uuid::new_v4().to_string()[..8]));
                match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, bytes)) {
                    Ok(_) => { let mut x = json!({"type":"attachment","path":file.to_string_lossy()}); if let Some(r) = rid { x["requestId"] = json!(r); } self.post(client, x); }
                    Err(_) => self.post(client, json!({"type":"attachmentError","requestId":rid,"message":"Không lưu được ảnh. Hãy chọn lại ảnh."})),
                }
            }
            "cancel" => { if let Some(s) = self.clients.get(client).and_then(|c| c.session.clone()) { self.cancel(&s); } }
            "compact" => {
                let c = self.clients.get(client).ok_or("client gone")?;
                let s = c.session.clone().ok_or("Nothing to compact yet — send a message first.")?;
                if s.status == "running" || self.is_busy(&s.provider, &s.native_session_id) { return Err("Wait for the current turn to finish before compacting.".into()); }
                let (model, effort) = (c.model.clone(), c.effort.clone());
                let n = self.resume_turn(&s, "/compact", &[], model, effort)?;
                self.clients.get_mut(client).unwrap().session = Some(n);
            }
            "sendPrompt" => self.send_prompt(client, &m)?,
            _ => {} // openFile/openLink/pick* do bridge tự xử phía trình duyệt / cửa sổ.
        }
        Ok(())
    }
    fn send_prompt(&mut self, client: &str, m: &Value) -> Result<(), String> {
        let text = m["text"].as_str().unwrap_or("").trim().to_string();
        if text.len() > 200_000 { return Ok(()); }
        let images: Vec<String> = m["attachments"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).take(16).collect()).unwrap_or_default();
        // Path ảnh đi thẳng vào prompt ⇒ chỉ nhận file trong thư mục app tự ghi.
        let root = format!("{}/", attachment_dir(&self.data).display());
        if let Some(bad) = images.iter().find(|p| !p.starts_with(&root) || p.contains("/../")) { return Err(format!("Refused an attachment outside the Dev Hub attachment folder: {bad}")); }
        if text.is_empty() && images.is_empty() { return Ok(()); }
        let c = self.clients.get(client).ok_or("client gone")?;
        let (model, effort) = (c.model.clone(), c.effort.clone());
        let qk = self.queue_key(client);
        if let Some(s) = c.session.clone() {
            let item = Queued { text, images };
            if s.status == "running" || self.is_busy(&s.provider, &s.native_session_id) { self.queues.entry(qk).or_default().push(item); self.post_queue(client); return Ok(()); }
            // Hàng chờ còn tin cũ (lần resume trước hỏng) ⇒ xếp tin mới vào cuối, chạy đầu hàng.
            let q = self.queues.entry(qk.clone()).or_default();
            let head = if q.is_empty() { item } else { q.push(item); q.remove(0) };
            self.post_queue(client);
            match self.resume_turn(&s, &head.text, &head.images, model, effort) {
                Ok(n) => { if let Some(c) = self.clients.get_mut(client) { c.session = Some(n); } Ok(()) }
                Err(e) => { self.queues.entry(qk).or_default().insert(0, head); self.post_queue(client); Err(e) }
            }
        } else {
            if c.draft.is_none() { return Err("Pick a session or a project first.".into()); }
            let item = Queued { text, images };
            let q = self.queues.entry(qk.clone()).or_default();
            let head = if q.is_empty() { item } else { q.push(item); q.remove(0) };
            match self.start_turn(client, head.text.clone(), head.images.clone()) {
                Ok(s) => {
                    if let Some(q) = self.queues.remove(&qk) { if !q.is_empty() { self.queues.insert(s.key(), q); } }
                    let c = self.clients.get_mut(client).unwrap(); c.session = Some(s); c.draft = None;
                    self.send_selected(client, false);
                    Ok(())
                }
                Err(e) => { self.queues.entry(qk).or_default().insert(0, head); self.post_queue(client); Err(e) }
            }
        }
    }

    // ---------- danh sách ----------
    fn account_label(&self, root: &str) -> Value {
        let c = &self.cfg.claude; if c.alt_account_file.is_empty() { return Value::Null; }
        json!(if account::alt_root_for(&c.alt_account_file, root).is_some() { &c.alt_account_name } else { &c.default_account_name })
    }
    fn session_list(&self) -> Value {
        let ws = &self.store.workspaces;
        let mut ss: Vec<&Session> = self.store.all().iter().filter(|s| s.provider == "claude").collect();
        ss.sort_by(|a, b| b.updated_at.partial_cmp(&a.updated_at).unwrap_or(std::cmp::Ordering::Equal));
        let sessions: Vec<Value> = ss.into_iter().take(200).map(|s| {
            let mut v = serde_json::to_value(s).unwrap_or_default();
            v["projectName"] = json!(self.store.project(&s.project_id).map(|p| p.name.clone()).unwrap_or(s.cwd.clone())); v
        }).collect();
        let projects: Vec<Value> = ws.projects.iter().map(|p| { let mut v = serde_json::to_value(p).unwrap_or_default(); let a = self.account_label(&p.root_path); if !a.is_null() { v["account"] = a; } v }).collect();
        json!({"workspaces":ws.workspaces,"projects":projects,"sessions":sessions})
    }
    fn choices(&mut self, client: &str, kind: &str) -> Value {
        let items: Vec<Value> = match kind {
            "model" => self.cfg.claude.models.iter().map(|m| json!({"label":m,"value":m})).collect(),
            "effort" => ["low", "medium", "high", "xhigh", "max"].iter().map(|m| json!({"label":m,"value":m})).collect(),
            "slash" => { let sid = self.clients.get(client).and_then(|c| c.session.as_ref().map(|s| s.native_session_id.clone())); self.slash(sid.as_deref()).iter().map(|c| json!({"label":format!("/{c}"),"value":format!("/{c} ")})).collect() }
            "provider" => vec![json!({"label":"Claude","value":"claude"})],
            _ => vec![],
        };
        json!({"items":items})
    }

    // ---------- nhịp ----------
    fn scan_history(&mut self) {
        if self.scanning { return; }
        self.scanning = true;
        let (projects, max, scan, tx) = (self.store.workspaces.projects.clone(), self.cfg.max_history_files, self.scan.clone(), self.tx.clone());
        tokio::task::spawn_blocking(move || { let _ = tx.send(Cmd::History(history::discover(&projects, max, &scan))); });
    }
    fn tick(&mut self) {
        self.ticks += 1;
        self.store.flush();
        if self.ticks % 60 == 0 {
            self.scan_history();
            // Mỗi process claude ~200 MB: thu hồi khi bỏ không. Còn task nền/lượt tự mở thì hẹn lại.
            let ttl = self.cfg.claude.idle_minutes as f64 * 60_000.0;
            if ttl > 0.0 {
                let now = now_ms();
                let idle: Vec<String> = self.procs.iter().filter(|(k, p)| !self.is_busy("claude", k) && !p.busy_self() && now - p.last_used > ttl).map(|(k, _)| k.clone()).collect();
                for k in idle { if let Some(p) = self.procs.remove(&k) { p.close(); } }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merge_cat_lich_su_theo_moc_live() {
        let loaded = vec![json!({"type":"user_message","timestamp":1}), json!({"type":"turn_done","timestamp":5})];
        let live = vec![json!({"type":"user_message","timestamp":5})];
        let m = merge_transcript(loaded, &live);
        assert_eq!(m.len(), 2); assert_eq!(m[1]["timestamp"], 5); assert_eq!(m[0]["timestamp"], 1);
    }
    #[test]
    fn buffer_gop_delta() {
        let mut b = Buffers::default();
        b.append("k", json!({"type":"assistant_delta","text":"a"})); b.append("k", json!({"type":"assistant_delta","text":"b"}));
        assert_eq!(b.get("k").unwrap().len(), 1); assert_eq!(b.get("k").unwrap()[0]["text"], "ab");
    }
    #[test]
    fn anh_thanh_url() {
        let e = for_web(&json!({"type":"assistant_image","path":"/tmp/a.png"}));
        assert!(e["src"].as_str().unwrap().starts_with("/api/file?p="));
    }
}
