use serde_json::{json, Value};
pub struct UsageHistory;
impl UsageHistory {
    // TODO(port): usageHistory.js
    pub fn record(&self, _: &Value, _: &Value, _: i64) {}
    pub fn history(&self, range: &str, now: i64) -> Value {
        let (range, span) = match range {
            "1h" => ("1h", 3_600_000),
            "7d" => ("7d", 604_800_000i64),
            "30d" => ("30d", 2_592_000_000),
            _ => ("24h", 86_400_000),
        };
        json!({"range":range,"from":now-span,"to":now,"sampleIntervalMin":5,"samples":[],"series":[]})
    }
}
