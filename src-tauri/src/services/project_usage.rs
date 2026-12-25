use chrono::{Duration, Local};
use serde_json::{json, Value};
pub struct ProjectUsage;
impl ProjectUsage {
    // TODO(port): projectUsage.js
    pub fn report(&self, _: bool, now: i64) -> Value {
        let mut report: Value =
            serde_json::from_str(include_str!("project_usage_empty.json")).unwrap();
        let date = chrono::DateTime::from_timestamp_millis(now)
            .unwrap()
            .with_timezone(&Local)
            .date_naive();
        report["generatedAt"] = json!(now);
        report["updatedAt"] = Value::Null;
        report["fromDate"] = json!((date - Duration::days(183)).format("%Y-%m-%d").to_string());
        report["toDate"] = json!(date.format("%Y-%m-%d").to_string());
        report["computing"] = json!(true);
        report["coverage"]["status"] = json!("computing");
        report
    }
    pub fn stop(&self) {}
}
