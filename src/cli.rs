//! CLI cài kiểu npm global không tự update, và chạy qua stream-json thì banner "update available"
//! của nó bị nuốt ⇒ tự so với registry. Chỗ DUY NHẤT app đi ra Internet: mọi lỗi đều im lặng.
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

pub const PACKAGES: [(&str, &str); 2] = [("claude", "@anthropic-ai/claude-code"), ("codex", "@openai/codex")];
const CHECK_MS: f64 = 6.0 * 3600.0 * 1000.0;

/// "2.1.266 (Claude Code)", "codex-cli 0.153.4", "v1.2.3".
pub fn parse_version(t: &str) -> Option<String> {
    t.split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',').find_map(|w| {
        let w = w.strip_prefix('v').unwrap_or(w);
        let core = w.split(|c| c == '-' || c == '+').next()?;
        (core.split('.').count() == 3 && core.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))).then(|| w.to_string())
    })
}
/// Prerelease thấp hơn bản release cùng số (2.1.0-rc < 2.1.0).
pub fn compare(a: &str, b: &str) -> std::cmp::Ordering {
    let sp = |v: &str| { let (c, p) = v.split_once(|c| c == '-' || c == '+').unwrap_or((v, "")); (c.split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>(), p.to_string()) };
    let ((x, xp), (y, yp)) = (sp(a), sp(b));
    x.cmp(&y).then_with(|| match (xp.is_empty(), yp.is_empty()) { (true, true) => std::cmp::Ordering::Equal, (true, false) => std::cmp::Ordering::Greater, (false, true) => std::cmp::Ordering::Less, _ => xp.cmp(&yp) })
}
fn installed(exe: &str) -> Option<String> {
    let mut c = std::process::Command::new(crate::config::expand_home(exe)); c.arg("--version");
    let (out, ok, _) = crate::agents::run(c, Duration::from_secs(5), false);
    ok.then(|| parse_version(&out)).flatten()
}
fn latest(pkg: &str) -> Option<String> {
    let mut c = std::process::Command::new("curl");
    c.args(["-sfL", "-m", "5", "-H", "accept: application/vnd.npm.install-v1+json, application/json", &format!("https://registry.npmjs.org/{}/latest", pkg.replace('/', "%2F"))]);
    let (out, ok, _) = crate::agents::run(c, Duration::from_secs(8), false);
    ok.then(|| serde_json::from_str::<Value>(&out).ok()?["version"].as_str().map(String::from)).flatten()
}
/// Version binary đọc mỗi lần (rẻ); registry chỉ hỏi 6 giờ/lần, cache trong `cli-versions.json`.
pub fn drifts(dir: &Path, exes: &[(&str, String)], now: f64) -> Vec<Value> {
    let f = dir.join("cli-versions.json");
    let mut cache: serde_json::Map<String, Value> = std::fs::read(&f).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut dirty = false; let mut out = vec![];
    for (provider, pkg) in PACKAGES {
        let Some(exe) = exes.iter().find(|(p, _)| *p == provider).map(|(_, e)| e.clone()) else { continue };
        let Some(have) = installed(&exe) else { continue };
        let fresh = cache.get(provider).and_then(|e| e["at"].as_f64()).map(|at| now - at < CHECK_MS).unwrap_or(false);
        if !fresh { cache.insert(provider.into(), json!({"at":now,"latest":latest(pkg)})); dirty = true; }
        if let Some(l) = cache[provider]["latest"].as_str() { if compare(&have, l) == std::cmp::Ordering::Less { out.push(json!({"provider":provider,"installed":have,"latest":l,"pkg":pkg,"command":command(pkg)})); } }
    }
    if dirty { let _ = crate::store::write_atomic(&f, Value::Object(cache).to_string().as_bytes()); }
    out
}
pub fn command(pkg: &str) -> String { format!("npm install -g {pkg}@latest") }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version() {
        assert_eq!(parse_version("2.1.266 (Claude Code)").as_deref(), Some("2.1.266"));
        assert_eq!(parse_version("codex-cli 0.153.4").as_deref(), Some("0.153.4"));
        assert_eq!(parse_version("v1.2.3-rc.1").as_deref(), Some("1.2.3-rc.1"));
        assert!(compare("2.1.0-rc", "2.1.0").is_lt() && compare("2.10.0", "2.9.9").is_gt() && compare("1.0.0", "1.0.0").is_eq());
    }
}
