use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
pub struct WindowFocuser;
pub(crate) fn safe_word(value: &Value) -> String {
    super::runtime::field(value)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}
pub(crate) fn conversation_id(payload: &Value, reply: bool) -> String {
    let mut id = if crate::config::truthy(&payload["sessionId"]) {
        super::runtime::field(&payload["sessionId"])
    } else if crate::config::truthy(&payload["id"]) {
        super::runtime::field(&payload["id"])
    } else {
        String::new()
    };
    for prefix in ["agy:", "claude:"] {
        if id.to_lowercase().starts_with(prefix) {
            id = id[prefix.len()..].to_owned();
        }
    }
    if reply && id.to_lowercase().starts_with("claude-app:") {
        id = id[11..].to_owned();
    }
    safe_word(&json!(id))
}
pub(crate) fn script(template: &str, payload: &Value, reply: bool) -> String {
    let provider = safe_word(&payload["provider"]);
    let id = conversation_id(payload, reply);
    let lock = if provider == "agy" && !id.is_empty() && !super::runtime::sandbox() {
        dirs::home_dir()
            .unwrap_or_default()
            .join(".gemini/antigravity-cli/presence")
            .join(format!("{id}.lock"))
            .to_string_lossy()
            .replace('\'', "''")
    } else {
        String::new()
    };
    // Reemplazo único: los valores de usuario nunca vuelven a interpretarse como plantillas.
    let values = [
        (
            "safePid",
            crate::config::number(&payload["pid"])
                .unwrap_or(0.)
                .to_string(),
        ),
        ("safeProvider", provider),
        ("safeSurface", safe_word(&payload["surface"])),
        ("escapedLockPath", lock),
        (
            "b64Text",
            STANDARD.encode(super::runtime::field(&payload["text"]).trim()),
        ),
        (
            "b64Action",
            STANDARD.encode(
                super::runtime::field(&payload["quickAction"])
                    .trim()
                    .to_lowercase(),
            ),
        ),
    ];
    regex::Regex::new(r"@@(\w+)@@")
        .unwrap()
        .replace_all(template, |caps: &regex::Captures| {
            values
                .iter()
                .find(|(k, _)| *k == &caps[1])
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        })
        .into_owned()
}
impl WindowFocuser {
    pub async fn focus(&self, payload: &Value) -> Value {
        if super::runtime::sandbox() {
            return json!({"ok":false,"detail":""});
        }
        match super::runtime::powershell(
            &script(include_str!("scripts/focus.ps1"), payload, false),
            "ai-pulse-focus",
            8000,
        )
        .await
        {
            Err(error) => json!({"ok":false,"reason":error.message}),
            Ok(out) if out.starts_with("needs_elevation") => {
                json!({"ok":false,"reason":"needs_elevation","detail":out,"error":"No se encontró la ventana sin elevación. Si la sesión corre como administrador, ejecutá el widget como administrador."})
            }
            Ok(out) => json!({"ok":out.starts_with("focused_"),"detail":out}),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_scripts_never_launch_user_executables() {
        for script in [
            include_str!("scripts/focus.ps1"),
            include_str!("scripts/reply.ps1"),
        ] {
            let lower = script.to_ascii_lowercase();
            assert!(!lower.contains("start-process"));
            assert!(!lower.contains("invoke-item"));
            assert!(!lower.contains("& $"));
        }
    }
    #[test]
    fn script_substitution_cannot_inject_shell_code() {
        let p = json!({"pid":"5;evil","provider":"agy\";evil","surface":"cli","id":"agy:abc/../x","text":"' $(evil) @@safePid@@"});
        let s = script(include_str!("scripts/reply.ps1"), &p, true);
        assert!(s.contains("$targetPid = 0"));
        assert!(s.contains("$provider = \"agyevil\""));
        assert!(!s.contains("$(evil)"));
        assert_eq!(conversation_id(&p, true), "abcx");
        assert_eq!(
            conversation_id(&json!({"id":"CLAUDE-APP:hello"}), true),
            "hello"
        );
    }
    #[test]
    fn focus_script_searches_rust_and_electron_widget_process_names() {
        let focus_ps1 = include_str!("scripts/focus.ps1");
        assert!(
            focus_ps1.contains(r#"Get-Process -Name "electron", "AI Pulse Widget", "ai-pulse""#)
        );
    }
}
