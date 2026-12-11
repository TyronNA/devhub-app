pub mod catalog;
pub mod history;
pub mod parser;
pub mod turn;
pub mod server;

pub fn is_codex(provider: &str) -> bool { provider == "codex" || provider == "codex-biz" }
pub fn label(provider: &str) -> &'static str { match provider { "codex" => "Codex", "codex-biz" => "Codex Business", "claude" => "Claude", _ => "Agent" } }
