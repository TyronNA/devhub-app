pub mod account;
pub mod history;
pub mod label;
pub mod parser;
pub mod process;

pub fn parser_str(v: &serde_json::Value) -> String { match v { serde_json::Value::String(s) => s.clone(), serde_json::Value::Null => String::new(), o => o.to_string() } }
