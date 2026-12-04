//! Cửa sổ desktop: tao + wry (lớp dưới của Tauri) — WebView của hệ điều hành load đúng trang mà
//! điện thoại load. Không bundler, không IPC riêng: mọi thứ đi qua HTTP như trang mobile.
use base64::Engine;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, WebViewBuilder};

/// `window.open` từ bridge: link ngoài ra trình duyệt mặc định; `/api/file?p=` (người dùng bấm vào
/// đường dẫn trong chat) mở bằng app mặc định của file — cửa sổ này là máy của chính người dùng.
fn open_external(origin: &str, url: &str) {
    let target = if let Some(rest) = url.strip_prefix(&format!("{origin}/api/file?")) {
        let p = rest.split('&').find_map(|kv| kv.strip_prefix("p=")).unwrap_or("");
        let Some(path) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(p.trim_end_matches('=')).ok().and_then(|b| String::from_utf8(b).ok()) else { return };
        if !std::path::Path::new(&path).is_absolute() || !std::path::Path::new(&path).exists() { return; }
        path
    } else if url.starts_with("https://") || url.starts_with("http://") { url.to_string() } else { return };
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(opener).arg(target).spawn();
}

pub fn run(url: String, origin: String, on_focus: impl Fn(bool) + 'static, on_close: impl FnOnce() + 'static) -> ! {
    // Bấm thông báo (main thread, delegate) ⇒ user event ⇒ chạy JS mở đúng chat trong cửa sổ này.
    let event_loop = EventLoopBuilder::<String>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    crate::notify::init(Box::new(move |k| { let _ = proxy.send_event(k); }));
    // WKWebView không tự có phím Cmd+C/V/Z/A: phải có menu Edit với item định sẵn.
    #[cfg(target_os = "macos")]
    let _menu = {
        use muda::{Menu, PredefinedMenuItem as P, Submenu};
        let app = Submenu::with_items("Dev Hub", true, &[&P::hide(None), &P::separator(), &P::quit(None)]).ok();
        let edit = Submenu::with_items("Edit", true, &[&P::undo(None), &P::redo(None), &P::separator(), &P::cut(None), &P::copy(None), &P::paste(None), &P::select_all(None)]).ok();
        let win = Submenu::with_items("Window", true, &[&P::minimize(None), &P::close_window(None)]).ok();
        let menu = Menu::new();
        for s in [app.as_ref(), edit.as_ref(), win.as_ref()].into_iter().flatten() { let _ = menu.append(s); }
        menu.init_for_nsapp();
        menu
    };
    let window = WindowBuilder::new().with_title("Dev Hub").with_inner_size(LogicalSize::new(1080.0, 820.0)).with_min_inner_size(LogicalSize::new(380.0, 480.0))
        .build(&event_loop).expect("không tạo được cửa sổ");
    let o = origin.clone();
    let _webview = WebViewBuilder::new()
        .with_url(url)
        .with_devtools(cfg!(debug_assertions))
        .with_new_window_req_handler(move |u, _| { open_external(&o, &u); NewWindowResponse::Deny })
        // Trang lạ không được chiếm cửa sổ (link markdown bấm thẳng, không qua window.open).
        .with_navigation_handler(move |u| { if u.starts_with(&origin) || u.starts_with("about:") { true } else { open_external(&origin, &u); false } })
        .build(&window).expect("không tạo được webview");
    let mut on_close = Some(on_close);
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent { event: WindowEvent::Focused(f), .. } => on_focus(f),
            Event::UserEvent(k) => {
                window.set_visible(true); window.set_minimized(false); window.set_focus();
                // Chỉ chuyền "provider|id" dạng JSON string: không bao giờ ghép chuỗi thô vào JS.
                let _ = _webview.evaluate_script(&format!("window.devhubOpen&&window.devhubOpen({})", serde_json::to_string(&k).unwrap_or_default()));
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => { if let Some(f) = on_close.take() { f(); } *flow = ControlFlow::Exit; }
            _ => {}
        }
    })
}
