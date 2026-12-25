use serde_json::{json, Value};
pub struct ConversationReader;
impl ConversationReader {
    // TODO(port): conversationReader.js
    pub fn messages(&self, id: &str, _: &[Value]) -> Value {
        if id.trim().is_empty() {
            json!({"ok":false,"messages":[]})
        } else {
            json!({"ok":true,"session":{"id":id.trim()},"messages":[]})
        }
    }
}
