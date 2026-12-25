//! Cấu hình: `config.json` trong data dir. Lần chạy đầu nhập các khoá `devHub.*` từ settings.json
//! của VS Code — người dùng chuyển sang từ extension không phải khai lại wrapper/acc/passcode.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeConfig {
    pub executable: String,
    pub permission_mode: String,
    pub model: String,
    pub effort: String,
    pub models: Vec<String>,
    pub append_system_prompt: String,
    pub auto_compact: String,
    pub prompt_cache_ttl: String,
    /// `strict` = `--strict-mcp-config`: mỗi process claude khỏi tự dựng cây MCP riêng.
    pub mcp: String,
    pub artifacts: bool,
    pub idle_minutes: u64,
    pub alt_account_file: String,
    pub alt_account_name: String,
    pub default_account_name: String,
    /// Model đặt tên + tình trạng cho chat sau mỗi lượt (label.rs). Rỗng = tắt: mỗi lượt tốn thêm một lần gọi.
    pub label_model: String,
    /// Chat chạy dưới các thư mục này thì không đặt tên (vd chat giọng nói hỏi một câu rồi thôi).
    pub label_skip: Vec<String>,
}
impl Default for ClaudeConfig {
    fn default() -> Self {
        Self {
            executable: "claude".into(), permission_mode: String::new(), model: "opus".into(), effort: "medium".into(),
            models: vec!["opus".into(), "sonnet".into(), "haiku".into(), "fable".into()],
            append_system_prompt: "Before starting a group of tool calls, say in one short line what you are about to do. Keep it to one line, skip it for a single trivial call, and do not restate it afterwards.".into(),
            auto_compact: "auto".into(), prompt_cache_ttl: String::new(), mcp: "inherit".into(), artifacts: true, idle_minutes: 30,
            alt_account_file: String::new(), alt_account_name: "Alt".into(), default_account_name: "Default".into(), label_model: String::new(), label_skip: vec![],
        }
    }
}

/// `codex` và `codexBiz` cùng một dạng; chỉ khác `home` (CODEX_HOME) và lựa chọn model/effort.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexConfig {
    pub executable: String,
    /// Rỗng = `model` trong config.toml của CODEX_HOME đó.
    pub model: String,
    pub effort: String,
    /// Chỉ dùng khi không đọc được catalog (`codex debug models` / `models_cache.json`).
    pub models: Vec<String>,
    /// Sandbox của thread Codex; chat chạy với approvalPolicy=never.
    pub sandbox: String,
    pub writable_roots: Vec<String>,
    pub developer_instructions: String,
    /// Rỗng = `$CODEX_HOME` hoặc `~/.codex`.
    pub home: String,
}
impl Default for CodexConfig {
    fn default() -> Self {
        Self { executable: "codex".into(), model: String::new(), effort: String::new(), models: vec![], sandbox: "workspace-write".into(),
            writable_roots: vec![], developer_instructions: String::new(), home: String::new() }
    }
}
impl CodexConfig {
    pub fn home_dir(&self) -> PathBuf {
        if !self.home.trim().is_empty() { return expand_home(self.home.trim()); }
        std::env::var("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".codex"))
    }
}
fn codex_biz_default() -> CodexConfig { CodexConfig { home: "~/.codex-biz".into(), ..CodexConfig::default() } }

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub passcode: String,
    /// Khác port của extension (39642) để hai bản chạy song song trong lúc chuyển.
    pub port: u16,
    pub lan: bool,
    /// Trần lượt chạy song song cho MỖI acc (claude chính/phụ, codex, codex-biz); quá trần thì lượt xếp hàng chờ.
    pub max_concurrent_turns: usize,
    pub max_history_files: usize,
    /// Mở app chưa chọn gì ⇒ vào thẳng draft của project này (id, tên, hoặc đường dẫn).
    pub default_project: String,
    pub claude: ClaudeConfig,
    pub codex: CodexConfig,
    pub codex_biz: CodexConfig,
    /// Bot terminal (`devHub.agents` của extension). Lệnh nằm ở đây, client chỉ được gửi tên.
    pub agents: Vec<crate::agents::AgentSpec>,
    /// id Slack thô → tên đọc được.
    pub agent_names: std::collections::HashMap<String, String>,
    pub vpn: Vec<crate::vpn::VpnSpec>,
    /// Pane SQL read-only; vắng ⇒ ẩn.
    pub sql: crate::sql::SqlConfig,
    /// Gói ngoài Claude/Codex hiện thêm ở trang Quota.
    pub quota: Vec<crate::quota::QuotaCommand>,
    /// `off` | `background` (cửa sổ không focus, hoặc không ai đang xem session đó) | `always`.
    pub notify: String,
    pub cli_update_check: bool,
    /// Câu hay dùng: hàng nút trên ô chat, bấm là gửi. Rỗng = ẩn.
    pub quick: Vec<String>,
}
impl Default for Config {
    fn default() -> Self {
        Self { passcode: String::new(), port: 39643, lan: false, max_concurrent_turns: 4, max_history_files: 1500, default_project: String::new(), claude: ClaudeConfig::default(),
            codex: CodexConfig::default(), codex_biz: codex_biz_default(), agents: vec![], agent_names: Default::default(), vpn: vec![], sql: Default::default(), quota: vec![], notify: "background".into(), cli_update_check: true,
            quick: ["ok, go ahead", "what's left?", "continue", "commit", "shorter, please"].map(String::from).to_vec() }
    }
}
impl Config {
    pub fn codex_for(&self, provider: &str) -> Option<&CodexConfig> {
        match provider { "codex" => Some(&self.codex), "codex-biz" => Some(&self.codex_biz), _ => None }
    }
}

pub fn home() -> PathBuf { crate::sys::home() }
pub fn expand_home(p: &str) -> PathBuf {
    if p == "~" { home() } else if let Some(rest) = p.strip_prefix("~/") { home().join(rest) } else { PathBuf::from(p) }
}

fn appdata() -> PathBuf { std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| home().join(r"AppData\Roaming")) }

pub fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("DEVHUB_DATA_DIR") { return PathBuf::from(d); }
    if cfg!(target_os = "macos") { home().join("Library/Application Support/devhub") }
    else if cfg!(windows) { appdata().join("devhub") }
    else { std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".local/share")).join("devhub") }
}

/// globalStorage của extension cũ — nguồn import workspaces/sessions lần đầu.
pub fn vscode_storage() -> PathBuf {
    if cfg!(target_os = "macos") { home().join("Library/Application Support/Code/User/globalStorage/local-devhub.dev-hub-claude-codex") }
    else if cfg!(windows) { appdata().join(r"Code\User\globalStorage\local-devhub.dev-hub-claude-codex") }
    else { home().join(".config/Code/User/globalStorage/local-devhub.dev-hub-claude-codex") }
}
fn vscode_settings() -> PathBuf {
    if cfg!(target_os = "macos") { home().join("Library/Application Support/Code/User/settings.json") }
    else if cfg!(windows) { appdata().join(r"Code\User\settings.json") }
    else { home().join(".config/Code/User/settings.json") }
}

/// settings.json của VS Code là JSONC: comment + dấu phẩy thừa. Bỏ cả hai, chừa chuỗi nguyên vẹn.
pub fn strip_jsonc(src: &str) -> String {
    let b = src.as_bytes(); let mut out: Vec<u8> = Vec::with_capacity(b.len()); let mut i = 0; let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() { out.push(b[i + 1]); i += 2; continue; }
            if c == b'"' { in_str = false; }
            i += 1; continue;
        }
        if c == b'"' { in_str = true; out.push(c); i += 1; continue; }
        if c == b'/' && b.get(i + 1) == Some(&b'/') { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'/' && b.get(i + 1) == Some(&b'*') { i += 2; while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') { i += 1; } i += 2; continue; }
        if c == b',' {
            let mut j = i + 1; while j < b.len() && b[j].is_ascii_whitespace() { j += 1; }
            if j < b.len() && (b[j] == b'}' || b[j] == b']') { i += 1; continue; }
        }
        out.push(c); i += 1;
    }
    // Chỉ bỏ byte ASCII, byte đa-byte đi nguyên ⇒ vẫn là UTF-8 hợp lệ.
    String::from_utf8(out).unwrap_or_default()
}

fn vscode_settings_value() -> Option<Value> {
    let text = std::fs::read_to_string(vscode_settings()).ok()?;
    serde_json::from_str::<Value>(&strip_jsonc(&text)).ok()
}
/// Extension dùng chung executable/sandbox/writableRoots/developerInstructions cho cả hai acc Codex.
fn import_agents(cfg: &mut Config, v: &Value) {
    cfg.agents = v.get("devHub.agents").and_then(|x| serde_json::from_value::<Vec<Value>>(x.clone()).ok()).unwrap_or_default().into_iter()
        .filter(|a| a["name"].is_string() && a["cwd"].is_string()).filter_map(|a| serde_json::from_value(a).ok()).collect();
    cfg.agent_names = v.get("devHub.agentNames").and_then(|x| serde_json::from_value(x.clone()).ok()).unwrap_or_default();
}
fn import_misc(cfg: &mut Config, v: &Value) {
    cfg.vpn = v.get("devHub.vpn.profiles").and_then(|x| x.as_array()).map(|a| a.iter()
        .filter(|p| ["name", "up", "down", "status"].iter().all(|k| p[*k].as_str().map(|s| !s.trim().is_empty()).unwrap_or(false)))
        .filter_map(|p| serde_json::from_value(p.clone()).ok()).collect()).unwrap_or_default();
    if let Some(x) = v.get("devHub.notify").and_then(|x| x.as_str()) { cfg.notify = x.into(); }
    if let Some(x) = v.get("devHub.cliUpdateCheck").and_then(|x| x.as_bool()) { cfg.cli_update_check = x; }
}
fn import_codex(cfg: &mut Config, v: &Value) {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
    let list = |k: &str| v.get(k).and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect::<Vec<_>>());
    for (c, ns) in [(&mut cfg.codex, "codex"), (&mut cfg.codex_biz, "codexBiz")] {
        if let Some(x) = s("devHub.codex.executable") { c.executable = x; }
        if let Some(x) = s("devHub.codex.sandbox") { c.sandbox = x; }
        if let Some(x) = list("devHub.codex.writableRoots") { c.writable_roots = x; }
        if let Some(x) = s("devHub.codex.developerInstructions") { c.developer_instructions = x; }
        if let Some(x) = s(&format!("devHub.{ns}.model")) { c.model = x; }
        if let Some(x) = s(&format!("devHub.{ns}.effort")) { c.effort = x; }
        if let Some(x) = list(&format!("devHub.{ns}.models")).filter(|x| !x.is_empty()) { c.models = x; }
    }
    if let Some(x) = s("devHub.codex.bizHome") { cfg.codex_biz.home = x; }
}

fn import_vscode(cfg: &mut Config) -> bool {
    let Some(v) = vscode_settings_value() else { return false };
    import_codex(cfg, &v); import_agents(cfg, &v); import_misc(cfg, &v);
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
    let c = &mut cfg.claude;
    if let Some(x) = s("devHub.mobile.passcode") { cfg.passcode = x; }
    // Extension mặc định `lan: true` khi bật mobile; settings không ghi khoá thì vẫn là đang mở LAN.
    let enabled = v.get("devHub.mobile.enabled").and_then(|x| x.as_bool()).unwrap_or(false);
    cfg.lan = enabled && v.get("devHub.mobile.lan").and_then(|x| x.as_bool()).unwrap_or(true);
    if let Some(x) = v.get("devHub.maxConcurrentTurns").and_then(|x| x.as_u64()) { cfg.max_concurrent_turns = x as usize; }
    if let Some(x) = s("devHub.claude.executable") { c.executable = x; }
    if let Some(x) = s("devHub.claude.permissionMode") { c.permission_mode = x; }
    if let Some(x) = s("devHub.claude.model") { c.model = x; }
    if let Some(x) = s("devHub.claude.effort") { c.effort = x; }
    if let Some(x) = s("devHub.claude.appendSystemPrompt") { c.append_system_prompt = x; }
    if let Some(x) = s("devHub.claude.autoCompact") { c.auto_compact = x; }
    if let Some(x) = s("devHub.claude.promptCacheTtl") { c.prompt_cache_ttl = x; }
    if let Some(x) = s("devHub.claude.mcp") { c.mcp = x; }
    if let Some(x) = v.get("devHub.claude.artifacts").and_then(|x| x.as_bool()) { c.artifacts = x; }
    if let Some(x) = v.get("devHub.claude.sessionIdleMinutes").and_then(|x| x.as_u64()) { c.idle_minutes = x; }
    if let Some(x) = s("devHub.claude.altAccountFile") { c.alt_account_file = x; }
    if let Some(x) = s("devHub.claude.altAccountName") { c.alt_account_name = x; }
    if let Some(x) = s("devHub.claude.defaultAccountName") { c.default_account_name = x; }
    if let Some(a) = v.get("devHub.claude.models").and_then(|x| x.as_array()) {
        let m: Vec<String> = a.iter().filter_map(|x| x.as_str().map(String::from)).collect();
        if !m.is_empty() { c.models = m; }
    }
    true
}

fn save(file: &Path, cfg: &Config) {
    if let Ok(text) = serde_json::to_string_pretty(cfg) {
        let _ = crate::store::write_atomic(file, text.as_bytes());
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)); }
    }
}

pub fn load(dir: &Path) -> Config {
    let file = dir.join("config.json");
    if let Ok(text) = std::fs::read_to_string(&file) {
        let clean = strip_jsonc(&text);
        match serde_json::from_str::<Config>(&clean) {
            Ok(mut c) => {
                // config.json có từ bản chỉ-Claude: khoá `codex` vắng ⇒ nhập một lần từ VS Code rồi ghi lại.
                let raw = serde_json::from_str::<Value>(&clean).unwrap_or(Value::Null);
                let (no_codex, no_agents, no_misc) = (raw.get("codex").is_none(), raw.get("agents").is_none(), raw.get("vpn").is_none());
                if no_codex || no_agents || no_misc {
                    if let Some(v) = vscode_settings_value() {
                        if no_codex { import_codex(&mut c, &v); eprintln!("devhub: đã nhập cấu hình Codex từ VS Code"); }
                        if no_agents { import_agents(&mut c, &v); eprintln!("devhub: đã nhập {} agent từ VS Code", c.agents.len()); }
                        if no_misc { import_misc(&mut c, &v); eprintln!("devhub: đã nhập {} VPN + notify từ VS Code", c.vpn.len()); }
                    }
                    save(&file, &c);
                }
                return c;
            }
            Err(e) => eprintln!("devhub: config.json không đọc được ({e}); dùng mặc định, KHÔNG ghi đè file"),
        }
        return Config::default();
    }
    let mut cfg = Config::default();
    let imported = import_vscode(&mut cfg);
    let _ = std::fs::create_dir_all(dir);
    save(&file, &cfg);
    if imported { eprintln!("devhub: đã nhập cấu hình từ VS Code → {}", file.display()); }
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jsonc_giu_chuoi_va_utf8() {
        let src = "{\n // c\n \"a\": \"x // y\", /* b */ \"b\": [1,2,],\n \"c\": \"Tiếng Việt\",\n}";
        let v: Value = serde_json::from_str(&strip_jsonc(src)).unwrap();
        assert_eq!(v["a"], "x // y"); assert_eq!(v["b"][1], 2); assert_eq!(v["c"], "Tiếng Việt");
    }
}
