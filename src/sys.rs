//! Khác biệt nền tảng gom một chỗ: tạo process, shell, mở file/link, giết cây process. macOS/Linux giữ nguyên
//! hành vi cũ; Windows có cách tương đương. Chỗ khác trong app gọi qua đây, không tự rẽ `cfg!`.
use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Command;

/// Process con không cửa sổ. Windows: app là GUI subsystem ⇒ mỗi process console (git, node, claude…) tự bật
/// một cửa sổ đen nếu không có CREATE_NO_WINDOW; tên trần cũng phải tự dò PATHEXT — CreateProcess chỉ thêm
/// `.exe`, nên `codex`/`claude` cài qua npm (`codex.cmd`) không bao giờ tìm thấy.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; let mut c = Command::new(resolve(program.as_ref())); c.creation_flags(CREATE_NO_WINDOW); c }
    #[cfg(not(windows))]
    { Command::new(program) }
}
pub fn tokio_command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    #[cfg(windows)]
    { let mut c = tokio::process::Command::new(resolve(program.as_ref())); c.creation_flags(CREATE_NO_WINDOW); c }
    #[cfg(not(windows))]
    { tokio::process::Command::new(program) }
}
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Tên trần (`claude`) ⇒ đường dẫn đầy đủ theo PATH × PATHEXT; có thư mục hoặc đuôi sẵn thì để nguyên.
#[cfg(windows)]
pub fn resolve(program: &OsStr) -> PathBuf {
    let p = std::path::Path::new(program);
    if p.components().count() > 1 || p.extension().is_some() { return p.to_path_buf(); }
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let Some(path) = std::env::var_os("PATH") else { return p.to_path_buf() };
    for d in std::env::split_paths(&path) {
        for e in exts.split(';').filter(|e| !e.is_empty()) {
            let mut name = program.to_os_string(); name.push(e);
            let c = d.join(&name); if c.is_file() { return c; }
        }
    }
    p.to_path_buf()
}
#[cfg(not(windows))]
pub fn resolve(program: &OsStr) -> PathBuf {
    let p = std::path::Path::new(program);
    if p.components().count() > 1 { return p.to_path_buf(); }
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join(p)).find(|c| c.is_file())).unwrap_or_else(|| p.to_path_buf())
}

/// Lệnh do người dùng viết trong config (agents, VPN, cập nhật CLI): `/bin/sh -lc`; Windows: PowerShell.
pub fn sh(cmd: &str) -> Command {
    #[cfg(windows)]
    { let mut c = command("powershell.exe"); c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", cmd]); c }
    #[cfg(not(windows))]
    { let mut c = command("/bin/sh"); c.arg("-lc").arg(cmd); c }
}
/// Lệnh dán vào ô chạy lệnh: shell đăng nhập của người dùng (`$SHELL`, lệnh dán thường viết cho zsh).
pub fn user_sh(cmd: &str) -> Command {
    #[cfg(windows)]
    { sh(cmd) }
    #[cfg(not(windows))]
    { let mut c = command(login_shell()); c.arg("-lc").arg(cmd); c }
}
pub fn login_shell() -> String {
    #[cfg(windows)]
    { "powershell.exe".into() }
    #[cfg(not(windows))]
    { std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into()) }
}

/// Mở file/thư mục/link bằng app mặc định. Windows: ShellExecute qua rundll32 — KHÔNG qua `cmd /C start`:
/// `&` trong URL thành dấu nối lệnh của cmd.
pub fn opener(target: impl AsRef<OsStr>) -> Command {
    #[cfg(target_os = "macos")]
    { let mut c = command("open"); c.arg(target); c }
    #[cfg(windows)]
    { let mut c = command("rundll32.exe"); c.arg("url.dll,FileProtocolHandler").arg(target); c }
    #[cfg(not(any(target_os = "macos", windows)))]
    { let mut c = command("xdg-open"); c.arg(target); c }
}
/// Mở link bằng một profile Chrome cụ thể; None = không tìm thấy Chrome.
pub fn chrome_with_profile(profile: &str, href: &str) -> Option<Command> {
    #[cfg(target_os = "macos")]
    // -n: Chrome đang chạy thì `open -a` bỏ qua --args; bản mới chuyển URL sang tiến trình cũ rồi thoát.
    { let mut c = command("open"); c.args(["-na", "Google Chrome", "--args"]).arg(format!("--profile-directory={profile}")).arg(href); Some(c) }
    #[cfg(windows)]
    {
        let exe = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"].iter()
            .filter_map(|v| std::env::var_os(v)).map(|d| PathBuf::from(d).join(r"Google\Chrome\Application\chrome.exe")).find(|p| p.is_file())?;
        let mut c = command(exe); c.arg(format!("--profile-directory={profile}")).arg(href); Some(c)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    { let _ = (profile, href); None }
}

/// pid còn sống không (không gửi tín hiệu thật).
pub fn alive(pid: u32) -> bool {
    #[cfg(windows)]
    { command("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\""))).unwrap_or(false) }
    #[cfg(not(windows))]
    { command("kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false) }
}
/// `TERM`/`KILL`. Windows không có tín hiệu cho process console: TERM = taskkill thường (cửa sổ nhận WM_CLOSE),
/// KILL = /F.
pub fn signal(pids: &[u32], sig: &str) -> bool {
    if pids.is_empty() { return true; }
    #[cfg(windows)]
    { let mut c = command("taskkill"); if sig == "KILL" { c.arg("/F"); } for p in pids { c.args(["/PID", &p.to_string()]); }
      c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false) }
    #[cfg(not(windows))]
    { command("kill").arg(format!("-{sig}")).args(pids.iter().map(|p| p.to_string())).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false) }
}
/// Giết cả cây ngay (Windows: taskkill /T lần theo cha-con, process chết rồi vẫn lần được nhờ job của nó).
#[cfg(windows)]
pub fn kill_tree_now(pid: u32) {
    let _ = command("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}

/// realpath để LƯU/so với đường dẫn người dùng gõ. Windows: canonicalize trả `\\?\C:\…` (verbatim) — git, CLI và
/// thư mục history của Claude đều không nhận dạng đó ⇒ bỏ tiền tố khi nó là ổ đĩa thường (UNC thì giữ nguyên).
pub fn canonicalize(p: impl AsRef<std::path::Path>) -> std::io::Result<PathBuf> {
    let r = std::fs::canonicalize(p)?;
    #[cfg(windows)]
    if let Some(s) = r.to_str().and_then(|s| s.strip_prefix(r"\\?\")) { if !s.starts_with("UNC\\") { return Ok(PathBuf::from(s)); } }
    Ok(r)
}

pub fn home() -> PathBuf {
    #[cfg(windows)]
    { PathBuf::from(std::env::var("USERPROFILE").unwrap_or_else(|_| r"C:\".into())) }
    #[cfg(not(windows))]
    { PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into())) }
}

/// Đường dẫn tuyệt đối theo cách của nền tảng (`/…`; Windows `C:\…`/`C:/…`), không có thành phần `..`.
pub fn abs_clean(p: &str) -> bool {
    let abs = if cfg!(windows) { let b = p.as_bytes(); b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') } else { p.starts_with('/') };
    abs && !p.split(['/', '\\']).any(|c| c == "..")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duong_dan_tuyet_doi() {
        if cfg!(windows) { assert!(abs_clean(r"C:\x\y.rs")); assert!(abs_clean("D:/a")); assert!(!abs_clean("/x")); assert!(!abs_clean(r"C:\a\..\b")); }
        else { assert!(abs_clean("/a/b")); assert!(!abs_clean("a/b")); assert!(!abs_clean("/a/../b")); assert!(!abs_clean(r"C:\x")); }
    }
}
