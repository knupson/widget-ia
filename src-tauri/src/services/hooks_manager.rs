use super::runtime::{read_json, sandbox};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
const MARKER: &str = "local-hook.mjs";
pub struct HooksManager {
    claude: PathBuf,
    agy: PathBuf,
    script: PathBuf,
}
impl HooksManager {
    #[cfg(test)]
    pub(crate) fn paths_for_test(&self) -> (PathBuf, PathBuf) {
        (self.claude.clone(), self.agy.clone())
    }

    pub fn new(root: &Path) -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let (claude, agy) = if sandbox() {
            let base = crate::paths::data_dir().join("sandbox");
            (
                base.join("claude-settings.json"),
                base.join("gemini-hooks.json"),
            )
        } else {
            (
                home.join(".claude/settings.json"),
                home.join(".gemini/config/hooks.json"),
            )
        };
        let root = crate::config::normalize_path(root);
        Self {
            claude,
            agy,
            script: root.join("src").join("scripts").join("local-hook.mjs"),
        }
    }
    pub fn at(home: &Path, root: &Path) -> Self {
        let root = crate::config::normalize_path(root);
        Self {
            claude: home.join("claude-settings.json"),
            agy: home.join("gemini-hooks.json"),
            script: root.join("src").join("scripts").join("local-hook.mjs"),
        }
    }
    pub fn status(&self, _: &Path) -> Value {
        let claude = claude_status(&read_json(&self.claude).unwrap_or(Value::Null));
        let agy = agy_status(&read_json(&self.agy).unwrap_or(Value::Null));
        json!({"claudeInstalled":claude=="installed","agyInstalled":agy=="installed","claudeStatus":claude,"agyStatus":agy,"hookScriptPath":crate::config::normalize_path(&self.script)})
    }
    pub fn set_enabled(&self, target: &str, enabled: bool) -> Result<(), String> {
        let script = crate::config::normalize_path(&self.script)
            .to_string_lossy()
            .replace('\\', "/");
        let (path, mut obj) = match target {
            "claude" => {
                let settings = if self.claude.exists() {
                    read_json(&self.claude).ok_or("No se pudo parsear ~/.claude/settings.json")?
                } else {
                    json!({})
                };
                (&self.claude, settings)
            }
            "agy" => (&self.agy, read_json(&self.agy).unwrap_or(json!({}))),
            _ => return Ok(()),
        };
        if target == "claude" {
            if !obj["hooks"].is_object() {
                obj["hooks"] = json!({});
            }
            for evt in ["Notification", "Stop", "SubagentStop"] {
                let mut groups = obj["hooks"][evt].as_array().cloned().unwrap_or_default();
                groups.retain(|g| !g.to_string().contains(MARKER));
                if enabled {
                    groups.push(json!({"hooks":[{"type":"command","command":format!("node \"{script}\" claude {evt}"),"timeout":5}]}));
                }
                if groups.is_empty() {
                    obj["hooks"].as_object_mut().unwrap().shift_remove(evt);
                } else {
                    obj["hooks"][evt] = json!(groups);
                }
            }
        } else if enabled {
            obj["ai-pulse-widget"] = json!({"enabled":true,"Stop":[{"type":"command","command":format!("node \"{script}\" agy Stop"),"timeout":5}]});
        } else if let Some(map) = obj.as_object_mut() {
            map.shift_remove("ai-pulse-widget");
        }
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(path, serde_json::to_string_pretty(&obj).unwrap()).map_err(|e| e.to_string())
    }
}
fn script_exists(cmd: &Value) -> bool {
    regex::Regex::new(r#""([^"\r\n]*local-hook\.mjs)""#)
        .unwrap()
        .captures(cmd.as_str().unwrap_or(""))
        .is_some_and(|c| Path::new(&c[1]).exists())
}
fn claude_status(settings: &Value) -> &'static str {
    let mut status = "missing";
    let Some(hooks) = settings["hooks"].as_object() else {
        return status;
    };
    for groups in hooks.values().filter_map(Value::as_array) {
        for group in groups {
            for h in group["hooks"].as_array().into_iter().flatten() {
                let legacy = h["args"].is_array() && h["args"].to_string().contains(MARKER);
                if !legacy && !h["command"].as_str().unwrap_or("").contains(MARKER) {
                    continue;
                }
                if legacy || !script_exists(&h["command"]) {
                    return "outdated";
                }
                status = "installed";
            }
        }
    }
    status
}
fn agy_status(obj: &Value) -> &'static str {
    if !crate::config::truthy(&obj["ai-pulse-widget"]) {
        "missing"
    } else if script_exists(&obj["ai-pulse-widget"]["Stop"][0]["command"]) {
        "installed"
    } else {
        "outdated"
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migrates_preserves_other_hooks_and_detects_missing_script() {
        let d = tempfile::tempdir().unwrap();
        let h = HooksManager::at(d.path(), d.path());
        std::fs::create_dir_all(h.script.parent().unwrap()).unwrap();
        std::fs::write(&h.script, "").unwrap();
        std::fs::write(&h.claude,r#"{"custom":42,"hooks":{"Stop":[{"hooks":[{"command":"write-guard.mjs"}]},{"hooks":[{"args":["local-hook.mjs"]}]}],"PreToolUse":[{"other":true}]}}"#).unwrap();
        assert_eq!(h.status(d.path())["claudeStatus"], "outdated");
        h.set_enabled("claude", true).unwrap();
        h.set_enabled("agy", true).unwrap();
        assert_eq!(h.status(d.path())["claudeStatus"], "installed");
        assert_eq!(h.status(d.path())["agyStatus"], "installed");
        let obj = read_json(&h.claude).unwrap();
        assert_eq!(obj["custom"], 42);
        assert_eq!(obj["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(obj["hooks"]["PreToolUse"][0]["other"], true);
        h.set_enabled("claude", true).unwrap();
        assert_eq!(
            read_json(&h.claude).unwrap()["hooks"]["Stop"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        std::fs::remove_file(&h.script).unwrap();
        assert_eq!(h.status(d.path())["agyStatus"], "outdated");
        h.set_enabled("claude", false).unwrap();
        h.set_enabled("agy", false).unwrap();
        assert_eq!(h.status(d.path())["claudeStatus"], "missing");
        assert_eq!(h.status(d.path())["agyStatus"], "missing");
        std::fs::write(&h.claude, "bad").unwrap();
        assert_eq!(
            h.set_enabled("claude", true).unwrap_err(),
            "No se pudo parsear ~/.claude/settings.json"
        );
        std::fs::write(&h.agy, "bad").unwrap();
        h.set_enabled("agy", true).unwrap();
    }
    #[test]
    fn shift_remove_preserves_key_order_in_claude_and_agy_configs() {
        let d = tempfile::tempdir().unwrap();
        let h = HooksManager::at(d.path(), d.path());
        std::fs::create_dir_all(h.script.parent().unwrap()).unwrap();
        std::fs::write(&h.script, "").unwrap();
        std::fs::write(
            &h.claude,
            r#"{"hooks":{"Notification":[{"hooks":[{"command":"local-hook.mjs"}]}],"PreToolUse":[{"other":1}],"Stop":[{"hooks":[{"command":"local-hook.mjs"}]}],"SubagentStop":[{"hooks":[{"command":"local-hook.mjs"}]}],"PostToolUse":[{"other":2}]}}"#,
        )
        .unwrap();
        h.set_enabled("claude", false).unwrap();
        let claude = read_json(&h.claude).unwrap();
        let hook_keys: Vec<&str> = claude["hooks"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(hook_keys, vec!["PreToolUse", "PostToolUse"]);

        std::fs::write(
            &h.agy,
            r#"{"first":1,"ai-pulse-widget":{"enabled":true},"middle":2,"last":3}"#,
        )
        .unwrap();
        h.set_enabled("agy", false).unwrap();
        let agy = read_json(&h.agy).unwrap();
        let agy_keys: Vec<&str> = agy.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(agy_keys, vec!["first", "middle", "last"]);
    }
    #[test]
    fn task11_hooks_never_write_verbatim_prefix_for_drive_or_unc() {
        let d = tempfile::tempdir().unwrap();
        let verbatim_drive = PathBuf::from(format!(r"\\?\{}", d.path().display()));
        let h_drive = HooksManager::at(d.path(), &verbatim_drive);
        h_drive.set_enabled("claude", true).unwrap();
        h_drive.set_enabled("agy", true).unwrap();
        let claude_raw = std::fs::read_to_string(&h_drive.claude).unwrap();
        let agy_raw = std::fs::read_to_string(&h_drive.agy).unwrap();
        assert!(!claude_raw.contains("//?/"), "{claude_raw}");
        assert!(!claude_raw.contains(r"\\?\"), "{claude_raw}");
        assert!(!agy_raw.contains("//?/"), "{agy_raw}");

        let unc_root = Path::new(r"\\?\UNC\server\share\widget-ia");
        let h_unc = HooksManager::at(d.path(), unc_root);
        h_unc.set_enabled("claude", true).unwrap();
        h_unc.set_enabled("agy", true).unwrap();
        let claude_unc = std::fs::read_to_string(&h_unc.claude).unwrap();
        let agy_unc = std::fs::read_to_string(&h_unc.agy).unwrap();
        assert!(!claude_unc.contains("//?/"), "{claude_unc}");
        assert!(!claude_unc.contains(r"\\?\"), "{claude_unc}");
        assert!(
            claude_unc.contains("//server/share/widget-ia/src/scripts/local-hook.mjs"),
            "{claude_unc}"
        );
        assert!(
            agy_unc.contains("//server/share/widget-ia/src/scripts/local-hook.mjs"),
            "{agy_unc}"
        );
    }
}
