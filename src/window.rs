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

pub enum Ui { Open(String), Show, Quit, QuitNow, MemCheck, Respawn, Drag, Zoom }

/// WKWebView rò surface đồ hoạ trong tiến trình WebContent (đo: ~300 MB/giờ lúc chat stream, 1,5 GB sau nửa ngày ⇒
/// cuộn lag); reload trang KHÔNG nhả (đo 1009→983 MB), chỉ chết tiến trình mới nhả — lỗi WebKit, app khác cũng dính
/// (monocode #1171). Nên vượt ngưỡng lúc cửa sổ không dùng thì giết WebContent rồi load lại: WebKit tự dựng tiến trình mới.
#[cfg(target_os = "macos")]
mod recycle {
    use objc2::{msg_send, sel};
    /// Footprint TỔNG (đồ hoạ + malloc); bản mới ~400 MB, đồ hoạ ~600 MB ≈ tổng ~1,15 GB.
    pub const LIMIT: u64 = 1200 << 20;
    pub const IDLE: std::time::Duration = std::time::Duration::from_secs(180);
    unsafe extern "C" { fn proc_pid_rusage(pid: i32, flavor: i32, buf: *mut u64) -> i32; fn kill(pid: i32, sig: i32) -> i32; }
    /// `_webProcessIdentifier` là SPI (có từ macOS 10.11) — hỏi `respondsToSelector:` trước, gửi selector lạ là abort.
    pub fn pid(wv: &wry::WebView) -> Option<i32> {
        use wry::WebViewExtMacOS;
        let w = wv.webview();
        let ok: bool = unsafe { msg_send![&*w, respondsToSelector: sel!(_webProcessIdentifier)] };
        let p: i32 = if ok { unsafe { msg_send![&*w, _webProcessIdentifier] } } else { 0 };
        (p > 0).then_some(p)
    }
    /// rusage_info_v0: uuid (2×u64) rồi 7 trường u64 ⇒ `ri_phys_footprint` ở u64 thứ 9 — đúng số `footprint` in ra.
    pub fn footprint(pid: i32) -> Option<u64> { let mut b = [0u64; 40]; (unsafe { proc_pid_rusage(pid, 0, b.as_mut_ptr()) } == 0).then_some(b[9]) }
    pub fn kill9(pid: i32) { unsafe { kill(pid, 9); } }
}
/// Hàm gọi từ thread khác để đưa cửa sổ lên (bản thứ hai của app mở ra thì gọi cái này rồi thoát).
pub type Shower = Box<dyn Fn() + Send + Sync>;

/// × chỉ ẩn cửa sổ: server, điện thoại và các lượt đang chạy sống tiếp — đóng cửa sổ mà tắt cả app là
/// mất kết nối từ xa. Thoát thật chỉ qua ⌘Q (hỏi lại nếu còn chat chạy) hoặc macOS terminate.
pub fn run(url: String, origin: String, on_focus: impl Fn(bool) + 'static, running: impl Fn() -> usize + 'static, on_exit: impl FnOnce() + 'static, set_show: impl FnOnce(Shower)) -> ! {
    // Bấm thông báo (main thread, delegate) ⇒ user event ⇒ chạy JS mở đúng chat trong cửa sổ này.
    let event_loop = EventLoopBuilder::<Ui>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    crate::notify::init(Box::new(move |k| { let _ = proxy.send_event(Ui::Open(k)); }));
    let p = event_loop.create_proxy(); set_show(Box::new(move || { let _ = p.send_event(Ui::Show); }));
    // SIGTERM (scripts/restart-app.sh sau release) ⇒ cùng đường với "vẫn thoát": ghi store, đóng CLI. Không bắt thì
    // mặc định là chết ngang; còn ⌘Q giả bằng AppleScript thì kẹt ở hộp thoại hỏi vì chat gọi restart đang chạy.
    #[cfg(unix)]
    { let p = event_loop.create_proxy(); std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        rt.block_on(async { if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) { s.recv().await; let _ = p.send_event(Ui::QuitNow); } });
    }); }
    // WKWebView không tự có phím Cmd+C/V/Z/A: phải có menu Edit với item định sẵn.
    #[cfg(target_os = "macos")]
    let _menu = {
        use muda::{Menu, PredefinedMenuItem as P, Submenu};
        use muda::accelerator::{Accelerator, Code, Modifiers};
        // Không dùng P::quit: `terminate:` thoát thẳng, không hỏi dù còn chat đang chạy.
        let quit = muda::MenuItem::with_id("quit", "Quit Dev Hub", true, Some(Accelerator::new(Modifiers::META, Code::KeyQ)));
        let p = event_loop.create_proxy();
        muda::MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: muda::MenuEvent| { if e.id == "quit" { let _ = p.send_event(Ui::Quit); } })));
        let app = Submenu::with_items("Dev Hub", true, &[&P::hide(None), &P::separator(), &quit]).ok();
        let edit = Submenu::with_items("Edit", true, &[&P::undo(None), &P::redo(None), &P::separator(), &P::cut(None), &P::copy(None), &P::paste(None), &P::select_all(None)]).ok();
        let win = Submenu::with_items("Window", true, &[&P::minimize(None), &P::close_window(None)]).ok();
        let menu = Menu::new();
        for s in [app.as_ref(), edit.as_ref(), win.as_ref()].into_iter().flatten() { let _ = menu.append(s); }
        menu.init_for_nsapp();
        menu
    };
    let window = WindowBuilder::new().with_title("Dev Hub").with_inner_size(LogicalSize::new(1080.0, 820.0)).with_min_inner_size(LogicalSize::new(380.0, 480.0));
    // Thanh tiêu đề trong suốt, trang phủ tới mép trên như VS Code; WKWebView nuốt chuột ở vùng đó nên kéo cửa sổ
    // phải đi qua ipc "drag" (bridge.js). Nút đèn dời xuống giữa header của trang.
    #[cfg(target_os = "macos")]
    let window = { use tao::platform::macos::WindowBuilderExtMacOS;
        window.with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true) };
    let window = window
        .build(&event_loop).expect("không tạo được cửa sổ");
    // Fullscreen native luôn tự ẩn menu bar (presentation options do hệ thống đề xuất, tao chuyền nguyên) ⇒ bỏ hẳn:
    // FullScreenNone biến nút xanh thành zoom — cửa sổ phủ màn hình mà menu bar + Dock vẫn đứng yên.
    #[cfg(target_os = "macos")]
    { use tao::platform::macos::WindowExtMacOS; use objc2::{msg_send, runtime::AnyObject};
      let w = window.ns_window() as *mut AnyObject;
      unsafe { let b: usize = msg_send![w, collectionBehavior]; let _: () = msg_send![w, setCollectionBehavior: (b & !(1 << 7)) | (1 << 9)]; } }
    // Toolbar rỗng kiểu Unified: thanh tiêu đề cao ~52px, AppKit tự căn nút đèn giữa — `with_traffic_light_inset`
    // không dời được trục y trên macOS 26 (đo: y=14 hay 28 vẫn một chỗ).
    #[cfg(target_os = "macos")]
    { use tao::platform::macos::WindowExtMacOS; use objc2::{msg_send, class, runtime::AnyObject};
      let w = window.ns_window() as *mut AnyObject;
      unsafe { let tb: *mut AnyObject = msg_send![class!(NSToolbar), new]; let _: () = msg_send![w, setToolbar: tb]; let _: () = msg_send![w, setToolbarStyle: 3isize]; } }
    let o = origin.clone();
    let home = format!("{origin}/");
    let _webview = WebViewBuilder::new()
        .with_url(url)
        // Bật cả bản release: rò bộ nhớ đồ hoạ chỉ hiện sau hàng giờ dùng thật, soi bằng Safari › Develop › Layers.
        .with_devtools(true)
        // Trang xác nhận "vẫn thoát" qua window.ipc — chỉ cửa sổ này có, điện thoại không thoát được app.
        .with_ipc_handler({ let p = event_loop.create_proxy(); move |r| { let _ = p.send_event(match r.body().as_str() { "quit-now" => Ui::QuitNow, "drag" => Ui::Drag, "zoom" => Ui::Zoom, _ => return }); } })
        .with_new_window_req_handler(move |u, _| { open_external(&o, &u); NewWindowResponse::Deny })
        // Trang lạ không được chiếm cửa sổ (link markdown bấm thẳng, không qua window.open).
        .with_navigation_handler(move |u| { if u.starts_with(&origin) || u.starts_with("about:") { true } else { open_external(&origin, &u); false } })
        .build(&window).expect("không tạo được webview");
    let mut on_exit = Some(on_exit);
    #[cfg(target_os = "macos")]
    { let p = event_loop.create_proxy(); std::thread::spawn(move || loop { std::thread::sleep(std::time::Duration::from_secs(60)); if p.send_event(Ui::MemCheck).is_err() { break } }); }
    // Rời cửa sổ từ lúc nào; None = đang dùng. Chỉ thay WebContent khi bỏ đi đủ lâu: tải lại mất chỗ cuộn. Khởi đầu
    // là "đã rời": mở app mà cửa sổ chưa từng được focus thì không có Focused(false) nào để bắt đầu đếm.
    let mut away = Some(std::time::Instant::now());
    let proxy = event_loop.create_proxy();
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        let show = |w: &tao::window::Window| { w.set_visible(true); w.set_minimized(false); w.set_focus(); };
        match event {
            Event::WindowEvent { event: WindowEvent::Focused(f), .. } => { away = (!f).then(std::time::Instant::now); on_focus(f) }
            #[cfg(target_os = "macos")]
            Event::UserEvent(Ui::MemCheck) => {
                if !away.is_some_and(|t| t.elapsed() >= recycle::IDLE) { return }
                let Some(pid) = recycle::pid(&_webview) else { return };
                let Some(fp) = recycle::footprint(pid).filter(|&b| b > recycle::LIMIT) else { return };
                eprintln!("devhub: WebContent {pid} footprint {} MB > {} MB — thay tiến trình", fp >> 20, recycle::LIMIT >> 20);
                // Lưu chữ đang gõ trước (saveState có debounce 250 ms); load lại sau khi WebKit đã biết tiến trình chết.
                let _ = _webview.evaluate_script("typeof saveState==='function'&&saveState()");
                let p = proxy.clone();
                std::thread::spawn(move || { std::thread::sleep(std::time::Duration::from_millis(500)); recycle::kill9(pid);
                    std::thread::sleep(std::time::Duration::from_millis(1500)); let _ = p.send_event(Ui::Respawn); });
            }
            // URL ban đầu `/api/desktop?k=` dùng một lần; cookie đã nằm ở tiến trình Networking (không chết theo) ⇒ về `/`.
            Event::UserEvent(Ui::Respawn) => { let _ = _webview.load_url(&home); }
            #[cfg(not(target_os = "macos"))]
            Event::UserEvent(Ui::MemCheck) => {}
            Event::UserEvent(Ui::Open(k)) => {
                show(&window);
                // Chỉ chuyền "provider|id" dạng JSON string: không bao giờ ghép chuỗi thô vào JS.
                let _ = _webview.evaluate_script(&format!("window.devhubOpen&&window.devhubOpen({})", serde_json::to_string(&k).unwrap_or_default()));
            }
            Event::UserEvent(Ui::Show) | Event::Reopen { .. } => show(&window),
            Event::UserEvent(Ui::Quit) => {
                let n = running();
                if n == 0 { *flow = ControlFlow::Exit; }
                else { show(&window); let _ = _webview.evaluate_script(&format!("window.devhubConfirmQuit&&window.devhubConfirmQuit({n})")); }
            }
            Event::UserEvent(Ui::QuitNow) => *flow = ControlFlow::Exit,
            Event::UserEvent(Ui::Drag) => { let _ = window.drag_window(); }
            Event::UserEvent(Ui::Zoom) => window.set_maximized(!window.is_maximized()),
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => { window.set_visible(false); away.get_or_insert_with(std::time::Instant::now); on_focus(false); }
            // Mọi đường thoát (⌘Q, Dock Quit, logout = `terminate:`) đều đi qua đây: tắt êm ở MỘT chỗ.
            Event::LoopDestroyed => { if let Some(f) = on_exit.take() { f(); } }
            _ => {}
        }
    })
}
