use serde_json::{json, Value};
#[derive(Default)]
pub struct RemoteManager;
impl RemoteManager {
    // TODO(port): remoteManager.js
    pub fn sessions(&self) -> Vec<Value> {
        vec![]
    }
    pub fn snippets(&self, config: &Value) -> Value {
        let topic = config["ntfyTopic"].as_str().unwrap_or("TU_TOPICO_NTFY");
        json!({"topic":topic,"relayUrl":format!("https://ntfy.sh/{topic}"),"directUrl":format!("http://TU_IP_LOCAL:{}/api/remote/report",config["port"]),"localIps":[],"bashRelayDaemon":"","psRelayOneLiner":"","claudeRemoteHookJson":""})
    }
    pub fn ntfy_connected(&self) -> bool {
        false
    }
    pub fn ingest(&mut self, _: &Value, _: &str) -> Value {
        Value::Null
    }
    pub fn remove(&mut self, _: &Value) {}
    pub fn send_alert(&self, _: &Value, _: &str) {}
    pub fn connect_ntfy(&mut self) {}
    pub fn reset_ssh_backoff(&mut self) {}
    pub fn poll_ssh(&mut self, _: bool) {}
    pub fn start(&mut self) {}
    pub fn stop(&mut self) {}
}
