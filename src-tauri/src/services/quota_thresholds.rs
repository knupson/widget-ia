use serde_json::Value;
pub struct QuotaThresholds;
impl QuotaThresholds {
    // TODO(port): quotaThresholds.js
    pub fn notify(&self, _: &str, _: &Value, _: i64) {}
}
