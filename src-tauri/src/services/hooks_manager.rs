use serde_json::{json, Value};
pub struct HooksManager;
impl HooksManager {
    // TODO(port): hooksManager.js
    pub fn status(&self, home: &std::path::Path) -> Value {
        json!({"claudeInstalled":false,"agyInstalled":false,"claudeStatus":"missing","agyStatus":"missing","hookScriptPath":home.join("src/scripts/local-hook.mjs")})
    }
    pub fn set_enabled(&self, _: &str, _: bool) -> Result<(), String> {
        Ok(())
    }
}
