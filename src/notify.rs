//! Thông báo hệ thống. macOS: UNUserNotificationCenter của chính app — `osascript display
//! notification` thì macOS ghi tên Script Editor, bấm vào là mở Script Editor.
//! Bấm thông báo ⇒ `on_click("provider|id")` trên main thread; cửa sổ tự mở đúng chat đó.

#[cfg(target_os = "macos")]
mod mac {
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{define_class, msg_send, ClassType};
    use objc2_foundation::{NSBundle, NSError, NSString};
    use objc2_user_notifications::*;
    use std::sync::{Mutex, OnceLock};

    static ON_CLICK: OnceLock<Mutex<Box<dyn Fn(String) + Send>>> = OnceLock::new();
    static READY: OnceLock<bool> = OnceLock::new();

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "DevHubNotifyDelegate"]
        struct Delegate;
        unsafe impl NSObjectProtocol for Delegate {}
        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(&self, _c: &UNUserNotificationCenter, r: &UNNotificationResponse, done: &block2::DynBlock<dyn Fn()>) {
                let id = r.notification().request().identifier().to_string();
                if let Some(f) = ON_CLICK.get() { if let Ok(f) = f.lock() { f(id); } }
                done.call(());
            }
            // Không có hàm này thì app đang ở trước mặt sẽ bị nuốt mất banner (mode "always").
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(&self, _c: &UNUserNotificationCenter, _n: &UNNotification, done: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>) {
                done.call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List | UNNotificationPresentationOptions::Sound,));
            }
        }
    );

    /// Chạy binary trần (cargo run, không .app) thì currentNotificationCenter ném exception ⇒ app chết.
    fn bundled() -> bool { NSBundle::mainBundle().bundleIdentifier().is_some() }

    pub fn init(on_click: Box<dyn Fn(String) + Send>) {
        let ok = bundled();
        let _ = READY.set(ok);
        if !ok { return; }
        let _ = ON_CLICK.set(Mutex::new(on_click));
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let d: Retained<Delegate> = unsafe { msg_send![Delegate::class(), new] };
        center.setDelegate(Some(ProtocolObject::from_ref(&*d)));
        // Center chỉ giữ tham chiếu yếu tới delegate.
        std::mem::forget(d);
        let cb = RcBlock::new(|_ok: Bool, _e: *mut NSError| {});
        center.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &cb);
    }
    pub fn available() -> bool { READY.get().copied().unwrap_or(false) }
    /// `id` trùng ⇒ thay thông báo cũ của cùng session thay vì chồng thêm.
    pub fn post(id: &str, title: &str, subtitle: &str, body: &str) {
        let c = UNMutableNotificationContent::new();
        c.setTitle(&NSString::from_str(title)); c.setSubtitle(&NSString::from_str(subtitle)); c.setBody(&NSString::from_str(body));
        c.setSound(Some(&UNNotificationSound::defaultSound()));
        let req = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(id), &c, None);
        UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&req, None);
    }
}

#[cfg(target_os = "macos")]
pub use mac::{available, init, post};
#[cfg(not(target_os = "macos"))]
pub fn init(_: Box<dyn Fn(String) + Send>) {}
#[cfg(not(target_os = "macos"))]
pub fn available() -> bool { false }
#[cfg(not(target_os = "macos"))]
pub fn post(_: &str, _: &str, _: &str, _: &str) {}
