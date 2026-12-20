//! Chromium (CEF) thay WKWebView: WebKit rò surface đồ hoạ ~300 MB/giờ lúc stream, chỉ giết WebContent mới nhả.
//! CEF chạy chung loop với tao (external_message_pump): tao vẫn lo cửa sổ, menu, thông báo; CEF chỉ vẽ một
//! NSView con. Helper (GPU/Renderer/…) là bin `devhub-helper` trong Contents/Frameworks (bundle-macos.sh).
//! Windows: browser là HWND con của cửa sổ tao, libcef.dll + helper `devhub-helper.exe` nằm cạnh exe.
use crate::window::Ui;
use cef::*;
#[cfg(target_os = "macos")]
use objc2::{msg_send, runtime::AnyObject};
use std::sync::{Arc, Mutex};
use tao::event_loop::EventLoopProxy;

/// Browser duy nhất + cờ đã đóng hẳn (shutdown() trước lúc đó là CEF assert ⇒ crash lúc thoát).
#[derive(Clone, Default)]
pub struct Slot(Arc<Mutex<(Option<Browser>, bool)>>);
impl Slot {
    pub fn get(&self) -> Option<Browser> { self.0.lock().unwrap().0.clone() }
    fn frame(&self) -> Option<Frame> { self.get().and_then(|b| b.main_frame()) }
    pub fn eval(&self, js: &str) { if let Some(f) = self.frame() { f.execute_java_script(Some(&CefString::from(js)), None, 0); } }
    pub fn closed(&self) -> bool { self.0.lock().unwrap().1 }
    /// Cửa sổ DevTools riêng (thay Safari › Develop của WKWebView): soi bộ nhớ, console của trang.
    pub fn devtools(&self) {
        #[cfg(target_os = "macos")]
        let wi = WindowInfo { runtime_style: RuntimeStyle::ALLOY, ..Default::default() };
        #[cfg(windows)]
        let wi = WindowInfo { runtime_style: RuntimeStyle::ALLOY, ..WindowInfo::default().set_as_popup(sys::HWND(std::ptr::null_mut()), "Dev Hub — Developer Tools") };
        if let Some(h) = self.get().and_then(|b| b.host()) { h.show_dev_tools(Some(&wi), None, Some(&BrowserSettings::default()), None); }
    }
    pub fn close(&self) { if let Some(h) = self.get().and_then(|b| b.host()) { h.close_browser(1); } }
}

#[cfg(target_os = "macos")]
pub struct Cef { _lib: library_loader::LibraryLoader }
/// Windows link thẳng libcef.dll lúc nạp exe — không có gì để giữ.
#[cfg(windows)]
pub struct Cef;

#[cfg(target_os = "macos")]
mod mac_app {
use objc2::{msg_send, runtime::{AnyClass, AnyObject, Bool, Sel}, sel};
// CEF đòi NSApp có CrAppProtocol (isHandlingSendEvent + bọc sendEvent:); NSApp lại là TaoApp của tao ⇒ vá
// thẳng lên lớp đó lúc chạy thay vì đổi lớp ứng dụng. Chỉ main thread đụng tới nên static là đủ.
static mut HANDLING: bool = false;
static mut ORIG_SEND: Option<extern "C" fn(*mut AnyObject, Sel, *mut AnyObject)> = None;
extern "C" fn is_handling(_: *mut AnyObject, _: Sel) -> Bool { Bool::new(unsafe { HANDLING }) }
extern "C" fn set_handling(_: *mut AnyObject, _: Sel, v: Bool) { unsafe { HANDLING = v.as_bool() } }
extern "C" fn send_event(this: *mut AnyObject, s: Sel, e: *mut AnyObject) {
    unsafe { let was = HANDLING; HANDLING = true; if let Some(f) = ORIG_SEND { f(this, s, e) } HANDLING = was; }
}
unsafe extern "C" {
    fn class_addMethod(c: *const AnyClass, s: Sel, imp: *const std::ffi::c_void, t: *const std::ffi::c_char) -> Bool;
    fn class_replaceMethod(c: *const AnyClass, s: Sel, imp: *const std::ffi::c_void, t: *const std::ffi::c_char) -> *const std::ffi::c_void;
    fn object_getClass(o: *const AnyObject) -> *const AnyClass;
}
pub fn patch_app() {
    unsafe {
        let app: *mut AnyObject = msg_send![objc2::class!(NSApplication), sharedApplication];
        let c = object_getClass(app);
        class_addMethod(c, sel!(isHandlingSendEvent), is_handling as *const _, c"c@:".as_ptr());
        class_addMethod(c, sel!(setHandlingSendEvent:), set_handling as *const _, c"v@:c".as_ptr());
        let o = class_replaceMethod(c, sel!(sendEvent:), send_event as *const _, c"v@:@".as_ptr());
        if !o.is_null() { ORIG_SEND = Some(std::mem::transmute::<*const std::ffi::c_void, extern "C" fn(*mut AnyObject, Sel, *mut AnyObject)>(o)); }
    }
}

}

/// None khi chạy ngoài bundle (target/debug/devhub không có Frameworks/) — gọi sau khi tao đã tạo NSApp.
#[cfg(target_os = "macos")]
pub fn init(proxy: EventLoopProxy<Ui>, cache: &std::path::Path) -> Option<Cef> {
    let exe = std::env::current_exe().ok()?;
    if !exe.parent()?.join("../Frameworks/Chromium Embedded Framework.framework").exists() { eprintln!("devhub: thiếu Chromium Embedded Framework — chạy từ Dev Hub.app (scripts/bundle-macos.sh)"); return None; }
    let lib = library_loader::LibraryLoader::new(&exe, false);
    if !lib.load() { eprintln!("devhub: không nạp được CEF"); return None; }
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    mac_app::patch_app();
    start(proxy, cache, None, "Macintosh; Intel Mac OS X 10_15_7").then_some(Cef { _lib: lib })
}
/// Helper riêng (`browser_subprocess_path`): exe chính không phải tự rẽ nhánh `execute_process` lúc khởi động.
#[cfg(windows)]
pub fn init(proxy: EventLoopProxy<Ui>, cache: &std::path::Path) -> Option<Cef> {
    let helper = std::env::current_exe().ok()?.with_file_name("devhub-helper.exe");
    if !helper.is_file() { eprintln!("devhub: thiếu {} — cửa sổ trống, server + điện thoại vẫn chạy", helper.display()); return None; }
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    start(proxy, cache, Some(&helper), "Windows NT 10.0; Win64; x64").then_some(Cef)
}
fn start(proxy: EventLoopProxy<Ui>, cache: &std::path::Path, helper: Option<&std::path::Path>, platform: &str) -> bool {
    let args = args::Args::new();
    let mut app = DhApp::new(proxy);
    let cache = cache.to_string_lossy().to_string();
    let settings = Settings {
        no_sandbox: 1, external_message_pump: 1, log_severity: LogSeverity::ERROR,
        // Profile riêng trong data dir: localStorage (tab, nháp, trạng thái cột trái) sống qua các lần mở.
        root_cache_path: CefString::from(cache.as_str()), cache_path: CefString::from(cache.as_str()),
        // bridge.js nhận ra cửa sổ app qua UA để dựng window.ipc (CEF không có kênh ipc sẵn như wry).
        user_agent: CefString::from(format!("Mozilla/5.0 ({platform}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36 DevHubDesk").as_str()),
        ..Default::default()
    };
    let mut settings = settings;
    if let Some(h) = helper { settings.browser_subprocess_path = CefString::from(h.to_string_lossy().as_ref()); }
    initialize(Some(args.as_main_args()), Some(&settings), Some(&mut app), std::ptr::null_mut()) == 1
}

/// Browser là view con phủ kín content view của cửa sổ tao, tự co giãn theo cửa sổ.
pub fn create(view: sys::cef_window_handle_t, w: i32, h: i32, url: &str, origin: String, proxy: EventLoopProxy<Ui>, slot: Slot) -> bool {
    #[cfg(target_os = "macos")]
    let wi = WindowInfo { parent_view: view, bounds: Rect { x: 0, y: 0, width: w, height: h }, runtime_style: RuntimeStyle::ALLOY, ..Default::default() };
    // Windows: không có autoresize như NSView ⇒ window.rs gọi `resize` theo WindowEvent::Resized.
    #[cfg(windows)]
    let wi = WindowInfo { runtime_style: RuntimeStyle::ALLOY, ..WindowInfo::default().set_as_child(view, &Rect { x: 0, y: 0, width: w, height: h }) };
    let mut client = DhClient::new(origin, proxy, slot);
    browser_host_create_browser(Some(&wi), Some(&mut client), Some(&CefString::from(url)), Some(&BrowserSettings::default()), None, None) == 1
}

/// Chromium 158 chưa có bản vá crbug.com/577708579: cửa sổ mất key (khoá màn hình, chuyển app) lúc ô password đang
/// focus thì SetActive bỏ qua SetTextInputActive(false) vì HasFocus() đã false ⇒ Secure Input bật mãi, macOS chặn mọi
/// bộ gõ và ép ABC toàn máy tới khi tắt app. Mất key ⇒ trả hết lượt bật của process này. Bộ đếm tính riêng từng
/// process: gọi dư bị từ chối (-50), không đụng app khác (đo 2026-12-08).
#[cfg(target_os = "macos")]
pub fn release_secure_input() {
    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" { fn DisableSecureEventInput() -> i32; }
    for _ in 0..16 { if unsafe { DisableSecureEventInput() } != 0 { break } }
}

#[cfg(not(target_os = "macos"))]
pub fn release_secure_input() {}

/// Windows: kéo HWND của browser phủ kín vùng client (pixel vật lý) mỗi khi cửa sổ đổi cỡ.
#[cfg(windows)]
pub fn resize(slot: &Slot, w: u32, h: u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOZORDER, SWP_NOACTIVATE};
    let Some(hw) = slot.get().and_then(|b| b.host()).map(|h| h.window_handle()) else { return };
    if hw.0.is_null() { return; }
    unsafe { SetWindowPos(hw.0.cast(), std::ptr::null_mut(), 0, 0, w as i32, h as i32, SWP_NOZORDER | SWP_NOACTIVATE); }
}

/// Đóng browser rồi shutdown CEF — bơm loop tới khi on_before_close báo xong (tối đa ~2 s), không xong thì bỏ
/// qua shutdown: process sắp thoát, helper tự chết theo cha.
pub fn quit(slot: &Slot) {
    slot.close();
    for _ in 0..200 { if slot.closed() { break } do_message_loop_work(); std::thread::sleep(std::time::Duration::from_millis(10)); }
    if slot.closed() { shutdown(); }
}

wrap_app! {
    struct DhApp { proxy: EventLoopProxy<Ui> }
    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> { Some(DhBph::new(self.proxy.clone())) }
        // mock keychain: Chromium Safe Storage hỏi mật khẩu login mỗi lần ký lại bundle. Thông báo đi qua
        // UNUserNotificationCenter của app (notify.rs), trang không cần quyền riêng.
        fn on_before_command_line_processing(&self, _t: Option<&CefString>, c: Option<&mut CommandLine>) {
            if let Some(c) = c { for s in ["use-mock-keychain", "disable-notifications"] { c.append_switch(Some(&CefString::from(s))); } }
        }
    }
}
wrap_browser_process_handler! {
    struct DhBph { proxy: EventLoopProxy<Ui> }
    impl BrowserProcessHandler {
        // Gọi từ bất kỳ thread nào ⇒ chỉ chuyển lịch sang loop của tao.
        fn on_schedule_message_pump_work(&self, delay_ms: i64) { let _ = self.proxy.send_event(Ui::Pump(delay_ms)); }
    }
}
wrap_client! {
    struct DhClient { origin: String, proxy: EventLoopProxy<Ui>, slot: Slot }
    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> { Some(DhLife::new(self.origin.clone(), self.proxy.clone(), self.slot.clone())) }
        fn request_handler(&self) -> Option<RequestHandler> { Some(DhReq::new(self.origin.clone())) }
    }
}
wrap_life_span_handler! {
    struct DhLife { origin: String, proxy: EventLoopProxy<Ui>, slot: Slot }
    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            let Some(b) = browser else { return };
            // NSViewWidthSizable|NSViewHeightSizable: theo cửa sổ khi resize/zoom.
            #[cfg(target_os = "macos")]
            { let v = b.host().map(|h| h.window_handle()).unwrap_or(std::ptr::null_mut()) as *mut AnyObject;
              if !v.is_null() { unsafe { let _: () = msg_send![v, setAutoresizingMask: 18usize]; } } }
            self.slot.0.lock().unwrap().0 = Some(b.clone());
        }
        fn on_before_close(&self, _browser: Option<&mut Browser>) { *self.slot.0.lock().unwrap() = (None, true); }
        // window.open: `devhub-ipc:` là kênh ipc của bridge.js, còn lại (link ngoài, /api/file) ra app ngoài.
        // Không bao giờ mở popup Chromium.
        fn on_before_popup(&self, _b: Option<&mut Browser>, _f: Option<&mut Frame>, _id: i32, url: Option<&CefString>, _n: Option<&CefString>,
            _d: WindowOpenDisposition, _g: i32, _p: Option<&PopupFeatures>, _w: Option<&mut WindowInfo>, _c: Option<&mut Option<Client>>,
            _s: Option<&mut BrowserSettings>, _e: Option<&mut Option<DictionaryValue>>, _j: Option<&mut i32>) -> i32 {
            let u = url.map(|u| u.to_string()).unwrap_or_default();
            if let Some(m) = u.strip_prefix("devhub-ipc:") {
                let ev = match m { "quit-now" => Ui::QuitNow, "quit" => Ui::Quit, "devtools" => Ui::DevTools, "drag" => Ui::Drag, "zoom" => Ui::Zoom,
                    _ => match m.strip_prefix("menu:") { Some(b) => Ui::Menu(b.to_string()), None => return 1 } };
                let _ = self.proxy.send_event(ev);
            } else { crate::window::open_external(&self.origin, &u); }
            1
        }
    }
}
wrap_request_handler! {
    struct DhReq { origin: String }
    impl RequestHandler {
        // Trang lạ không được chiếm cửa sổ (link markdown bấm thẳng, không qua window.open).
        fn on_before_browse(&self, _b: Option<&mut Browser>, _f: Option<&mut Frame>, req: Option<&mut Request>, _g: i32, _r: i32) -> i32 {
            let u = req.map(|r| CefString::from(&r.url()).to_string()).unwrap_or_default();
            if u.starts_with(&self.origin) || u.starts_with("about:") || u.starts_with("devtools:") { return 0 }
            crate::window::open_external(&self.origin, &u);
            1
        }
    }
}

