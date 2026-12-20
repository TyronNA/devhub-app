//! Cửa sổ desktop: tao + Chromium (CEF, xem cef.rs) load đúng trang mà điện thoại load. Không bundler, không
//! IPC riêng ngoài `devhub-ipc:` (drag/zoom/quit): mọi thứ đi qua HTTP như trang mobile.
use base64::Engine;
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;

/// `window.open` từ bridge: link ngoài ra trình duyệt mặc định; `/api/file?p=` (người dùng bấm vào
/// đường dẫn trong chat) mở bằng app mặc định của file — cửa sổ này là máy của chính người dùng.
pub fn open_external(origin: &str, url: &str) {
    let target = if let Some(rest) = url.strip_prefix(&format!("{origin}/api/file?")) {
        let p = rest.split('&').find_map(|kv| kv.strip_prefix("p=")).unwrap_or("");
        let Some(path) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(p.trim_end_matches('=')).ok().and_then(|b| String::from_utf8(b).ok()) else { return };
        if !std::path::Path::new(&path).is_absolute() || !std::path::Path::new(&path).exists() { return; }
        path
    } else if url.starts_with("https://") || url.starts_with("http://") { url.to_string() } else { return };
    let _ = crate::agents::spawn_reaped(crate::sys::opener(target));
}

/// `Pump(ms)`: CEF xin chạy do_message_loop_work sau ms (≤0 = ngay). `Menu(b64)`: menu chuột phải native của trang
/// (bridge.js `nativeMenu`), `MenuPick(i)`: mục thứ i được chọn.
pub enum Ui { Open(String), Show, Quit, QuitNow, Drag, Zoom, DevTools, Pump(i64), Menu(String), MenuPick(usize) }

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
    // Menu chuột phải native (Ui::Menu) chọn mục ⇒ "ctx:i"; trên macOS còn menu bar (quit/devtools).
    { let p = event_loop.create_proxy();
      muda::MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: muda::MenuEvent| { let _ = p.send_event(if e.id == "quit" { Ui::Quit } else if e.id == "devtools" { Ui::DevTools }
            else if let Some(i) = e.id.0.strip_prefix("ctx:").and_then(|i| i.parse().ok()) { Ui::MenuPick(i) } else { return }); }))); }
    // Phím Cmd+C/V/Z/A đi qua menu Edit (selector copy:/paste:… tới view đang focus), không có menu là mất.
    // Windows: Chromium tự xử Ctrl+C/V; Ctrl+Q / Ctrl+Shift+I do trang gửi qua ipc (bridge.js) ⇒ không cần menu bar.
    #[cfg(target_os = "macos")]
    let _menu = {
        use muda::{Menu, PredefinedMenuItem as P, Submenu};
        use muda::accelerator::{Accelerator, Code, Modifiers};
        // Không dùng P::quit: `terminate:` thoát thẳng, không hỏi dù còn chat đang chạy.
        let quit = muda::MenuItem::with_id("quit", "Quit Dev Hub", true, Some(Accelerator::new(Modifiers::META, Code::KeyQ)));
        let dev = muda::MenuItem::with_id("devtools", "Developer Tools", true, Some(Accelerator::new(Modifiers::META | Modifiers::ALT, Code::KeyI)));
        let app = Submenu::with_items("Dev Hub", true, &[&P::hide(None), &P::separator(), &quit]).ok();
        let edit = Submenu::with_items("Edit", true, &[&P::undo(None), &P::redo(None), &P::separator(), &P::cut(None), &P::copy(None), &P::paste(None), &P::select_all(None)]).ok();
        let win = Submenu::with_items("Window", true, &[&P::minimize(None), &P::close_window(None), &P::separator(), &dev]).ok();
        let menu = Menu::new();
        for s in [app.as_ref(), edit.as_ref(), win.as_ref()].into_iter().flatten() { let _ = menu.append(s); }
        menu.init_for_nsapp();
        menu
    };
    let window = WindowBuilder::new().with_title("Dev Hub").with_inner_size(LogicalSize::new(1080.0, 820.0)).with_min_inner_size(LogicalSize::new(380.0, 480.0));
    // macOS lấy icon từ bundle; Windows thì cửa sổ/taskbar cần icon gắn tay.
    #[cfg(windows)]
    let window = window.with_window_icon(app_icon());
    // Thanh tiêu đề trong suốt, trang phủ tới mép trên như VS Code; view của trang nuốt chuột ở vùng đó nên kéo cửa sổ
    // phải đi qua ipc "drag" (bridge.js). Nút đèn dời xuống giữa header của trang.
    #[cfg(target_os = "macos")]
    let window = { use tao::platform::macos::WindowBuilderExtMacOS;
        window.with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true) };
    let window = window
        .build(&event_loop).expect("không tạo được cửa sổ");
    // Toolbar rỗng kiểu Unified: thanh tiêu đề cao ~52px, AppKit tự căn nút đèn giữa — `with_traffic_light_inset`
    // không dời được trục y trên macOS 26 (đo: y=14 hay 28 vẫn một chỗ).
    #[cfg(target_os = "macos")]
    { use tao::platform::macos::WindowExtMacOS; use objc2::{msg_send, class, runtime::AnyObject};
      let w = window.ns_window() as *mut AnyObject;
      unsafe { let tb: *mut AnyObject = msg_send![class!(NSToolbar), new]; let _: () = msg_send![w, setToolbar: tb]; let _: () = msg_send![w, setToolbarStyle: 3isize]; } }
    let mut on_exit = Some(on_exit);
    let slot = crate::chromium::Slot::default();
    // CEF sau khi tao đã tạo NSApp (vá lên TaoApp). Thiếu framework thì cửa sổ trống nhưng server + điện thoại vẫn chạy.
    let cef = crate::chromium::init(event_loop.create_proxy(), &crate::config::data_dir().join("devhub").join("cef"));
    #[cfg(target_os = "macos")]
    if cef.is_some() {
        use tao::platform::macos::WindowExtMacOS;
        let s = window.inner_size().to_logical::<f64>(window.scale_factor());
        if !crate::chromium::create(window.ns_view(), s.width as i32, s.height as i32, &url, origin.clone(), event_loop.create_proxy(), slot.clone()) { eprintln!("devhub: CEF không tạo được browser"); }
    }
    // HWND con tính bằng pixel thật (không chia scale như NSView).
    #[cfg(windows)]
    if cef.is_some() {
        use tao::platform::windows::WindowExtWindows;
        let s = window.inner_size();
        if !crate::chromium::create(::cef::sys::HWND(window.hwnd() as *mut _), s.width as i32, s.height as i32, &url, origin.clone(), event_loop.create_proxy(), slot.clone()) { eprintln!("devhub: CEF không tạo được browser"); }
    }
    // Đăng ký SAU CEF: initialize() cài handler SIGTERM riêng của Chromium (tắt browser rồi tự kill, bỏ qua on_exit) ⇒
    // trả về mặc định trước, để handler của tokio là cái duy nhất.
    #[cfg(unix)]
    { unsafe extern "C" { fn signal(s: i32, h: usize) -> usize; } unsafe { signal(15, 0); } }
    // SIGTERM (scripts/restart-app.sh sau release) ⇒ cùng đường với "vẫn thoát": ghi store, đóng CLI. Không bắt thì
    // mặc định là chết ngang; còn ⌘Q giả bằng AppleScript thì kẹt ở hộp thoại hỏi vì chat gọi restart đang chạy.
    #[cfg(unix)]
    { let p = event_loop.create_proxy(); std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        rt.block_on(async { if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) { s.recv().await; let _ = p.send_event(Ui::QuitNow); } });
    }); }
    // Hạn bơm CEF kế tiếp; trần 33 ms như cefclient (CEF có lúc xin trễ dài mà việc đã tới sớm hơn).
    let mut pump: Option<std::time::Instant> = None;
    event_loop.run(move |event, _, flow| {
        let show = |w: &tao::window::Window| { w.set_visible(true); w.set_minimized(false); w.set_focus(); };
        let mut exit = false;
        match event {
            Event::UserEvent(Ui::Pump(d)) if cef.is_some() => {
                if d <= 0 { pump = None; ::cef::do_message_loop_work(); }
                else { let t = std::time::Instant::now() + std::time::Duration::from_millis(d.min(33) as u64); pump = Some(pump.map_or(t, |p| p.min(t))); }
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                if pump.is_some_and(|t| t <= std::time::Instant::now()) { pump = None; ::cef::do_message_loop_work(); }
            }
            Event::WindowEvent { event: WindowEvent::Focused(f), .. } => { if !f && cef.is_some() { crate::chromium::release_secure_input(); } on_focus(f) }
            Event::UserEvent(Ui::Open(k)) => {
                show(&window);
                // Chỉ chuyền "provider|id" dạng JSON string: không bao giờ ghép chuỗi thô vào JS.
                slot.eval(&format!("window.devhubOpen&&window.devhubOpen({})", serde_json::to_string(&k).unwrap_or_default()));
            }
            Event::UserEvent(Ui::Show) | Event::Reopen { .. } => show(&window),
            Event::UserEvent(Ui::Quit) => {
                let n = running();
                if n == 0 { exit = true; }
                else { show(&window); slot.eval(&format!("window.devhubConfirmQuit&&window.devhubConfirmQuit({n})")); }
            }
            Event::UserEvent(Ui::QuitNow) => exit = true,
            Event::UserEvent(Ui::DevTools) => slot.devtools(),
            Event::UserEvent(Ui::Drag) => { let _ = window.drag_window(); }
            Event::UserEvent(Ui::Zoom) => window.set_maximized(!window.is_maximized()),
            // NSMenu tại con trỏ; popUp chặn tới khi đóng, chọn mục thì MenuEvent "ctx:i" về lại loop thành MenuPick.
            #[cfg(target_os = "macos")]
            Event::UserEvent(Ui::Menu(b)) => {
                use muda::ContextMenu; use tao::platform::macos::WindowExtMacOS;
                let items: Vec<Option<String>> = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b.trim_end_matches('='))
                    .ok().and_then(|j| serde_json::from_slice(&j).ok()).unwrap_or_default();
                let m = muda::Menu::new();
                for (i, it) in items.iter().enumerate() {
                    let _ = match it { Some(l) => m.append(&muda::MenuItem::with_id(format!("ctx:{i}"), l, true, None)), None => m.append(&muda::PredefinedMenuItem::separator()) };
                }
                if !items.is_empty() { unsafe { m.show_context_menu_for_nsview(window.ns_view() as _, None); } }
            }
            #[cfg(windows)]
            Event::UserEvent(Ui::Menu(b)) => {
                use muda::ContextMenu; use tao::platform::windows::WindowExtWindows;
                let items: Vec<Option<String>> = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b.trim_end_matches('='))
                    .ok().and_then(|j| serde_json::from_slice(&j).ok()).unwrap_or_default();
                let m = muda::Menu::new();
                for (i, it) in items.iter().enumerate() {
                    let _ = match it { Some(l) => m.append(&muda::MenuItem::with_id(format!("ctx:{i}"), l, true, None)), None => m.append(&muda::PredefinedMenuItem::separator()) };
                }
                if !items.is_empty() { unsafe { m.show_context_menu_for_hwnd(window.hwnd() as _, None); } }
            }
            #[cfg(windows)]
            Event::WindowEvent { event: WindowEvent::Resized(s), .. } => crate::chromium::resize(&slot, s.width, s.height),
            Event::UserEvent(Ui::MenuPick(i)) => slot.eval(&format!("window.devhubMenu&&window.devhubMenu({i})")),
            // Fullscreen: nút đèn ẩn ⇒ trang bỏ lề 94px chừa cho chúng (desktop.css, html.fs). NSWindowStyleMaskFullScreen = 1<<14.
            #[cfg(target_os = "macos")]
            Event::WindowEvent { event: WindowEvent::Resized(_), .. } => {
                use tao::platform::macos::WindowExtMacOS; use objc2::{msg_send, runtime::AnyObject};
                let w = window.ns_window() as *mut AnyObject;
                let fs = unsafe { let m: usize = msg_send![w, styleMask]; m & (1 << 14) != 0 };
                // Toolbar rỗng (chỉ để căn nút đèn) thành dải xám 52px đè header khi fullscreen ⇒ ẩn nó đi.
                unsafe { let tb: *mut AnyObject = msg_send![w, toolbar]; if !tb.is_null() { let _: () = msg_send![tb, setVisible: !fs]; } }
                slot.eval(&format!("document.documentElement.classList.toggle('fs',{fs})"));
            }
            // Windows không có Dock để gọi lại cửa sổ đã ẩn ⇒ × thu xuống taskbar; thoát thật là Ctrl+Q.
            #[cfg(windows)]
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => { window.set_minimized(true); on_focus(false); }
            #[cfg(not(windows))]
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => { window.set_visible(false); on_focus(false); }
            // Mọi đường thoát (⌘Q, Dock Quit, logout = `terminate:`) đều đi qua đây: tắt êm ở MỘT chỗ.
            Event::LoopDestroyed => { if let Some(f) = on_exit.take() { f(); } if cef.is_some() { crate::chromium::quit(&slot); } }
            _ => {}
        }
        // Như cefclient: luôn hẹn lại ≤33 ms — chỉ chờ CEF tự xin lịch thì trang không nạp nổi (đo: kẹt ở browser trống).
        if cef.is_some() && pump.is_none() { pump = Some(std::time::Instant::now() + std::time::Duration::from_millis(33)); }
        *flow = if exit { ControlFlow::Exit } else if let Some(t) = pump { ControlFlow::WaitUntil(t) } else { ControlFlow::Wait };
    })
}

/// Icon cửa sổ/taskbar từ PNG 1024 đã commit (assets/icon-1024.png); hỏng thì để icon mặc định.
#[cfg(windows)]
fn app_icon() -> Option<tao::window::Icon> {
    let mut r = png::Decoder::new(std::io::Cursor::new(&include_bytes!("../assets/icon-1024.png")[..])).read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight { return None; }
    buf.truncate(info.buffer_size());
    tao::window::Icon::from_rgba(buf, info.width, info.height).ok()
}
