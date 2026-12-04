mod claude;
mod codex;
mod config;
mod hub;
mod ports;
mod git;
mod agents;
mod cli;
mod totp;
mod vpn;
mod server;
mod store;
mod window;
mod notify;

use std::net::SocketAddr;

/// App mở từ Finder/Dock chỉ có PATH tối thiểu (`/usr/bin:/bin…`), trong khi `claude` và wrapper cần
/// node/bun… của shell đăng nhập. Hỏi shell một lần lúc khởi động — PHẢI trước khi có thread nào.
fn adopt_login_path() {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    if let Ok(o) = std::process::Command::new(&shell).args(["-lc", "printf %s \"$PATH\""]).output() {
        let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
        // SAFETY: gọi đầu `main`, chưa thread nào được tạo nên không ai đọc env cùng lúc.
        if o.status.success() && p.contains('/') { unsafe { std::env::set_var("PATH", p) }; }
    }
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

    let focus_tx = hub_tx.clone();
    let shutdown = move |rt: &tokio::runtime::Runtime| {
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
    window::run(format!("{origin}/api/desktop?k={key}"), origin, move |f| { let _ = focus_tx.send(hub::Cmd::Focus(f)); }, move || shutdown(&rt));
}
