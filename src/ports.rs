//! Cổng TCP đang LISTEN, nhóm theo project. Port `portScanner.ts`.
//! Không có root nên chỉ thấy process của chính user — đúng phạm vi cần.
use crate::claude::history::project_for_cwd;
use crate::store::Project;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Proc { pub pid: u32, pub command: String, pub cwd: Option<String>, pub ports: Vec<u16> }

/// `lsof -F`: mỗi field một dòng, tiền tố p=pid c=command n=name; p/c áp cho mọi n phía sau.
#[cfg_attr(windows, allow(dead_code))]
fn fields(out: &str, mut on: impl FnMut(u32, &str, &str)) {
    let (mut pid, mut cmd) = (0u32, String::new());
    for l in out.lines() {
        let (tag, val) = match l.chars().next() { Some(c) => (c, &l[c.len_utf8()..]), None => continue };
        match tag { 'p' => { pid = val.parse().unwrap_or(0); cmd.clear(); } 'c' => cmd = val.into(), 'n' if pid > 0 => on(pid, &cmd, val), _ => {} }
    }
}
/// `*:8080`, `127.0.0.1:8080`, `[::1]:8080` -> 8080.
pub fn port_of(name: &str) -> Option<u16> { name.rsplit_once(':')?.1.parse().ok().filter(|p| *p > 0) }

#[cfg_attr(windows, allow(dead_code))]
pub fn parse_listen(out: &str) -> BTreeMap<u32, Proc> {
    let mut m: BTreeMap<u32, Proc> = BTreeMap::new();
    fields(out, |pid, cmd, name| {
        let Some(port) = port_of(name) else { return };
        let p = m.entry(pid).or_insert_with(|| Proc { pid, command: if cmd.is_empty() { pid.to_string() } else { cmd.into() }, cwd: None, ports: vec![] });
        // Bind cả IPv4 lẫn IPv6 thì cùng cổng ra hai lần.
        if !p.ports.contains(&port) { p.ports.push(port); }
    });
    for p in m.values_mut() { p.ports.sort(); }
    m
}

fn lsof(args: &[&str]) -> String {
    // lsof trả exit 1 khi có pid không đọc được, nhưng stdout vẫn dùng được.
    crate::sys::command("lsof").args(args).stderr(std::process::Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// Windows không có lsof: `netstat -ano` cho pid/cổng, `tasklist` cho tên. Không đọc được cwd của process khác ⇒
/// không nhóm theo project được, tất cả vào một nhóm.
#[cfg(windows)]
pub fn scan() -> Vec<Proc> {
    let out = |c: &mut std::process::Command| c.output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let mut by = parse_netstat(&out(crate::sys::command("netstat").args(["-ano", "-p", "TCP"])));
    by.extend(parse_netstat(&out(crate::sys::command("netstat").args(["-ano", "-p", "TCPv6"]))).into_iter().filter(|(k, _)| !by.contains_key(k)).collect::<Vec<_>>());
    if by.is_empty() { return vec![]; }
    let names = parse_tasklist(&out(crate::sys::command("tasklist").args(["/FO", "CSV", "/NH"])));
    for p in by.values_mut() { if let Some(n) = names.get(&p.pid) { p.command = n.clone(); } }
    let mut v: Vec<Proc> = by.into_values().collect();
    v.sort_by_key(|p| p.ports[0]);
    v
}
/// `  TCP    0.0.0.0:3000    0.0.0.0:0    LISTENING    1234`. Chữ LISTENING bị dịch trên Windows bản địa hoá
/// (ABHÖREN…) ⇒ nhận socket listen qua địa chỉ đầu kia `:0`, cột pid là cột cuối.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_netstat(out: &str) -> BTreeMap<u32, Proc> {
    let mut m: BTreeMap<u32, Proc> = BTreeMap::new();
    for l in out.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 5 || !f[0].eq_ignore_ascii_case("TCP") || !f[2].ends_with(":0") { continue; }
        let (Some(port), Ok(pid)) = (port_of(f[1]), f[f.len() - 1].parse::<u32>()) else { continue };
        if pid == 0 { continue; }
        let p = m.entry(pid).or_insert_with(|| Proc { pid, command: pid.to_string(), cwd: None, ports: vec![] });
        if !p.ports.contains(&port) { p.ports.push(port); }
    }
    for p in m.values_mut() { p.ports.sort(); }
    m
}
/// `"node.exe","1234","Console","1","45,000 K"` → pid → `node`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_tasklist(out: &str) -> HashMap<u32, String> {
    out.lines().filter_map(|l| { let f: Vec<&str> = l.split("\",\"").collect(); let pid = f.get(1)?.trim_matches('"').parse().ok()?;
        let n = f.first()?.trim_matches('"'); Some((pid, n.strip_suffix(".exe").unwrap_or(n).to_string())) }).collect()
}

#[cfg(not(windows))]
pub fn scan() -> Vec<Proc> {
    let mut by = parse_listen(&lsof(&["-nP", "-iTCP", "-sTCP:LISTEN", "-F", "pcn"]));
    if by.is_empty() { return vec![]; }
    let pids = by.keys().map(|p| p.to_string()).collect::<Vec<_>>().join(",");
    let mut cwds: HashMap<u32, String> = HashMap::new();
    fields(&lsof(&["-a", "-d", "cwd", "-p", &pids, "-F", "pn"]), |pid, _, name| { cwds.entry(pid).or_insert_with(|| name.into()); });
    for p in by.values_mut() { p.cwd = cwds.get(&p.pid).filter(|c| c.as_str() != "/").cloned(); }
    let mut v: Vec<Proc> = by.into_values().collect();
    v.sort_by_key(|p| p.ports[0]);
    v
}

/// pid có thật đang LISTEN trên cổng này không — chặn việc client gửi pid bất kỳ để kill.
pub fn listening(pid: u32, port: u16) -> bool {
    #[cfg(windows)]
    { let o = crate::sys::command("netstat").args(["-ano", "-p", "TCP"]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
      return parse_netstat(&o).get(&pid).is_some_and(|p| p.ports.contains(&port)); }
    #[allow(unreachable_code)]
    let out = lsof(&["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"]);
    out.lines().any(|l| l.trim().parse::<u32>().ok() == Some(pid))
}
pub fn alive(pid: u32) -> bool { crate::sys::alive(pid) }
pub fn signal(pid: u32, sig: &str) -> bool { crate::sys::signal(&[pid], sig) }

pub const PINNED: &str = "Pinned";
const SYSTEM: &str = "System";
/// Basename của cwd thường là tên repo, TRỪ khi chạy từ `~/Library` (docker ra `Data`) ⇒ lấy tên lệnh.
fn group_name(p: &Proc) -> String {
    match &p.cwd { None => String::new(), Some(c) if c.contains("/Library/") => p.command.clone(), Some(c) => Path::new(c).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }
}

/// Nhóm theo project Dev Hub; repo chưa add vẫn nhóm riêng theo thư mục (dồn chung thì server thật
/// lẫn với daemon hệ thống). Cổng ghim SANG nhóm Pinned, không nằm hai chỗ.
pub fn group(procs: &[Proc], projects: &[Project], pins: &HashSet<u16>) -> Vec<Value> {
    struct G { name: String, project: Option<String>, known: bool, pinned: bool, procs: Vec<Value> }
    let mut gs: Vec<(String, G)> = vec![];
    let mut put = |key: String, name: String, project: Option<&Project>, pinned: bool, p: &Proc, ports: Vec<u16>, from: Option<String>| {
        let i = match gs.iter().position(|(k, _)| *k == key) { Some(i) => i, None => { gs.push((key, G { name, project: project.map(|x| x.id.clone()), known: project.is_some(), pinned, procs: vec![] })); gs.len() - 1 } };
        let mut v = json!({"pid":p.pid,"command":p.command,"cwd":p.cwd,"ports":ports}); if let Some(f) = from { v["group"] = json!(f); }
        gs[i].1.procs.push(v);
    };
    for p in procs {
        let project = p.cwd.as_deref().and_then(|c| project_for_cwd(projects, c));
        let name = project.map(|x| x.name.clone()).unwrap_or_else(|| { let n = group_name(p); if n.is_empty() { SYSTEM.into() } else { n } });
        // Key ≠ nhãn: hai repo cùng basename ("api") khác path không được gộp.
        let key = match project { Some(x) => format!("p:{}", x.id), None => format!("n:{name}\u{0}{}", p.cwd.clone().unwrap_or_default()) };
        let (pinned, rest): (Vec<u16>, Vec<u16>) = p.ports.iter().partition(|x| pins.contains(x));
        if !pinned.is_empty() { put(PINNED.into(), PINNED.into(), None, true, p, pinned, Some(name.clone())); }
        if !rest.is_empty() { put(key, name, project, false, p, rest, None); }
    }
    let mut v: Vec<G> = gs.into_iter().map(|(_, g)| g).collect();
    v.sort_by(|a, b| (!a.pinned).cmp(&!b.pinned).then((a.name == SYSTEM).cmp(&(b.name == SYSTEM))).then(b.known.cmp(&a.known)).then(a.name.cmp(&b.name)));
    v.into_iter().map(|g| json!({"name":g.name,"projectId":g.project,"known":g.known,"pinned":g.pinned,"procs":g.procs})).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn netstat_tasklist_windows() {
        let ns = "\r\nActive Connections\r\n\r\n  Proto  Local Address          Foreign Address        State           PID\r\n  TCP    0.0.0.0:3000           0.0.0.0:0              LISTENING       4120\r\n  TCP    [::]:3000              [::]:0                 ABHÖREN         4120\r\n  TCP    127.0.0.1:5432         0.0.0.0:0              LISTENING       88\r\n  TCP    192.168.1.5:50122      140.82.114.4:443       ESTABLISHED     4120\r\n  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       0\r\n";
        let m = parse_netstat(ns);
        assert_eq!(m.len(), 2); assert_eq!(m[&4120].ports, vec![3000]); assert_eq!(m[&88].ports, vec![5432]);
        let t = parse_tasklist("\"node.exe\",\"4120\",\"Console\",\"1\",\"45,000 K\"\r\n\"postgres.exe\",\"88\",\"Services\",\"0\",\"9,000 K\"\r\n");
        assert_eq!(t[&4120], "node"); assert_eq!(t[&88], "postgres");
    }
    #[test]
    fn lsof_gop_ipv4_ipv6() {
        let m = parse_listen("p10\ncnode\nn*:3000\nn[::1]:3000\nn127.0.0.1:9229\np20\ncpython\nn*:8000\n");
        assert_eq!(m[&10].ports, vec![3000, 9229]); assert_eq!(m[&20].command, "python");
    }
    #[test]
    fn ghim_sang_pinned_va_khong_gop_trung_ten() {
        let pr = |id: &str, r: &str| Project { id: id.into(), workspace_id: "w".into(), name: "api".into(), root_path: r.into(), git_root: None, created_at: 0.0, updated_at: 0.0, chrome_profile: None };
        let projects = vec![pr("a", "/x/api"), pr("b", "/y/api")];
        let procs = vec![Proc { pid: 1, command: "node".into(), cwd: Some("/x/api".into()), ports: vec![3000, 3001] }, Proc { pid: 2, command: "node".into(), cwd: Some("/y/api".into()), ports: vec![4000] }, Proc { pid: 3, command: "ControlCe".into(), cwd: None, ports: vec![5000] }];
        let g = group(&procs, &projects, &[3001].into_iter().collect());
        assert_eq!(g[0]["name"], "Pinned"); assert_eq!(g[0]["procs"][0]["group"], "api");
        assert_eq!(g.iter().filter(|x| x["name"] == "api").count(), 2);
        assert_eq!(g.last().unwrap()["name"], "System");
    }
}
