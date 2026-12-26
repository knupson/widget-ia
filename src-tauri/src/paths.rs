use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    crate::security::aipulse_env("AIPULSE_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_default()
                .join(".claude/ai-pulse")
        })
}
