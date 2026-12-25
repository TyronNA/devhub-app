//! Trang Quota: phần CÒN LẠI của mọi gói, mỗi acc một mục. Số tới từ hai đường: chat đang chạy báo (đúng acc, không tốn gì)
//! và hỏi thẳng CLI lúc mở trang — cả hai đều không mở lượt nào. Lần đọc cuối nằm trong `quota.json` để trang hiện ngay.
//! Gói ngoài Claude/Codex khai trong config `quota`: app không biết tool nào cả, chỉ đọc những gì lệnh in ra.
use crate::{claude::history::parse_iso, codex, config::{self, CodexConfig}, store::{now_ms, num}};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{collections::{HashMap, HashSet}, path::PathBuf, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Lệnh in `nhóm⇥cửa sổ⇥NN%⇥ISO reset` mỗi dòng (% còn lại; cửa sổ có chữ "hour"/"week") ⇒ thanh đo; in kiểu khác ⇒ hiện nguyên chữ.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct QuotaCommand { pub name: String, pub command: Vec<String> }

#[derive(Clone)]
pub enum Source { Claude { exe: String, cwd: PathBuf }, Codex(Box<CodexConfig>), Command(Vec<String>) }
pub struct Account { pub id: String, pub name: String, pub source: Source }

pub enum Probe {
    Data(Value),
    /// Acc đăng nhập bằng token dài hạn: CLI không trả hạn mức ⇒ chỉ còn số chat báo, hỏi lại cũng vô ích.
    ChatOnly,
    Failed(String),
}

const FRESH_MS: f64 = 60_000.0;
const TIMEOUT: Duration = Duration::from_secs(45);
/// Mỗi CLI ~200–400 MB lúc khởi động: mở trang không được bật cả loạt cùng lúc.
static PROBES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

#[derive(Default)]
pub struct Quota { file: PathBuf, last: Map<String, Value>, dirty: bool, busy: HashSet<String>, tried: HashMap<String, f64>, chat_only: HashSet<String>, errors: HashMap<String, String> }

impl Quota {
    pub fn open(file: PathBuf) -> Self { let last = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default(); Self { file, last, ..Default::default() } }
    pub fn save(&mut self) { if std::mem::take(&mut self.dirty) { let _ = crate::store::write_atomic(&self.file, Value::Object(self.last.clone()).to_string().as_bytes()); } }
    pub fn has(&self, id: &str) -> bool { self.last.contains_key(id) }

    /// Usage của một chat (`quota5h…`/`quota7d…`). Field có mặt mà `null` = cửa sổ đó không còn áp dụng.
    pub fn observe(&mut self, id: &str, usage: &Value) {
        let at = observed_at(usage); if at <= 0.0 || self.last.get(id).and_then(|e| e["at"].as_f64()).is_some_and(|old| old > at) { return; }
        let mut e = self.last.get(id).cloned().filter(|e| e["groups"].is_array()).unwrap_or_else(|| json!({"groups":[{}]}));
        for (k, w) in [("quota5h", "h5"), ("quota7d", "d7")] {
            let Some(used) = usage.get(format!("{k}UsedPercentage")) else { continue };
            e["groups"][0][w] = used.as_f64().map(|u| window(100.0 - u, usage[format!("{k}ResetsAt")].as_f64())).unwrap_or(Value::Null);
        }
        e["at"] = num(at); e["via"] = json!("chat"); self.last.insert(id.into(), e); self.dirty = true;
    }
    /// Có nên hỏi CLI ngay không; `true` thì coi như đã bắt đầu hỏi.
    pub fn begin(&mut self, id: &str, force: bool) -> bool {
        let recent = self.tried.get(id).is_some_and(|t| now_ms() - t < FRESH_MS) || self.chat_only.contains(id);
        if self.busy.contains(id) || (recent && !force) { return false; }
        self.tried.insert(id.into(), now_ms()); self.busy.insert(id.into()); true
    }
    pub fn done(&mut self, id: &str, result: Probe) {
        self.busy.remove(id); self.errors.remove(id); self.chat_only.remove(id);
        match result {
            Probe::Data(mut e) => { e["at"] = num(now_ms()); self.last.insert(id.into(), e); self.dirty = true; self.save(); }
            Probe::ChatOnly => { self.chat_only.insert(id.into()); }
            Probe::Failed(why) => { self.errors.insert(id.into(), why); }
        }
    }
    pub fn view(&self, accounts: &[Account]) -> Value {
        let now = now_ms();
        json!({"accounts": accounts.iter().map(|a| {
            let mut e = self.last.get(&a.id).cloned().unwrap_or_else(|| json!({}));
            // Qua giờ reset mà chưa đọc lại: cửa sổ đã đầy lại, giữ số cũ là báo sai.
            if let Some(gs) = e["groups"].as_array_mut() { for g in gs { for w in ["h5", "d7"] { if g[w]["resetsAt"].as_f64().is_some_and(|r| r <= now) { g[w] = window(100.0, None); } } } }
            e["id"] = json!(a.id); e["name"] = json!(a.name); e["busy"] = json!(self.busy.contains(&a.id));
            if self.chat_only.contains(&a.id) { e["chatOnly"] = json!(true); }
            if let Some(x) = self.errors.get(&a.id) { e["error"] = json!(x); }
            e
        }).collect::<Vec<_>>()})
    }
}
pub fn observed_at(usage: &Value) -> f64 { ["quota5hObservedAt", "quota7dObservedAt"].iter().filter_map(|k| usage[*k].as_f64()).fold(0.0, f64::max) }
fn window(left: f64, resets_at: Option<f64>) -> Value { json!({"left": num((left.clamp(0.0, 100.0) * 10.0).round() / 10.0), "resetsAt": resets_at.map(num)}) }

pub async fn probe(source: Source) -> Probe {
    let Ok(_slot) = PROBES.acquire().await else { return Probe::Failed("shutting down".into()) };
    match source { Source::Claude { exe, cwd } => claude(&exe, &cwd).await, Source::Codex(cfg) => codex_limits(&cfg).await, Source::Command(argv) => command(&argv).await }
}

async fn claude(exe: &str, cwd: &std::path::Path) -> Probe {
    let mut c = crate::sys::tokio_command(config::expand_home(exe));
    // Không hook, không MCP: chỉ cần CLI đã đăng nhập, cwd là thứ wrapper dùng để chọn acc.
    c.args(["--print", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--setting-sources", "", "--strict-mcp-config"])
        .current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let mut ch = match c.spawn() { Ok(c) => c, Err(e) => return Probe::Failed(format!("{exe}: {e}")) };
    let (mut stdin, out) = (ch.stdin.take().expect("stdin"), ch.stdout.take().expect("stdout"));
    let ask = async {
        stdin.write_all(b"{\"type\":\"control_request\",\"request_id\":\"devhub-quota\",\"request\":{\"subtype\":\"get_usage\"}}\n").await.ok()?; stdin.flush().await.ok()?;
        let mut lines = BufReader::new(out).lines();
        while let Ok(Some(l)) = lines.next_line().await { if let Ok(m) = serde_json::from_str::<Value>(&l) && m["type"] == "control_response" && m["response"]["request_id"] == "devhub-quota" { return Some(m["response"].clone()); } }
        None
    };
    let r = tokio::time::timeout(TIMEOUT, ask).await;
    let _ = ch.kill().await;
    match r {
        Err(_) => Probe::Failed("claude did not answer in time".into()),
        Ok(None) => Probe::Failed("claude closed without answering".into()),
        Ok(Some(m)) if m["subtype"] != "success" => Probe::Failed(m["error"].as_str().unwrap_or("claude refused get_usage").into()),
        Ok(Some(m)) => from_claude(&m["response"]),
    }
}
fn from_claude(r: &Value) -> Probe {
    let l = &r["rate_limits"];
    let w = |k: &str| l[k]["utilization_precise"].as_f64().or(l[k]["utilization"].as_f64()).map(|u| window(100.0 - u, l[k]["resets_at"].as_str().and_then(parse_iso))).unwrap_or(Value::Null);
    let (h5, d7) = (w("five_hour"), w("seven_day"));
    if h5.is_null() && d7.is_null() { return Probe::ChatOnly; }
    Probe::Data(json!({"plan": r["subscription_type"], "groups": [{"h5": h5, "d7": d7}]}))
}

async fn codex_limits(cfg: &CodexConfig) -> Probe {
    match tokio::time::timeout(TIMEOUT, codex::server::rate_limits(cfg)).await {
        Err(_) => Probe::Failed("codex did not answer in time".into()), Ok(Err(e)) => Probe::Failed(e), Ok(Ok(r)) => from_codex(&r["rateLimits"]),
    }
}
fn from_codex(l: &Value) -> Probe {
    let mut g = json!({});
    // Gói đổi được độ dài cửa sổ ⇒ nhận theo số phút, không theo primary/secondary.
    for w in [&l["primary"], &l["secondary"]] {
        let k = match w["windowDurationMins"].as_f64() { Some(300.0) => "h5", Some(10080.0) => "d7", _ => continue };
        if let Some(u) = w["usedPercent"].as_f64() { g[k] = window(100.0 - u, w["resetsAt"].as_f64().map(|s| s * 1000.0)); }
    }
    if g["h5"].is_null() && g["d7"].is_null() { return Probe::Failed("codex reported no plan limits".into()); }
    Probe::Data(json!({"plan": l["planType"], "groups": [g]}))
}

async fn command(argv: &[String]) -> Probe {
    let mut c = crate::sys::tokio_command(config::expand_home(&argv[0]));
    c.args(&argv[1..]).current_dir(config::home()).stdin(Stdio::null()).kill_on_drop(true);
    match tokio::time::timeout(TIMEOUT, c.output()).await {
        Err(_) => Probe::Failed(format!("{} did not answer in time", argv[0])),
        Ok(Err(e)) => Probe::Failed(format!("{}: {e}", argv[0])),
        Ok(Ok(o)) if !o.status.success() => Probe::Failed(String::from_utf8_lossy(&o.stderr).lines().rfind(|l| !l.trim().is_empty()).map(|l| l.trim().chars().take(200).collect()).unwrap_or_else(|| format!("{}: exit {}", argv[0], o.status.code().unwrap_or(-1)))),
        Ok(Ok(o)) => from_table(&String::from_utf8_lossy(&o.stdout)).map(Probe::Data).unwrap_or_else(|| Probe::Failed(format!("{} printed nothing", argv[0]))),
    }
}
fn from_table(out: &str) -> Option<Value> {
    let mut groups: Vec<Value> = vec![];
    for l in out.lines() {
        let c: Vec<&str> = l.split('\t').map(str::trim).collect(); if c.len() < 3 { continue; }
        let Some(left) = c[2].strip_suffix('%').and_then(|x| x.trim().parse::<f64>().ok()) else { continue };
        let win = c[1].to_lowercase(); let k = if win.contains("week") { "d7" } else if win.contains("hour") { "h5" } else { continue };
        let i = groups.iter().position(|g| g["label"] == c[0]).unwrap_or_else(|| { groups.push(json!({"label": c[0]})); groups.len() - 1 });
        groups[i][k] = window(left, c.get(3).and_then(|s| parse_iso(s)));
    }
    if !groups.is_empty() { return Some(json!({"groups": groups})); }
    let text = out.lines().map(str::trim).filter(|l| !l.is_empty()).take(4).collect::<Vec<_>>().join(" · ");
    (!text.is_empty()).then(|| json!({"text": text.chars().take(240).collect::<String>()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn data(p: Probe) -> Value { match p { Probe::Data(v) => v, Probe::ChatOnly => json!("chat-only"), Probe::Failed(e) => json!(e) } }
    fn acc(id: &str) -> Account { Account { id: id.into(), name: id.into(), source: Source::Command(vec![]) } }
    #[test]
    fn claude_doc_con_lai_va_acc_token() {
        let v = data(from_claude(&json!({"subscription_type":"team","rate_limits":{"five_hour":{"utilization":38,"utilization_precise":37.9,"resets_at":"2026-12-25T01:30:00+00:00"},"seven_day":{"utilization":93,"resets_at":null}}})));
        assert_eq!(v["groups"][0]["h5"], json!({"left":62.1,"resetsAt":1798162200000i64})); assert_eq!(v["groups"][0]["d7"], json!({"left":7,"resetsAt":null})); assert_eq!(v["plan"], "team");
        assert_eq!(data(from_claude(&json!({"rate_limits":null,"rate_limits_available":false}))), "chat-only");
    }
    #[test]
    fn codex_theo_so_phut() {
        let v = data(from_codex(&json!({"planType":"plus","primary":{"usedPercent":100,"windowDurationMins":10080,"resetsAt":1798327727},"secondary":null})));
        assert_eq!(v["groups"][0]["d7"], json!({"left":0,"resetsAt":1798327727000i64})); assert!(v["groups"][0]["h5"].is_null());
    }
    #[test]
    fn lenh_ngoai_bang_hoac_chu() {
        let v = from_table("Gemini\tWeekly Limit Remaining\t98%\t2026-12-27T00:32:00Z\nGemini\tFive Hour Limit Remaining\t100%\t\nOther\tWeekly\t50%\n").unwrap();
        assert_eq!(v["groups"].as_array().unwrap().len(), 2); assert_eq!(v["groups"][0]["h5"]["left"], 100); assert!(v["groups"][0]["d7"]["resetsAt"].is_number()); assert_eq!(v["groups"][1]["label"], "Other");
        assert_eq!(from_table("Balance: 192 units\n\nActive: 0\n").unwrap()["text"], "Balance: 192 units · Active: 0"); assert!(from_table(" \n").is_none());
    }
    #[test]
    fn chat_bao_moi_hon_thi_thay_cu_hon_thi_bo() {
        let mut q = Quota::default(); let now = now_ms();
        q.observe("a", &json!({"quota5hUsedPercentage":10,"quota5hObservedAt":now,"quota5hResetsAt":now+9e6,"quota7dUsedPercentage":40,"quota7dObservedAt":now,"quota7dResetsAt":now-1.0}));
        q.observe("a", &json!({"quota5hUsedPercentage":99,"quota5hObservedAt":now-5.0})); q.observe("a", &json!({"inputTokens":3}));
        let v = q.view(&[acc("a"), acc("b")]); let g = &v["accounts"][0]["groups"][0];
        assert_eq!(g["h5"]["left"], 90); assert_eq!(g["d7"]["left"], 100, "qua giờ reset ⇒ đầy lại"); assert!(v["accounts"][1]["groups"].is_null());
        q.observe("a", &json!({"quota5hUsedPercentage":null,"quota5hObservedAt":now+1.0})); assert!(q.last["a"]["groups"][0]["h5"].is_null());
    }
    #[test]
    fn khong_hoi_don_dap_va_giu_so_cu_khi_loi() {
        let mut q = Quota::default(); q.observe("a", &json!({"quota5hUsedPercentage":10,"quota5hObservedAt":now_ms()}));
        assert!(q.begin("a", false) && !q.begin("a", true), "đang hỏi thì không hỏi chồng");
        q.done("a", Probe::Failed("x".into())); assert!(!q.begin("a", false) && q.begin("a", true));
        q.done("a", Probe::ChatOnly); q.tried.clear(); assert!(!q.begin("a", false), "acc chỉ có số từ chat: chỉ hỏi lại khi bấm ⟳");
        assert_eq!(q.view(&[acc("a")])["accounts"][0]["groups"][0]["h5"]["left"], 90);
    }
}
