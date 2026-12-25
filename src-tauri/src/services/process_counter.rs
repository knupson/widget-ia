use serde_json::{json, Value};
pub struct ProcessCounter;
impl ProcessCounter {
    // TODO(port): processCounter.js
    pub fn counts(&self) -> Value {
        json!({"claude":0,"codex":0,"agy":0,"updatedAt":null})
    }
    pub fn start(&self) {}
    pub fn stop(&self) {}
}
