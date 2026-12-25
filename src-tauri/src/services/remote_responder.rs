use serde_json::{json, Value};
pub struct RemoteResponder;
impl RemoteResponder {
    // TODO(port): remoteResponder.js
    pub async fn reply(&self, payload: &Value) -> Value {
        let action = payload["quickAction"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_lowercase();
        let error = if !action.is_empty()
            && ![
                "approve", "enter", "option1", "option2", "option3", "reject", "escape",
            ]
            .contains(&action.as_str())
        {
            "Acción no permitida"
        } else if action.is_empty() && payload["text"].as_str().unwrap_or("").trim().is_empty() {
            "Mensaje o acción vacía"
        } else {
            return json!({"ok":false,"error":"No se encontró una consola activa para esta sesión en tu PC.","detail":""});
        };
        json!({"ok":false,"error":error})
    }
}
