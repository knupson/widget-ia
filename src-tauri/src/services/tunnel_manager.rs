use serde_json::{json, Value};
#[derive(Default)]
pub struct TunnelManager;
impl TunnelManager {
    // TODO(port): tunnelManager.js
    pub fn status(&self, config: &Value) -> Value {
        json!({"enabled":crate::config::truthy(&config["tunnelEnabled"]),"status":"stopped","publicUrl":"","error":"","binaryInstalled":false})
    }
    pub fn start(&mut self, config: &Value) -> Value {
        self.status(config)
    }
    pub fn stop(&mut self, config: &Value) -> Value {
        self.status(config)
    }
}
