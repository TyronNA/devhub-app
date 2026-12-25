//! Một app-server cho một hội thoại. Hub chỉ giữ server rảnh sau khi nhận turn/completed.
use super::{history, parser, turn::{self, CodexMsg}};
use crate::{config::CodexConfig, store::{now_ms, num}};
use serde_json::{json, Value};
use std::{collections::HashSet, io, path::PathBuf, sync::Arc, time::{Duration, Instant}};
use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines}, process::{Child, ChildStdin, ChildStdout}, sync::mpsc::UnboundedSender};

pub struct Server {
    child: Child,
    writer: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    thread: Option<String>,
    request_id: u64,
    model: Option<String>,
    effort: Option<String>,
    pending: std::collections::VecDeque<Value>,
    pub last_used: Instant,
}

impl Server {
    pub fn open(cfg: &CodexConfig, cwd: &str) -> io::Result<Self> {
        let mut child = turn::command(cfg, &cfg.home_dir(), &["app-server".into()], cwd)
            .stderr(std::process::Stdio::null()).spawn()?;
        Ok(Self { writer: child.stdin.take().unwrap(), lines: BufReader::new(child.stdout.take().unwrap()).lines(),
            child, thread: None, model: None, effort: None, pending: Default::default(), request_id: 0, last_used: Instant::now() })
    }
    pub fn options_match(&self, model: &Option<String>, effort: &Option<String>) -> bool { &self.model == model && &self.effort == effort }
    pub fn alive(&mut self) -> bool { matches!(self.child.try_wait(), Ok(None)) }

    async fn write(&mut self, msg: Value) -> Result<(), String> {
        let mut bytes = serde_json::to_vec(&msg).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        self.writer.write_all(&bytes).await.map_err(|e| e.to_string())
    }
    async fn read(&mut self) -> Result<Value, String> {
        loop {
            let line = self.lines.next_line().await.map_err(|e| e.to_string())?.ok_or("Codex app-server disconnected")?;
            let msg: Value = serde_json::from_str(&line).map_err(|e| format!("Invalid Codex response: {e}"))?;
            if msg["id"].is_null() || msg["method"].is_null() { return Ok(msg); }
            // Chat chạy với approvalPolicy=never. Yêu cầu client không hỗ trợ phải được trả lời.
            self.write(json!({"id":msg["id"],"error":{"code":-32601,"message":"Client request unsupported by Dev Hub"}})).await?;
        }
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request_id += 1;
        let id = self.request_id;
        tokio::time::timeout(Duration::from_secs(60), async {
            self.write(json!({"id":id,"method":method,"params":params})).await?;
            loop {
                let msg = self.read().await?;
                if msg["id"].as_u64() == Some(id) {
                    return if msg["error"].is_null() { Ok(msg["result"].clone()) } else { Err(turn::rpc_error(&msg["error"])) };
                }
                if method == "turn/start" && msg["method"].is_string() { self.pending.push_back(msg); }
            }
        }).await.map_err(|_| format!("Codex timed out during {method}"))?
    }
    async fn attach(&mut self, cfg: &CodexConfig, cwd: &str, resume: Option<&str>) -> Result<String, String> {
        if let Some(id) = &self.thread { return Ok(id.clone()); }
        self.rpc("initialize", json!({"clientInfo":{"name":"devhub-app","version":env!("CARGO_PKG_VERSION")}})).await?;
        self.write(json!({"method":"initialized","params":{}})).await?;
        let mut p = json!({"cwd":cwd,"approvalPolicy":"never","config":{}});
        if let Some(model) = &self.model { p["model"] = json!(model); }
        if !cfg.sandbox.is_empty() { p["sandbox"] = json!(cfg.sandbox); }
        if !cfg.developer_instructions.is_empty() { p["developerInstructions"] = json!(cfg.developer_instructions); }
        let roots = turn::writable_roots(&cfg.writable_roots);
        if !roots.is_empty() { p["config"]["sandbox_workspace_write.writable_roots"] = json!(roots); }
        let method = if let Some(id) = resume { p["threadId"] = json!(id); p["excludeTurns"] = json!(true); "thread/resume" } else { "thread/start" };
        let result = self.rpc(method, p).await?;
        let id = result["thread"]["id"].as_str().filter(|s| !s.is_empty()).ok_or("Missing Codex thread id")?;
        if resume.is_some_and(|expected| expected != id) { return Err("Codex resumed a different thread".into()); }
        self.thread = Some(id.into());
        Ok(id.into())
    }
}

/// Hạn mức gói của acc (`account/rateLimits/read`), không mở thread nào.
pub async fn rate_limits(cfg: &CodexConfig) -> Result<Value, String> {
    let mut s = Server::open(cfg, &crate::config::home().to_string_lossy()).map_err(|e| format!("{}: {e}", cfg.executable))?;
    let r = async {
        s.rpc("initialize", json!({"clientInfo":{"name":"devhub-app","version":env!("CARGO_PKG_VERSION")}})).await?;
        s.write(json!({"method":"initialized","params":{}})).await?;
        s.rpc("account/rateLimits/read", json!({})).await
    }.await;
    let _ = s.child.kill().await; r
}

struct Events {
    turn: u64,
    tx: UnboundedSender<CodexMsg>,
    home: PathBuf,
    images: HashSet<PathBuf>,
    window: Option<f64>,
    live_context: bool,
}

impl Events {
    fn send(&self, mut event: Value) {
        event["timestamp"] = num(now_ms());
        let _ = self.tx.send(CodexMsg::Event { turn: self.turn, event });
    }
    fn item(&mut self, method: &str, item: &Value) {
        let complete = method == "item/completed";
        let mut i = item.clone();
        match item["type"].as_str().unwrap_or("") {
            "agentMessage" if complete => {
                self.send(json!({"type":"assistant_message","itemId":item["id"],"text":item["text"]})); return;
            }
            "commandExecution" => { i["type"] = json!("command_execution"); i["aggregated_output"] = item["aggregatedOutput"].clone(); }
            "mcpToolCall" => { i["type"] = json!("mcp_tool_call"); }
            "fileChange" => {
                i["type"] = json!("file_change");
                if let Some(changes) = i["changes"].as_array_mut() {
                    for change in changes { if change["kind"].is_object() { change["kind"] = change["kind"]["type"].clone(); } }
                }
            }
            "reasoning" if complete => {
                let summary = item["summary"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
                if !summary.is_empty() { self.send(json!({"type":"reasoning_summary","text":summary})); } return;
            }
            "imageGeneration" if complete => {
                if let Some(event) = parser::image_event(item, now_ms(), &self.home) {
                    if let Some(path) = event["path"].as_str() { self.images.insert(path.into()); }
                    self.send(event);
                } return;
            }
            "subAgentActivity" | "collabAgentToolCall" => { i["receiver_thread_ids"] = item["receiverThreadIds"].clone(); }
            _ => return,
        }
        let ty = if complete { "item.completed" } else { "item.started" };
        for e in parser::parse_event(&json!({"type":ty,"item":i}), &self.home) { self.send(e); }
    }
    async fn run(&mut self, server: &mut Server, thread: &str, input: Value, model: Option<String>, effort: Option<String>) -> Result<(), String> {
        let result = server.rpc("turn/start", json!({"threadId":thread,"input":input,"model":model,"effort":effort,"summary":"detailed"})).await?;
        let id = result["turn"]["id"].as_str().ok_or("Missing Codex turn id")?;
        loop {
            let msg = match server.pending.pop_front() { Some(m) => m, None => server.read().await? };
            let p = &msg["params"];
            if p["threadId"] != thread || p["turnId"].as_str().is_some_and(|t| t != id) { continue; }
            match msg["method"].as_str().unwrap_or("") {
                "item/agentMessage/delta" => self.send(json!({"type":"assistant_delta","itemId":p["itemId"],"text":p["delta"]})),
                method @ ("item/started" | "item/completed") => self.item(method, &p["item"]),
                "thread/tokenUsage/updated" => {
                    let u = &p["tokenUsage"];
                    let mut usage = json!({});
                    for k in ["inputTokens","cachedInputTokens","cacheWriteInputTokens","outputTokens","reasoningOutputTokens"] {
                        if u["total"][k].is_number() { usage[k] = u["total"][k].clone(); }
                    }
                    if u["last"]["totalTokens"].is_number() { self.live_context = true; usage["contextUsedTokens"] = u["last"]["totalTokens"].clone(); }
                    if let Some(window) = u["modelContextWindow"].as_f64().or(self.window) { usage["contextWindowTokens"] = num(window); }
                    self.send(json!({"type":"usage","cumulative":true,"usage":usage}));
                }
                "error" if p["willRetry"] == true => self.send(json!({"type":"warning","message":turn::rpc_error(&p["error"])})),
                "thread/closed" => return Err("Codex closed the thread before the turn completed".into()),
                "thread/status/changed" if p["status"]["type"] == "systemError" => return Err("Codex thread entered an error state".into()),
                "turn/completed" if p["turn"]["id"] == id => {
                    return match p["turn"]["status"].as_str() {
                        Some("completed") => Ok(()),
                        Some("interrupted") => Err("Codex turn interrupted".into()),
                        _ => Err(turn::rpc_error(&p["turn"]["error"])),
                    };
                }
                _ => {}
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn start(mut server: Box<Server>, cfg: CodexConfig, cwd: String, turn: u64, resume: Option<String>, prompt: &str,
    images: &[String], model: Option<String>, effort: Option<String>, max_history: usize, scan: Arc<history::ScanCache>,
    tx: UnboundedSender<CodexMsg>) -> Option<u32> {
    server.model = model.clone();
    server.effort = effort.clone();
    let pid = server.child.id();
    let mut input = vec![json!({"type":"text","text":prompt})];
    input.extend(images.iter().map(|path| json!({"type":"localImage","path":path})));
    tokio::spawn(async move {
        let home = cfg.home_dir();
        let mut events = Events { turn, tx: tx.clone(), home: home.clone(), images: HashSet::new(), window: super::catalog::context_window(model.as_deref(), &home), live_context: false };
        let result = async {
            let thread = server.attach(&cfg, &cwd, resume.as_deref()).await?;
            if resume.is_none() { let _ = tx.send(CodexMsg::Thread { turn, id: thread.clone() }); }
            events.images.extend(history::list_images(&thread, &home));
            let outcome = events.run(&mut server, &thread, json!(input), model, effort).await;
            for path in history::list_images(&thread, &home) {
                if events.images.insert(path.clone()) { events.send(json!({"type":"assistant_image","path":path,"alt":"Generated image"})); }
            }
            outcome?;
            events.send(json!({"type":"turn_done"}));
            let gauges = tokio::task::spawn_blocking(move || history::find_transcript(&thread, &home, max_history, &scan)
                .and_then(|file| history::load_context(&file, &home))).await.ok().flatten();
            if let Some(mut usage) = gauges {
                if events.live_context { usage.retain(|k, _| !k.starts_with("context")); }
                if !usage.is_empty() { events.send(json!({"type":"usage","usage":usage})); }
            }
            Ok::<(),String>(())
        }.await;
        let warm = match result {
            Ok(()) => { server.last_used = Instant::now(); Some(server) }
            Err(error) => { events.send(json!({"type":"error","message":error})); None }
        };
        let _ = tx.send(CodexMsg::Done { turn, warm });
    });
    pid
}
