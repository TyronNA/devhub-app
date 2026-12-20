//! Acc Claude theo project: mỗi dòng của `altAccountFile` là một thư mục gốc chạy acc phụ. Wrapper
//! (`claude.executable`) đọc CÙNG file theo `pwd -P` lúc spawn — app chỉ sửa file, không tự chọn acc,
//! nên terminal và app luôn khớp nhau. So bằng realpath vì wrapper dùng `pwd -P`.
use crate::config::expand_home;
use std::path::{Path, PathBuf};

fn real(p: &Path) -> PathBuf { crate::sys::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()) }
fn under(p: &Path, root: &Path) -> bool { p == root || p.starts_with(root) }

pub fn read_alt_roots(file: &str) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(expand_home(file)) else { return vec![] };
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(|l| real(&expand_home(l))).collect()
}
pub fn alt_root_for(file: &str, cwd: &str) -> Option<PathBuf> { let p = real(Path::new(cwd)); read_alt_roots(file).into_iter().find(|r| under(&p, r)) }
pub fn is_under(path: &str, root: &str) -> bool { under(&real(Path::new(path)), &real(Path::new(root))) }

/// Bật/tắt acc phụ cho `root`. Project nằm dưới một dòng cha thì gỡ dòng con vẫn chạy acc phụ —
/// trả `inherited` để báo, không đụng dòng cha. Ghi tmp + rename: wrapper không được thấy file dở.
pub fn toggle(file: &str, root: &str) -> std::io::Result<(bool, Option<PathBuf>)> {
    let path = expand_home(file); let target = real(Path::new(root));
    let mut lines: Vec<String> = std::fs::read_to_string(&path).map(|t| t.split('\n').map(String::from).collect()).unwrap_or_default();
    let own = |l: &str| { let t = l.trim(); !t.is_empty() && !t.starts_with('#') && real(&expand_home(t)) == target };
    let alt;
    if lines.iter().any(|l| own(l)) { lines.retain(|l| !own(l)); alt = false; } else {
        if let Some(parent) = read_alt_roots(file).into_iter().find(|r| under(&target, r)) { return Ok((true, Some(parent))); }
        while lines.last().map(|l| l.trim().is_empty()).unwrap_or(false) { lines.pop(); }
        lines.push(target.to_string_lossy().into_owned()); alt = true;
    }
    let mut body = lines.join("\n"); while body.ends_with('\n') { body.pop(); } body.push('\n');
    crate::store::write_atomic(&path, body.as_bytes())?;
    let inherited = if alt { None } else { read_alt_roots(file).into_iter().find(|r| under(&target, r)) };
    Ok((inherited.is_some() || alt, inherited))
}
