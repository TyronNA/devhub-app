//! Tên + một dòng tình trạng + "có đang đợi người dùng không" cho mỗi chat, do một model nhỏ viết sau khi lượt xong.
//! Chạy qua đúng `executable` và `cwd` của session ⇒ wrapper chọn acc theo project như chính chat đó.
use serde_json::{json, Value};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

const PROMPT: &str = include_str!("label_prompt.txt");
/// Tăng khi đổi luật trong prompt: lần mở app sau đọc lại các chat trong ngày bằng luật mới.
pub const VERSION: u64 = 4;
/// CLI khởi động ~5 s trên máy đang bận, model ~2 s; quá hạn thì bỏ, lượt sau viết lại.
const TIMEOUT_SECS: u64 = 90;

/// Giữ đầu và đuôi: câu hỏi đang đợi luôn nằm cuối tin, đề bài nằm đầu.
fn cut(s: &str, head: usize, tail: usize) -> String {
    let n = s.chars().count(); if n <= head + tail { return s.into(); }
    format!("{} […] {}", s.chars().take(head).collect::<String>(), s.chars().skip(n - tail).collect::<String>())
}
/// Các câu ở giữa chỉ để model thấy chat đã chuyển việc: đủ dài để hiểu, đủ ít để không thành tiền.
const MID_TURNS: usize = 40;
const MID_CHARS: usize = 90;
/// Lời người dùng thật gõ, bỏ đường dẫn ảnh đính kèm. `None` = dòng CLI tự chèn (bản tóm tắt khi nén, báo job nền): tính là
/// một lượt thì nó đẩy câu thật ra khỏi các lượt gần nhất.
fn typed(t: &str) -> Option<String> {
    if t.starts_with("This session is being continued from a previous conversation") || t.starts_with("<task-notification>") { return None; }
    let own: Vec<&str> = t.lines().filter(|l| !l.contains("/devhub/attachments/")).collect();
    let own = own.join("\n").trim().to_string(); Some(if own.is_empty() { "[ảnh]".into() } else { own })
}
/// Câu cũ nhất (chat dài chỉ đọc được đuôi file nên có thể không phải câu mở chat) + các câu giữa cắt ngắn + 4 lượt gần nhất rút gọn + tin cuối gần như nguyên. `None` = chưa có lượt nào để tóm.
pub fn digest(events: &[Value]) -> Option<String> {
    let mut turns: Vec<(String, Option<&str>)> = vec![];
    for e in events {
        let Some(t) = e["text"].as_str().map(str::trim).filter(|t| !t.is_empty()) else { continue };
        match e["type"].as_str() { Some("user_message") => if let Some(u) = typed(t) { turns.push((u, None)); }, Some("assistant_message") => if let Some(l) = turns.last_mut() { l.1 = Some(t); }, _ => {} }
    }
    let (last, rest) = turns.split_last()?;
    let mut out = vec![];
    if let Some(first) = rest.first() { out.push(format!("NGƯỜI DÙNG (câu cũ nhất còn đọc được): {}", cut(&first.0, 600, 200))); }
    let from = rest.len().saturating_sub(4).max(1);
    // Câu cụt ("ok", "tiếp", "sao r") không nói lên việc gì.
    let mid: Vec<String> = rest.iter().take(from).skip(1).filter(|t| t.0.chars().count() >= 12).map(|t| format!("- {}", cut(&t.0.split_whitespace().collect::<Vec<_>>().join(" "), MID_CHARS, 0))).collect();
    if !mid.is_empty() { out.push(format!("CÁC CÂU NGƯỜI DÙNG NHẮN Ở GIỮA (cũ → mới, cắt ngắn):\n{}", mid[mid.len().saturating_sub(MID_TURNS)..].join("\n"))); }
    for (u, a) in rest.iter().skip(from) {
        out.push(format!("NGƯỜI DÙNG: {}", cut(u, 400, 150)));
        if let Some(a) = a { out.push(format!("AI: {}", cut(a, 250, 350))); }
    }
    out.push(format!("NGƯỜI DÙNG (câu cuối): {}", cut(&last.0, 1200, 300)));
    out.push(format!("AI (TIN CUỐI): {}", last.1.map(|a| cut(a, 1500, 2500)).unwrap_or("(chưa trả lời)".into())));
    Some(out.join("\n\n"))
}
/// Trả lời của model → `{name,line,need,done,left,reply}` (`done`/`left`/`reply`: thẻ tóm tắt và câu gợi ý trên ô chat, chỉ đúng cho lượt vừa xong). `need` suy từ câu trích được, không hỏi model: có lúc nó trích đúng câu đang hỏi mà vẫn ghi `need:false`.
pub fn parse(stdout: &str) -> Option<Value> {
    let r: Value = serde_json::from_str(stdout.trim()).ok()?;
    let t = r["result"].as_str()?; let v: Value = serde_json::from_str(t.get(t.find('{')?..=t.rfind('}')?)?).ok()?;
    let s = |k: &str, n: usize| v[k].as_str().map(|x| x.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(n).collect::<String>()).unwrap_or_default();
    let name = s("name", 60); if name.is_empty() { return None; }
    let reply: Vec<String> = v["reply"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).map(|x| x.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|x| !x.is_empty() && x.chars().count() <= 60).take(3).collect()).unwrap_or_default();
    Some(json!({"name":name,"line":s("line", 120),"need":!s("ask", 400).is_empty(),"done":s("done", 160),"left":s("left", 160),"reply":reply,"v":VERSION}))
}
pub async fn run(exe: &str, model: &str, cwd: &str, old_name: &str, digest: &str) -> Option<Value> {
    let mut c = crate::sys::tokio_command(crate::config::expand_home(exe));
    // Không tool, không hook/CLAUDE.md, không lưu transcript: lần gọi này không được đẻ ra chat mới trong danh sách.
    c.args(["-p", "--model", model, "--effort", "low", "--tools", "", "--setting-sources", "", "--strict-mcp-config", "--no-session-persistence", "--output-format", "json", "--system-prompt", PROMPT])
        .current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let mut ch = c.spawn().ok()?;
    // Qua stdin, không qua argv: nội dung chat không được hiện trong `ps`.
    let text = format!("{}<chat>\n{digest}\n</chat>", if old_name.is_empty() { String::new() } else { format!("Tên cũ: {old_name}\n") });
    let mut stdin = ch.stdin.take()?;
    let job = async move { stdin.write_all(text.as_bytes()).await.ok()?; drop(stdin); ch.wait_with_output().await.ok() };
    let out = tokio::time::timeout(std::time::Duration::from_secs(TIMEOUT_SECS), job).await.ok()??;
    parse(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn digest_giu_cau_dau_va_tin_cuoi() {
        let mut ev = vec![];
        for i in 0..8 { ev.push(json!({"type":"user_message","text":format!("câu hỏi số {i}")})); ev.push(json!({"type":"assistant_message","text":format!("nháp {i}")})); ev.push(json!({"type":"assistant_message","text":format!("đáp {i}")})); }
        let d = digest(&ev).unwrap();
        assert!(d.contains("còn đọc được): câu hỏi số 0") && d.contains("cắt ngắn):\n- câu hỏi số 1\n- câu hỏi số 2\n\nNGƯỜI DÙNG: câu hỏi số 3") && d.contains("AI: đáp 3") && d.ends_with("TIN CUỐI): đáp 7") && !d.contains("nháp"));
        assert!(digest(&[]).is_none());
        assert!(digest(&[json!({"type":"user_message","text":"a"})]).unwrap().ends_with("(chưa trả lời)"));
    }
    #[test]
    fn digest_bo_dong_cli_chen_va_duong_dan_anh() {
        let u = |t: &str| json!({"type":"user_message","text":t}); let a = |t: &str| json!({"type":"assistant_message","text":t});
        let d = digest(&[u("/x/devhub/attachments/1.png\nlàm tập 1"), a("xong tập 1"), u("This session is being continued from a previous conversation that ran out"), u("làm tập 2"), a("đang dựng"), u("<task-notification>\nx"), a("xong tập 2")]).unwrap();
        assert_eq!(d, "NGƯỜI DÙNG (câu cũ nhất còn đọc được): làm tập 1\n\nNGƯỜI DÙNG (câu cuối): làm tập 2\n\nAI (TIN CUỐI): xong tập 2");
        assert!(digest(&[u("/x/devhub/attachments/1.png")]).unwrap().contains("[ảnh]"));
    }
    #[test]
    fn parse_chiu_rac_va_doi_bang_chung() {
        let w = |t: &str| json!({"result":t}).to_string();
        assert_eq!(parse(&w("```json\n{\"name\":\"Dọn ổ\",\"line\":\"Xoá không?\",\"ask\":\"Xoá nhé?\",\"need\":false,\"reply\":[\"xoá đi\",\"\",5,\"giữ lại\",\"c\",\"d\"]}\n```")).unwrap(), json!({"name":"Dọn ổ","line":"Xoá không?","need":true,"done":"","left":"","reply":["xoá đi","giữ lại","c"],"v":VERSION}));
        assert_eq!(parse(&w("{\"name\":\"A\",\"line\":\"b\",\"ask\":\"\",\"need\":true}")).unwrap()["need"], false);
        assert!(parse(&w("không phải json")).is_none() && parse("").is_none() && parse(&w("{\"name\":\"\"}")).is_none());
    }
}
