pub mod agy_collector;
pub mod claude_collector;
pub mod codex_collector;
pub mod codex_rate_limits;
pub mod remote_manager;
pub mod token_weights;
use serde_json::Value;

#[derive(Clone, Default)]
pub struct CollectedData {
    pub source_error: bool,
    pub sessions: Vec<Value>,
    pub daily_tokens: Value,
    pub model_tokens: Value,
    pub quota: Value,
}
pub trait Collector: Send + Sync {
    fn collect(&self, config: &Value, hook_overrides: &Value, now: i64) -> CollectedData;
    fn stop(&self) {}
}

pub mod agy_quota_status;
