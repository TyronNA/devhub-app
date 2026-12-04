//! VPN cần OTP mỗi lần bật: `up` chứa `{otp}`, Dev Hub hỏi mã rồi thay vào. Quyền root là việc của
//! lệnh (sudoers NOPASSWD cho helper do root sở hữu) — app không có terminal để gõ mật khẩu.
use crate::agents::run_sh;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct VpnSpec { pub name: String, pub up: String, pub down: String, pub status: String, #[serde(skip_serializing_if = "String::is_empty")] pub check: String }

/// Chỉ chữ số mới được thay vào lệnh shell — chặn chèn lệnh qua ô nhập.
pub fn is_otp(s: &str) -> bool { let t = s.trim(); (4..=8).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit()) }
pub fn with_otp(cmd: &str, otp: &str) -> Result<String, String> { if !is_otp(otp) { return Err("OTP must be 4–8 digits".into()); } Ok(cmd.replace("{otp}", otp.trim())) }

/// openvpn management in "…,CONNECTED,SUCCESS,<ip>,…"; script khác in "connected"/"up".
pub fn parse_status(out: &str) -> (bool, String) {
    let t = out.trim(); let low = t.to_lowercase();
    let words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric()).collect();
    let first = low.lines().next().unwrap_or("").split_whitespace().next().unwrap_or("");
    let connected = (words.contains(&"connected") || first == "up") && !low.contains("not connected") && !words.contains(&"disconnected") && first != "down";
    let ip = connected.then(|| t.split(|c: char| !(c.is_ascii_digit() || c == '.')).find(|w| w.split('.').count() == 4 && w.split('.').all(|p| !p.is_empty() && p.len() <= 3)).map(String::from)).flatten();
    (connected, if connected { ip.unwrap_or("connected".into()) } else { "down".into() })
}
pub fn status(v: &VpnSpec) -> Value {
    let (out, ok, timed) = run_sh(&v.status, &crate::config::home(), Duration::from_secs(8));
    let (connected, detail) = if timed { (false, "unavailable: status timed out".to_string()) } else if !ok && out.trim().is_empty() { (false, "unavailable".into()) } else { parse_status(&out) };
    json!({"name":v.name,"connected":connected,"detail":detail})
}
pub fn statuses(list: &[VpnSpec]) -> Vec<Value> {
    let hs: Vec<_> = list.iter().cloned().map(|v| std::thread::spawn(move || status(&v))).collect();
    hs.into_iter().filter_map(|h| h.join().ok()).collect()
}
/// `up` của openvpn chờ tới ~30 s cho tới CONNECTED. Bật xong thì chạy `check`: VPN đẩy DNS có thể
/// làm cả máy mất mạng ⇒ phải nói to chứ không im lặng.
pub fn up(v: &VpnSpec, otp: &str) -> Value {
    let cmd = match with_otp(&v.up, otp) { Ok(c) => c, Err(e) => return json!({"ok":false,"output":e}) };
    let (out, ok, timed) = run_sh(&cmd, &crate::config::home(), Duration::from_secs(60));
    let st = status(v);
    let mut r = json!({"ok":ok && !timed,"output":tail(&out),"status":st});
    if st["connected"] == true && !v.check.trim().is_empty() {
        let (c, cok, _) = run_sh(&v.check, &crate::config::home(), Duration::from_secs(8));
        if !cok { r["warning"] = json!(format!("connected, but local network check failed — {}", tail(&c))); }
    }
    r
}
pub fn down(v: &VpnSpec) -> Value {
    let (out, ok, timed) = run_sh(&v.down, &crate::config::home(), Duration::from_secs(16));
    json!({"ok":ok && !timed,"output":tail(&out),"status":status(v)})
}
fn tail(s: &str) -> String { let l: Vec<&str> = s.trim().lines().collect(); l[l.len().saturating_sub(6)..].join("\n").chars().take(600).collect() }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn otp_chi_so() {
        assert!(with_otp("vpn up {otp}", "123456").unwrap() == "vpn up 123456");
        assert!(with_otp("vpn up {otp}", "1; rm -rf ~").is_err() && !is_otp("12"));
    }
    #[test]
    fn status_openvpn() {
        assert_eq!(parse_status("1733,CONNECTED,SUCCESS,10.8.0.6,1.2.3.4"), (true, "10.8.0.6".into()));
        assert_eq!(parse_status("not connected").0, false);
        assert_eq!(parse_status("down").0, false);
        assert_eq!(parse_status("up since 10:00").1, "connected");
    }
}
