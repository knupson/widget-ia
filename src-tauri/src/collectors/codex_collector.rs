use super::*;
use serde_json::json;
pub struct CodexCollector;
impl Collector for CodexCollector {
    fn collect(&self, _: &Value, _: &Value, _: i64) -> CollectedData {
        // TODO(port): codexCollector.js
        CollectedData {
            sessions: vec![],
            daily_tokens: json!({}),
            model_tokens: json!({}),
            quota: json!({"available":false,"source":"local-session","limitId":"codex","planType":null,"updatedAt":null,"stale":true,"fiveHourPct":null,"sevenDayPct":null,"nextFiveHourResetAt":null,"nextWeeklyResetAt":null,"windows":[]}),
        }
    }
}
