//! Hub = một actor sở hữu MỌI trạng thái: store, client SSE, buffer event, process, hàng chờ,
//! permission. HTTP handler và process chỉ gửi `Cmd` vào đây, nên không có khoá nào bị giữ qua
//! `await` và không có hai đường ghi đua nhau — thứ mà bản TS phải vá bằng `claim()`/`chain`.
//! Hành vi port từ `mobileServer.ts` + `sessionManager.ts`; lý do từng chỗ ghi ở bản đó.
use crate::claude::{account, history, process::{ClaudeProc, ProcMsg}};
use crate::codex::{self, history as chistory, turn::CodexMsg};
use crate::config::Config;
use crate::store::{merge_usage, now_ms, num, skey, Project, Session, Store, Workspace};
use base64::Engine;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

const PERM_TIMEOUT_MS: u64 = 5 * 60 * 1000;
const ASK_TIMEOUT_MS: u64 = 60 * 60 * 1000;
/// Mở session chỉ gửi đuôi: 1.500 dòng DOM vẽ lại từ đầu là thứ làm điện thoại khựng.
/// Trang transcript gửi xuống mỗi lần (mở chat / tải thêm). 80 chứ không 200: trên 4G mỗi lần mở chat là JSON
/// gzip 7–21 KB thay vì 22–40 KB, còn phần cũ thì web tự xin khi cuộn lên gần đầu.
const PAGE: usize = 80;
pub const MAX_EVENTS: usize = 1500;
/// Mỗi lần nạp transcript giữ tới ~16 MB đuôi file + Value đã parse: chạy song song cả chục cái
/// (mở nhanh qua nhiều tab, nhiều máy) là đỉnh RSS hàng trăm MB mà allocator trả lại rất chậm.
static LOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
const MAX_BUFFERED_SESSIONS: usize = 12;

pub enum Cmd {
    Connect { tx: UnboundedSender<String>, reply: oneshot::Sender<String> },
    Disconnect { id: String },
    /// Số chat đang chạy — ⌘Q hỏi lại khi > 0.
    Running { reply: oneshot::Sender<usize> },
    Msg { client: String, body: Value, reply: oneshot::Sender<bool> },
    Sessions { limit: usize, per_project: usize, reply: oneshot::Sender<Value> },
    Ports { reply: oneshot::Sender<Value> },
    Agents { reply: oneshot::Sender<Value> },
    Vpn { reply: oneshot::Sender<Value> },
    Totp { reply: oneshot::Sender<Value> },
    /// `refresh`: `None` = chỉ xem số đang giữ; `Some(force)` = hỏi lại các CLI.
    Quota { refresh: Option<bool>, reply: oneshot::Sender<Value> },
    QuotaDone { id: String, result: crate::quota::Probe },
    /// `None` = hỏi cấu hình (pane có hiện không); `Some((env, sql))` = chạy.
    Sql { req: Option<(String, String)>, reply: oneshot::Sender<Value> },
    /// Cửa sổ desktop đổi focus. Headless không bao giờ gửi ⇒ không bao giờ hiện thông báo.
    Focus(bool),
    /// Chẩn đoán bộ nhớ (scripts/soak.js): đếm thứ hub đang giữ.
    Stats { reply: oneshot::Sender<Value> },
    CliDrifts(Vec<Value>),
    /// Token vừa đổi: đóng SSE của mọi client khác — chúng nối lại bằng cookie cũ và gặp 401.
    DropClients { except: String },
    AgentThreads { name: String, limit: usize, offset: usize, reply: oneshot::Sender<Value> },
    /// Kết quả việc chạy nền (kill cổng…) gửi về đúng client.
    Post { client: String, msg: Value },
    Choices { client: String, kind: String, reply: oneshot::Sender<Value> },
    Proc(ProcMsg),
    Codex(CodexMsg),
    Loaded { key: String, result: Result<Vec<Value>, String> },
    /// Đặt tên xong (`None` = model lỗi/quá hạn, giữ note cũ).
    Labeled { key: String, note: Option<Value> },
    History(Vec<Session>),
    PermTimeout { id: String },
    /// Đọc git xong (`None` = không phải repo).
    Git { root: String, status: Option<Value> },
    Tick,
    Shutdown { reply: oneshot::Sender<()> },
}

#[derive(Clone)]
struct Draft { workspace: Workspace, project: Project, provider: String }
struct Client {
    tx: UnboundedSender<String>,
    session: Option<Session>, draft: Option<Draft>, workspace: Option<Workspace>, project: Option<Project>,
    model: Option<String>, effort: Option<String>, shown: Option<(String, usize)>,
    /// (epoch buffer, chỉ số tuyệt đối của event đầu client đang có) — để `loadOlder` chỉ gửi trang mới.
    head: Option<(u64, u64)>,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Queued { text: String, images: Vec<String> }
/// Lượt đợi slot vì acc của nó đã chạy đủ `max_concurrent_turns`. FIFO, xả mỗi khi có lượt kết thúc.
/// Chat cũ: tin nằm trong hàng chờ của session, ở đây chỉ giữ khoá. Chat mới (draft): giữ luôn tin + draft — người dùng
/// chuyển sang chat khác trong lúc chờ thì `new_draft` xoá hàng chờ `draft:` nhưng tin này vẫn chạy.
fn new_key(project: &str, provider: &str) -> String { format!("new:{project}\u{0}{provider}") }
enum Waiting { Resume(String), New { client: String, draft: Draft, model: Option<String>, effort: Option<String>, item: Queued } }
struct Perm { provider: String, sid: String, input: Value, req: Value }
/// Một process codex (exec một lượt, hoặc app-server lúc nén). `sid` đổi khi rekey.
/// Cache chip git theo root: `at` = lần đọc xong gần nhất (ms), `inflight` = single-flight.
#[derive(Default)]
struct GitEntry { at: f64, status: Option<Value>, inflight: bool, hot: bool }
struct CTurn { provider: String, sid: String, pid: Option<u32>, compact: bool, cancelled: bool }

/// LRU nhỏ: 12 session × 1.500 event. Session nằm ngoài thì mở lại đọc từ transcript.
/// `ids[k]` = (epoch, số event đã drain ở đầu): chỉ số tuyệt đối = drained + vị trí, sống qua append/drain.
/// Buffer bị thay (set: nạp lại, rekey) ⇒ epoch mới, chỉ số client giữ không còn nghĩa.
#[derive(Default)]
struct Buffers { m: HashMap<String, Vec<Value>>, order: VecDeque<String>, ids: HashMap<String, (u64, u64)>, next: u64 }
impl Buffers {
    fn touch(&mut self, k: &str) { self.order.retain(|x| x != k); self.order.push_back(k.into()); while self.order.len() > MAX_BUFFERED_SESSIONS { if let Some(o) = self.order.pop_front() { self.m.remove(&o); self.ids.remove(&o); } } }
    fn get(&mut self, k: &str) -> Option<&Vec<Value>> { if self.m.contains_key(k) { self.touch(k); } self.m.get(k) }
    fn set(&mut self, k: &str, mut v: Vec<Value>) { if v.len() > MAX_EVENTS { v.drain(..v.len() - MAX_EVENTS); } self.m.insert(k.into(), v); self.next += 1; self.ids.insert(k.into(), (self.next, 0)); self.touch(k); }
    fn id(&mut self, k: &str) -> (u64, u64) { let n = &mut self.next; *self.ids.entry(k.into()).or_insert_with(|| { *n += 1; (*n, 0) }) }
    /// Delta liền nhau gộp thành một; `assistant_view` sau chứa trọn cái trước nên thay thế.
    fn append(&mut self, k: &str, e: Value) {
        if !self.m.contains_key(k) { self.next += 1; self.ids.insert(k.into(), (self.next, 0)); }
        let cur = self.m.entry(k.into()).or_default();
        let t = e["type"].as_str().unwrap_or("");
        if let Some(last) = cur.last_mut() {
            let lt = last["type"].as_str().unwrap_or("").to_string();
            if lt == "assistant_delta" && last["itemId"] == e["itemId"] {
                if t == "assistant_delta" {
                    if let Some(Value::String(text)) = last.get_mut("text") { text.push_str(e["text"].as_str().unwrap_or("")); }
                    self.touch(k); return;
                }
                if t == "assistant_message" && e["itemId"].is_string() { *last = e; self.touch(k); return; }
            }
            if lt == "assistant_view" && t == "assistant_view" { *last = e; self.touch(k); return; }
        }
        cur.push(e); if cur.len() > MAX_EVENTS { let n = cur.len() - MAX_EVENTS; cur.drain(..n); if let Some(x) = self.ids.get_mut(k) { x.1 += n as u64; } }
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
    let dims = |p: &str| crate::imgsize::dims(Path::new(p)).map(|(w, h)| json!([w, h])).unwrap_or(Value::Null);
    if t == "assistant_image" { if let Some(p) = e["path"].as_str() { let mut x = e.clone(); x["src"] = json!(uri(p)); x["dims"] = dims(p); return x; } }
    if t == "user_message" { if let Some(a) = e["images"].as_array().filter(|a| !a.is_empty()) { let mut x = e.clone(); let ps: Vec<&str> = a.iter().filter_map(|p| p.as_str()).collect();
        x["imageSrcs"] = json!(ps.iter().map(|p| uri(p)).collect::<Vec<_>>()); x["imageDims"] = json!(ps.iter().map(|p| dims(p)).collect::<Vec<_>>()); return x; } }
    if t == "assistant_message" || t == "reasoning_summary" {
        let m: Map<String, Value> = media_paths(e["text"].as_str().unwrap_or("")).into_iter().filter_map(|p| { let d = dims(&p); (!d.is_null()).then_some((p, d)) }).collect();
        if !m.is_empty() { let mut x = e.clone(); x["mediaDims"] = Value::Object(m); return x; }
    }
    e.clone()
}
/// Đường dẫn ảnh tuyệt đối agent nhắc trong markdown (`![](/a.png)`, `` `/a.png` ``) — cùng tập mà
/// `mediaPath` của chat.js vẽ thành ảnh. Đường dẫn có dấu cách thì bỏ: web vẫn vẽ, chỉ không giữ chỗ trước.
fn media_paths(text: &str) -> Vec<String> {
    let mut v: Vec<String> = text.split(|c: char| c.is_whitespace() || "()[]<>`'\"".contains(c))
        .map(|w| w.strip_prefix("file://").unwrap_or(w))
        .filter(|w| w.starts_with('/') && { let l = w.to_lowercase(); [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|x| l.ends_with(x)) })
        .map(String::from).collect();
    v.sort(); v.dedup(); v
}
/// Snapshot gửi đi: `*_started` đã có `*_completed` cùng callId thì chỉ giữ bản completed, đặt vào ĐÚNG chỗ của
/// started (web vẽ dòng ở vị trí started rồi ghi đè bằng completed — DOM y hệt) — bớt ~20% JSON. Không có callId
/// hoặc chưa xong thì giữ nguyên. Chỉ áp cho snapshot; event live vẫn tới từng cái.
fn fold_started(evs: &[Value]) -> Vec<Value> {
    let id = |e: &Value| e["callId"].as_str().filter(|s| !s.is_empty()).map(String::from);
    let kind = |e: &Value| e["type"].as_str().and_then(|t| t.strip_suffix("_completed")).map(String::from);
    let done: HashMap<(String, String), usize> = evs.iter().enumerate().filter_map(|(i, e)| Some(((kind(e)?, id(e)?), i))).collect();
    let mut moved: HashSet<usize> = HashSet::new();
    let mut out = Vec::with_capacity(evs.len());
    for (i, e) in evs.iter().enumerate() {
        if moved.contains(&i) { continue; }
        let started = e["type"].as_str().and_then(|t| t.strip_suffix("_started")).map(String::from);
        if let (Some(k), Some(c)) = (started, id(e)) { if let Some(&j) = done.get(&(k, c)) { if j > i && moved.insert(j) { out.push(evs[j].clone()); continue; } } }
        out.push(e.clone());
    }
    out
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
    waiting: VecDeque<Waiting>,
    /// Hàng chờ còn lại từ lần chạy trước (đọc từ queues.json), chờ được báo khi session mở lại.
    stale_queues: HashMap<String, Vec<Queued>>,
    queues_saved: String,
    seen: VecDeque<String>,
    known_slash: Vec<String>,
    scan: Arc<history::ScanCache>,
    tx: UnboundedSender<Cmd>,
    proc_tx: UnboundedSender<ProcMsg>,
    codex_tx: UnboundedSender<CodexMsg>,
    cturns: HashMap<u64, CTurn>,
    warm_codex: HashMap<String, Box<codex::server::Server>>,
    next_turn: u64,
    compacting: HashSet<String>,
    cscan: Arc<chistory::ScanCache>,
    /// `pending:` → id thật: bridge nối lại có thể mở session theo id cũ ngay sau rekey.
    aliases: HashMap<String, String>,
    pins: std::collections::HashSet<u16>,
    git: HashMap<String, GitEntry>,
    focused: Option<bool>,
    totp: Vec<crate::totp::Entry>,
    cli_drifts: Vec<Value>,
    quota: crate::quota::Quota,
    /// Chat chờ đặt tên → giờ sớm nhất được chạy, và chat đang đặt.
    label_due: HashMap<String, f64>,
    labeling: HashSet<String>,
    ticks: u64,
    scanning: bool,
    /// Đang tắt: các lượt bị đóng sẽ báo xong ⇒ KHÔNG được xả hàng chờ (spawn CLI mới lúc thoát, rồi Tick ghi đè queues.json thành rỗng).
    quitting: bool,
}

/// Hai lượt đặt tên cùng lúc là đủ: mỗi lượt khởi động một CLI (~5 s CPU).
const LABEL_SLOTS: usize = 2;
const LABEL_BACKFILL: usize = 30;
const ATTACHMENT_TTL_SECS: u64 = 30 * 24 * 3600;
/// Chỉ thư mục attachments của CHÍNH app; thư mục của extension cũ để extension tự lo.
pub fn prune_attachments(dir: &std::path::Path, ttl: u64) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let now = std::time::SystemTime::now(); let mut n = 0;
    for e in rd.flatten() {
        let old = e.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()).and_then(|t| now.duration_since(t).ok()).map(|d| d.as_secs() > ttl).unwrap_or(false);
        if old && std::fs::remove_file(e.path()).is_ok() { n += 1; }
    }
    n
}
pub fn attachment_dir(data: &std::path::Path) -> PathBuf { data.join("devhub").join("attachments") }

pub fn start(cfg: Config, data: PathBuf) -> UnboundedSender<Cmd> {
    let (tx, rx) = unbounded_channel::<Cmd>();
    let (proc_tx, mut proc_rx) = unbounded_channel::<ProcMsg>();
    let fwd = tx.clone();
    tokio::spawn(async move { while let Some(m) = proc_rx.recv().await { if fwd.send(Cmd::Proc(m)).is_err() { break; } } });
    let (codex_tx, mut codex_rx) = unbounded_channel::<CodexMsg>();
    let fwd = tx.clone();
    tokio::spawn(async move { while let Some(m) = codex_rx.recv().await { if fwd.send(Cmd::Codex(m)).is_err() { break; } } });
    // Catalog chuẩn từ `codex debug models` (~1 s); trong lúc chờ đã có models_cache.json.
    for c in [cfg.codex.clone(), cfg.codex_biz.clone()] {
        let home = c.home_dir(); if !home.exists() { continue; }
        tokio::task::spawn_blocking(move || codex::catalog::refresh(&crate::config::expand_home(&c.executable), &home));
    }
    let mut store = Store::open(&data);
    // Session `running` trong file = lần chạy trước chết giữa lượt (hoặc bản chép từ VS Code đang chạy dở).
    let stale: Vec<Session> = store.all().iter().filter(|s| s.status == "running").cloned().collect();
    for mut s in stale { s.status = "imported".into(); store.upsert(s); }
    let known_slash = std::fs::read(data.join("devhub").join("slash.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let stale_queues: HashMap<String, Vec<Queued>> = std::fs::read(data.join("devhub").join("queues.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let pins = std::fs::read(data.join("devhub").join("ports.json")).ok().and_then(|b| serde_json::from_slice::<Vec<u16>>(&b).ok()).unwrap_or_default().into_iter().collect();
    let totp = crate::totp::load(&data.join("devhub"));
    // Chat trong ngày chưa có tên (lần đầu bật, hoặc app tắt đúng lúc đang đặt), hay đặt bằng luật cũ.
    let mut fresh: Vec<&Session> = store.all().iter().filter(|s| s.provider == "claude" && now_ms() - s.updated_at < 86_400_000.0 && s.extra.get("note").is_none_or(|n| n["v"] != crate::claude::label::VERSION)).collect();
    fresh.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at));
    let label_due = fresh.into_iter().take(LABEL_BACKFILL).map(|s| (s.key(), now_ms() + 15_000.0)).collect();
    let quota = crate::quota::Quota::open(data.join("devhub").join("quota.json"));
    let hub = Hub { cfg, data, store, quota, clients: HashMap::new(), buffers: Buffers::default(), loading: HashMap::new(), perms: HashMap::new(), procs: HashMap::new(),
        active: HashSet::new(), out_of_turn: HashSet::new(), saw_error: HashSet::new(), cancelled: HashSet::new(), retired: HashSet::new(), queues: HashMap::new(), waiting: VecDeque::new(), stale_queues, queues_saved: String::new(),
        seen: VecDeque::new(), known_slash, scan: Arc::new(history::ScanCache::default()), tx: tx.clone(), proc_tx, codex_tx, cturns: HashMap::new(), warm_codex: HashMap::new(), next_turn: 1,
        compacting: HashSet::new(), cscan: Arc::new(chistory::ScanCache::default()), aliases: HashMap::new(),
        pins, git: HashMap::new(), focused: None, totp, cli_drifts: vec![], label_due, labeling: HashSet::new(), ticks: 0, scanning: false, quitting: false };
    // Actor panic thì app còn sống mà vô dụng ("hub down"); thoát mã lỗi để launchd mở lại.
    let actor = tokio::spawn(hub.run(rx));
    tokio::spawn(async move { if let Err(e) = actor.await { if e.is_panic() { eprintln!("devhub: hub panic — thoát (70) để launchd mở lại"); std::process::exit(70); } } });
    let t = tx.clone();
    tokio::spawn(async move { let mut iv = tokio::time::interval(std::time::Duration::from_secs(1)); loop { iv.tick().await; if t.send(Cmd::Tick).is_err() { break; } } });
    tx
}

impl Hub {
    async fn run(mut self, mut rx: UnboundedReceiver<Cmd>) {
        self.scan_history();
        self.seed_quota();
        while let Some(cmd) = rx.recv().await {
            match cmd {
                Cmd::Connect { tx, reply } => {
                    let id = uuid::Uuid::new_v4().to_string();
                    let c = Client { tx, session: None, draft: None, workspace: None, project: None, model: None, effort: None, shown: None, head: None };
                    self.clients.insert(id.clone(), c);
                    self.post(&id, json!({"type":"hello","clientId":id,"build":crate::server::build_id()}));
                    self.post(&id, json!({"type":"mediaBase","base":"/api/file?f="}));
                    self.post(&id, json!({"type":"quick","items":self.cfg.quick}));
                    if !self.cli_drifts.is_empty() { self.post(&id, json!({"type":"cliUpdates","drifts":self.cli_drifts})); }
                    let _ = reply.send(id);
                }
                Cmd::Running { reply } => { let _ = reply.send(self.active.len() + self.out_of_turn.len() + self.compacting.len()); }
                // Không deny permission ở đây: iPhone cắt ống SSE mỗi lần khoá màn hình, deny ngay là mất
                // thẻ người dùng sắp bấm. CLI vẫn không treo — PermTimeout / hết lượt / Shutdown luôn trả lời,
                // mở lại chat thì replay_perms đưa thẻ về.
                Cmd::Disconnect { id } => { self.clients.remove(&id); }
                Cmd::Msg { client, body, reply } => {
                    if !self.clients.contains_key(&client) { let _ = reply.send(false); continue; }
                    let _ = reply.send(true);
                    if self.duplicate(&body) { continue; }
                    if let Err(e) = self.handle(&client, body) { self.post(&client, json!({"type":"error","message":e})); }
                }
                Cmd::Sessions { limit, per_project, reply } => { let _ = reply.send(self.session_list(limit, per_project)); }
                Cmd::Ports { reply } => {
                    let (projects, pins) = (self.store.workspaces.projects.clone(), self.pins.clone());
                    tokio::task::spawn_blocking(move || { let _ = reply.send(json!({"groups":crate::ports::group(&crate::ports::scan(), &projects, &pins)})); });
                }
                Cmd::Agents { reply } => {
                    let list = self.cfg.agents.clone();
                    tokio::task::spawn_blocking(move || { let _ = reply.send(json!({"agents":crate::agents::statuses(&list)})); });
                }
                Cmd::Vpn { reply } => { let list = self.cfg.vpn.clone(); tokio::task::spawn_blocking(move || { let _ = reply.send(json!({"vpn":crate::vpn::statuses(&list)})); }); }
                Cmd::Sql { req, reply } => match req {
                    None => { let _ = reply.send(crate::sql::info(&self.cfg.sql)); }
                    Some((env, q)) => { let c = self.cfg.sql.clone(); tokio::spawn(async move { let _ = reply.send(crate::sql::run(&c, &env, &q).await); }); }
                },
                Cmd::Totp { reply } => { let _ = reply.send(json!({"entries":crate::totp::view(&self.totp, (now_ms() / 1000.0) as u64)})); }
                Cmd::Quota { refresh, reply } => {
                    let accounts = self.quota_accounts();
                    if let Some(force) = refresh { for a in &accounts { if self.quota.begin(&a.id, force) {
                        let (tx, id, source) = (self.tx.clone(), a.id.clone(), a.source.clone());
                        tokio::spawn(async move { let result = crate::quota::probe(source).await; let _ = tx.send(Cmd::QuotaDone { id, result }); });
                    } } }
                    let _ = reply.send(self.quota.view(&accounts));
                }
                Cmd::QuotaDone { id, result } => {
                    self.quota.done(&id, result);
                    let v = json!({"type":"quotaChanged","quota":self.quota.view(&self.quota_accounts())}); for id in self.clients.keys() { self.post(id, v.clone()); }
                }
                Cmd::Focus(f) => self.focused = Some(f),
                Cmd::Stats { reply } => {
                    let bytes: usize = self.buffers.m.values().map(|v| v.iter().map(|e| serde_json::to_vec(e).map(|b| b.len()).unwrap_or(0)).sum::<usize>()).sum();
                    let _ = reply.send(json!({"clients":self.clients.len(),"buffers":self.buffers.m.len(),"events":self.buffers.m.values().map(|v| v.len()).sum::<usize>(),"eventBytes":bytes,
                        "loading":self.loading.len(),"perms":self.perms.len(),"queues":self.queues.len(),"git":self.git.len(),"aliases":self.aliases.len(),"procs":self.procs.len(),"cturns":self.cturns.len(),"sessions":self.store.all().len()}));
                }
                Cmd::CliDrifts(d) => { if d != self.cli_drifts { self.cli_drifts = d; for id in self.clients.keys() { self.post(id, json!({"type":"cliUpdates","drifts":self.cli_drifts})); } } }
                Cmd::DropClients { except } => {
                    let gone: Vec<String> = self.clients.keys().filter(|k| **k != except).cloned().collect();
                    for id in gone { self.clients.remove(&id); }
                }
                Cmd::AgentThreads { name, limit, offset, reply } => {
                    let (spec, names) = (self.cfg.agents.iter().find(|a| a.name == name).cloned(), self.cfg.agent_names.clone());
                    let cwd = spec.as_ref().map(|a| a.cwd.clone()).unwrap_or_default();
                    let job = tokio::task::spawn_blocking(move || spec.map(|a| crate::agents::threads(&a, limit, offset)).unwrap_or_default());
                    // `read_dir` trong ~/Documents chạy NGAY trong process này: TCC giữ syscall tới khi có người bấm
                    // hộp thoại quyền, không kill được ⇒ chỉ có thể thôi chờ và nói lý do.
                    tokio::spawn(async move {
                        let v = match tokio::time::timeout(std::time::Duration::from_secs(10), job).await {
                            Ok(Ok(t)) => json!({"threads":t,"names":names}),
                            _ => json!({"threads":[],"names":names,"error":crate::agents::blocked_hint(&cwd)}),
                        };
                        let _ = reply.send(v);
                    });
                }
                Cmd::Post { client, msg } => self.post(&client, msg),
                Cmd::Choices { client, kind, reply } => { let _ = reply.send(self.choices(&client, &kind)); }
                Cmd::Proc(m) => self.on_proc(m),
                Cmd::Codex(m) => self.on_codex(m),
                Cmd::Loaded { key, result } => self.on_loaded(key, result),
                Cmd::Labeled { key, note } => self.on_labeled(key, note),
                Cmd::History(found) => { self.scanning = false; if self.store.reconcile(found) > 0 { self.sessions_changed(); } }
                Cmd::PermTimeout { id } => {
                    if let Some(p) = self.perms.get(&id) { let (pr, sid) = (p.provider.clone(), p.sid.clone()); self.close_card(&pr, &sid, &id, "expired"); }
                    self.settle(&id, false, None, true, None);
                }
                Cmd::Git { root, status } => self.on_git(root, status),
                Cmd::Tick => self.tick(),
                Cmd::Shutdown { reply } => {
                    self.quitting = true;
                    for id in self.perms.keys().cloned().collect::<Vec<_>>() { self.settle(&id, false, None, false, None); }
                    self.save_queues();
                    for p in self.procs.values() { p.close(); }
                    for t in self.cturns.values() { if let Some(pid) = t.pid { tokio::spawn(crate::claude::process::kill_tree(pid)); } }
                    self.warm_codex.clear();
                    self.store.flush_all(); self.quota.save();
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
    fn is_busy(&self, provider: &str, sid: &str) -> bool { let k = skey(provider, sid); self.active.contains(&k) || self.out_of_turn.contains(&k) || self.compacting.contains(&k) }
    fn defaults(&self, provider: &str) -> (Option<String>, Option<String>) {
        let (m, e) = match self.cfg.codex_for(provider) { Some(c) => (&c.model, &c.effort), None => (&self.cfg.claude.model, &self.cfg.claude.effort) };
        (Some(m.clone()).filter(|x| !x.is_empty()), Some(e.clone()).filter(|x| !x.is_empty()))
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
    /// Acc chạy lượt: codex theo provider (mỗi provider một CODEX_HOME), claude theo file acc phụ — cùng luật wrapper dùng lúc spawn.
    fn account_of(&self, provider: &str, cwd: &str) -> String {
        if codex::is_codex(provider) { return provider.into(); }
        let f = &self.cfg.claude.alt_account_file;
        if !f.is_empty() && account::alt_root_for(f, cwd).is_some() { "claude-alt".into() } else { "claude".into() }
    }
    fn account_name(&self, acct: &str) -> String {
        let c = &self.cfg.claude;
        match acct { "claude-alt" => format!("Claude {}", c.alt_account_name), "claude" if !c.alt_account_file.is_empty() => format!("Claude {}", c.default_account_name), a => codex::label(a).to_string() }
    }
    fn quota_accounts(&self) -> Vec<crate::quota::Account> {
        use crate::quota::{Account, Source};
        let (c, home) = (&self.cfg.claude, crate::config::home()); let mut out = vec![];
        let mut add = |id: &str, source| out.push(Account { id: id.into(), name: self.account_name(id), source });
        // Wrapper chọn acc theo cwd ⇒ hỏi acc nào thì phải đứng ở thư mục của acc đó.
        if self.account_of("claude", &home.to_string_lossy()) == "claude" { add("claude", Source::Claude { exe: c.executable.clone(), cwd: home }); }
        if !c.alt_account_file.is_empty() && let Some(cwd) = account::read_alt_roots(&c.alt_account_file).into_iter().find(|r| r.is_dir()) { add("claude-alt", Source::Claude { exe: c.executable.clone(), cwd }); }
        for (id, x) in [("codex", &self.cfg.codex), ("codex-biz", &self.cfg.codex_biz)] { if x.home_dir().is_dir() { add(id, Source::Codex(Box::new(x.clone()))); } }
        out.extend(self.cfg.quota.iter().filter(|q| !q.command.is_empty()).map(|q| Account { id: format!("cmd:{}", q.name), name: q.name.clone(), source: Source::Command(q.command.clone()) }));
        out
    }
    /// Lần đầu có trang Quota: lấy số từ chat gần nhất của mỗi acc. Sau đó ghi theo từng event — suy từ session thì
    /// project vừa đổi acc sẽ kéo số của acc cũ sang.
    fn seed_quota(&mut self) {
        let want = ["claude", "claude-alt", "codex", "codex-biz"]; if want.iter().all(|a| self.quota.has(a)) { return; }
        let mut seen: Vec<(f64, String, String, Value)> = self.store.all().iter().filter_map(|s| { let u = s.usage.as_ref()?; let at = crate::quota::observed_at(u); (at > 0.0).then(|| (at, s.provider.clone(), s.cwd.clone(), u.clone())) }).collect();
        seen.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, p, cwd, u) in seen { let a = self.account_of(&p, &cwd); if !self.quota.has(&a) { self.quota.observe(&a, &u); if want.iter().all(|a| self.quota.has(a)) { break; } } }
    }
    fn observe_quota(&mut self, provider: &str, key: &str, usage: &Value) {
        if crate::quota::observed_at(usage) <= 0.0 { return; }
        let Some(cwd) = self.store.get(provider, key).map(|s| s.cwd.clone()) else { return };
        let a = self.account_of(provider, &cwd); self.quota.observe(&a, usage);
    }
    fn running_on(&self, acct: &str) -> usize {
        self.active.iter().filter(|k| k.split_once('\u{0}').and_then(|(p, sid)| self.store.get(p, sid)).map(|s| self.account_of(&s.provider, &s.cwd) == acct).unwrap_or(false)).count()
    }
    fn has_room(&self, provider: &str, cwd: &str) -> bool { self.running_on(&self.account_of(provider, cwd)) < self.cfg.max_concurrent_turns.max(1) }
    fn full_msg(&self, provider: &str, cwd: &str) -> String {
        format!("{} already has {} turns running — this one starts automatically when one finishes.", self.account_name(&self.account_of(provider, cwd)), self.cfg.max_concurrent_turns.max(1))
    }
    /// Cho đường không xếp hàng (/compact): báo đầy, không hứa tự chạy.
    fn full_err(&self, provider: &str, cwd: &str) -> String {
        format!("{} already has {} turns running — try again when one finishes.", self.account_name(&self.account_of(provider, cwd)), self.cfg.max_concurrent_turns.max(1))
    }
    fn wait_resume(&mut self, key: &str) { if !self.waiting.iter().any(|w| matches!(w, Waiting::Resume(k) if k == key)) { self.waiting.push_back(Waiting::Resume(key.into())); } }
    /// Tin đợi slot của ĐÚNG draft client đang đứng (cùng project + provider); draft khác của cùng client không tính.
    fn waiting_new(&self, client: &str) -> Option<usize> {
        let cur = self.clients.get(client).filter(|c| c.session.is_none()).and_then(|c| c.draft.as_ref())?;
        self.waiting.iter().position(|w| matches!(w, Waiting::New { client: c, draft, .. } if c == client && draft.project.id == cur.project.id && draft.provider == cur.provider))
    }
    /// Một lượt vừa xong (hoặc vừa bỏ hàng): chạy những lượt đang đợi mà acc của chúng đã có slot, theo thứ tự đến.
    fn drain_waiting(&mut self) {
        if self.quitting { return; }
        let mut i = 0;
        while i < self.waiting.len() {
            let room = match &self.waiting[i] {
                Waiting::Resume(k) => k.split_once('\u{0}').and_then(|(p, sid)| self.store.get(p, sid)).map(|s| self.has_room(&s.provider, &s.cwd)).unwrap_or(true),
                Waiting::New { draft, .. } => self.has_room(&draft.provider, &draft.project.root_path),
            };
            if !room { i += 1; continue; }
            match self.waiting.remove(i).unwrap() {
                Waiting::Resume(k) => self.flush_queue(&k),
                Waiting::New { client, draft, model, effort, item } => self.start_waiting(&client, draft, model, effort, item),
            }
        }
    }
    fn start_waiting(&mut self, client: &str, d: Draft, model: Option<String>, effort: Option<String>, item: Queued) {
        let same = |c: &Client| c.session.is_none() && c.draft.as_ref().is_some_and(|x| x.project.id == d.project.id && x.provider == d.provider);
        match self.start_new(&d, model, effort, item.text.clone(), item.images.clone()) {
            Ok(s) => {
                // Tab vẫn đứng ở draft đó ⇒ chuyển nó sang chat vừa chạy, kéo theo tin gõ thêm trong lúc chờ.
                if self.clients.get(client).is_some_and(same) {
                    let qk = format!("draft:{client}");
                    if let Some(q) = self.queues.remove(&qk) { if !q.is_empty() { self.queues.insert(s.key(), q); } }
                    let c = self.clients.get_mut(client).unwrap(); c.session = Some(s); c.draft = None;
                    self.send_selected(client, false);
                }
            }
            Err(e) => { if self.clients.contains_key(client) { self.post(client, json!({"type":"error","message":format!("Could not start the waiting message: {e}\n{}", item.text)})); } }
        }
    }
    fn queue_key(&self, client: &str) -> String {
        match self.clients.get(client).and_then(|c| c.session.as_ref()) { Some(s) => s.key(), None => format!("draft:{client}") }
    }
    fn post_queue(&self, client: &str) {
        let k = self.queue_key(client);
        let mut q = self.queues.get(&k).cloned().unwrap_or_default();
        let c = self.clients.get(client);
        let mut waiting = None;
        if let Some(Waiting::New { draft, item, .. }) = self.waiting_new(client).map(|i| &self.waiting[i]) {
            q.insert(0, item.clone()); waiting = Some(self.full_msg(&draft.provider, &draft.project.root_path));
        } else if self.waiting.iter().any(|w| matches!(w, Waiting::Resume(x) if *x == k)) && let Some(s) = c.and_then(|c| c.session.as_ref()) {
            waiting = Some(self.full_msg(&s.provider, &s.cwd));
        }
        self.post(client, json!({"type":"queue","waiting":waiting,"items":q.iter().map(|x| json!({"text":x.text,"images":x.images.len()})).collect::<Vec<_>>()}));
    }
    fn post_queue_for(&self, key: &str) {
        for (id, c) in &self.clients { if c.session.as_ref().map(|s| s.key()) .as_deref() == Some(key) { self.post_queue(id); } }
    }
    fn post_options(&mut self, client: &str) {
        let provider = self.provider_of(client);
        let sid = self.clients.get(client).and_then(|c| c.session.as_ref().map(|s| s.native_session_id.clone()));
        let slash = provider == "claude" && !self.slash(sid.as_deref()).is_empty();
        let Some(c) = self.clients.get(client) else { return };
        self.post(client, json!({"type":"optionsChanged","model":c.model,"effort":c.effort,"provider":provider,"slash":slash}));
    }

    /// Drawer/sheet đang mở tự nạp lại; chat.js không biết message này (bridge nuốt).
    fn sessions_changed(&self) { for id in self.clients.keys() { self.post(id, json!({"type":"sessionsChanged"})); } }
    fn provider_of(&self, client: &str) -> String {
        let Some(c) = self.clients.get(client) else { return "claude".into() };
        c.draft.as_ref().map(|d| d.provider.clone()).or(c.session.as_ref().map(|s| s.provider.clone())).unwrap_or("claude".into())
    }
    fn emit(&mut self, provider: &str, sid: &str, event: Value) {
        if event["type"] != "thinking" { self.buffers.append(&skey(provider, sid), event.clone()); }
        let msg = json!({"type":"event","sessionId":sid,"event":for_web(&event)}).to_string();
        for v in self.viewers(provider, sid) { if let Some(c) = self.clients.get(&v) { let _ = c.tx.send(msg.clone()); } }
    }
    /// Ghi session + báo mọi tab đang xem. Lượt xong thì đóng permission còn treo và xả hàng chờ.
    fn set_session(&mut self, s: Session) {
        // Đổi trạng thái thì drawer đang mở phải chuyển dòng giữa Running/Recent.
        let was = self.store.get(&s.provider, &s.native_session_id).map(|o| o.status.clone());
        let moved = was.as_deref() != Some(s.status.as_str());
        if was.as_deref() == Some("running") && (s.status == "done" || s.status == "failed") { self.notify(&s, if s.status == "done" { "finished" } else { "failed" }); }
        self.store.upsert(s.clone());
        if moved {
            // Người dùng vừa nhắn tiếp (hoặc bấm dừng) ⇒ câu hỏi cũ hết đợi. Xong lượt thì 2 s nữa đặt lại tên:
            // CLI ghi nốt transcript, và hàng chờ có thể mở ngay lượt kế.
            self.store.expire_note(&s.provider, &s.native_session_id);
            if s.status == "done" || s.status == "failed" { self.label_due.insert(s.key(), now_ms() + 2000.0); } else { self.label_due.remove(&s.key()); }
            self.sessions_changed();
        }
        // `s` là bản chụp của người gọi, còn mang note cũ.
        let s = self.store.get(&s.provider, &s.native_session_id).cloned().unwrap_or(s);
        for v in self.viewers(&s.provider, &s.native_session_id) {
            if let Some(c) = self.clients.get_mut(&v) { c.session = Some(s.clone()); }
            self.post(&v, json!({"type":"sessionUpdated","session":s}));
        }
        if s.status != "running" { self.close_perms(&s.provider, &s.native_session_id, "the turn ended"); self.flush_queue(&s.key()); self.drain_waiting(); }
    }

    // ---------- tên + tình trạng (label.rs) ----------
    fn drain_labels(&mut self) {
        let model = self.cfg.claude.label_model.trim().to_string();
        if model.is_empty() || self.quitting { return; }
        let now = now_ms();
        let mut due: Vec<(String, f64)> = self.label_due.iter().filter(|(k, t)| **t <= now && !self.labeling.contains(*k)).map(|(k, t)| (k.clone(), *t)).collect();
        due.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (k, _) in due {
            if self.labeling.len() >= LABEL_SLOTS { return; }
            self.label_due.remove(&k);
            let Some((provider, id)) = k.split_once('\u{0}').map(|(p, i)| (p.to_string(), i.to_string())) else { continue };
            // Lượt mới đang chạy: lúc nó xong sẽ tự hẹn lại.
            if provider != "claude" || self.is_busy(&provider, &id) { continue; }
            let Some(s) = self.store.get(&provider, &id) else { continue };
            if self.cfg.claude.label_skip.iter().any(|r| account::is_under(&s.cwd, &crate::config::expand_home(r).to_string_lossy())) { continue; }
            let old = s.extra.get("note").and_then(|n| n["name"].as_str()).unwrap_or("").to_string();
            let (exe, cwd, scan, tx, model) = (self.cfg.claude.executable.clone(), s.cwd.clone(), self.scan.clone(), self.tx.clone(), model.clone());
            self.labeling.insert(k.clone());
            tokio::spawn(async move {
                let text = { let _slot = LOADS.acquire().await;
                    tokio::task::spawn_blocking(move || history::find_transcript(&id, &scan).and_then(|f| history::load_transcript(&f).ok()).and_then(|v| crate::claude::label::digest(&v))).await.ok().flatten() };
                let note = match text { Some(t) => crate::claude::label::run(&exe, &model, &cwd, &old, &t).await, None => None };
                let _ = tx.send(Cmd::Labeled { key: k, note });
            });
        }
    }
    fn on_labeled(&mut self, key: String, note: Option<Value>) {
        self.labeling.remove(&key);
        let (Some(mut note), Some((provider, id))) = (note, key.split_once('\u{0}')) else { return };
        // Đã có lượt mới trong lúc đặt tên ⇒ câu hỏi vừa đọc được là chuyện cũ; tên thì vẫn dùng.
        if self.is_busy(provider, id) || self.label_due.contains_key(&key) { note["need"] = json!(false); if let Some(o) = note.as_object_mut() { for k in ["done", "left", "reply"] { o.remove(k); } } }
        if !self.store.set_note(provider, id, note) { return; }
        self.sessions_changed();
        let Some(s) = self.store.get(provider, id).cloned() else { return };
        for v in self.viewers(provider, id) { if let Some(c) = self.clients.get_mut(&v) { c.session = Some(s.clone()); } self.post(&v, json!({"type":"sessionUpdated","session":s})); }
    }

    // ---------- lượt ----------
    fn start_turn(&mut self, client: &str, text: String, images: Vec<String>) -> Result<Session, String> {
        let c = self.clients.get(client).ok_or("client gone")?;
        let d = c.draft.clone().ok_or("Pick a session or a project first.")?;
        let (model, effort) = (c.model.clone(), c.effort.clone());
        self.start_new(&d, model, effort, text, images)
    }
    fn start_new(&mut self, d: &Draft, model: Option<String>, effort: Option<String>, text: String, images: Vec<String>) -> Result<Session, String> {
        if !self.has_room(&d.provider, &d.project.root_path) { return Err(self.full_err(&d.provider, &d.project.root_path)); }
        if codex::is_codex(&d.provider) {
            // Codex tự cấp id và chỉ báo giữa stream: giữ chỗ bằng `pending:`, `thread.started` sẽ rekey.
            let id = format!("pending:{}", uuid::Uuid::new_v4());
            let now = now_ms();
            let session = Session { provider: d.provider.clone(), native_session_id: id.clone(), workspace_id: d.workspace.id.clone(), project_id: d.project.id.clone(), cwd: d.project.root_path.clone(),
                title: history::truncate_title(&text).replace("Untitled chat", &format!("{} chat", d.provider)), status: "running".into(), created_at: now, updated_at: now, usage: None, model: model.clone(), effort: effort.clone(), extra: Map::new() };
            self.spawn_codex(&session, &text, &images, None, model, effort)?;
            self.store.upsert(session.clone()); self.sessions_changed();
            self.active.insert(session.key());
            let mut ev = json!({"type":"user_message","text":text,"timestamp":num(now)}); if !images.is_empty() { ev["images"] = json!(images); }
            self.emit(&session.provider, &id, ev);
            return Ok(session);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let mut proc = ClaudeProc::spawn(&self.cfg.claude, &id, &d.project.root_path, false, model.clone(), effort.clone(), self.proc_tx.clone())
            .map_err(|e| format!("Could not start {}: {e}", self.cfg.claude.executable))?;
        let now = now_ms();
        let session = Session { provider: "claude".into(), native_session_id: id.clone(), workspace_id: d.workspace.id.clone(), project_id: d.project.id.clone(), cwd: d.project.root_path.clone(),
            title: history::truncate_title(&text).replace("Untitled chat", "claude chat"), status: "running".into(), created_at: now, updated_at: now, usage: None, model, effort, extra: Map::new() };
        self.store.upsert(session.clone()); self.sessions_changed();
        self.active.insert(session.key());
        let mut ev = json!({"type":"user_message","text":text,"timestamp":num(now)}); if !images.is_empty() { ev["images"] = json!(images); }
        if !proc.send(&with_images(&text, &images)) { self.active.remove(&session.key()); proc.close(); return Err("Claude session is not accepting input".into()); }
        self.procs.insert(id.clone(), proc);
        self.emit("claude", &id, ev);
        Ok(session)
    }
    fn resume_turn(&mut self, session: &Session, text: &str, images: &[String], model: Option<String>, effort: Option<String>) -> Result<Session, String> {
        if self.is_busy(&session.provider, &session.native_session_id) { return Err("That session is already running a turn".into()); }
        if !self.has_room(&session.provider, &session.cwd) { return Err(self.full_err(&session.provider, &session.cwd)); }
        let id = session.native_session_id.clone();
        if codex::is_codex(&session.provider) {
            // Lượt đầu chết trước `thread.started`: không có thread nào để resume.
            if id.starts_with("pending:") { return Err("This Codex chat never received a session id — start a new chat.".into()); }
            self.spawn_codex(session, text, images, Some(id.clone()), model.clone(), effort.clone())?;
            let next = Session { model, effort, status: "running".into(), updated_at: now_ms(), ..session.clone() };
            self.active.insert(next.key());
            self.set_session(next.clone());
            let mut ev = json!({"type":"user_message","text":text,"timestamp":num(now_ms())}); if !images.is_empty() { ev["images"] = json!(images); }
            self.emit(&next.provider, &id, ev);
            return Ok(next);
        }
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
        if self.quitting { return; }
        let Some(q) = self.queues.get_mut(key) else { return };
        if q.is_empty() { return; }
        let Some((provider, sid)) = key.split_once('\u{0}') else { return };
        if self.is_busy(provider, sid) { return; }
        let Some(s) = self.store.get(provider, sid).cloned() else { return };
        if !self.has_room(provider, &s.cwd) { self.wait_resume(key); self.post_queue_for(key); return; }
        let next = self.queues.get_mut(key).unwrap().remove(0);
        self.post_queue_for(key);
        if let Err(e) = self.resume_turn(&s, &next.text, &next.images, s.model.clone(), s.effort.clone()) {
            self.queues.entry(key.into()).or_default().insert(0, next); self.post_queue_for(key);
            for v in self.viewers(provider, sid) { self.post(&v, json!({"type":"error","message":e})); }
        }
    }

    /// Hàng chờ chỉ ở RAM: restart/crash là mất chữ đã gõ. Ghi ra queues.json khi đổi (gọi mỗi tick, so chuỗi);
    /// bản lần trước chưa báo vẫn được giữ trong file tới khi session đó được mở.
    fn save_queues(&mut self) {
        let mut all: std::collections::BTreeMap<String, Vec<&Queued>> = Default::default();
        for (k, q) in self.stale_queues.iter().chain(self.queues.iter().filter(|(k, _)| !k.starts_with("draft:"))) { if !q.is_empty() { all.entry(k.clone()).or_default().extend(q.iter()); } }
        // Chat mới đang đợi slot chưa có session: ghi theo project + provider, mở lại draft đó thì báo (new_draft).
        for w in &self.waiting { if let Waiting::New { draft, item, .. } = w { all.entry(new_key(&draft.project.id, &draft.provider)).or_default().push(item); } }
        let body = serde_json::to_string(&all).unwrap_or_default();
        if body == self.queues_saved { return; }
        let f = self.data.join("devhub").join("queues.json");
        let r = if all.is_empty() { std::fs::remove_file(&f).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) } else { crate::store::write_atomic(&f, body.as_bytes()) };
        match r { Ok(()) => self.queues_saved = body, Err(e) => eprintln!("devhub: ghi queues.json lỗi: {e}") }
    }
    /// Như extension: in lại thành cảnh báo, KHÔNG tự xếp lại — hàng chờ của lần chạy cũ tự bắn là lượt không ai yêu cầu.
    fn report_stale_queue(&mut self, s: &Session) {
        let Some(q) = self.stale_queues.remove(&s.key()) else { return };
        for x in q {
            let imgs = if x.images.is_empty() { String::new() } else { format!(" (+{} image{})", x.images.len(), if x.images.len() == 1 { "" } else { "s" }) };
            self.emit(&s.provider, &s.native_session_id, json!({"type":"warning","message":format!("Queued before Dev Hub restarted and never sent{imgs}:\n{}", x.text),"timestamp":num(now_ms())}));
        }
    }

    fn spawn_codex(&mut self, s: &Session, text: &str, images: &[String], resume: Option<String>, model: Option<String>, effort: Option<String>) -> Result<(), String> {
        let cfg = self.cfg.codex_for(&s.provider).ok_or("unknown provider")?.clone();
        let turn = self.next_turn; self.next_turn += 1;
        let warm = self.warm_codex.remove(&s.key()).and_then(|mut server| {
            (server.options_match(&model, &effort) && server.alive()).then_some(server)
        });
        let server = match warm {
            Some(server) => server,
            None => Box::new(codex::server::Server::open(&cfg, &s.cwd)
                .map_err(|e| format!("Could not start {}: {e}", cfg.executable))?),
        };
        let pid = codex::server::start(server, cfg, s.cwd.clone(), turn, resume, text, images, model, effort,
            self.cfg.max_history_files, self.cscan.clone(), self.codex_tx.clone());
        self.cturns.insert(turn, CTurn { provider: s.provider.clone(), sid: s.native_session_id.clone(), pid, compact: false, cancelled: false });
        Ok(())
    }
    fn compact_codex(&mut self, s: &Session) -> Result<(), String> {
        if s.native_session_id.starts_with("pending:") { return Err("Nothing to compact yet — send a message first.".into()); }
        self.warm_codex.remove(&s.key());
        let cfg = self.cfg.codex_for(&s.provider).ok_or("unknown provider")?.clone();
        let turn = self.next_turn; self.next_turn += 1;
        // `thread/resume` không trả usage ⇒ mức trước khi nén lấy từ usage Dev Hub đang giữ.
        let before = s.usage.as_ref().and_then(|u| u["contextUsedTokens"].as_f64());
        let pid = codex::turn::spawn_compact(&cfg, turn, s.native_session_id.clone(), &s.cwd, before, self.codex_tx.clone()).map_err(|e| format!("Could not start {}: {e}", cfg.executable))?;
        self.cturns.insert(turn, CTurn { provider: s.provider.clone(), sid: s.native_session_id.clone(), pid, compact: true, cancelled: false });
        self.compacting.insert(s.key());
        Ok(())
    }
    fn rekey(&mut self, provider: &str, old: &str, new: &str) {
        let (ok, nk) = (skey(provider, old), skey(provider, new));
        let Some(mut s) = self.store.get(provider, old).cloned() else { return };
        self.store.remove(provider, old);
        s.native_session_id = new.into(); s.updated_at = now_ms();
        self.store.upsert(s.clone());
        if let Some(b) = self.buffers.m.remove(&ok) { self.buffers.set(&nk, b); }
        for set in [&mut self.active, &mut self.out_of_turn, &mut self.saw_error, &mut self.cancelled, &mut self.compacting] { if set.remove(&ok) { set.insert(nk.clone()); } }
        if let Some(q) = self.queues.remove(&ok) { self.queues.insert(nk.clone(), q); }
        for t in self.cturns.values_mut() { if t.provider == provider && t.sid == old { t.sid = new.into(); } }
        self.aliases.insert(ok.clone(), new.into());
        for v in self.clients.values_mut() { if v.session.as_ref().map(|x| x.key() == ok).unwrap_or(false) { v.session = Some(s.clone()); if let Some((k, _)) = v.shown.as_mut() { *k = nk.clone(); } } }
        for v in self.viewers(provider, new) { self.post(&v, json!({"type":"sessionUpdated","session":s})); }
    }
    fn on_codex(&mut self, m: CodexMsg) {
        match m {
            CodexMsg::Thread { turn, id } => {
                let Some(t) = self.cturns.get(&turn) else { return };
                if t.sid != id && t.sid.starts_with("pending:") { let (p, old) = (t.provider.clone(), t.sid.clone()); self.rekey(&p, &old, &id); }
            }
            CodexMsg::Event { turn, event } => {
                let Some(t) = self.cturns.get(&turn) else { return };
                let (p, sid, cancelled) = (t.provider.clone(), t.sid.clone(), t.cancelled);
                let ty = event["type"].as_str().unwrap_or("").to_string();
                // Bấm dừng = kill ⇒ "exited by signal" là hệ quả, không phải lỗi để báo.
                if cancelled && ty == "error" { return; }
                if ty == "usage" { self.observe_quota(&p, &sid, &event["usage"]); }
                if ty == "usage" && let Some(mut s) = self.store.get(&p, &sid).cloned() {
                    let usage = &event["usage"];
                    s.usage = Some(if event["cumulative"] == true {
                        let mut totals = s.usage.take().unwrap_or_else(|| json!({}));
                        if let Some(fields) = usage.as_object() {
                            for (key, value) in fields { totals[key] = value.clone(); }
                        }
                        totals
                    } else { merge_usage(s.usage.as_ref(), usage) });
                    s.updated_at = now_ms();
                    self.store.upsert_lazy(s.clone());
                    for v in self.viewers(&p, &sid) {
                        if let Some(c) = self.clients.get_mut(&v) { c.session = Some(s.clone()); }
                        self.post(&v, json!({"type":"sessionUpdated","session":s}));
                    }
                }
                if ty == "error" { self.saw_error.insert(skey(&p, &sid)); }
                self.emit(&p, &sid, event);
            }
            CodexMsg::Done { turn, warm } => {
                let Some(t) = self.cturns.remove(&turn) else { return };
                let k = skey(&t.provider, &t.sid);
                if let Some(server) = warm.filter(|_| !t.cancelled) {
                    self.warm_codex.insert(k.clone(), server);
                    if self.warm_codex.len() > self.cfg.max_concurrent_turns.max(1) {
                        let oldest = self.warm_codex.iter().min_by_key(|(_, s)| s.last_used).map(|(k, _)| k.clone());
                        if let Some(key) = oldest { self.warm_codex.remove(&key); }
                    }
                }
                if t.compact { self.compacting.remove(&k); self.saw_error.remove(&k); self.flush_queue(&k); return; }
                self.active.remove(&k);
                let status = if self.cancelled.remove(&k) || t.cancelled { "cancelled" } else if self.saw_error.contains(&k) { "failed" } else { "done" };
                self.saw_error.remove(&k);
                if let Some(mut s) = self.store.get(&t.provider, &t.sid).cloned() { s.status = status.into(); s.updated_at = now_ms(); self.set_session(s); }
            }
        }
    }

    fn on_proc(&mut self, m: ProcMsg) {
        match m {
            ProcMsg::Event { key, event, in_turn } => {
                let k = skey("claude", &key); let t = event["type"].as_str().unwrap_or("").to_string();
                if t == "usage" { self.observe_quota("claude", &key, &event["usage"]); }
                if in_turn && self.active.contains(&k) {
                    if t == "usage" { if let Some(mut s) = self.store.get("claude", &key).cloned() { s.usage = Some(merge_usage(s.usage.as_ref(), &event["usage"])); s.updated_at = now_ms(); self.store.upsert_lazy(s.clone()); for v in self.viewers("claude", &key) { if let Some(c) = self.clients.get_mut(&v) { c.session = Some(s.clone()); } } } }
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
        if codex::is_codex(&s.provider) {
            self.warm_codex.remove(&k);
            let mut hit = false;
            for t in self.cturns.values_mut().filter(|t| t.provider == s.provider && t.sid == s.native_session_id) { t.cancelled = true; hit = true; if let Some(pid) = t.pid { tokio::spawn(crate::claude::process::kill_tree(pid)); } }
            if hit && self.active.contains(&k) { self.cancelled.insert(k); let mut n = s.clone(); n.status = "cancelled".into(); n.updated_at = now_ms(); self.set_session(n); }
            return;
        }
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
        if let Some(s) = self.store.get(provider, sid).cloned() { let what = format!("needs approval: {}", req["displayName"].as_str().or(req["toolName"].as_str()).unwrap_or("a tool")); self.notify(&s, &what); }
    }
    /// Chỉ báo cái mắt chưa thấy: `background` bỏ qua khi cửa sổ đang focus VÀ có client đang xem session đó.
    fn cli_exes(&self) -> Vec<(&'static str, String)> { vec![("claude", self.cfg.claude.executable.clone()), ("codex", self.cfg.codex.executable.clone())] }
    fn notify(&self, s: &Session, what: &str) {
        if self.cfg.notify == "off" { return; }
        let always = self.cfg.notify == "always";
        let project = self.store.workspaces.projects.iter().find(|p| p.id == s.project_id).map(|p| p.name.clone())
            .unwrap_or_else(|| std::path::Path::new(&s.cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let title = format!("{project} · {} {what}", codex::label(&s.provider));
        let body: String = s.extra.get("name").or(s.extra.get("note").map(|n| &n["name"])).and_then(|n| n.as_str()).unwrap_or(&s.title).chars().take(120).collect();
        // Toast trong trang (như showInformationMessage của extension): mỗi tab tự xét — tab đang xem chính session này thì mắt đã thấy.
        let toast = json!({"type":"toast","title":title,"body":body,"provider":s.provider,"id":s.native_session_id});
        for (id, c) in &self.clients { if always || c.session.as_ref().map(|x| x.key() != s.key()).unwrap_or(true) { self.post(id, toast.clone()); } }
        // Cửa sổ đang focus thì toast đã đủ — thêm banner macOS là báo hai lần. Chưa biết focus (headless) ⇒ thôi như cũ.
        let Some(focused) = self.focused else { return };
        if focused { return; }
        // Chuỗi đi qua argv, không nối vào AppleScript: tiêu đề session là văn bản tuỳ ý.
        if crate::notify::available() {
            let (id, t) = (format!("{}|{}", s.provider, s.native_session_id), title.clone());
            tokio::task::spawn_blocking(move || crate::notify::post(&id, "Dev Hub", &t, &body)); return;
        }
        // Windows: chưa có toast của app (notify.rs) ⇒ chỉ toast trong trang.
        if cfg!(windows) { return; }
        let mut c = crate::sys::command("osascript");
        c.args(["-e", "on run argv", "-e", "display notification (item 2 of argv) with title \"Dev Hub\" subtitle (item 1 of argv)", "-e", "end run", &title, &body]);
        if cfg!(target_os = "macos") { tokio::task::spawn_blocking(move || { let _ = crate::agents::run(c, std::time::Duration::from_secs(5), false); }); }
        else { tokio::task::spawn_blocking(move || { let mut n = crate::sys::command("notify-send"); n.args([&title, &body]); let _ = crate::agents::run(n, std::time::Duration::from_secs(5), false); }); }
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
        } else if expired {
            // Agent đọc "Denied" là người dùng từ chối rồi bỏ việc; hết giờ chỉ là không ai ở máy.
            json!({"behavior":"deny","message":"Dev Hub: the approval request timed out with no answer. The user did not reject it; the command did not run."})
        } else { json!({"behavior":"deny","message":"Denied in Dev Hub"}) };
        if let Some(proc) = self.procs.get(&p.sid) { proc.respond(id, decision); }
    }
    fn close_card(&self, provider: &str, sid: &str, id: &str, note: &str) { for v in self.viewers(provider, sid) { self.post(&v, json!({"type":"permissionClosed","requestId":id,"note":note})); } }
    fn close_perms(&mut self, provider: &str, sid: &str, note: &str) {
        let ids: Vec<String> = self.perms.iter().filter(|(_, p)| p.provider == provider && p.sid == sid).map(|(k, _)| k.clone()).collect();
        for id in ids { self.close_card(provider, sid, &id, note); self.settle(&id, false, None, false, None); }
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
        if let Some(cfg) = self.cfg.codex_for(&s.provider) {
            let (home, max, cscan) = (cfg.home_dir(), self.cfg.max_history_files, self.cscan.clone());
            tokio::spawn(async move {
                let _slot = LOADS.acquire().await;
                let result = tokio::task::spawn_blocking(move || {
                    // Session mới chưa có thread: chưa có rollout nào để đọc, transcript rỗng là đúng.
                    if id.starts_with("pending:") { Ok(vec![]) } else {
                        chistory::find_transcript(&id, &home, max, &cscan).ok_or_else(|| "Codex transcript not found".to_string())
                            .and_then(|f| chistory::load_transcript(&f, &home).map_err(|e| e.to_string())) }
                }).await.unwrap_or_else(|e| Err(e.to_string()));
                let _ = tx.send(Cmd::Loaded { key: k, result });
            });
            return;
        }
        tokio::spawn(async move {
            let _slot = LOADS.acquire().await;
            let result = tokio::task::spawn_blocking(move || history::find_transcript(&id, &scan).ok_or_else(|| "Claude transcript not found".to_string())
                .and_then(|f| history::load_transcript(&f).map_err(|e| e.to_string()))
                .map(|v| v.into_iter().map(|e| history::recover_images(e, &roots)).collect())).await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = tx.send(Cmd::Loaded { key: k, result });
        });
    }
    fn on_loaded(&mut self, key: String, result: Result<Vec<Value>, String>) {
        let waiters = self.loading.remove(&key).unwrap_or_default();
        match result {
            Ok(events) => {
                let live = self.buffers.get(&key).cloned().unwrap_or_default();
                let merged = merge_transcript(events, &live);
                self.restore_codex_usage(&key, &merged);
                self.buffers.set(&key, merged);
            }
            Err(e) => for (c, _) in &waiters { self.post(c, json!({"type":"error","message":format!("Transcript unavailable: {e}")})); },
        }
        for (c, keep) in waiters {
            if self.clients.get(&c).and_then(|x| x.session.as_ref()).map(|s| s.key() == key).unwrap_or(false) { self.send_selected(&c, keep); }
        }
    }
    /// Codex: gauge (context/quota) lấy từ rollout; bộ đếm chỉ ĐIỀN chỗ trống — cộng lại là đếm hai lần lượt cũ.
    fn restore_codex_usage(&mut self, key: &str, events: &[Value]) {
        let Some((provider, sid)) = key.split_once('\u{0}') else { return };
        if !codex::is_codex(provider) { return; }
        let Some(mut s) = self.store.get(provider, sid).cloned() else { return };
        let mut u = s.usage.clone().and_then(|u| u.as_object().cloned()).unwrap_or_default(); let before = u.clone();
        for (k, v) in codex::parser::snapshot(events) { u.insert(k, v); }
        if !self.is_busy(provider, sid) { for (k, v) in codex::parser::history_counters(events) { if u.get(&k).map(|x| x.is_null()).unwrap_or(true) { u.insert(k, v); } } }
        if u == before { return; }
        s.usage = Some(Value::Object(u));
        self.store.upsert(s.clone());
        for v in self.viewers(provider, sid) { if let Some(c) = self.clients.get_mut(&v) { c.session = Some(s.clone()); } }
    }
    fn send_selected(&mut self, client: &str, keep_scroll: bool) {
        let Some(c) = self.clients.get(client) else { return };
        let Some(s) = c.session.clone() else { return };
        let k = s.key();
        let n = match &c.shown { Some((sk, n)) if *sk == k => *n, _ => PAGE };
        // Chỉ chép phần đuôi gửi đi — clone cả buffer (tới 1.500 event) mỗi lần mở tab là phí.
        let (tail, total): (Vec<Value>, usize) = match self.buffers.get(&k) { Some(all) => (fold_started(&all[all.len().saturating_sub(n)..]).iter().map(for_web).collect(), all.len()), None => (vec![], 0) };
        let (ep, dropped) = self.buffers.id(&k);
        let c = self.clients.get_mut(client).unwrap(); c.shown = Some((k, n)); c.head = Some((ep, dropped + total.saturating_sub(n) as u64));
        let mut msg = json!({"type":"sessionSelected","session":s,"events":tail,"workspace":c.workspace,"project":c.project,"older":total.saturating_sub(n)});
        if keep_scroll { msg["keepScroll"] = json!(true); }
        self.post(client, msg);
        self.post_options(client); self.post_queue(client);
        self.post_scm(client);
        self.report_stale_queue(&s);
        self.replay_perms(client);
    }
    /// Chỉ trang cũ hơn liền trước phần client đang có. Gửi lại cả đuôi thì web phải dựng lại toàn bộ DOM (tạo lại
    /// mọi ảnh) mỗi trang — cuộn lên giật. false = không xác định được ranh giới (buffer bị thay/drain) ⇒ gửi cả đuôi như cũ.
    fn send_older(&mut self, client: &str) -> bool {
        let Some(c) = self.clients.get(client) else { return false };
        let (Some(s), Some((ep, head))) = (c.session.clone(), c.head) else { return false };
        let k = s.key();
        let (cur_ep, dropped) = self.buffers.id(&k);
        let Some(all) = self.buffers.get(&k) else { return false };
        if cur_ep != ep || head < dropped || head - dropped > all.len() as u64 { return false; }
        let b = (head - dropped) as usize; let a = b.saturating_sub(PAGE);
        // `*_started` mà completed đã nằm ở phần client có: client đã vẽ dòng completed rồi — gửi started là thêm dòng treo.
        let id = |e: &Value| Some((e["type"].as_str()?.rsplit_once('_')?.0.to_string(), e["callId"].as_str().filter(|x| !x.is_empty())?.to_string()));
        let shown_done: HashSet<(String, String)> = all[b..].iter().filter(|e| e["type"].as_str().map(|t| t.ends_with("_completed")).unwrap_or(false)).filter_map(id).collect();
        let page: Vec<Value> = fold_started(&all[a..b]).iter().filter(|e| !(e["type"].as_str().map(|t| t.ends_with("_started")).unwrap_or(false) && id(e).map(|x| shown_done.contains(&x)).unwrap_or(false))).map(for_web).collect();
        let c = self.clients.get_mut(client).unwrap(); c.head = Some((ep, dropped + a as u64));
        self.post(client, json!({"type":"olderEvents","events":page,"older":a}));
        true
    }
    // ---------- chip git ----------
    fn git_root_of(&self, client: &str) -> Option<String> {
        let p = self.clients.get(client)?.project.as_ref()?;
        Some(p.git_root.clone().filter(|g| !g.is_empty()).unwrap_or_else(|| p.root_path.clone()))
    }
    /// Gửi ngay bản cache (đổi tab không phải chờ git) rồi đọc lại; bản mới khác thì `on_git` đẩy tiếp.
    fn post_scm(&mut self, client: &str) {
        let Some(root) = self.git_root_of(client) else { self.post(client, json!({"type":"scm"})); return };
        let st = self.git.get(&root).and_then(|e| e.status.clone());
        self.post(client, json!({"type":"scm","status":st}));
        self.refresh_git(root);
    }
    fn refresh_git(&mut self, root: String) {
        let e = self.git.entry(root.clone()).or_default(); if e.inflight { return; } e.inflight = true;
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || { let status = crate::git::read(&root); let _ = tx.send(Cmd::Git { root, status }); });
    }
    fn on_git(&mut self, root: String, status: Option<Value>) {
        let e = self.git.entry(root.clone()).or_default(); e.inflight = false; e.at = now_ms();
        if e.status == status { return; }
        e.status = status.clone();
        let viewers: Vec<String> = self.clients.keys().filter(|c| self.git_root_of(c).as_deref() == Some(root.as_str())).cloned().collect();
        for c in viewers { self.post(&c, json!({"type":"scm","status":status})); }
    }
    /// Chỉ đọc root ĐANG có người xem. Có lượt chạy thì 5 s (agent đang sửa file), không thì 30 s.
    fn poll_git(&mut self) {
        let mut roots: HashMap<String, bool> = HashMap::new();
        for (id, c) in &self.clients {
            let Some(r) = self.git_root_of(id) else { continue };
            let hot = c.session.as_ref().map(|s| self.is_busy(&s.provider, &s.native_session_id)).unwrap_or(false);
            *roots.entry(r).or_default() |= hot;
        }
        let now = now_ms();
        self.git.retain(|r, e| e.inflight || roots.contains_key(r));
        for (r, hot) in roots {
            let e = self.git.entry(r.clone()).or_default();
            // Lượt vừa xong: file sửa ở mấy giây cuối không được chờ thêm 30 s mới hiện.
            let ended = e.hot && !hot; e.hot = hot;
            if ended || now - e.at >= if hot { 5_000.0 } else { 30_000.0 } { self.refresh_git(r); }
        }
    }
    fn attachment_roots(&self) -> Vec<String> {
        // Gồm cả thư mục của extension cũ: transcript cũ mang path ảnh dưới đó.
        [attachment_dir(&self.data), crate::config::vscode_storage().join("devhub").join("attachments")].iter().map(|p| format!("{}/", p.display())).collect()
    }

    // ---------- message từ client ----------
    fn default_project(&self) -> Option<(Workspace, Project)> {
        let want = self.cfg.default_project.trim(); if want.is_empty() { return None; }
        let path = crate::config::expand_home(want).to_string_lossy().into_owned();
        let pr = self.store.workspaces.projects.iter().find(|p| p.id == want || p.name == want || history::path_key(&p.root_path) == history::path_key(&path))?.clone();
        Some((self.store.workspace(&pr.workspace_id)?.clone(), pr))
    }
    fn new_draft(&mut self, client: &str, workspace: Workspace, project: Project, provider: String) {
        let (model, effort) = self.defaults(&provider);
        let draft = Draft { workspace: workspace.clone(), project: project.clone(), provider: provider.clone() };
        if let Some(c) = self.clients.get_mut(client) { *c = Client { tx: c.tx.clone(), session: None, draft: Some(draft), workspace: Some(workspace.clone()), project: Some(project.clone()), model, effort, shown: None, head: None }; }
        self.queues.remove(&format!("draft:{client}"));
        self.post(client, json!({"type":"draftSelected","draft":{"workspace":workspace,"project":project,"provider":provider},"events":[]}));
        // Như report_stale_queue: tin chat mới đợi slot lúc app tắt — báo lại, không tự gửi.
        if let Some(q) = self.stale_queues.remove(&new_key(&project.id, &provider)) {
            for x in q { self.post(client, json!({"type":"error","message":format!("Queued before Dev Hub restarted and never sent:\n{}", x.text)})); }
        }
        self.post_options(client); self.post_queue(client); self.post_scm(client);
    }
    fn handle(&mut self, client: &str, m: Value) -> Result<(), String> {
        let ty = m["type"].as_str().unwrap_or("").to_string();
        let id_ok = |v: &Value| v.as_str().filter(|s| !s.is_empty() && s.len() <= 400).map(String::from);
        match ty.as_str() {
            "ready" => {
                let (has_session, has_draft) = self.clients.get(client).map(|c| (c.session.is_some(), c.draft.is_some())).unwrap_or((false, false));
                if has_session { self.push_session(client, false); }
                else if let (false, Some((ws, pr))) = (has_draft, self.default_project()) { self.new_draft(client, ws, pr, "claude".into()); return Ok(()); }
                else { self.post(client, json!({"type":"empty"})); }
                self.post_options(client); self.post_queue(client);
            }
            "openSession" => {
                let (Some(p), Some(id)) = (id_ok(&m["provider"]), id_ok(&m["id"])) else { return Ok(()) };
                let id = self.aliases.get(&skey(&p, &id)).cloned().unwrap_or(id);
                let Some(s) = self.store.get(&p, &id).cloned() else { return Err("That session is gone.".into()) };
                if s.provider != "claude" && !codex::is_codex(&s.provider) { return Err(format!("{} sessions are not available in this app.", s.provider)); }
                let (dm, de) = self.defaults(&s.provider);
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
                if !self.send_older(client) { self.push_session(client, true); }
            }
            "openProject" => {
                let pid = id_ok(&m["projectId"]).unwrap_or_default();
                let pr = self.store.project(&pid).cloned().ok_or("That project is gone.")?;
                let ws = self.store.workspace(&pr.workspace_id).cloned().ok_or("That project is gone.")?;
                let provider = m["provider"].as_str().filter(|p| codex::is_codex(p)).unwrap_or("claude").to_string();
                self.new_draft(client, ws, pr, provider);
            }
            "newTab" | "setProvider" => {
                let provider = if ty == "setProvider" { m["provider"].as_str().unwrap_or("").to_string() } else { self.provider_of(client) };
                if provider != "claude" && !codex::is_codex(&provider) { return Err(format!("Unknown provider: {provider}")); }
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
                let mut i = m["index"].as_u64().unwrap_or(u64::MAX) as usize; let k = self.queue_key(client);
                if let Some(w) = self.waiting_new(client) {
                    if i == 0 {
                        let next = self.queues.get_mut(&k).filter(|q| !q.is_empty()).map(|q| q.remove(0));
                        match (next, &mut self.waiting[w]) { (Some(n), Waiting::New { item, .. }) => *item = n, _ => { self.waiting.remove(w); } }
                        self.post_queue(client); return Ok(());
                    }
                    i -= 1;
                }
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
                if codex::is_codex(&s.provider) { return self.compact_codex(&s); }
                let (model, effort) = (c.model.clone(), c.effort.clone());
                let n = self.resume_turn(&s, "/compact", &[], model, effort)?;
                self.clients.get_mut(client).unwrap().session = Some(n);
            }
            "sendPrompt" => self.send_prompt(client, &m)?,
            "renameSession" => {
                let (Some(p), Some(id)) = (id_ok(&m["provider"]), id_ok(&m["id"])) else { return Ok(()) };
                let name: String = m["name"].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
                let s = self.store.rename(&p, &id, &name).ok_or("That session is gone.")?;
                for v in self.viewers(&p, &id) { if let Some(c) = self.clients.get_mut(&v) { c.session = Some(s.clone()); } self.post(&v, json!({"type":"sessionUpdated","session":s})); }
                self.sessions_changed();
            }
            "clearNeed" => {
                let (Some(p), Some(id)) = (id_ok(&m["provider"]), id_ok(&m["id"])) else { return Ok(()) };
                if self.store.clear_need(&p, &id) { self.sessions_changed(); }
            }
            "stopSession" => {
                let (Some(p), Some(id)) = (id_ok(&m["provider"]), id_ok(&m["id"])) else { return Ok(()) };
                if let Some(s) = self.store.get(&p, &id).cloned() { self.cancel(&s); self.sessions_changed(); }
            }
            "refreshHistory" => { self.scan_history(); }
            "pinPort" => {
                let Some(port) = m["port"].as_u64().filter(|p| *p > 0 && *p < 65536) else { return Ok(()) };
                if m["on"] == true { self.pins.insert(port as u16); } else { self.pins.remove(&(port as u16)); }
                let mut v: Vec<u16> = self.pins.iter().copied().collect(); v.sort();
                let _ = crate::store::write_atomic(&self.data.join("devhub").join("ports.json"), serde_json::to_string(&v).unwrap_or_default().as_bytes());
                self.post(client, json!({"type":"portsChanged"}));
            }
            "vpnUp" | "vpnDown" => {
                let Some(spec) = m["name"].as_str().and_then(|n| self.cfg.vpn.iter().find(|v| v.name == n)).cloned() else { return Err("Unknown VPN.".into()) };
                let otp = m["otp"].as_str().unwrap_or("").to_string();
                if ty == "vpnUp" && !crate::vpn::is_otp(&otp) { return Err("OTP must be 4–8 digits.".into()); }
                let (tx, client, up) = (self.tx.clone(), client.to_string(), ty == "vpnUp");
                tokio::task::spawn_blocking(move || {
                    let mut r = if up { crate::vpn::up(&spec, &otp) } else { crate::vpn::down(&spec) };
                    r["type"] = json!("vpnDone"); r["name"] = json!(spec.name); r["verb"] = json!(if up { "up" } else { "down" });
                    let _ = tx.send(Cmd::Post { client, msg: r });
                });
            }
            "unlockMac" => {
                let (tx, client) = (self.tx.clone(), client.to_string());
                tokio::task::spawn_blocking(move || { let mut r = crate::unlock::run(); r["type"] = json!("unlockDone"); let _ = tx.send(Cmd::Post { client, msg: r }); });
            }
            "totpAdd" => {
                let raw = m["uri"].as_str().unwrap_or("");
                let mut e = crate::totp::parse(raw, "2FA")?;
                if let Some(n) = m["name"].as_str().map(str::trim).filter(|n| !n.is_empty()) { e.name = n.chars().take(80).collect(); }
                self.totp.push(e);
                crate::totp::save(&self.data.join("devhub"), &self.totp)?;
                self.post(client, json!({"type":"totpChanged"}));
            }
            "totpRemove" => {
                let Some(i) = m["index"].as_u64().map(|i| i as usize).filter(|i| *i < self.totp.len()) else { return Ok(()) };
                // Chỉ số có thể cũ (sheet mở trên máy khác): khớp thêm tên mới xoá.
                if m["name"].as_str() != Some(self.totp[i].name.as_str()) { return Err("The 2FA list changed — reopen it.".into()); }
                self.totp.remove(i);
                crate::totp::save(&self.data.join("devhub"), &self.totp)?;
                self.post(client, json!({"type":"totpChanged"}));
            }
            "cliUpdate" => {
                let Some(d) = m["provider"].as_str().and_then(|p| self.cli_drifts.iter().find(|d| d["provider"] == p)).cloned() else { return Err("Nothing to update.".into()) };
                let (tx, client, cmd) = (self.tx.clone(), client.to_string(), d["command"].as_str().unwrap_or("").to_string());
                let (exes, dir) = (self.cli_exes(), self.data.join("devhub"));
                tokio::task::spawn_blocking(move || {
                    let (out, ok, timed) = crate::agents::run_sh(&cmd, &crate::config::home(), std::time::Duration::from_secs(300));
                    let lines: Vec<&str> = out.lines().collect();
                    let msg = json!({"type":"cliUpdated","provider":d["provider"],"ok":ok && !timed,"output":lines[lines.len().saturating_sub(8)..].join("\n")});
                    let _ = tx.send(Cmd::Post { client, msg });
                    let _ = tx.send(Cmd::CliDrifts(crate::cli::drifts(&dir, &exes, now_ms())));
                });
            }
            "runCommand" => {
                let cmd = m["cmd"].as_str().unwrap_or("").trim().to_string();
                if cmd.is_empty() { return Ok(()); }
                let cwd = self.git_root_of(client).map(std::path::PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(crate::config::home);
                let (tx, client) = (self.tx.clone(), client.to_string());
                tokio::task::spawn_blocking(move || {
                    // $SHELL thay vì /bin/sh: lệnh dán từ chỗ khác thường viết cho zsh. Không có stdin/tty ⇒ lệnh hỏi
                    // mật khẩu/xác nhận nhận EOF ngay chứ không treo; hết 5 phút thì giết cả process group.
                    let mut c = crate::sys::user_sh(&cmd); c.current_dir(&cwd);
                    let (out, ok, timed) = crate::agents::run(c, std::time::Duration::from_secs(300), true);
                    let lines: Vec<&str> = out.lines().collect();
                    let msg = json!({"type":"commandDone","cmd":cmd,"cwd":cwd.to_string_lossy(),"ok":ok,"timedOut":timed,"output":lines[lines.len().saturating_sub(3000)..].join("\n")});
                    let _ = tx.send(Cmd::Post { client, msg });
                });
            }
            "agentAction" => {
                let Some(spec) = m["name"].as_str().and_then(|n| self.cfg.agents.iter().find(|a| a.name == n)).cloned() else { return Err("Unknown agent.".into()) };
                let verbs: &[&str] = match m["verb"].as_str() { Some("start") => &["start"], Some("stop") => &["stop"], Some("restart") => &["stop", "start"], Some("logs") => &["logs"], _ => return Ok(()) };
                let (tx, client, logs) = (self.tx.clone(), client.to_string(), verbs == ["logs"]);
                tokio::task::spawn_blocking(move || {
                    let mut text = String::new(); let mut ok = true;
                    for v in verbs {
                        // `logs` thường là `tail -f`: chụp 3 s rồi cắt, lấy đuôi.
                        let (out, good, timed) = crate::agents::run_sh(&spec.cmd(v), &spec.dir(), std::time::Duration::from_secs(if logs { 3 } else { 32 }));
                        if !logs && (!good || timed) { ok = false; }
                        text.push_str(&out);
                        if !ok { break; }
                    }
                    let lines: Vec<&str> = text.lines().collect();
                    let tail = lines[lines.len().saturating_sub(if logs { 200 } else { 20 })..].join("\n");
                    let msg = json!({"type":"agentDone","name":spec.name,"verb":verbs.join("+"),"ok":ok,"output":tail,"status":crate::agents::status(&spec)});
                    let _ = tx.send(Cmd::Post { client, msg });
                });
            }
            "killPort" => {
                let (Some(pid), Some(port)) = (m["pid"].as_u64().filter(|p| *p > 1 && *p < u32::MAX as u64), m["port"].as_u64().filter(|p| *p > 0 && *p < 65536)) else { return Ok(()) };
                let (pid, port, force, tx, client) = (pid as u32, port as u16, m["force"] == true, self.tx.clone(), client.to_string());
                // Chỉ kill pid ĐANG giữ đúng cổng đó: client hỏng không biến route này thành `kill` tuỳ ý.
                tokio::task::spawn_blocking(move || {
                    let msg = if !crate::ports::listening(pid, port) && !(force && crate::ports::alive(pid)) { json!({"type":"error","message":format!("pid {pid} is no longer listening on :{port}")}) }
                    else {
                        // SIGTERM để nó tự dọn; phớt lờ thì client hỏi tiếp có SIGKILL không.
                        crate::ports::signal(pid, if force { "KILL" } else { "TERM" });
                        std::thread::sleep(std::time::Duration::from_millis(1200));
                        json!({"type":"portKilled","pid":pid,"port":port,"alive":crate::ports::alive(pid)})
                    };
                    let _ = tx.send(Cmd::Post { client, msg });
                });
            }
            "addWorkspace" => {
                let name = m["name"].as_str().unwrap_or("").trim().to_string();
                if name.is_empty() { return Err("Workspace name is required".into()); }
                let ws = self.store.add_workspace(&name);
                self.post(client, json!({"type":"workspaceAdded","workspace":ws}));
                self.sessions_changed();
            }
            "renameWorkspace" => {
                let (id, name) = (id_ok(&m["workspaceId"]).unwrap_or_default(), m["name"].as_str().unwrap_or("").trim().to_string());
                if name.is_empty() { return Err("Workspace name is required".into()); }
                self.store.rename_workspace(&id, &name).ok_or("Workspace not found")?;
                self.sessions_changed();
            }
            "addProject" => {
                let ws = id_ok(&m["workspaceId"]).unwrap_or_default();
                let path = m["path"].as_str().unwrap_or("").trim().to_string();
                let (name, root, git) = crate::store::resolve_project(&path)?;
                let p = self.store.add_project(&ws, name, root, git)?;
                self.post(client, json!({"type":"projectAdded","project":p}));
                // Lịch sử cũ của repo vừa thêm hiện ngay, không đợi nhịp quét 60 s.
                self.scan_history(); self.sessions_changed();
            }
            "removeProject" => {
                let id = id_ok(&m["projectId"]).unwrap_or_default();
                self.store.remove_project(&id).ok_or("That project is gone.")?;
                self.sessions_changed();
            }
            "revealProject" => {
                let id = id_ok(&m["projectId"]).unwrap_or_default();
                let pr = self.store.project(&id).ok_or("That project is gone.")?;
                let mut c = crate::sys::opener(&pr.root_path); c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
                crate::agents::spawn_reaped(c).map_err(|e| e.to_string())?;
            }
            "setChromeProfile" => {
                let id = id_ok(&m["projectId"]).unwrap_or_default();
                let v = m["profile"].as_str().unwrap_or("").trim().to_string();
                if !v.is_empty() && !chrome_profile_ok(&v) { return Err("Chrome profile = tên thư mục như \"Profile 1\" (xem chrome://version).".into()); }
                self.store.set_chrome_profile(&id, (!v.is_empty()).then_some(v)).ok_or("That project is gone.")?;
                self.sessions_changed();
            }
            // Chỉ cửa sổ desktop gửi (điện thoại tự window.open): chat thuộc project có Chrome profile ⇒ mở đúng profile đó.
            "openLink" => {
                let href = m["href"].as_str().unwrap_or("");
                if !(href.starts_with("https://") || href.starts_with("http://")) { return Err("Refused to open a non-http link.".into()); }
                // Đọc lại từ store: c.project là bản chụp lúc mở chat, đổi profile sau đó sẽ không thấy.
                let prof = self.clients.get(client).and_then(|c| c.project.as_ref()).and_then(|p| self.store.project(&p.id)).and_then(|p| p.chrome_profile.clone());
                let mut c = prof.and_then(|p| crate::sys::chrome_with_profile(&p, href)).unwrap_or_else(|| crate::sys::opener(href));
                c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
                crate::agents::spawn_reaped(c).map_err(|e| e.to_string())?;
            }
            _ => {} // openFile/pick* do bridge tự xử phía trình duyệt / cửa sổ.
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
            // Acc đã đủ lượt ⇒ vào hàng chờ của session, tự chạy khi có slot (drain_waiting).
            if !self.has_room(&s.provider, &s.cwd) { self.queues.entry(qk.clone()).or_default().push(item); self.wait_resume(&qk); self.post_queue(client); return Ok(()); }
            // Hàng chờ còn tin cũ (lần resume trước hỏng) ⇒ xếp tin mới vào cuối, chạy đầu hàng.
            let q = self.queues.entry(qk.clone()).or_default();
            let head = if q.is_empty() { item } else { q.push(item); q.remove(0) };
            self.post_queue(client);
            match self.resume_turn(&s, &head.text, &head.images, model, effort) {
                Ok(n) => { if let Some(c) = self.clients.get_mut(client) { c.session = Some(n); } Ok(()) }
                Err(e) => { self.queues.entry(qk).or_default().insert(0, head); self.post_queue(client); Err(e) }
            }
        } else {
            let Some(d) = c.draft.clone() else { return Err("Pick a session or a project first.".into()) };
            let item = Queued { text, images };
            // Draft đã có tin đợi slot ⇒ tin gõ thêm xếp sau nó; chưa có mà acc đầy ⇒ tin này thành tin đợi.
            if self.waiting_new(client).is_some() { self.queues.entry(qk).or_default().push(item); self.post_queue(client); return Ok(()); }
            if !self.has_room(&d.provider, &d.project.root_path) {
                let q = self.queues.entry(qk).or_default();
                let head = if q.is_empty() { item } else { q.push(item); q.remove(0) };
                self.waiting.push_back(Waiting::New { client: client.into(), draft: d, model, effort, item: head });
                self.post_queue(client); return Ok(());
            }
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
    /// `per_project` > 0: thêm N session mới nhất của MỖI project ngoài trang chung — cây bên trái
    /// cần project cũ cũng có dòng, mà gửi cả ~3000 session mỗi lần status đổi thì quá nặng.
    fn session_list(&self, limit: usize, per_project: usize) -> Value {
        let ws = &self.store.workspaces;
        let mut ss: Vec<&Session> = self.store.all().iter().filter(|s| s.provider == "claude" || codex::is_codex(&s.provider)).collect();
        ss.sort_by(|a, b| b.updated_at.partial_cmp(&a.updated_at).unwrap_or(std::cmp::Ordering::Equal));
        let total = ss.len();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        let keep: Vec<bool> = ss.iter().enumerate().map(|(i, s)| { let n = counts.entry(s.project_id.as_str()).or_insert(0); *n += 1;
            // Session đang chạy luôn có mặt, kể cả khi nằm ngoài trang: drawer gom chúng lên đầu.
            i < limit || *n <= per_project || s.extra.get("note").is_some_and(|n| n["need"] == true) || self.is_busy(&s.provider, &s.native_session_id) }).collect();
        let counts: HashMap<String, usize> = counts.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        let sessions: Vec<Value> = ss.into_iter().zip(keep).filter(|(_, k)| *k).map(|(s, _)| {
            let mut v = serde_json::to_value(s).unwrap_or_default();
            v["projectName"] = json!(self.store.project(&s.project_id).map(|p| p.name.clone()).unwrap_or(s.cwd.clone()));
            if self.perms.values().any(|p| p.provider == s.provider && p.sid == s.native_session_id) { v["asking"] = json!(true); } v
        }).collect();
        let projects: Vec<Value> = ws.projects.iter().map(|p| { let mut v = serde_json::to_value(p).unwrap_or_default(); let a = self.account_label(&p.root_path); if !a.is_null() { v["account"] = a; } v }).collect();
        json!({"workspaces":ws.workspaces,"projects":projects,"sessions":sessions,"total":total,"counts":counts})
    }
    fn choices(&mut self, client: &str, kind: &str) -> Value {
        if kind == "folders" {
            let have: Vec<String> = self.store.workspaces.projects.iter().map(|p| history::path_key(&p.root_path)).collect();
            let items = crate::store::repo_candidates(&crate::config::home().join("Projects"), 3).into_iter().filter(|p| !have.contains(&history::path_key(p)))
                .map(|p| { let name = p.rsplit('/').next().unwrap_or(&p).to_string(); json!({"label":name,"description":p.replacen(&crate::config::home().to_string_lossy().to_string(), "~", 1),"value":p}) }).collect::<Vec<_>>();
            return json!({"items":items});
        }
        let provider = self.provider_of(client);
        if let Some(cfg) = self.cfg.codex_for(&provider) {
            let home = cfg.home_dir();
            let items: Vec<Value> = match kind {
                "model" => { let cat = codex::catalog::models(&home);
                    if cat.is_empty() { cfg.models.iter().map(|m| json!({"label":m,"value":m})).collect() } else { cat.iter().map(|m| json!({"label":m.label,"description":m.slug,"value":m.slug})).collect() } }
                "effort" => { let model = self.clients.get(client).and_then(|c| c.model.clone());
                    let e = codex::catalog::efforts(model.as_deref(), &home);
                    let e = if e.is_empty() { ["low", "medium", "high", "xhigh"].iter().map(|x| x.to_string()).collect() } else { e };
                    e.iter().map(|m| json!({"label":m,"value":m})).collect() }
                "provider" => Self::providers(),
                _ => vec![],
            };
            return json!({"items":items});
        }
        let items: Vec<Value> = match kind {
            "model" => self.cfg.claude.models.iter().map(|m| json!({"label":m,"value":m})).collect(),
            "effort" => ["low", "medium", "high", "xhigh", "max"].iter().map(|m| json!({"label":m,"value":m})).collect(),
            "slash" => { let sid = self.clients.get(client).and_then(|c| c.session.as_ref().map(|s| s.native_session_id.clone())); self.slash(sid.as_deref()).iter().map(|c| json!({"label":format!("/{c}"),"value":format!("/{c} ")})).collect() }
            "provider" => Self::providers(),
            _ => vec![],
        };
        json!({"items":items})
    }
    fn providers() -> Vec<Value> { ["claude", "codex", "codex-biz"].iter().map(|p| json!({"label":codex::label(p),"value":p})).collect() }

    // ---------- nhịp ----------
    fn scan_history(&mut self) {
        if self.scanning { return; }
        self.scanning = true;
        let (projects, max, scan, tx) = (self.store.workspaces.projects.clone(), self.cfg.max_history_files, self.scan.clone(), self.tx.clone());
        let homes: Vec<(String, PathBuf)> = [("codex", &self.cfg.codex), ("codex-biz", &self.cfg.codex_biz)].iter().map(|(p, c)| (p.to_string(), c.home_dir())).collect();
        let cscan = self.cscan.clone();
        tokio::task::spawn_blocking(move || {
            let mut found = history::discover(&projects, max, &scan);
            for (p, home) in homes { if home.join("sessions").is_dir() { found.extend(chistory::discover(&projects, &home, max, &cscan, &p)); } }
            let _ = tx.send(Cmd::History(found));
        });
    }
    fn tick(&mut self) {
        self.ticks += 1;
        self.store.flush();
        if !self.quitting { self.save_queues(); }
        if self.ticks % 5 == 0 { self.poll_git(); }
        if self.ticks % 30 == 0 { self.quota.save(); }
        self.drain_labels();
        // Ảnh dán vào chat: dọn file quá 30 ngày (6 giờ/lần) — không thì thư mục chỉ có lớn lên.
        if self.ticks % 21600 == 30 { let dir = attachment_dir(&self.data); tokio::task::spawn_blocking(move || prune_attachments(&dir, ATTACHMENT_TTL_SECS)); }
        // Lần đầu sau 20 s (đừng tranh lúc khởi động), rồi mỗi giờ; registry thật chỉ hỏi 6 giờ/lần (cache).
        if self.cfg.cli_update_check && (self.ticks == 20 || self.ticks % 3600 == 0) {
            let (tx, exes, dir) = (self.tx.clone(), self.cli_exes(), self.data.join("devhub"));
            tokio::task::spawn_blocking(move || { let _ = tx.send(Cmd::CliDrifts(crate::cli::drifts(&dir, &exes, now_ms()))); });
        }
        if self.ticks % 60 == 0 {
            self.warm_codex.retain(|_, s| s.last_used.elapsed().as_secs() < 600 && s.alive());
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

/// Chrome nhận `--profile-directory` là đường dẫn tương đối dưới thư mục dữ liệu: chặn `/`, `..` để không tạo profile lạc chỗ.
fn chrome_profile_ok(v: &str) -> bool { v.len() <= 64 && v != ".." && v.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '_' || c == '-') }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ten_chrome_profile() {
        assert!(chrome_profile_ok("Profile 1") && chrome_profile_ok("Default"));
        assert!(!chrome_profile_ok("../x") && !chrome_profile_ok("a/b") && !chrome_profile_ok(&"x".repeat(65)));
    }
    #[test]
    fn don_attachment_cu() {
        let d = std::env::temp_dir().join(format!("dh-prune-{}", std::process::id())); std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.png"), b"x").unwrap();
        assert_eq!(prune_attachments(&d, 3600), 0);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert_eq!(prune_attachments(&d, 0), 1); assert!(!d.join("a.png").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn fold_started_giu_cho_cua_started() {
        let e = |t: &str, id: &str| json!({"type":t,"callId":id});
        let v = vec![e("command_started","a"), e("tool_started","b"), json!({"type":"assistant_message"}), e("tool_completed","b"), e("command_completed","a"), e("command_started","c"), e("tool_started","")];
        let t: Vec<String> = fold_started(&v).iter().map(|x| format!("{}:{}", x["type"].as_str().unwrap(), x["callId"].as_str().unwrap_or(""))).collect();
        assert_eq!(t, ["command_completed:a", "tool_completed:b", "assistant_message:", "command_started:c", "tool_started:"]);
    }
    #[test]
    fn media_paths_bat_link_va_code() {
        let t = "xem ![a](/tmp/x.png) và `/tmp/y.JPG`, file:///tmp/z.webp bỏ /tmp/n.txt, ~/a.png, (/tmp/x.png)";
        assert_eq!(media_paths(t), vec!["/tmp/x.png", "/tmp/y.JPG", "/tmp/z.webp"]);
    }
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
