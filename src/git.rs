//! Chip git trên đầu chat: cây BẨN so với HEAD + vị trí so với upstream. Port `gitStatus.ts`.
use serde_json::{json, Value};

/// Cây bẩn cả chục nghìn file thì danh sách không còn để đọc, mà SSE vẫn phải cõng.
const MAX_CHANGES: usize = 500;

#[derive(Default, Debug)]
pub struct Branch { pub branch: Option<String>, pub upstream: Option<String>, pub ahead: i64, pub behind: i64, pub untracked: Vec<String> }

/// `status --porcelain=v2 -b -z`: bản ghi kết bằng NUL, path để trần (tên tiếng Việt không bị escape).
/// Bẫy: bản ghi rename `2 ` nuốt thêm MỘT token là path cũ.
pub fn parse_branch(out: &str) -> Branch {
    let parts: Vec<&str> = out.split('\0').collect();
    let mut b = Branch::default(); let mut i = 0;
    while i < parts.len() {
        let r = parts[i];
        if let Some(x) = r.strip_prefix("# branch.head ") { b.branch = Some(x.to_string()).filter(|x| !x.is_empty()); }
        else if let Some(x) = r.strip_prefix("# branch.upstream ") { b.upstream = Some(x.to_string()).filter(|x| !x.is_empty()); }
        else if let Some(x) = r.strip_prefix("# branch.ab ") {
            let mut it = x.split(' ');
            if let (Some(a), Some(c)) = (it.next().and_then(|a| a.strip_prefix('+')).and_then(|a| a.parse().ok()), it.next().and_then(|c| c.strip_prefix('-')).and_then(|c| c.parse().ok())) { b.ahead = a; b.behind = c; }
        }
        else if r.starts_with("2 ") { i += 1; }
        else if let Some(x) = r.strip_prefix("? ") { b.untracked.push(x.into()); }
        i += 1;
    }
    b
}
/// `diff --numstat --no-renames -z`: `added\tremoved\tpath\0`; file nhị phân in `-`.
pub fn parse_numstat(out: &str) -> Vec<(String, i64, i64)> {
    out.split('\0').filter_map(|r| { let mut it = r.splitn(3, '\t'); let (a, d, p) = (it.next()?, it.next()?, it.next()?); (!p.is_empty()).then(|| (p.to_string(), a.parse().unwrap_or(0), d.parse().unwrap_or(0))) }).collect()
}
/// Untracked tính vào SỐ FILE nhưng không vào số dòng (`diff HEAD` không thấy file chưa add).
pub fn summarize(b: Branch, mut tracked: Vec<(String, i64, i64)>) -> Value {
    let (added, removed) = tracked.iter().fold((0, 0), |s, c| (s.0 + c.1, s.1 + c.2));
    tracked.sort_by(|x, y| (y.1 + y.2).cmp(&(x.1 + x.2)));
    let mut changes: Vec<Value> = tracked.into_iter().map(|(p, a, d)| json!({"path":p,"added":a,"removed":d})).collect();
    for p in &b.untracked { changes.push(json!({"path":p,"added":0,"removed":0,"untracked":true})); }
    // `files` lấy TRƯỚC khi cắt: số trên chip là sự thật, danh sách mới bị cắt.
    let files = changes.len(); changes.truncate(MAX_CHANGES);
    json!({"branch":b.branch,"upstream":b.upstream,"ahead":b.ahead,"behind":b.behind,"files":files,"untracked":b.untracked.len(),"added":added,"removed":removed,"changes":changes})
}
fn git(root: &str, args: &[&str]) -> Option<String> {
    // --no-optional-locks: `git status` mặc định ghi lại .git/index khi stat cũ — poll 5–30 s/lần là ghi SSD đều đặn.
    let mut c = std::process::Command::new("git"); c.arg("--no-optional-locks").arg("-C").arg(root).args(args);
    // Repo cỡ mộng mất ~0,4 s; 15 s là chỉ để không treo vĩnh viễn khi macOS giữ `open()` chờ quyền.
    let (out, ok, _) = crate::agents::run(c, std::time::Duration::from_secs(15), false);
    ok.then_some(out)
}
/// None = không phải repo (chip ẩn hẳn). Repo chưa có commit: `diff HEAD` lỗi, branch + untracked vẫn đúng.
pub fn read(root: &str) -> Option<Value> {
    let head = git(root, &["status", "--porcelain=v2", "-b", "-z"])?;
    let tracked = git(root, &["diff", "--numstat", "--no-renames", "-z", "HEAD"]).map(|o| parse_numstat(&o)).unwrap_or_default();
    Some(summarize(parse_branch(&head), tracked))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rename_nuot_path_cu() {
        let b = parse_branch("# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\x002 R. N... 100644 100644 100644 a b R100 mới.rs\0cũ.rs\0? tệp.txt\0");
        assert_eq!(b.branch.as_deref(), Some("main")); assert_eq!((b.ahead, b.behind), (2, 1)); assert_eq!(b.untracked, vec!["tệp.txt"]);
        let s = summarize(b, parse_numstat("3\t1\ta.rs\0-\t-\timg.png\0"));
        assert_eq!(s["files"], 3); assert_eq!(s["added"], 3); assert_eq!(s["changes"][0]["path"], "a.rs");
    }
}
