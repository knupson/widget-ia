use super::*;
use serde_json::json;
pub struct ClaudeCollector;
impl Collector for ClaudeCollector {
    fn collect(&self, _: &Value, _: &Value, _: i64) -> CollectedData {
        // TODO(port): claudeCollector.js
        CollectedData {
            sessions: vec![],
            daily_tokens: json!({}),
            model_tokens: json!({}),
            quota: json!({"available":false,"fiveHourPct":null,"sevenDayPct":null,"updatedAt":null,"nextWeeklyResetAt":null,"lastReset":null,"lastBonusReset":null,"resets":[],"history":[]}),
        }
    }
}
