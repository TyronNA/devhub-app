//! Nút "Unlock Mac" trên điện thoại: app tự nối Screen Sharing của chính máy (`127.0.0.1:5900`, xác thực
//! Apple kiểu 30 = DH + MD5 + AES-128-ECB) rồi gõ mật khẩu đăng nhập vào màn khoá. Màn khoá bật secure input
//! nên phím giả (CGEvent/macpilot) bị bỏ — chỉ phím đi qua screensharingd mới ăn.
//! Screen Sharing phải bật qua System Settings: bật bằng `launchctl` thì xác thực qua nhưng khung đen, phím rơi.
//! Mật khẩu: Keychain `devhub-agent-sudo` (account = $USER) — không bao giờ ghi log/trả về client.
use serde_json::{json, Value};

pub fn run() -> Value {
    #[cfg(target_os = "macos")]
    { let (ok, detail) = match mac::unlock() { Ok(d) => (true, d), Err(e) => (false, e) }; json!({"ok":ok,"detail":detail}) }
    #[cfg(not(target_os = "macos"))]
    { json!({"ok":false,"detail":"Unlock is macOS only."}) }
}

/// Keysym X11 của một ký tự: ASCII/Latin-1 giữ nguyên, còn lại 0x0100_0000 + codepoint. Ký tự điều khiển ⇒ None.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn keysym(c: char) -> Option<u32> {
    let u = c as u32;
    match u { 0x20..=0x7e | 0xa0..=0xff => Some(u), 0x100.. => Some(0x0100_0000 | u), _ => None }
}

#[cfg(target_os = "macos")]
mod mac {
    use aes::cipher::{BlockCipherEncrypt, KeyInit};
    use md5::{Digest, Md5};
    use num_bigint::BigUint;
    use std::ffi::{c_char, c_void};
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" { fn CGSessionCopyCurrentDictionary() -> *const c_void; }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(alloc: *const c_void, s: *const c_char, enc: u32) -> *const c_void;
        fn CFDictionaryGetValue(d: *const c_void, k: *const c_void) -> *const c_void;
        fn CFBooleanGetValue(b: *const c_void) -> u8;
        fn CFRelease(p: *const c_void);
    }

    /// Mở khoá thì key `CGSSessionScreenIsLocked` vắng hẳn. None = không có phiên GUI (chạy ngoài Aqua).
    pub fn locked() -> Option<bool> {
        unsafe {
            let d = CGSessionCopyCurrentDictionary();
            if d.is_null() { return None }
            let k = CFStringCreateWithCString(std::ptr::null(), c"CGSSessionScreenIsLocked".as_ptr(), 0x0800_0100);
            let v = CFDictionaryGetValue(d, k);
            let r = !v.is_null() && CFBooleanGetValue(v) != 0;
            CFRelease(k); CFRelease(d);
            Some(r)
        }
    }

    static BUSY: AtomicBool = AtomicBool::new(false);
    struct Busy;
    impl Drop for Busy { fn drop(&mut self) { BUSY.store(false, Ordering::SeqCst); } }

    pub fn unlock() -> Result<String, String> {
        if BUSY.swap(true, Ordering::SeqCst) { return Err("An unlock is already running.".into()) }
        let _b = Busy;
        // 🔴 Chốt an toàn: máy đang mở mà gõ mật khẩu + Enter là mật khẩu rơi vào app đang ở trước.
        match locked() { Some(true) => {}, Some(false) => return Ok("Screen is not locked — nothing typed.".into()), None => return Err("No GUI session.".into()) }
        // Màn đang tắt thì khung đen và phím rơi ⇒ báo "có người dùng" để bật màn trước.
        let mut wake = crate::sys::command("/usr/bin/caffeinate"); wake.args(["-u", "-t", "5"]);
        let _ = crate::agents::spawn_reaped(wake);
        std::thread::sleep(Duration::from_millis(2500));
        let user = std::env::var("USER").map_err(|_| "USER not set.")?;
        let pw = keychain(&user)?;
        let mut s = connect()?;
        let r = session(&mut s, &user, &pw);
        drop(pw);
        if r.is_ok() && locked() == Some(false) { std::thread::spawn(move || hold(s)); }
        r
    }

    /// 🔴 Ngắt viewer là ScreensharingAgent gọi SACLockScreenImmediate: máy vừa mở đã khoá lại sau <1 s. Giữ kết nối tới khi
    /// máy tự khoá (hết giờ/⌃⌘Q) rồi mới đóng; đọc bỏ những gì server gửi để ống không đầy.
    fn hold(mut s: TcpStream) {
        s.set_read_timeout(Some(Duration::from_secs(2))).ok();
        let mut b = [0u8; 4096];
        while locked() == Some(false) {
            match s.read(&mut b) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {}
                Err(_) => break,
            }
        }
    }

    fn keychain(user: &str) -> Result<String, String> {
        let o = crate::sys::command("/usr/bin/security").args(["find-generic-password", "-a", user, "-s", "devhub-agent-sudo", "-w"]).output().map_err(|e| e.to_string())?;
        let pw = String::from_utf8(o.stdout).unwrap_or_default().trim_end_matches('\n').to_string();
        if !o.status.success() || pw.is_empty() { return Err("Login password not in Keychain (service devhub-agent-sudo).".into()) }
        Ok(pw)
    }

    fn rd(s: &mut TcpStream, n: usize) -> Result<Vec<u8>, String> {
        let mut b = vec![0; n]; s.read_exact(&mut b).map_err(|e| format!("Screen Sharing closed the connection ({e})."))?; Ok(b)
    }
    fn u16be(b: &[u8]) -> usize { u16::from_be_bytes([b[0], b[1]]) as usize }
    fn u32be(b: &[u8]) -> usize { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize }
    fn wr(s: &mut TcpStream, b: &[u8]) -> Result<(), String> { s.write_all(b).map_err(|e| e.to_string()) }
    fn key(s: &mut TcpStream, sym: u32) -> Result<(), String> {
        for down in [1u8, 0] { let k = sym.to_be_bytes(); wr(s, &[4, down, 0, 0, k[0], k[1], k[2], k[3]])?; std::thread::sleep(Duration::from_millis(30)); }
        Ok(())
    }

    /// Bắt tay + xác thực + ServerInit; trả bytes/pixel.
    fn login(s: &mut TcpStream, user: &str, pw: &str) -> Result<usize, String> {
        rd(s, 12)?; wr(s, b"RFB 003.008\n")?;
        let n = rd(s, 1)?[0] as usize;
        if n == 0 { let l = u32be(&rd(s, 4)?); return Err(format!("Screen Sharing refused: {}", String::from_utf8_lossy(&rd(s, l)?))) }
        if !rd(s, n)?.contains(&30) { return Err("Screen Sharing does not offer Apple auth (type 30).".into()) }
        wr(s, &[30])?;
        let h = rd(s, 4)?; let (g, klen) = (u16be(&h[0..2]), u16be(&h[2..4]));
        let (p, spub) = (rd(s, klen)?, rd(s, klen)?);
        let mut priv_ = vec![0u8; klen]; rand::fill(&mut priv_[..]);
        wr(s, &super::ard_reply(g as u64, &p, &spub, &priv_, user, pw)?)?;
        if u32be(&rd(s, 4)?) != 0 { let l = u32be(&rd(s, 4)?); return Err(format!("Screen Sharing login failed: {}", String::from_utf8_lossy(&rd(s, l)?))) }
        wr(s, &[1])?; // ClientInit, shared
        let si = rd(s, 24)?; let bpp = (si[4] as usize).max(8) / 8; let name_len = u32be(&si[20..24]); rd(s, name_len)?;
        Ok(bpp)
    }

    fn connect() -> Result<TcpStream, String> {
        let s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], 5900)), Duration::from_secs(5)).map_err(|e| format!("Screen Sharing not reachable on :5900 ({e}). Turn it on in System Settings."))?;
        s.set_read_timeout(Some(Duration::from_secs(15))).ok(); s.set_write_timeout(Some(Duration::from_secs(10))).ok();
        Ok(s)
    }

    /// Kiểm đường đi tới trước bước gõ phím (đăng nhập + kéo 1 khung) — không gõ gì, chạy được cả khi máy đang mở.
    #[cfg(test)]
    pub fn probe() -> Result<usize, String> {
        let user = std::env::var("USER").map_err(|_| "USER not set.")?;
        let mut s = connect()?; let bpp = login(&mut s, &user, &keychain(&user)?)?;
        frame(&mut s, bpp)?; Ok(bpp)
    }

    fn frame(s: &mut TcpStream, bpp: usize) -> Result<(), String> {
        // Xin 1 khung 1×1 raw rồi đọc hết: bản thử 19/12 luôn kéo khung trước khi gõ — giữ đúng trình tự đó.
        wr(s, &[2, 0, 0, 1, 0, 0, 0, 0])?;          // SetEncodings: raw
        wr(s, &[3, 0, 0, 0, 0, 0, 0, 1, 0, 1])?;    // FramebufferUpdateRequest 1×1 tại 0,0
        drain_update(s, bpp)
    }

    fn session(s: &mut TcpStream, user: &str, pw: &str) -> Result<String, String> {
        let bpp = login(s, user, pw)?;
        if locked() != Some(true) { return Ok("Screen unlocked meanwhile — nothing typed.".into()) }
        frame(s, bpp)?;
        // Shift: đánh thức, hiện ô mật khẩu. 🔴 screensharingd bỏ mọi phím NHẤN trong 2 s sau khi màn bật/đổi trạng thái
        // (log "ignore key event"; mốc đặt lại lúc "set curent mouse"): chờ 1,2 s từng làm rơi trọn mật khẩu.
        key(s, 0xffe1)?; std::thread::sleep(Duration::from_millis(3500));
        if locked() != Some(true) { return Ok("Screen unlocked meanwhile — nothing typed.".into()) }
        for c in pw.chars() { key(s, super::keysym(c).ok_or("Password has a control character.")?)?; }
        key(s, 0xff0d)?;
        for _ in 0..20 { std::thread::sleep(Duration::from_millis(500)); if locked() == Some(false) { return Ok("Mac unlocked.".into()) } }
        Err("Typed the password but the Mac is still locked after 10 s.".into())
    }

    fn drain_update(s: &mut TcpStream, bpp: usize) -> Result<(), String> {
        loop {
            match rd(s, 1)?[0] {
                0 => break,
                1 => { let h = rd(s, 5)?; rd(s, 6 * u16be(&h[3..5]))?; }  // SetColourMapEntries
                2 => {}                                                      // Bell
                3 => { rd(s, 3)?; let l = u32be(&rd(s, 4)?); rd(s, l)?; }   // ServerCutText
                t => return Err(format!("Unexpected Screen Sharing message {t}.")),
            }
        }
        rd(s, 1)?; let n = u16be(&rd(s, 2)?);
        for _ in 0..n {
            let r = rd(s, 12)?; let (w, h) = (u16be(&r[4..6]), u16be(&r[6..8]));
            if r[8..12] != [0, 0, 0, 0] { return Err("Screen Sharing sent a non-raw rectangle.".into()) }
            rd(s, w * h * bpp)?;
        }
        Ok(())
    }

    /// AES-128-ECB(MD5(khoá chung DH)) của [user 64 B | pass 64 B] + khoá công khai của client.
    pub fn encrypt_creds(shared: &[u8], user: &str, pw: &str) -> Result<Vec<u8>, String> {
        let mut creds = Vec::with_capacity(128);
        for v in [user, pw] {
            if v.len() > 63 { return Err("User or password longer than 63 bytes.".into()) }
            // Đuôi sau NUL là byte ngẫu nhiên như noVNC — server chỉ đọc tới NUL.
            let mut f = [0u8; 64]; rand::fill(&mut f[..]); f[..v.len()].copy_from_slice(v.as_bytes()); f[v.len()] = 0;
            creds.extend_from_slice(&f);
        }
        let c = aes::Aes128::new(&Md5::digest(shared));
        for b in creds.chunks_mut(16) { c.encrypt_block(b.try_into().map_err(|_| "block")?); }
        Ok(creds)
    }
    pub fn be_pad(v: &BigUint, len: usize) -> Vec<u8> { let b = v.to_bytes_be(); let mut o = vec![0; len.saturating_sub(b.len())]; o.extend_from_slice(&b); o }
}

#[cfg(target_os = "macos")]
fn ard_reply(g: u64, p: &[u8], spub: &[u8], priv_: &[u8], user: &str, pw: &str) -> Result<Vec<u8>, String> {
    use num_bigint::BigUint;
    let (p_n, klen) = (BigUint::from_bytes_be(p), p.len());
    let x = BigUint::from_bytes_be(priv_) % (&p_n - 2u32) + 1u32;
    let cpub = BigUint::from(g).modpow(&x, &p_n);
    let shared = BigUint::from_bytes_be(spub).modpow(&x, &p_n);
    let mut out = mac::encrypt_creds(&mac::be_pad(&shared, klen), user, pw)?;
    out.extend_from_slice(&mac::be_pad(&cpub, klen));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// `cargo test vnc_that -- --ignored`: đăng nhập Screen Sharing thật bằng mật khẩu Keychain + kéo 1 khung, không gõ phím.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn vnc_that() { assert!(mac::locked().is_some()); assert_eq!(mac::probe(), Ok(4)); }
    #[test]
    fn keysym_ky_tu() {
        assert_eq!(keysym('a'), Some(0x61));
        assert_eq!(keysym('é'), Some(0xe9));
        assert_eq!(keysym('ệ'), Some(0x0100_1ec7));
        assert_eq!(keysym('\n'), None);
    }
    /// Đóng vai server: từ khoá công khai client gửi, tính lại khoá chung rồi giải mã phải ra đúng user/pass.
    #[cfg(target_os = "macos")]
    #[test]
    fn ard_server_giai_ma_duoc() {
        use aes::cipher::{BlockCipherDecrypt, KeyInit};
        use md5::{Digest, Md5};
        use num_bigint::BigUint;
        // p = số nguyên tố 128-bit (2^127 - 1), đủ để kiểm đường đi; server thật dùng 1024-bit.
        let p = BigUint::from(2u32).pow(127) - 1u32; let pb = mac::be_pad(&p, 16);
        let sx = BigUint::from(123456789u64); let spub = mac::be_pad(&BigUint::from(2u32).modpow(&sx, &p), 16);
        let out = ard_reply(2, &pb, &spub, &[7u8; 16], "tyron", "mật khẩu").unwrap();
        assert_eq!(out.len(), 128 + 16);
        let cpub = BigUint::from_bytes_be(&out[128..]);
        let shared = mac::be_pad(&cpub.modpow(&sx, &p), 16);
        let c = aes::Aes128::new(&Md5::digest(&shared));
        let mut creds = out[..128].to_vec();
        for b in creds.chunks_mut(16) { c.decrypt_block(b.try_into().unwrap()); }
        let field = |f: &[u8]| String::from_utf8(f[..f.iter().position(|&x| x == 0).unwrap()].to_vec()).unwrap();
        assert_eq!(field(&creds[..64]), "tyron");
        assert_eq!(field(&creds[64..]), "mật khẩu");
    }
}
