//! Pane SQL read-only. Không giữ credential DB nào: `command` (config.json) là argv của một lệnh in
//! TSV kiểu `mysql -B` (dòng đầu là tên cột), vd `["ssh","bastion","db {env} {sql}"]`. Chặn ghi là
//! việc của đầu bên kia — app chỉ gom câu lệnh và dựng bảng. Không khai `sql` ⇒ pane ẩn, POST báo chưa cấu hình.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SqlConfig {
    /// argv, KHÔNG qua shell local: `{env}`/`{sql}` thay trong từng phần tử nên câu SQL không chèn được lệnh vào máy này.
    pub command: Vec<String>,
    pub envs: Vec<String>,
    /// Regex chọn DB mặc định khi chưa nhớ lựa chọn nào; nhiều DB khớp ⇒ lấy tên lớn nhất (snapshot theo ngày).
    pub default_db: String,
    /// Giây; 0 = 90.
    pub timeout: u64,
}
impl SqlConfig { pub fn enabled(&self) -> bool { !self.command.is_empty() && !self.envs.is_empty() } }

pub fn info(c: &SqlConfig) -> Value { json!({"enabled": c.enabled(), "envs": c.envs, "defaultDb": c.default_db}) }

/// Trình duyệt dựng bảng; quá mức này thì DOM nặng mà cũng không ai đọc hết.
const MAX_ROWS: usize = 2000;

/// Wrapper kiểu bastion chỉ đọc dòng đầu của lệnh: câu nhiều dòng bị cắt rồi báo "refused" ⇒ gộp về một dòng.
fn one_line(sql: &str) -> String { sql.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches(|c: char| c == ';' || c.is_whitespace()).to_string() }

pub async fn run(c: &SqlConfig, env: &str, sql: &str) -> Value {
    if !c.enabled() { return json!({"ok": false, "error": "sql is not configured"}); }
    if !c.envs.iter().any(|e| e == env) { return json!({"ok": false, "error": format!("env must be {}", c.envs.join(" | "))}); }
    let sql = one_line(sql);
    if sql.is_empty() { return json!({"ok": false, "error": "empty query"}); }
    let argv: Vec<String> = c.command.iter().map(|a| a.replace("{env}", env).replace("{sql}", &sql)).collect();
    let t0 = Instant::now();
    let mut cmd = tokio::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let secs = if c.timeout == 0 { 90 } else { c.timeout };
    let out = match tokio::time::timeout(Duration::from_secs(secs), cmd.output()).await {
        // ssh qua cloudflared mà token hết hạn thì treo chờ đăng nhập trên trình duyệt chứ không fail.
        Err(_) => return json!({"ok": false, "error": format!("timed out after {secs} s — if the connection needs a fresh login, run `{}` once in a terminal", argv[..argv.len().saturating_sub(1)].join(" "))}),
        Ok(Err(e)) => return json!({"ok": false, "error": format!("{}: {e}", argv[0])}),
        Ok(Ok(o)) => o,
    };
    let ms = t0.elapsed().as_millis() as u64;
    let rc = out.status.code().unwrap_or(-1);
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    // rc=5: wrapper bastion cắt output ở 20 MB — mất phần CUỐI, phần còn lại vẫn hiện nhưng phải báo.
    if rc != 0 && rc != 5 {
        // mysql in lại câu lệnh giữa hai vạch `-----` trước dòng ERROR; chỉ giữ phần lỗi.
        let err = stderr.lines().filter(|l| !l.trim().is_empty() && !l.starts_with("-----") && l.trim() != sql).collect::<Vec<_>>().join("\n");
        return json!({"ok": false, "error": if err.is_empty() { format!("exit {rc}") } else { err }, "ms": ms});
    }
    let mut lines = stdout.lines();
    let cols: Vec<&str> = lines.next().map(|h| h.split('\t').collect()).unwrap_or_default();
    // mysql raw: tab/xuống dòng nằm TRONG giá trị không được escape ⇒ dòng đó lệch cột (hiếm, chấp nhận).
    let all: Vec<Vec<&str>> = lines.map(|l| l.split('\t').collect()).collect();
    let total = all.len();
    json!({"ok": true, "cols": cols, "rows": &all[..total.min(MAX_ROWS)], "total": total, "ms": ms, "truncated": rc == 5})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cfg(cmd: &[&str]) -> SqlConfig { SqlConfig { command: cmd.iter().map(|s| s.to_string()).collect(), envs: vec!["stag".into()], ..Default::default() } }
    #[tokio::test]
    async fn guards() {
        assert_eq!(run(&SqlConfig::default(), "stag", "SELECT 1").await["error"], "sql is not configured");
        assert_eq!(run(&cfg(&["true"]), "prod", "SELECT 1").await["ok"], false);
        assert_eq!(run(&cfg(&["true"]), "stag", "  ;  ").await["error"], "empty query");
    }
    /// `{sql}` đi nguyên một argv, không qua shell: `$(…)`/`;` không chạy, câu nhiều dòng thành một dòng.
    #[tokio::test]
    async fn argv_not_shell_and_tsv() {
        let r = run(&cfg(&["printf", "q\\t{env}\\n%s\\tNULL\\n", "{sql}"]), "stag", "SELECT $(touch /tmp/x);\n FROM t;").await;
        assert_eq!(r["cols"], json!(["q", "stag"]));
        assert_eq!(r["rows"], json!([["SELECT $(touch /tmp/x); FROM t", "NULL"]]));
    }
}
