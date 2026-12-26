use super::{
    runtime,
    window_focuser::{conversation_id, safe_word, script},
};
use serde_json::{json, Value};
pub struct RemoteResponder;
impl RemoteResponder {
    pub async fn reply(&self, payload: &Value) -> Value {
        let action = runtime::field(&payload["quickAction"])
            .trim()
            .to_lowercase();
        let clean_text = runtime::field(&payload["text"]);
        let text = clean_text.trim();
        if !action.is_empty()
            && ![
                "approve", "enter", "option1", "option2", "option3", "reject", "escape",
            ]
            .contains(&action.as_str())
        {
            return json!({"ok":false,"error":"Acción no permitida"});
        }
        if action.is_empty() && text.is_empty() {
            return json!({"ok":false,"error":"Mensaje o acción vacía"});
        }
        if runtime::sandbox() {
            return json!({"ok":false,"error":"No se encontró una consola activa para esta sesión en tu PC.","detail":""});
        }
        let result = runtime::powershell(
            &script(include_str!("scripts/reply.ps1"), payload, true),
            "ai-pulse-reply",
            8500,
        )
        .await;
        if let Err(error) = &result {
            if error.preparation {
                return json!({"ok":false,"error":error.message});
            }
        }
        let out = match &result {
            Ok(out) => out.clone(),
            Err(error) => error.stdout.clone(),
        };
        if result.is_ok() && out.starts_with("sent_") {
            return json!({"ok":true,"method":"console_inject","detail":out});
        }
        if out.starts_with("needs_elevation") {
            return json!({"ok":false,"code":"needs_elevation","error":"La consola de esta sesión corre elevada. Ejecutá el widget como administrador para responder.","detail":out});
        }
        let id = conversation_id(payload, true);
        if safe_word(&payload["provider"]) == "claude"
            && safe_word(&payload["surface"]) != "app"
            && !id.is_empty()
            && !text.is_empty()
        {
            let Some((file, prefix)) = resolve_claude().await else {
                return json!({"ok":false,"error":"La consola no está abierta y no se encontró el ejecutable de claude"});
            };
            let workspace = std::path::Path::new(payload["workspace"].as_str().unwrap_or(""));
            let cwd = if workspace.exists() {
                workspace.to_path_buf()
            } else {
                dirs::home_dir().unwrap_or_default()
            };
            return match runtime::output(
                runtime::command(file)
                    .args(prefix)
                    .args(["--resume", &id, "-p", text])
                    .current_dir(cwd),
                60000,
            )
            .await
            {
                Ok(detail) => {
                    json!({"ok":true,"method":"claude_resume_headless","detail":runtime::utf16_slice(&detail,300)})
                }
                Err(err) => {
                    json!({"ok":false,"error":format!("La consola no está abierta y falló claude --resume: {err}")})
                }
            };
        }
        json!({"ok":false,"error":result.err().map(|e|e.message).unwrap_or_else(||"No se encontró una consola activa para esta sesión en tu PC.".into()),"detail":out})
    }
}
async fn resolve_claude() -> Option<(String, Vec<String>)> {
    let out = runtime::output(runtime::command("where").arg("claude"), 5000)
        .await
        .ok()?;
    let lines: Vec<_> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if let Some(exe) = lines.iter().find(|l| l.to_lowercase().ends_with(".exe")) {
        return Some((exe.to_string(), vec![]));
    }
    let shim = lines
        .iter()
        .find(|l| l.to_lowercase().ends_with(".cmd") || l.to_lowercase().ends_with(".bat"))?;
    let cli = std::path::Path::new(shim)
        .parent()?
        .join("node_modules/@anthropic-ai/claude-code/cli.js");
    cli.exists()
        .then(|| ("node".into(), vec![cli.to_string_lossy().into_owned()]))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn validates_actions_before_any_process_or_file_access() {
        assert_eq!(
            RemoteResponder.reply(&json!({"quickAction":"oops"})).await,
            json!({"ok":false,"error":"Acción no permitida"})
        );
        assert_eq!(
            RemoteResponder.reply(&json!({"text":"   "})).await,
            json!({"ok":false,"error":"Mensaje o acción vacía"})
        );
    }
}
