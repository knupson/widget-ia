use serde_json::{json, Value};
pub struct WindowFocuser;
impl WindowFocuser {
    // TODO(port): windowFocuser.js
    pub async fn focus(&self, _: &Value) -> Value {
        json!({"ok":false,"detail":""})
    }
}
