//! Terminal của panel dưới (desktop): shell login thật trên PTY, trang vẽ bằng xterm.js qua WebSocket `/api/term/ws`.
//! Shell sống độc lập với trang: ẩn panel/tải lại trang chỉ là ngắt ống, gắn lại thì nhận lại scrollback. Chỉ chết khi
//! người dùng kill, shell tự exit, hoặc app thoát (`kill_all`).
use axum::body::Bytes;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::broadcast;

/// Đủ cho vài màn `ls`/log gần nhất khi gắn lại; nhiều hơn thì xterm phải replay lâu.
const SCROLL_MAX: usize = 512 * 1024;

pub struct Term {
    pub id: u32,
    pub cwd: String,
    pid: i32,
    #[cfg(unix)]
    master: OwnedFd,
    /// Windows: ConPTY qua portable-pty (resize cần master).
    #[cfg(windows)]
    master: Mutex<Box<dyn portable_pty::MasterPty + Send>>,
    /// Scrollback + kênh phát chung một khoá: người gắn vào lấy ảnh chụp và subscribe trong cùng khoá ⇒ không mất/lặp byte.
    out: Mutex<(VecDeque<u8>, broadcast::Sender<Bytes>)>,
    input: std::sync::mpsc::Sender<Vec<u8>>,
}

fn terms() -> &'static Mutex<HashMap<u32, Arc<Term>>> { static T: OnceLock<Mutex<HashMap<u32, Arc<Term>>>> = OnceLock::new(); T.get_or_init(Default::default) }

#[cfg(unix)]
fn cloexec(fd: i32) { unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC); } }
#[cfg(unix)]
fn winsize(cols: u16, rows: u16) -> libc::winsize { libc::winsize { ws_row: rows.max(2), ws_col: cols.max(10), ws_xpixel: 0, ws_ypixel: 0 } }

/// Nửa phụ thuộc nền tảng của `spawn`: (pid, master, đọc, ghi, chờ shell thoát).
#[cfg(unix)]
type Opened = (i32, OwnedFd, Box<dyn Read + Send>, Box<dyn Write + Send>, Box<dyn FnOnce() + Send>);
#[cfg(unix)]
fn open(dir: &std::path::Path, cols: u16, rows: u16) -> std::io::Result<Opened> {
    let (mut m, mut s) = (0, 0);
    let mut ws = winsize(cols, rows);
    if unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) } != 0 { return Err(std::io::Error::last_os_error()); }
    // openpty không đặt CLOEXEC: thiếu là mọi process claude/codex spawn sau đó giữ fd PTY, shell không bao giờ nhận EOF/HUP.
    cloexec(m); cloexec(s);
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
    let mut c = std::process::Command::new(crate::sys::login_shell());
    c.arg("-l").current_dir(dir).env("TERM", "xterm-256color").env("COLORTERM", "truecolor").env("TERM_PROGRAM", "DevHub")
        .env_remove("CLAUDECODE").env_remove("CLAUDE_CODE_ENTRYPOINT");
    let sfd = slave.as_raw_fd();
    // login_tty: setsid + slave thành controlling tty + dup2 vào 0/1/2 — chạy sau khi std đã set stdio nên đè lên.
    unsafe { use std::os::unix::process::CommandExt; c.pre_exec(move || if libc::login_tty(sfd) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }); }
    let mut child = c.spawn()?;
    drop(slave);
    let pid = child.id() as i32;
    let w = Box::new(std::fs::File::from(master.try_clone()?)); let r = Box::new(std::fs::File::from(master.try_clone()?));
    Ok((pid, master, r, w, Box::new(move || { let _ = child.wait(); })))
}
#[cfg(windows)]
type Opened = (i32, Mutex<Box<dyn portable_pty::MasterPty + Send>>, Box<dyn Read + Send>, Box<dyn Write + Send>, Box<dyn FnOnce() + Send>);
#[cfg(windows)]
fn open(dir: &std::path::Path, cols: u16, rows: u16) -> std::io::Result<Opened> {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    fn io(e: impl std::fmt::Display) -> std::io::Error { std::io::Error::other(e.to_string()) }
    let pair = native_pty_system().openpty(PtySize { rows: rows.max(2), cols: cols.max(10), pixel_width: 0, pixel_height: 0 }).map_err(io)?;
    let mut c = CommandBuilder::new(crate::sys::login_shell()); c.arg("-NoLogo"); c.cwd(dir);
    c.env("TERM", "xterm-256color"); c.env("COLORTERM", "truecolor"); c.env("TERM_PROGRAM", "DevHub");
    c.env_remove("CLAUDECODE"); c.env_remove("CLAUDE_CODE_ENTRYPOINT");
    let mut child = pair.slave.spawn_command(c).map_err(io)?;
    drop(pair.slave);
    let pid = child.process_id().unwrap_or(0) as i32;
    let r = pair.master.try_clone_reader().map_err(io)?; let w = pair.master.take_writer().map_err(io)?;
    Ok((pid, Mutex::new(pair.master), r, w, Box::new(move || { let _ = child.wait(); })))
}

pub fn spawn(cwd: &str, cols: u16, rows: u16) -> std::io::Result<Arc<Term>> {
    let dir = std::path::Path::new(cwd);
    let dir = if dir.is_dir() { dir.to_path_buf() } else { crate::config::home() };
    let (pid, master, mut r, mut w, wait) = open(&dir, cols, rows)?;
    let (tx, _) = broadcast::channel(1024);
    let (itx, irx) = std::sync::mpsc::channel::<Vec<u8>>();
    // Id ngẫu nhiên, không đếm từ 1: app restart xong mà trang cũ còn giữ id cũ thì không được gắn nhầm vào shell mới trùng số.
    let id = loop { let i = rand::random::<u32>() >> 1; if i != 0 && !terms().lock().unwrap().contains_key(&i) { break i } };
    let t = Arc::new(Term { id, cwd: dir.to_string_lossy().into_owned(), pid, master, out: Mutex::new((VecDeque::new(), tx)), input: itx });
    // Ghi một luồng riêng: dán dài mà shell chưa đọc thì write chặn — không được chặn runtime tokio.
    std::thread::spawn(move || { for b in irx { if w.write_all(&b).is_err() || w.flush().is_err() { break } } });
    let tr = t.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        // EIO khi shell (và mọi con giữ slave) đã thoát.
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 { break }
            let mut o = tr.out.lock().unwrap();
            o.0.extend(&buf[..n]); let over = o.0.len().saturating_sub(SCROLL_MAX);
            // Cắt đầu ở ranh giới dòng: cắt giữa mã màu/ký tự UTF-8 thì lần gắn lại in rác ở đầu màn.
            if over > 0 { o.0.drain(..over); if let Some(p) = o.0.iter().take(8192).position(|&b| b == b'\n') { o.0.drain(..=p); } }
            let _ = o.1.send(Bytes::copy_from_slice(&buf[..n]));
        }
        wait();
        terms().lock().unwrap().remove(&tr.id);
        // Thả Sender ⇒ mọi WebSocket đang gắn nhận Closed và đóng.
        let (dead, _) = broadcast::channel(1); tr.out.lock().unwrap().1 = dead;
    });
    terms().lock().unwrap().insert(id, t.clone());
    Ok(t)
}

pub fn get(id: u32) -> Option<Arc<Term>> { terms().lock().unwrap().get(&id).cloned() }
pub fn list() -> Vec<Arc<Term>> { let mut v: Vec<_> = terms().lock().unwrap().values().cloned().collect(); v.sort_by_key(|t| t.id); v }

impl Term {
    /// Ảnh chụp scrollback + đăng ký nhận phần sau đó, không hở giữa hai cái.
    pub fn attach(&self) -> (Vec<u8>, broadcast::Receiver<Bytes>) { let o = self.out.lock().unwrap(); (o.0.iter().copied().collect(), o.1.subscribe()) }
    pub fn write(&self, b: Vec<u8>) { let _ = self.input.send(b); }
    #[cfg(unix)]
    pub fn resize(&self, cols: u16, rows: u16) { let ws = winsize(cols, rows); unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws); } }
    #[cfg(windows)]
    pub fn resize(&self, cols: u16, rows: u16) { let _ = self.master.lock().unwrap().resize(portable_pty::PtySize { rows: rows.max(2), cols: cols.max(10), pixel_width: 0, pixel_height: 0 }); }
    /// HUP nhóm của shell (session leader nhờ login_tty); zsh tự chuyển HUP cho các job ở nhóm riêng (đo: `sleep` foreground chết theo).
    #[cfg(unix)]
    pub fn kill(&self) { unsafe { libc::kill(-self.pid, libc::SIGHUP); } }
    #[cfg(windows)]
    pub fn kill(&self) { if self.pid > 0 { crate::sys::kill_tree_now(self.pid as u32); } }
}

pub fn kill_all() { for t in list() { t.kill(); } }
