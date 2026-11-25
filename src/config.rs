//! Configuration from the environment, the data folder and the local API key.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};

pub const DEFAULT_PORT: u16 = 8765;
pub const API_KEY_FILE: &str = "api-key";
pub const DEFAULT_TELEGRAM_API: &str = "https://api.telegram.org";

/// Settings shared by every command: where the data lives and which port the daemon uses.
#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub port: u16,
}

impl Paths {
    pub fn new(home: Option<PathBuf>, port: Option<u16>) -> Self {
        Self {
            home: home.unwrap_or_else(default_home),
            port: port.unwrap_or(DEFAULT_PORT),
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn db_path(&self) -> PathBuf {
        self.home.join("hyperwave.db")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.home.join("daemon.lock")
    }
}

/// Telegram provider settings. Present only when `HYPERWAVE_TELEGRAM_TOKEN` is set.
#[derive(Clone)]
pub struct TelegramConfig {
    pub token: String,
    pub chat_id: Option<i64>,
    pub api_base: String,
}

impl std::fmt::Debug for TelegramConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramConfig")
            .field("token", &"<secret>")
            .field("chat_id_set", &self.chat_id.is_some())
            .field("api_base", &self.api_base)
            .finish()
    }
}

impl TelegramConfig {
    pub fn from_env() -> Result<Option<Self>> {
        let token = match std::env::var("HYPERWAVE_TELEGRAM_TOKEN") {
            Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
            _ => return Ok(None),
        };
        let chat_id = match std::env::var("HYPERWAVE_TELEGRAM_CHAT_ID") {
            Ok(v) if !v.trim().is_empty() => Some(
                v.trim()
                    .parse::<i64>()
                    .context("HYPERWAVE_TELEGRAM_CHAT_ID must be a number")?,
            ),
            _ => None,
        };
        let api_base = std::env::var("HYPERWAVE_TELEGRAM_API_BASE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_TELEGRAM_API.to_string());
        Ok(Some(Self {
            token,
            chat_id,
            api_base: api_base.trim_end_matches('/').to_string(),
        }))
    }
}

/// The default data folder: `%LOCALAPPDATA%\hyperwave` on Windows, `~/.local/share/hyperwave` on
/// Linux and `~/Library/Application Support/hyperwave` on macOS.
pub fn default_home() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("hyperwave")
}

/// Reads the local API key, creating it (owner-only permissions) if it does not exist.
pub fn load_or_create_api_key(home: &Path) -> Result<String> {
    if let Ok(key) = read_api_key(home) {
        return Ok(key);
    }
    fs::create_dir_all(home).with_context(|| format!("creating {}", home.display()))?;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("random generator failed: {e}"))?;
    let key: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let path = home.join(API_KEY_FILE);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut f) => {
            f.write_all(key.as_bytes())?;
            Ok(key)
        }
        // Another process created it at the same moment: use theirs.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_api_key(home),
        Err(e) => Err(e).with_context(|| format!("writing {}", path.display())),
    }
}

pub fn read_api_key(home: &Path) -> Result<String> {
    let path = home.join(API_KEY_FILE);
    let key = fs::read_to_string(&path)
        .with_context(|| format!("reading {}", path.display()))?
        .trim()
        .to_string();
    if key.is_empty() {
        bail!("{} is empty", path.display());
    }
    Ok(key)
}

/// Turns a client name into a safe identifier: letters, digits, `.`, `_` and `-`, at most 64 chars.
pub fn sanitize_client(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_is_created_once() {
        let dir = tempfile::tempdir().unwrap();
        let a = load_or_create_api_key(dir.path()).unwrap();
        let b = load_or_create_api_key(dir.path()).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn sanitizes_client_names() {
        assert_eq!(sanitize_client("Claude Code"), "claude-code");
        assert_eq!(sanitize_client("  "), "unknown");
        assert_eq!(sanitize_client("a/b\\c"), "a-b-c");
    }
}
