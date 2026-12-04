//! 2FA: mã TOTP (RFC 6238). Secret nằm trong `devhub/totp.json` (0600, cạnh config.json đang giữ
//! passcode) — không dùng Keychain: app ký ad-hoc đổi chữ ký mỗi bản build ⇒ macOS hỏi lại quyền mỗi lần.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry { pub name: String, pub secret: String, pub digits: u32, pub period: u64, pub algorithm: String }

pub fn base32(s: &str) -> Result<Vec<u8>, String> {
    let t: String = s.to_uppercase().chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    let t = t.trim_end_matches('=');
    if t.is_empty() { return Err("secret is empty".into()); }
    let (mut out, mut bits, mut val) = (vec![], 0u32, 0u32);
    for ch in t.chars() {
        let v = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".find(ch).ok_or("secret must be base32 (A–Z, 2–7)")? as u32;
        val = (val << 5) | v; bits += 5;
        if bits >= 8 { bits -= 8; out.push((val >> bits) as u8); val &= (1 << bits) - 1; }
    }
    Ok(out)
}
fn hash(alg: &str, data: &[u8]) -> Vec<u8> {
    use sha2::Digest;
    match alg { "sha256" => sha2::Sha256::digest(data).to_vec(), "sha512" => sha2::Sha512::digest(data).to_vec(), _ => sha1_smol::Sha1::from(data).digest().bytes().to_vec() }
}
fn hmac(alg: &str, key: &[u8], msg: &[u8]) -> Vec<u8> {
    let block = if alg == "sha512" { 128 } else { 64 };
    let mut k = if key.len() > block { hash(alg, key) } else { key.to_vec() }; k.resize(block, 0);
    let inner: Vec<u8> = k.iter().map(|b| b ^ 0x36).chain(msg.iter().copied()).collect();
    let outer: Vec<u8> = k.iter().map(|b| b ^ 0x5c).chain(hash(alg, &inner)).collect();
    hash(alg, &outer)
}
/// `now` tính bằng giây để test truyền giờ cố định.
pub fn code(e: &Entry, now: u64) -> String {
    let h = hmac(&e.algorithm, &base32(&e.secret).unwrap_or_default(), &(now / e.period).to_be_bytes());
    let o = (h[h.len() - 1] & 0xf) as usize;
    let bin = ((h[o] as u32 & 0x7f) << 24) | ((h[o + 1] as u32) << 16) | ((h[o + 2] as u32) << 8) | h[o + 3] as u32;
    format!("{:0w$}", bin % 10u32.pow(e.digits), w = e.digits as usize)
}
pub fn left(e: &Entry, now: u64) -> u64 { e.period - now % e.period }

fn pct_decode(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    let hex = |x: u8| (x as char).to_digit(16).map(|d| d as u8);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() { if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) { out.push(h * 16 + l); i += 3; continue; } }
        out.push(if b[i] == b'+' { b' ' } else { b[i] }); i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
/// Link `otpauth://totp/...` (từ QR) hoặc secret base32 trơn. Sai thì Err để ô nhập báo ngay.
pub fn parse(raw: &str, fallback: &str) -> Result<Entry, String> {
    let s = raw.trim();
    let clean = |x: &str| x.to_uppercase().chars().filter(|c| !c.is_whitespace() && *c != '-').collect::<String>().trim_end_matches('=').to_string();
    let Some(rest) = s.strip_prefix("otpauth://").or_else(|| s.strip_prefix("OTPAUTH://")) else {
        base32(s)?; return Ok(Entry { name: fallback.into(), secret: clean(s), digits: 6, period: 30, algorithm: "sha1".into() });
    };
    let (kind, rest) = rest.split_once('/').ok_or("bad otpauth link")?;
    if !kind.eq_ignore_ascii_case("totp") { return Err("only otpauth://totp is supported (no HOTP)".into()); }
    let (label, query) = rest.split_once('?').unwrap_or((rest, ""));
    let q = |k: &str| query.split('&').find_map(|kv| { let (a, b) = kv.split_once('=')?; a.eq_ignore_ascii_case(k).then(|| pct_decode(b)) });
    let secret = clean(&q("secret").unwrap_or_default()); base32(&secret)?;
    let label = pct_decode(label); let issuer = q("issuer").unwrap_or_default();
    let (li, acct) = match label.split_once(':') { Some((a, b)) => (a.trim().to_string(), b.trim().to_string()), None => (String::new(), label.trim().to_string()) };
    let name = [if issuer.is_empty() { li } else { issuer }, acct].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
    let digits: u32 = q("digits").map(|d| d.parse().unwrap_or(0)).unwrap_or(6);
    let period: u64 = q("period").map(|d| d.parse().unwrap_or(0)).unwrap_or(30);
    let algorithm = q("algorithm").unwrap_or("SHA1".into()).to_lowercase();
    if !(6..=8).contains(&digits) { return Err("digits must be 6–8".into()); }
    if !(1..=300).contains(&period) { return Err("bad period".into()); }
    if !["sha1", "sha256", "sha512"].contains(&algorithm.as_str()) { return Err("unsupported algorithm".into()); }
    Ok(Entry { name: if name.is_empty() { fallback.into() } else { name }, secret, digits, period, algorithm })
}

pub fn load(dir: &Path) -> Vec<Entry> {
    // Mục hỏng thì bỏ, không làm hỏng cả danh sách.
    std::fs::read(dir.join("totp.json")).ok().and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok()).unwrap_or_default().into_iter()
        .filter_map(|v| serde_json::from_value::<Entry>(v).ok()).filter(|e| base32(&e.secret).is_ok() && (6..=8).contains(&e.digits) && e.period > 0).collect()
}
pub fn save(dir: &Path, list: &[Entry]) -> Result<(), String> {
    let f = dir.join("totp.json");
    crate::store::write_atomic(&f, serde_json::to_string(list).unwrap_or_default().as_bytes()).map_err(|e| e.to_string())?;
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; let _ = std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)); }
    Ok(())
}
/// Gửi cho client: mã hiện tại + mã kế tiếp (sắp hết bước thì copy mã sau, dán vẫn còn hạn). Không bao giờ gửi secret.
pub fn view(list: &[Entry], now: u64) -> Value {
    json!(list.iter().enumerate().map(|(i, e)| json!({"index":i,"name":e.name,"code":code(e, now),"next":code(e, now + e.period),"left":left(e, now),"period":e.period})).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    // Vector RFC 6238 phụ lục B (key ASCII "12345678901234567890"…), T=59 s, 8 số.
    #[test]
    fn rfc6238() {
        let e = |alg: &str, key: &[u8]| Entry { name: "x".into(), secret: b32(key), digits: 8, period: 30, algorithm: alg.into() };
        let k20 = b"12345678901234567890"; let k32 = b"12345678901234567890123456789012"; let k64 = b"1234567890123456789012345678901234567890123456789012345678901234";
        assert_eq!(code(&e("sha1", k20), 59), "94287082");
        assert_eq!(code(&e("sha256", k32), 59), "46119246");
        assert_eq!(code(&e("sha512", k64), 59), "90693936");
        assert_eq!(code(&e("sha1", k20), 1111111109), "07081804");
    }
    fn b32(b: &[u8]) -> String {
        let a = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"; let (mut out, mut bits, mut val) = (String::new(), 0u32, 0u32);
        for x in b { val = (val << 8) | *x as u32; bits += 8; while bits >= 5 { bits -= 5; out.push(a[((val >> bits) & 31) as usize] as char); } val &= (1 << bits) - 1; }
        if bits > 0 { out.push(a[((val << (5 - bits)) & 31) as usize] as char); } out
    }
    #[test]
    fn otpauth() {
        let e = parse("otpauth://totp/ACME%20Co:anh%40x.vn?secret=jbsw y3dp&issuer=ACME&digits=6", "2FA").unwrap();
        assert_eq!((e.name.as_str(), e.secret.as_str(), e.digits), ("ACME · anh@x.vn", "JBSWY3DP", 6));
        assert!(parse("otpauth://hotp/x?secret=JBSWY3DP", "").is_err());
        assert!(parse("not-base32!", "").is_err());
        assert_eq!(parse("jbsw-y3dp", "Mine").unwrap().name, "Mine");
    }
}
