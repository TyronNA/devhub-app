// Bản release Windows là app GUI: không bật cửa sổ console đi kèm. Log đi vào devhub.log (log_to_file).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod claude;
mod codex;
mod config;
mod hub;
mod imgsize;
mod ports;
mod quota;
mod git;
mod agents;
mod cli;
mod totp;
mod vpn;
mod unlock;
mod server;
mod sql;
mod store;
mod term;
mod window;
#[cfg(any(target_os = "macos", windows))]
mod chromium;
mod notify;
mod sys;

use std::net::SocketAddr;

/// App mở từ Finder/Dock chỉ có PATH tối thiểu (`/usr/bin:/bin…`), trong khi `claude` và wrapper cần
/// node/bun… của shell đăng nhập. Hỏi shell một lần lúc khởi động — PHẢI trước khi có thread nào.
#[cfg(windows)]
fn adopt_login_path() {}
#[cfg(not(windows))]
fn adopt_login_path() {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    if let Ok(o) = std::process::Command::new(&shell).args(["-lc", "printf %s \"$PATH\""]).output() {
        let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
        // SAFETY: gọi đầu `main`, chưa thread nào được tạo nên không ai đọc env cùng lúc.
        if o.status.success() && p.contains('/') { unsafe { std::env::set_var("PATH", p) }; }
    }
}

#[cfg(not(windows))]
unsafe extern "C" { fn dup2(a: i32, b: i32) -> i32; fn isatty(fd: i32) -> i32; }
// Windows: stderr của Rust hỏi GetStdHandle mỗi lần ghi ⇒ SetStdHandle là đủ chuyển hướng (dup2 của CRT thì không).
#[cfg(windows)]
unsafe extern "system" { fn GetStdHandle(n: u32) -> *mut std::ffi::c_void; fn SetStdHandle(n: u32, h: *mut std::ffi::c_void) -> i32; }
#[cfg(windows)]
const STD_ERROR_HANDLE: u32 = -12i32 as u32;
/// Mở từ Finder/launchd thì stderr đi vào hư không: mọi `eprintln!` (lỗi ghi file, login bị từ chối,
/// panic) mất sạch. Chạy trong terminal thì để nguyên. File > 5 MB thì xoay sang `.1`.
fn log_to_file(dir: &std::path::Path) {
    #[cfg(not(windows))]
    if unsafe { isatty(2) } == 1 { return; }
    // App GUI mở từ Explorer không có stderr (handle null); bản debug là app console ⇒ để in ra terminal.
    #[cfg(windows)]
    if !unsafe { GetStdHandle(STD_ERROR_HANDLE) }.is_null() { return; }
    let f = dir.join("devhub.log");
    if std::fs::metadata(&f).map(|m| m.len() > 5 << 20).unwrap_or(false) { let _ = std::fs::rename(&f, dir.join("devhub.log.1")); }
    let _ = std::fs::create_dir_all(dir);
    let Ok(h) = std::fs::OpenOptions::new().create(true).append(true).open(&f) else { return };
    #[cfg(not(windows))]
    { use std::os::unix::io::IntoRawFd; unsafe { dup2(h.into_raw_fd(), 2); } }
    #[cfg(windows)]
    { use std::os::windows::io::IntoRawHandle; unsafe { SetStdHandle(STD_ERROR_HANDLE, h.into_raw_handle()); } }
    let when = if cfg!(windows) { String::new() } else { sys::command("date").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default() };
    eprintln!("==== devhub {} pid {} — {when}", env!("CARGO_PKG_VERSION"), std::process::id());
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| { let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0); eprintln!("devhub: PANIC (unix {t})"); prev(i); }));
}

/// Đã có Dev Hub giữ port này (LaunchAgent mở sẵn, rồi người dùng bấm app trong Finder) ⇒ nhờ bản đó
/// hiện cửa sổ và thoát, TRƯỚC khi đụng vào store. Port bị thứ khác giữ thì để luồng cũ lo.
fn hand_over(port: u16) -> bool {
    use std::io::{Read, Write};
    let Ok(mut c) = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), std::time::Duration::from_millis(500)) else { return false };
    let _ = c.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    if c.write_all(b"POST /api/show HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").is_err() { return false; }
    let mut r = String::new(); let _ = c.read_to_string(&mut r);
    r.starts_with("HTTP/1.1 200") && r.contains("devhub")
}

fn lan_ip() -> Option<String> {
    // Không gửi gì đi: connect UDP chỉ để hỏi kernel route ra LAN dùng địa chỉ nào.
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?; s.connect("192.168.1.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip().to_string();
    let private = ip.starts_with("10.") || ip.starts_with("192.168.") || (ip.starts_with("172.") && ip.split('.').nth(1).and_then(|x| x.parse::<u8>().ok()).map(|n| (16..=31).contains(&n)).unwrap_or(false));
    private.then_some(ip)
}

fn main() {
    adopt_login_path();
    let args: Vec<String> = std::env::args().collect();
    let headless = args.iter().any(|a| a == "--headless");
    let data = config::data_dir();
    let mut cfg = config::load(&data);
    if let Some(i) = args.iter().position(|a| a == "--port") { if let Some(p) = args.get(i + 1).and_then(|x| x.parse().ok()) { cfg.port = p; } }
    if args.iter().any(|a| a == "--lan") { cfg.lan = true; }
    if !headless {
        log_to_file(&data.join("devhub"));
        if cfg.port != 0 && hand_over(cfg.port) { eprintln!("devhub: đã có bản đang chạy ở port {} — đưa cửa sổ đó lên rồi thoát", cfg.port); return; }
    }
    // Không passcode hợp lệ thì không mở ra LAN: cả mạng chạm được một endpoint chạy CLI.
    let lan = cfg.lan && server::passcode_ok(&cfg.passcode);
    if cfg.lan && !lan { eprintln!("devhub: chưa có passcode hợp lệ (4 số, hoặc ≥8 ký tự) trong config.json — chỉ nghe trên loopback"); }

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio");
    let (hub_tx, state, port) = rt.block_on(async {
        let hub_tx = hub::start(cfg.clone(), data.clone());
        let token = server::load_token(&data.join("devhub"));
        let state = server::AppState::new(hub_tx.clone(), token, data.join("devhub").join("mobile-token"), cfg.passcode.clone(), hub::attachment_dir(&data));
        let host = if lan { "0.0.0.0" } else { "127.0.0.1" };
        let listener = match tokio::net::TcpListener::bind((host, cfg.port)).await {
            Ok(l) => l,
            Err(e) => { eprintln!("devhub: port {} bận ({e}) — dùng port ngẫu nhiên, link điện thoại sẽ khác", cfg.port); tokio::net::TcpListener::bind((host, 0)).await.expect("bind") }
        };
        let port = listener.local_addr().unwrap().port();
        let app = server::router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { if let Err(e) = axum::serve(listener, app).await { eprintln!("devhub: server dừng: {e}"); } });
        (hub_tx, state, port)
    });
    eprintln!("devhub: http://127.0.0.1:{port}  (data: {})", data.display());
    if lan { if let Some(ip) = lan_ip() { eprintln!("devhub: điện thoại → http://{ip}:{port}"); } }

    let focus_tx = hub_tx.clone(); let run_tx = hub_tx.clone();
    let shutdown = move |rt: &tokio::runtime::Runtime| {
        eprintln!("devhub: tắt êm — ghi store, đóng CLI");
        term::kill_all();
        rt.block_on(async {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if hub_tx.send(hub::Cmd::Shutdown { reply: tx }).is_ok() { let _ = tokio::time::timeout(std::time::Duration::from_secs(3), rx).await; }
            // Cho kill_tree kịp TERM con cháu của các process claude.
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        });
    };
    if headless {
        rt.block_on(async { let _ = tokio::signal::ctrl_c().await; });
        shutdown(&rt);
        return;
    }
    let key = uuid::Uuid::new_v4().simple().to_string();
    *state.desktop_key.lock().unwrap() = Some(key.clone());
    let origin = format!("http://127.0.0.1:{port}");
    let running = move || { let (tx, rx) = tokio::sync::oneshot::channel(); if run_tx.send(hub::Cmd::Running { reply: tx }).is_err() { return 0; } rx.blocking_recv().unwrap_or(0) };
    let st = state.clone();
    window::run(format!("{origin}/api/desktop?k={key}"), origin, move |f| { let _ = focus_tx.send(hub::Cmd::Focus(f)); }, running, move || shutdown(&rt), move |f| { *st.show.lock().unwrap() = Some(f); });
}
