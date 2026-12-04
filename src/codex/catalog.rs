//! Catalog model + cửa sổ context. Nguồn chuẩn `codex debug models` (CLI tự render, có
//! `context_window` và effort theo model); `models_cache.json` chỉ là bản CLI cache lại.
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Model { pub slug: String, pub label: String, pub efforts: Vec<String>, pub context_window: Option<f64>, pub effective_percent: Option<f64> }

pub fn parse_catalog(text: &str) -> Vec<Model> {
    let Ok(d) = serde_json::from_str::<Value>(text) else { return vec![] };
    d["models"].as_array().map(|a| a.iter().filter(|m| m["slug"].is_string() && m["visibility"] != "hide").map(|m| Model {
        slug: m["slug"].as_str().unwrap().into(),
        label: m["display_name"].as_str().filter(|x| !x.is_empty()).unwrap_or(m["slug"].as_str().unwrap()).into(),
        efforts: m["supported_reasoning_levels"].as_array().map(|l| l.iter().filter_map(|x| x["effort"].as_str().map(String::from)).collect()).unwrap_or_default(),
        context_window: m["context_window"].as_f64().filter(|x| *x > 0.0),
        effective_percent: m["effective_context_window_percent"].as_f64(),
    }).collect()).unwrap_or_default()
}
/// Cửa sổ Codex thực dùng = context_window × effective_context_window_percent.
pub fn effective_window(m: &Model) -> Option<f64> {
    let w = m.context_window?;
    let x = match m.effective_percent { Some(p) if p > 0.0 && p <= 100.0 => (w * p / 100.0).floor(), _ => w };
    (x > 0.0).then_some(x)
}

static CACHE: Mutex<Option<HashMap<PathBuf, (Instant, Vec<Model>)>>> = Mutex::new(None);
/// Cache 60 s; hết hạn mà bản cũ có dữ liệu thì giữ (bản đó thường là từ `debug models`).
pub fn models(home: &Path) -> Vec<Model> {
    let mut g = CACHE.lock().unwrap(); let m = g.get_or_insert_with(HashMap::new);
    if let Some((at, v)) = m.get(home) { if at.elapsed() < Duration::from_secs(60) || !v.is_empty() { return v.clone(); } }
    let v = std::fs::read_to_string(home.join("models_cache.json")).map(|t| parse_catalog(&t)).unwrap_or_default();
    m.insert(home.into(), (Instant::now(), v.clone())); v
}
/// Chạy `codex debug models` (chặn, tối đa 8 s); lệnh hỏng thì giữ nguyên cache.
pub fn refresh(executable: &Path, home: &Path) {
    let child = std::process::Command::new(executable).args(["debug", "models"]).env("CODEX_HOME", home)
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn();
    let Ok(mut child) = child else { return };
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut out = child.stdout.take();
    let reader = std::thread::spawn(move || { let mut s = String::new(); if let Some(o) = out.as_mut() { use std::io::Read; let _ = o.take(8 * 1024 * 1024).read_to_string(&mut s); } s });
    loop {
        match child.try_wait() { Ok(Some(st)) => { let text = reader.join().unwrap_or_default(); if st.success() { let v = parse_catalog(&text); if !v.is_empty() { CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(home.into(), (Instant::now(), v)); } } return; }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => { let _ = child.kill(); let _ = child.wait(); return; } }
    }
}

/// `model_context_window` trong config.toml là override thật. KHÔNG dùng `model_auto_compact_token_limit`
/// — đó là ngưỡng kích hoạt auto-compact, lấy làm cửa sổ là ra phần trăm sai.
pub fn toml_int(toml: &str, key: &str) -> Option<f64> {
    toml.lines().find_map(|l| { let l = l.trim_start(); let r = l.strip_prefix(key)?.trim_start().strip_prefix('=')?.trim_start();
        let d: String = r.chars().take_while(|c| c.is_ascii_digit()).collect(); d.parse::<f64>().ok().filter(|x| *x > 0.0) })
}
pub fn toml_str(toml: &str, key: &str) -> Option<String> {
    toml.lines().find_map(|l| { let l = l.trim_start(); let r = l.strip_prefix(key)?.trim_start().strip_prefix('=')?.trim_start().strip_prefix('"')?; Some(r[..r.find('"')?].to_string()) })
}
/// Override trong config.toml, rồi catalog. Không suy ra được ⇒ None (UI hiện `—`, không đoán).
pub fn context_window(model: Option<&str>, home: &Path) -> Option<f64> {
    let toml = std::fs::read_to_string(home.join("config.toml")).unwrap_or_default();
    if let Some(w) = toml_int(&toml, "model_context_window") { return Some(w); }
    let slug = model.map(String::from).or_else(|| toml_str(&toml, "model"))?;
    models(home).iter().find(|m| m.slug == slug).and_then(effective_window)
}
/// Effort của model đang chọn; không rõ model thì gộp mọi mức catalog biết.
pub fn efforts(model: Option<&str>, home: &Path) -> Vec<String> {
    let list = models(home);
    if let Some(m) = model.and_then(|s| list.iter().find(|m| m.slug == s)) { if !m.efforts.is_empty() { return m.efforts.clone(); } }
    let mut out: Vec<String> = vec![];
    for e in list.iter().flat_map(|m| m.efforts.iter()) { if !out.contains(e) { out.push(e.clone()); } }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn toml_khong_nham_khoa() {
        let t = "model = \"gpt-x\"\nmodel_auto_compact_token_limit = 9\nmodel_context_window = 400000\n";
        assert_eq!(toml_int(t, "model_context_window"), Some(400000.0));
        assert_eq!(toml_str(t, "model"), Some("gpt-x".into()));
        assert_eq!(toml_int("model_auto_compact_token_limit = 9", "model_context_window"), None);
    }
    #[test]
    fn cua_so_hieu_dung() {
        let v = parse_catalog(r#"{"models":[{"slug":"a","context_window":500000,"effective_context_window_percent":95,"supported_reasoning_levels":[{"effort":"low"}]},{"slug":"b","visibility":"hide"}]}"#);
        assert_eq!(v.len(), 1); assert_eq!(effective_window(&v[0]), Some(475000.0)); assert_eq!(v[0].efforts, vec!["low"]);
    }
}
