//! HTTP: đúng protocol của `mobileServer.ts` (SSE xuống, POST lên) để `bridge.js` + `chat.js` chạy
//! nguyên xi — cửa sổ desktop và điện thoại là CÙNG một trang. Passcode là cửa duy nhất; cửa sổ
//! desktop vào bằng khoá dùng-một-lần chỉ nhận từ loopback.
use crate::hub::Cmd;
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use futures_util::stream::{self, Stream};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

const CHAT_JS: &str = include_str!("../web/chat.js");
const CHAT_CSS: &str = include_str!("../web/chat.css");
const BRIDGE_JS: &str = include_str!("../web/bridge.js");
const MOBILE_CSS: &str = include_str!("../web/mobile.css");
const DESKTOP_CSS: &str = include_str!("../web/desktop.css");
const BODY: &str = include_str!("../web/body.html");
const KEYPAD_PIN: &str = include_str!("../web/keypad-pin.html");
const KEYPAD_TEXT: &str = include_str!("../web/keypad-text.html");
// xterm.js 6.0.0 + addon-fit 0.11.0 (MIT, web/vendor/xterm/LICENSE): chỉ nạp khi mở panel terminal lần đầu. Bản vá DUY NHẤT
// (nâng phiên bản thì vá lại): `_addStyle` của DOM renderer đổi `setAttribute("style",…)` → `style.cssText+=` — thuộc tính
// style bị CSP chặn (mất màu truecolor), CSSOM thì không. Thẻ <style> của xterm đi qua nonce (bridge.js termLoad).
const XTERM_JS: &str = include_str!("../web/vendor/xterm/xterm.js");
const XTERM_FIT_JS: &str = include_str!("../web/vendor/xterm/addon-fit.js");
const XTERM_CSS: &str = include_str!("../web/vendor/xterm/xterm.css");
const COOKIE: &str = "devhub_mobile";
/// Mọi thứ trang nạp đều same-origin ⇒ `'self'` là đủ, không `'unsafe-inline'`. Nonce style mỗi lần tải: chỉ cho thẻ <style>
/// mà xterm.js tự chèn (theme, cỡ ô).
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'nonce-{n}'; img-src 'self' data:; media-src 'self'; connect-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const MAX_BODY: usize = 16 * 1024 * 1024;

pub fn build_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| { let mut h = sha1_smol::Sha1::new(); for s in [CHAT_JS, CHAT_CSS, BRIDGE_JS, MOBILE_CSS, DESKTOP_CSS] { h.update(s.as_bytes()); h.update(b"\0"); } h.digest().to_string()[..12].to_string() })
}
/// ĐÚNG 4 số, HOẶC 8+ ký tự không trắng — bàn số tự gửi khi đủ 4.
pub fn passcode_ok(p: &str) -> bool { (p.len() == 4 && p.bytes().all(|b| b.is_ascii_digit())) || (p.chars().count() >= 8 && p.len() <= 128 && !p.chars().any(char::is_whitespace)) }

pub struct AppState {
    pub hub: UnboundedSender<Cmd>,
    /// Đổi được lúc chạy ("đăng xuất mọi thiết bị khác").
    pub token: Mutex<String>,
    token_file: PathBuf,
    pub passcode: String,
    pub desktop_key: Mutex<Option<String>>,
    attempts: Mutex<HashMap<String, (u32, u128)>>,
    roots: Vec<PathBuf>,
    /// Đưa cửa sổ lên — cửa sổ gắn vào sau khi event loop có; headless thì không bao giờ có.
    pub show: Mutex<Option<crate::window::Shower>>,
}

fn now() -> u128 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0) }
fn eq_ct(a: &[u8], b: &[u8]) -> bool { a.len() == b.len() && a.iter().zip(b).fold(0u8, |x, (p, q)| x | (p ^ q)) == 0 }

/// Token là giá trị cookie và phải SỐNG QUA restart — không thì mọi PWA bị đá ra mỗi lần mở app.
pub fn load_token(dir: &Path) -> String {
    let f = dir.join("mobile-token");
    if let Ok(t) = std::fs::read_to_string(&f) { let t = t.trim().to_string(); if t.len() >= 24 && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') { return t; } }
    let t = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>());
    let _ = crate::store::write_atomic(&f, t.as_bytes());
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; let _ = std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)); }
    t
}

impl AppState {
    pub fn new(hub: UnboundedSender<Cmd>, token: String, token_file: PathBuf, passcode: String, attachments: PathBuf) -> Arc<AppState> {
        let mut roots = vec![];
        let home = crate::config::home();
        for p in [home.clone(), PathBuf::from("/tmp"), std::env::temp_dir(), attachments, crate::claude::parser::tool_image_dir()] {
            roots.push(p.clone()); if let Ok(r) = std::fs::canonicalize(&p) { roots.push(r); }
        }
        Arc::new(AppState { hub, token: Mutex::new(token), token_file, passcode, desktop_key: Mutex::new(None), attempts: Mutex::new(HashMap::new()), roots, show: Mutex::new(None) })
    }
    fn authed(&self, h: &HeaderMap) -> bool {
        let Some(c) = h.get(header::COOKIE).and_then(|v| v.to_str().ok()) else { return false };
        c.split(';').map(str::trim).filter_map(|s| s.strip_prefix(&format!("{COOKIE}="))).any(|v| eq_ct(v.as_bytes(), self.token.lock().unwrap().as_bytes()))
    }
    /// Trang lạ (DNS rebinding/CSRF) gửi Origin khác Host ⇒ chặn. Không có Origin = không phải browser.
    fn same_origin(h: &HeaderMap) -> bool {
        let Some(o) = h.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else { return true };
        if o == "null" { return true; }
        let host = o.split("://").nth(1).unwrap_or("");
        [header::HOST.as_str(), "x-forwarded-host"].iter().filter_map(|k| h.get(*k).and_then(|v| v.to_str().ok())).any(|x| x == host)
    }
    fn cookie(&self, secure: bool) -> String { format!("{COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000{}", self.token.lock().unwrap(), if secure { "; Secure" } else { "" }) }
}

fn text(status: StatusCode, body: &str) -> Response { (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body.to_string()).into_response() }
/// `?v=` khớp build hiện tại ⇒ cache hẳn: mỗi lần mở PWA khỏi tải lại ~180 KB JS/CSS. HTML vẫn no-store và
/// mang `v` mới sau mỗi bản build, nên không bao giờ dính JS cũ. Sai/thiếu `v` thì no-store như trước.
fn asset(body: &'static str, ty: &'static str, cache: bool) -> Response { ([(header::CONTENT_TYPE, ty), (header::CACHE_CONTROL, if cache { "private, max-age=31536000, immutable" } else { "no-store" })], body).into_response() }

pub fn router(st: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index)).route("/index.html", get(index))
        .route("/api/login", post(login))
        .route("/api/show", post(show))
        .route("/api/desktop", get(desktop))
        .route("/manifest.webmanifest", get(manifest))
        .route("/assets/{name}", get(assets))
        .route("/api/stream", get(stream_route))
        .route("/api/file", get(file))
        .route("/api/text", get(text_file))
        .route("/api/sessions", get(sessions))
        .route("/api/ports", get(ports))
        .route("/api/agents", get(agents))
        .route("/api/vpn", get(vpn))
        .route("/api/quota", get(quota))
        .route("/api/debug/stats", get(stats))
        .route("/api/totp", get(totp))
        .route("/api/sql", get(sql_info).post(sql))
        .route("/api/rotate-token", post(rotate_token))
        .route("/api/agents/threads", get(agent_threads))
        .route("/api/choices", get(choices))
        .route("/api/msg", post(msg))
        .route("/api/term", get(term_list).post(term_new))
        .route("/api/term/kill", post(term_kill))
        .route("/api/term/ws", get(term_ws))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(axum::middleware::from_fn(guard))
        .with_state(st)
}

async fn guard(method: Method, h: HeaderMap, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let _ = method;
    if !AppState::same_origin(&h) { return text(StatusCode::FORBIDDEN, "Dev Hub: cross-origin request refused."); }
    next.run(req).await
}

async fn index(State(st): State<Arc<AppState>>, h: HeaderMap) -> Response {
    if !st.authed(&h) {
        let pin = st.passcode.len() == 4;
        let nonce = base64::engine::general_purpose::STANDARD.encode(rand::random::<[u8; 16]>());
        let html = (if pin { KEYPAD_PIN } else { KEYPAD_TEXT }).replace("{{NONCE}}", &nonce);
        let csp = format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'");
        return ([(header::CONTENT_TYPE, "text/html; charset=utf-8".to_string()), (header::CACHE_CONTROL, "no-store".into()), (header::CONTENT_SECURITY_POLICY, csp), (header::REFERRER_POLICY, "no-referrer".into())], html).into_response();
    }
    let nonce = base64::engine::general_purpose::STANDARD.encode(rand::random::<[u8; 16]>());
    let html = format!(concat!(
        "<!doctype html><html><head><meta charset=\"UTF-8\"><title>Dev Hub</title><meta name=\"devhub-build\" content=\"{b}\"><meta name=\"devhub-nonce\" content=\"{n}\">",
        "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover,interactive-widget=resizes-content\">",
        "<meta name=\"referrer\" content=\"no-referrer\"><meta name=\"apple-mobile-web-app-capable\" content=\"yes\">",
        "<meta name=\"apple-mobile-web-app-status-bar-style\" content=\"default\">",
        "<meta name=\"theme-color\" content=\"#f6f6f6\" media=\"(prefers-color-scheme: light)\"><meta name=\"theme-color\" content=\"#181818\" media=\"(prefers-color-scheme: dark)\">",
        "<link rel=\"manifest\" href=\"/manifest.webmanifest\" crossorigin=\"use-credentials\">",
        "<link rel=\"stylesheet\" href=\"/assets/chat.css?v={b}\"><link rel=\"stylesheet\" href=\"/assets/mobile.css?v={b}\"><link rel=\"stylesheet\" href=\"/assets/desktop.css?v={b}\">",
        "</head><body><div class=\"ios-top-edge\" aria-hidden=\"true\"></div>{body}<div id=\"sheet\" hidden></div>",
        // bridge PHẢI chạy trước: chat.js gọi acquireVsCodeApi() ngay dòng 1.
        "<script src=\"/assets/bridge.js?v={b}\"></script><script src=\"/assets/chat.js?v={b}\"></script></body></html>"), b = build_id(), body = BODY, n = nonce);
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8".to_string()), (header::CACHE_CONTROL, "no-store".into()), (header::CONTENT_SECURITY_POLICY, CSP.replace("{n}", &nonce)), (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()), (header::REFERRER_POLICY, "no-referrer".into())], html).into_response()
}

/// 4 số = 10.000 tổ hợp và cửa này mở ra một shell: lockout tăng gấp đôi sau 5 lần sai.
async fn login(State(st): State<Arc<AppState>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    let who = addr.ip().to_string();
    let locked = |st: &AppState| { let a = st.attempts.lock().unwrap(); a.get(&who).map(|(_, until)| until.saturating_sub(now())).unwrap_or(0) };
    let wait = locked(&st);
    if wait > 0 { return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error":"locked","retryAfter":wait.div_ceil(1000)}))).into_response(); }
    let code = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["code"].as_str().map(String::from)).unwrap_or_default();
    if !(passcode_ok(&st.passcode) && eq_ct(code.as_bytes(), st.passcode.as_bytes())) {
        { let mut a = st.attempts.lock().unwrap(); let e = a.entry(who.clone()).or_insert((0, 0)); e.0 += 1;
          if e.0 > 5 { e.1 = now() + (30_000u128 << (e.0 - 6).min(5)).min(15 * 60_000); } }
        eprintln!("devhub: login bị từ chối từ {who}");
        let left = locked(&st);
        return if left > 0 { (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error":"locked","retryAfter":left.div_ceil(1000)}))).into_response() }
            else { (StatusCode::UNAUTHORIZED, Json(json!({"error":"bad code"}))).into_response() };
    }
    st.attempts.lock().unwrap().remove(&who);
    let secure = h.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).map(|v| v.contains("https")).unwrap_or(false);
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, st.cookie(secure)), (header::CACHE_CONTROL, "no-store".into())]).into_response()
}

/// Cửa sổ desktop: khoá dùng một lần, chỉ từ loopback. Đổi lấy cookie rồi về `/`.
async fn desktop(State(st): State<Arc<AppState>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, Query(q): Query<HashMap<String, String>>) -> Response {
    let ok = addr.ip().is_loopback() && { let mut k = st.desktop_key.lock().unwrap(); let hit = k.as_deref().map(|x| eq_ct(x.as_bytes(), q.get("k").map(|s| s.as_bytes()).unwrap_or(b""))).unwrap_or(false); if hit { *k = None; } hit };
    if !ok { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad desktop key."); }
    (StatusCode::FOUND, [(header::SET_COOKIE, st.cookie(false)), (header::LOCATION, "/".into())]).into_response()
}

async fn manifest(State(st): State<Arc<AppState>>, h: HeaderMap) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    ([(header::CONTENT_TYPE, "application/manifest+json")], json!({"name":"Dev Hub","short_name":"Dev Hub","start_url":"/","scope":"/","display":"standalone","orientation":"portrait","background_color":"#181818","theme_color":"#181818"}).to_string()).into_response()
}

async fn assets(State(st): State<Arc<AppState>>, h: HeaderMap, axum::extract::Path(name): axum::extract::Path<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let c = q.get("v").is_some_and(|v| v == build_id());
    match name.as_str() {
        "chat.js" => asset(CHAT_JS, "application/javascript; charset=utf-8", c), "bridge.js" => asset(BRIDGE_JS, "application/javascript; charset=utf-8", c),
        "xterm.js" => asset(XTERM_JS, "application/javascript; charset=utf-8", c), "xterm-fit.js" => asset(XTERM_FIT_JS, "application/javascript; charset=utf-8", c),
        "xterm.css" => asset(XTERM_CSS, "text/css; charset=utf-8", c),
        "chat.css" => asset(CHAT_CSS, "text/css; charset=utf-8", c), "mobile.css" => asset(MOBILE_CSS, "text/css; charset=utf-8", c), "desktop.css" => asset(DESKTOP_CSS, "text/css; charset=utf-8", c),
        _ => text(StatusCode::NOT_FOUND, "no such asset"),
    }
}

/// Stream SSE gắn guard: trình duyệt đóng ⇒ stream bị drop ⇒ hub biết client đã đi.
struct Gone(UnboundedSender<Cmd>, String);
impl Drop for Gone { fn drop(&mut self) { let _ = self.0.send(Cmd::Disconnect { id: self.1.clone() }); } }

fn wants_gzip(h: &HeaderMap) -> bool { h.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(',').any(|e| e.trim().starts_with("gzip"))) }
/// JSON lớn (danh sách session ~60 KB) nén còn ~1/5 khi trình duyệt nhận gzip.
fn json_gz(h: &HeaderMap, v: &Value) -> Response {
    let body = serde_json::to_vec(v).unwrap_or_default();
    if !wants_gzip(h) || body.len() < 1024 { return ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], body).into_response(); }
    use std::io::Write; let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()); let _ = e.write_all(&body);
    ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store"), (header::CONTENT_ENCODING, "gzip"), (header::VARY, "accept-encoding")], e.finish().unwrap_or_default()).into_response()
}

async fn stream_route(State(st): State<Arc<AppState>>, h: HeaderMap) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let (tx, rx) = unbounded_channel::<String>();
    let (rtx, rrx) = oneshot::channel();
    if st.hub.send(Cmd::Connect { tx, reply: rtx }).is_err() { return text(StatusCode::SERVICE_UNAVAILABLE, "hub down"); }
    let Ok(id) = rrx.await else { return text(StatusCode::SERVICE_UNAVAILABLE, "hub down") };
    if wants_gzip(&h) { return gz_stream(rx, Gone(st.hub.clone(), id)); }
    let s: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> = Box::pin(stream::unfold((rx, Gone(st.hub.clone(), id)), |(mut rx, g): (UnboundedReceiver<String>, Gone)| async move {
        rx.recv().await.map(|m| (Ok(Event::default().data(m)), (rx, g)))
    }));
    // Ping giữ ống mở qua proxy. Là message thật chứ không phải comment: comment không tới `onmessage`,
    // mà iOS mở lại Safari sau khoá màn hình thì ống chết vẫn báo OPEN — bridge chỉ biết qua việc ping ngừng tới.
    let mut r = Sse::new(s).keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(25)).event(Event::default().data(r#"{"type":"ping"}"#))).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, "no-store, no-transform".parse().unwrap());
    r.headers_mut().insert("x-accel-buffering", "no".parse().unwrap());
    r
}

/// SSE nén: transcript mở chat (~100–170 KB JSON) còn ~1/4 — qua 4G đó là nửa giây. Một GzEncoder sống suốt
/// ống (từ điển dùng chung giữa các frame) và sync-flush sau MỖI frame: không flush thì zlib giữ byte lại và
/// tin nhắn đứng ở server tới khi đủ block. Ping 25 s như nhánh không nén, và cũng là message thật.
fn gz_stream(rx: UnboundedReceiver<String>, g: Gone) -> Response {
    use std::io::Write;
    let enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let body = stream::unfold((rx, g, enc), |(mut rx, g, mut enc)| async move {
        let m = tokio::select! { m = rx.recv() => m?, _ = tokio::time::sleep(std::time::Duration::from_secs(25)) => r#"{"type":"ping"}"#.to_string() };
        let frame = format!("data: {}\n\n", m.replace('\n', "\ndata: "));
        enc.write_all(frame.as_bytes()).ok()?; enc.flush().ok()?;
        let out = std::mem::take(enc.get_mut());
        Some((Ok::<_, Infallible>(axum::body::Bytes::from(out)), (rx, g, enc)))
    });
    Response::builder().header(header::CONTENT_TYPE, "text/event-stream").header(header::CONTENT_ENCODING, "gzip").header(header::VARY, "accept-encoding")
        .header(header::CACHE_CONTROL, "no-store, no-transform").header("x-accel-buffering", "no").body(Body::from_stream(body)).unwrap()
}

/// Bản thứ hai của app (mở từ Finder khi LaunchAgent đã chạy một bản) gọi vào đây rồi tự thoát.
/// Chỉ nhận từ máy này: việc duy nhất là hiện cửa sổ, nhưng LAN không có lý do gì chạm tới.
async fn show(State(st): State<Arc<AppState>>, ConnectInfo(addr): ConnectInfo<SocketAddr>) -> Response {
    if !addr.ip().is_loopback() { return text(StatusCode::FORBIDDEN, "loopback only"); }
    match st.show.lock().unwrap().as_ref() { Some(f) => { f(); text(StatusCode::OK, "devhub") } None => text(StatusCode::OK, "devhub headless") }
}

async fn ask<T>(st: &AppState, f: impl FnOnce(oneshot::Sender<T>) -> Cmd) -> Option<T> { let (tx, rx) = oneshot::channel(); st.hub.send(f(tx)).ok()?; rx.await.ok() }

async fn sessions(State(st): State<Arc<AppState>>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let limit = q.get("limit").and_then(|x| x.parse::<usize>().ok()).unwrap_or(200).clamp(1, 5000);
    let per_project = q.get("perProject").and_then(|x| x.parse::<usize>().ok()).unwrap_or(0).min(500);
    let slim = q.get("slim").is_some_and(|x| x == "1");
    match ask(&st, |reply| Cmd::Sessions { limit, per_project, reply }).await {
        Some(mut v) => {
            // Danh sách/cây không đọc usage (~70% mỗi dòng): điện thoại qua Tailscale tải 200 dòng ≈ 210 KB → ~60 KB.
            if slim { if let Some(a) = v["sessions"].as_array_mut() { for s in a { if let Some(o) = s.as_object_mut() { for k in ["usage", "model", "effort", "createdAt", "workspaceId"] { o.remove(k); } } } } }
            json_gz(&h, &v)
        }
        None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down"),
    }
}
async fn ports(State(st): State<Arc<AppState>>, h: HeaderMap) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    match ask(&st, |reply| Cmd::Ports { reply }).await { Some(v) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(), None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down") }
}
async fn agents(State(st): State<Arc<AppState>>, h: HeaderMap) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    match ask(&st, |reply| Cmd::Agents { reply }).await { Some(v) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(), None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down") }
}
async fn stats(State(st): State<Arc<AppState>>, h: HeaderMap) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    match ask(&st, |reply| Cmd::Stats { reply }).await { Some(v) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(), None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down") }
}
async fn vpn(State(st): State<Arc<AppState>>, h: HeaderMap) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    match ask(&st, |reply| Cmd::Vpn { reply }).await { Some(v) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(), None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down") }
}
/// `refresh=1` hỏi lại acc nào quá một phút chưa hỏi, `refresh=force` hỏi hết; số mới về sau qua SSE `quotaChanged`.
async fn quota(State(st): State<Arc<AppState>>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let refresh = q.get("refresh").map(|r| r == "force");
    match ask(&st, |reply| Cmd::Quota { refresh, reply }).await { Some(v) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(), None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down") }
}
async fn totp(State(st): State<Arc<AppState>>, h: HeaderMap) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    match ask(&st, |reply| Cmd::Totp { reply }).await { Some(v) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(), None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down") }
}
async fn sql(State(st): State<Arc<AppState>>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let v = serde_json::from_slice::<Value>(&body).unwrap_or_default();
    let req = (v["env"].as_str().unwrap_or("").to_string(), v["sql"].as_str().unwrap_or("").to_string());
    match ask(&st, |reply| Cmd::Sql { req: Some(req), reply }).await { Some(r) => json_gz(&h, &r), None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down") }
}
async fn sql_info(State(st): State<Arc<AppState>>, h: HeaderMap) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    match ask(&st, |reply| Cmd::Sql { req: None, reply }).await { Some(r) => ([(header::CACHE_CONTROL, "no-store")], Json(r)).into_response(), None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down") }
}
/// Máy bấm giữ phiên (nhận cookie mới ngay trong response); mọi máy khác — kể cả cái đã mất — phải nhập lại passcode.
async fn rotate_token(State(st): State<Arc<AppState>>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    if !AppState::same_origin(&h) { return text(StatusCode::FORBIDDEN, "Dev Hub: cross-origin request refused."); }
    let fresh = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>());
    if crate::store::write_atomic(&st.token_file, fresh.as_bytes()).is_err() { return text(StatusCode::INTERNAL_SERVER_ERROR, "Dev Hub: could not save the new token."); }
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; let _ = std::fs::set_permissions(&st.token_file, std::fs::Permissions::from_mode(0o600)); }
    *st.token.lock().unwrap() = fresh;
    let _ = st.hub.send(Cmd::DropClients { except: q.get("c").cloned().unwrap_or_default() });
    let secure = h.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https");
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, st.cookie(secure))]).into_response()
}
async fn agent_threads(State(st): State<Arc<AppState>>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let name = q.get("name").cloned().unwrap_or_default();
    let n = |k: &str, d: usize| q.get(k).and_then(|v| v.parse::<usize>().ok()).unwrap_or(d);
    let (limit, offset) = (n("limit", 30).clamp(1, 500), n("offset", 0).min(100_000));
    match ask(&st, |reply| Cmd::AgentThreads { name, limit, offset, reply }).await { Some(v) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(), None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down") }
}
async fn choices(State(st): State<Arc<AppState>>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let (client, kind) = (q.get("c").cloned().unwrap_or_default(), q.get("kind").cloned().unwrap_or_default());
    match ask(&st, |reply| Cmd::Choices { client, kind, reply }).await { Some(v) => ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response(), None => text(StatusCode::SERVICE_UNAVAILABLE, "hub down") }
}
async fn msg(State(st): State<Arc<AppState>>, h: HeaderMap, Query(q): Query<HashMap<String, String>>, body: axum::body::Bytes) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let body: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
    let client = q.get("c").cloned().unwrap_or_default();
    match ask(&st, |reply| Cmd::Msg { client, body, reply }).await {
        Some(true) => Json(json!({"ok":true})).into_response(),
        // 409 = server đã quên client này (restart): bridge nối lại rồi gửi lại.
        _ => text(StatusCode::CONFLICT, "stale client — reload"),
    }
}

// ---------- terminal (panel dưới của desktop, xem term.rs) ----------
fn term_json(t: &crate::term::Term) -> Value { json!({"id":t.id,"cwd":t.cwd}) }
async fn term_list(State(st): State<Arc<AppState>>, h: HeaderMap) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    Json(Value::Array(crate::term::list().iter().map(|t| term_json(t)).collect())).into_response()
}
async fn term_new(State(st): State<Arc<AppState>>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let b: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
    let cwd = crate::config::expand_home(b["cwd"].as_str().unwrap_or("~")).to_string_lossy().into_owned();
    let (cols, rows) = (b["cols"].as_u64().unwrap_or(80) as u16, b["rows"].as_u64().unwrap_or(24) as u16);
    match crate::term::spawn(&cwd, cols, rows) {
        Ok(t) => Json(term_json(&t)).into_response(),
        Err(e) => text(StatusCode::INTERNAL_SERVER_ERROR, &format!("Dev Hub: không mở được shell: {e}")),
    }
}
async fn term_kill(State(st): State<Arc<AppState>>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let id = serde_json::from_slice::<Value>(&body).ok().and_then(|b| b["id"].as_u64()).unwrap_or(0) as u32;
    if let Some(t) = crate::term::get(id) { t.kill(); }
    StatusCode::NO_CONTENT.into_response()
}
/// Binary lên = phím gõ, Text lên = JSON điều khiển (`{"resize":[cols,rows]}`); xuống chỉ Binary (scrollback trước, rồi output).
/// Đóng socket không đụng tới shell. Tụt hậu quá kênh phát ⇒ đóng để trang gắn lại lấy scrollback, khỏi vẽ thiếu.
async fn term_ws(State(st): State<Arc<AppState>>, h: HeaderMap, Query(q): Query<HashMap<String, String>>, ws: axum::extract::ws::WebSocketUpgrade) -> Response {
    use axum::extract::ws::Message;
    use futures_util::{SinkExt, StreamExt};
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let Some(t) = q.get("id").and_then(|i| i.parse().ok()).and_then(crate::term::get) else { return text(StatusCode::GONE, "Dev Hub: terminal is gone.") };
    ws.on_upgrade(move |sock| async move {
        let (mut tx, mut rx) = sock.split();
        let (back, mut out) = t.attach();
        if !back.is_empty() && tx.send(Message::Binary(back.into())).await.is_err() { return; }
        let tin = t.clone();
        let mut up = tokio::spawn(async move {
            while let Some(Ok(m)) = rx.next().await {
                match m {
                    Message::Binary(b) => tin.write(b.to_vec()),
                    Message::Text(s) => if let Some(r) = serde_json::from_str::<Value>(s.as_str()).ok().and_then(|v| v["resize"].as_array().cloned()) {
                        tin.resize(r.first().and_then(|x| x.as_u64()).unwrap_or(80) as u16, r.get(1).and_then(|x| x.as_u64()).unwrap_or(24) as u16);
                    },
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        });
        loop {
            tokio::select! {
                m = out.recv() => match m { Ok(b) => if tx.send(Message::Binary(b)).await.is_err() { break }, Err(_) => break },
                _ = &mut up => break,
            }
        }
        up.abort(); let _ = tx.close().await;
    })
}

const MEDIA: [(&str, &str); 9] = [(".png", "image/png"), (".jpg", "image/jpeg"), (".jpeg", "image/jpeg"), (".gif", "image/gif"), (".webp", "image/webp"), (".mp4", "video/mp4"), (".m4v", "video/mp4"), (".mov", "video/quicktime"), (".webm", "video/webm")];
fn mime_of(p: &Path) -> Option<&'static str> { let n = p.to_string_lossy().to_lowercase(); MEDIA.iter().find(|(e, _)| n.ends_with(e)).map(|(_, m)| *m) }

/// Gốc rộng (`~`, tmp) CHỈ an toàn nhờ chốt đuôi media — chốt hai lần, trước và sau realpath,
/// để `x.png` symlink sang `~/.ssh/id_rsa` chết ở đây.
pub fn media_path(roots: &[PathBuf], raw: &str) -> Result<PathBuf, StatusCode> {
    let p = PathBuf::from(raw);
    // abs_clean chặn `..` theo cả `\` — Windows coi đó cũng là dấu phân cách.
    if !p.is_absolute() || !crate::sys::abs_clean(raw) { return Err(StatusCode::FORBIDDEN); }
    let ok = |f: &Path| mime_of(f).is_some() && roots.iter().any(|r| f.starts_with(r));
    if !ok(&p) { return Err(StatusCode::FORBIDDEN); }
    let real = std::fs::canonicalize(&p).map_err(|_| StatusCode::NOT_FOUND)?;
    if !ok(&real) { return Err(StatusCode::FORBIDDEN); }
    Ok(real)
}

async fn file(State(st): State<Arc<AppState>>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let raw = match q.get("f").filter(|s| !s.is_empty()) {
        Some(f) => f.clone(),
        None => match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(q.get("p").map(|s| s.trim_end_matches('=')).unwrap_or("")).ok().and_then(|b| String::from_utf8(b).ok()) { Some(s) => s, None => return text(StatusCode::BAD_REQUEST, "bad path") },
    };
    let real = match media_path(&st.roots, &raw) { Ok(p) => p, Err(c) => return text(c, if c == StatusCode::NOT_FOUND { "gone" } else { "not a media file inside the media roots" }) };
    let hashed = real.starts_with(std::fs::canonicalize(crate::claude::parser::tool_image_dir()).unwrap_or_default()) && real.parent().is_some();
    let w = q.get("w").and_then(|w| w.parse::<u32>().ok()).filter(|w| (200..=2000).contains(w));
    let (real, ty) = match w { Some(w) => match small(&real, w).await { Some(t) => (t, "image/jpeg"), None => (real.clone(), mime_of(&real).unwrap_or("application/octet-stream")) },
        None => (real.clone(), mime_of(&real).unwrap_or("application/octet-stream")) };
    let Ok(mut fh) = tokio::fs::File::open(&real).await else { return text(StatusCode::NOT_FOUND, "gone") };
    let size = match fh.metadata().await { Ok(m) => m.len() as usize, Err(_) => return text(StatusCode::NOT_FOUND, "gone") };
    // Ảnh tool tên theo sha1 nội dung ⇒ không bao giờ đổi, cache hẳn (bản nhẹ của nó cũng vậy).
    let cache = if hashed { "private, max-age=31536000, immutable" } else { "private, max-age=600" };
    // Safari không phát <video> nếu không có 206 cho Range — kể cả file nhỏ.
    let range = h.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|r| r.strip_prefix("bytes=")).and_then(|r| r.split_once('-'));
    if let Some((a, b)) = range {
        if size == 0 { return (StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, format!("bytes */{size}"))]).into_response(); }
        let (start, mut end) = if a.is_empty() { (size.saturating_sub(b.parse().unwrap_or(0)), size - 1) } else { (a.parse().unwrap_or(0), b.parse().map(|x: usize| x.min(size - 1)).unwrap_or(size - 1)) };
        if start > end || start >= size { return (StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, format!("bytes */{size}"))]).into_response(); }
        // `bytes=N-` (mở) thì được trả ngắn hơn: video 500 MB không bị nạp nguyên vào RAM mỗi lần tua.
        if b.is_empty() { end = end.min(start + RANGE_CHUNK - 1); }
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let mut buf = vec![0u8; end - start + 1];
        if fh.seek(std::io::SeekFrom::Start(start as u64)).await.is_err() || fh.read_exact(&mut buf).await.is_err() { return text(StatusCode::NOT_FOUND, "gone"); }
        return Response::builder().status(StatusCode::PARTIAL_CONTENT).header(header::CONTENT_TYPE, ty).header(header::ACCEPT_RANGES, "bytes").header(header::CACHE_CONTROL, cache)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}")).body(Body::from(buf)).unwrap();
    }
    // Stream theo khúc: tải ảnh/video không giữ nguyên file trong RAM suốt thời gian gửi.
    let body = Body::from_stream(stream::unfold(fh, |mut fh| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 256 * 1024];
        match fh.read(&mut buf).await { Ok(0) | Err(_) => None, Ok(n) => { buf.truncate(n); Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(buf)), fh)) } }
    }));
    Response::builder().header(header::CONTENT_TYPE, ty).header(header::ACCEPT_RANGES, "bytes").header(header::CACHE_CONTROL, cache).header(header::CONTENT_LENGTH, size).body(body).unwrap()
}

/// Bản nhẹ cho điện thoại (đo: ảnh tool trung bình 264 KB PNG; JPEG q70 ≤1000px còn ~1/3) — qua 4G đó là
/// phần nặng nhất mỗi lần mở chat. `sips` có sẵn trên macOS; cache theo đường dẫn+mtime+cỡ nên file sửa là ra bản mới.
/// Không làm cho: file nhỏ, GIF (động), WebP, PNG trong suốt (JPEG không có alpha ⇒ nền đen). Lỗi gì cũng trả None ⇒ gửi bản gốc.
async fn small(src: &Path, w: u32) -> Option<PathBuf> {
    static SIPS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let meta = tokio::fs::metadata(src).await.ok()?;
    let ext = src.extension()?.to_string_lossy().to_lowercase();
    if meta.len() < 120 * 1024 || !["png", "jpg", "jpeg"].contains(&ext.as_str()) { return None; }
    let (iw, ih) = crate::imgsize::dims(src)?;
    if iw.max(ih) <= w && ext != "png" { return None; }
    let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let key = sha1_smol::Sha1::from(format!("{}|{mtime}|{}|{w}", src.display(), meta.len())).digest().to_string();
    let dir = std::env::temp_dir().join("devhub-thumbs"); let out = dir.join(format!("{key}.jpg")); let skip = dir.join(format!("{key}.skip"));
    if tokio::fs::metadata(&out).await.is_ok() { return Some(out); }
    if tokio::fs::metadata(&skip).await.is_ok() { return None; }
    let _slot = SIPS.acquire().await.ok()?;
    if tokio::fs::metadata(&out).await.is_ok() { return Some(out); }
    tokio::fs::create_dir_all(&dir).await.ok()?;
    // Ảnh chụp màn hình hay là RGBA mà đục hết (108/300 ảnh tool gần nhất) ⇒ phải decode mới biết; ảnh trong suốt
    // thật thì ghi `.skip` để lần sau khỏi decode lại.
    if ext == "png" {
        let p = src.to_path_buf();
        let alpha = tokio::task::spawn_blocking(move || { let mut head = vec![0u8; 64 * 1024]; use std::io::Read;
            let n = std::fs::File::open(&p).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
            crate::imgsize::png_alpha(&head[..n]) && !crate::imgsize::png_opaque(&p) }).await.unwrap_or(true);
        if alpha { let _ = tokio::fs::write(&skip, b"").await; return None; }
    }
    // Ghi ra tên tạm rồi rename: hai request cùng ảnh không bao giờ đọc phải file đang ghi dở.
    let tmp = dir.join(format!("{key}.{}.tmp.jpg", rand::random::<u32>()));
    let ok = crate::sys::tokio_command("/usr/bin/sips").args(["-s", "format", "jpeg", "-s", "formatOptions", "70", "-Z", &w.to_string()]).arg(src).arg("--out").arg(&tmp)
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().await.map(|s| s.success()).unwrap_or(false);
    let small_enough = ok && tokio::fs::metadata(&tmp).await.map(|m| m.len() < meta.len()).unwrap_or(false);
    if !small_enough { let _ = tokio::fs::remove_file(&tmp).await; return None; }
    tokio::fs::rename(&tmp, &out).await.ok()?;
    Some(out)
}

/// Xem file chữ từ điện thoại (bấm đường dẫn trong chat). Gốc KHÔNG phải `~` như media — không chốt đuôi
/// thì `~/.ssh/id_rsa` cũng là "file chữ". Chỉ file trong project đã đăng ký (sau realpath: symlink trỏ ra
/// ngoài chết ở đây), trừ tên kiểu khoá/secret; chỉ đọc, cắt ở TEXT_MAX.
async fn text_file(State(st): State<Arc<AppState>>, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !st.authed(&h) { return text(StatusCode::UNAUTHORIZED, "Dev Hub: bad or missing token."); }
    let Some(raw) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(q.get("p").map(|s| s.trim_end_matches('=')).unwrap_or("")).ok().and_then(|b| String::from_utf8(b).ok()) else { return text(StatusCode::BAD_REQUEST, "bad path") };
    if !crate::sys::abs_clean(&raw) { return text(StatusCode::FORBIDDEN, "absolute paths only"); }
    let Some(v) = ask(&st, |reply| Cmd::Sessions { limit: 1, per_project: 0, reply }).await else { return text(StatusCode::SERVICE_UNAVAILABLE, "hub down") };
    let roots: Vec<PathBuf> = v["projects"].as_array().map(|a| a.iter().filter_map(|p| p["rootPath"].as_str()).filter_map(|r| std::fs::canonicalize(r).ok()).collect()).unwrap_or_default();
    let Ok(real) = std::fs::canonicalize(&raw) else { return text(StatusCode::NOT_FOUND, "gone") };
    if !roots.iter().any(|r| real.starts_with(r)) { return text(StatusCode::FORBIDDEN, "Only files inside a Dev Hub project can be viewed."); }
    let name = real.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let secret = name.starts_with(".env") || name.starts_with("id_rsa") || name.starts_with("id_ed25519") || name == ".netrc" || name == "credentials.json"
        || [".pem", ".key", ".p12", ".pfx", ".keystore", ".jks"].iter().any(|e| name.ends_with(e));
    if secret { return text(StatusCode::FORBIDDEN, "That looks like a key or secret — not shown."); }
    let res = tokio::task::spawn_blocking(move || -> std::io::Result<Option<(Vec<u8>, u64)>> {
        use std::io::Read;
        let f = std::fs::File::open(&real)?; let m = f.metadata()?; if !m.is_file() { return Ok(None); }
        let mut buf = Vec::new(); f.take(TEXT_MAX as u64).read_to_end(&mut buf)?; Ok(Some((buf, m.len())))
    }).await;
    let (buf, size) = match res { Ok(Ok(Some(x))) => x, Ok(Ok(None)) => return text(StatusCode::NOT_FOUND, "not a file"), _ => return text(StatusCode::NOT_FOUND, "gone") };
    if buf[..buf.len().min(8192)].contains(&0) { return text(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Binary file — not shown."); }
    ([(header::CACHE_CONTROL, "no-store")], Json(json!({"path":raw,"text":String::from_utf8_lossy(&buf),"size":size,"truncated":size as usize > buf.len()}))).into_response()
}
const TEXT_MAX: usize = 1 << 20;

/// Trần một lần trả Range mở (`bytes=N-`).
const RANGE_CHUNK: usize = 4 * 1024 * 1024;

#[allow(dead_code)]
fn _uri(_: Uri) {}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn passcode() { assert!(passcode_ok("1234")); assert!(!passcode_ok("230")); assert!(passcode_ok("abcdefgh")); assert!(!passcode_ok("abc defgh")); }
    // Tạo symlink trên Windows cần quyền Developer Mode ⇒ test này chỉ chạy trên Unix.
    #[cfg(unix)]
    #[test]
    fn media_chan_duoi_va_symlink() {
        let d = std::env::temp_dir().join(format!("dh-test-{}", std::process::id())); std::fs::create_dir_all(&d).unwrap();
        let secret = d.join("secret.txt"); std::fs::write(&secret, "x").unwrap();
        let link = d.join("x.png"); let _ = std::fs::remove_file(&link); std::os::unix::fs::symlink(&secret, &link).unwrap();
        let roots = vec![std::fs::canonicalize(&d).unwrap(), d.clone()];
        assert_eq!(media_path(&roots, secret.to_str().unwrap()), Err(StatusCode::FORBIDDEN));
        assert_eq!(media_path(&roots, link.to_str().unwrap()), Err(StatusCode::FORBIDDEN));
        let real = d.join("ok.png"); std::fs::write(&real, "p").unwrap();
        assert!(media_path(&roots, real.to_str().unwrap()).is_ok());
        assert_eq!(media_path(&roots, "/etc/../etc/a.png"), Err(StatusCode::FORBIDDEN));
    }
}
