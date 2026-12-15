use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub bind: String,
    pub port: u16,
    pub shared_dir: String,
    pub max_upload_mb: usize,
    pub actions: Vec<ActionConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ActionConfig {
    pub id: String,
    pub label: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

fn default_timeout_secs() -> u64 {
    15
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: "0.0.0.0".to_string(),
            port: 9876,
            shared_dir: "~/PocketDeck".to_string(),
            max_upload_mb: 200,
            actions: vec![
                ActionConfig {
                    id: "uptime".to_string(),
                    label: "System Uptime".to_string(),
                    program: "uptime".to_string(),
                    args: vec![],
                    timeout_secs: 5,
                    confirm: false,
                    group: None,
                },
                ActionConfig {
                    id: "disk".to_string(),
                    label: "Disk Free".to_string(),
                    program: "df".to_string(),
                    args: vec!["-h".to_string(), "--output=target,pcent,avail".to_string()],
                    timeout_secs: 5,
                    confirm: false,
                    group: None,
                },
                ActionConfig {
                    id: "memory".to_string(),
                    label: "Memory Usage".to_string(),
                    program: "free".to_string(),
                    args: vec!["-h".to_string()],
                    timeout_secs: 5,
                    confirm: false,
                    group: None,
                },
            ],
        }
    }
}

impl Config {
    pub fn resolved_shared_dir(&self) -> PathBuf {
        expand_tilde(&self.shared_dir)
    }

    pub fn max_upload_bytes(&self) -> usize {
        self.max_upload_mb
            .saturating_mul(1024 * 1024)
            .max(1024 * 1024)
    }
}

pub fn default_config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("pocket-deck/config.toml");
    }
    home_dir().join(".config/pocket-deck/config.toml")
}

pub fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("pocket-deck");
    }
    home_dir().join(".local/state/pocket-deck")
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return home_dir();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(raw)
}

pub fn load_or_create(path: &Path) -> Result<Config, String> {
    if !path.exists() {
        let cfg = Config::default();
        write_default_config(path, &cfg)?;
        return Ok(cfg);
    }
    let content = fs::read_to_string(path)
        .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
    toml::from_str::<Config>(&content)
        .map_err(|e| format!("invalid TOML in {}: {e}", path.display()))
}

pub fn write_default_config(path: &Path, cfg: &Config) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create config dir {}: {e}", parent.display()))?;
    }
    let body = toml::to_string_pretty(cfg)
        .map_err(|e| format!("failed to serialize default config: {e}"))?;
    fs::write(path, body).map_err(|e| format!("failed to write config {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrip_parses() {
        let cfg = Config::default();
        let raw = toml::to_string_pretty(&cfg).unwrap();
        let parsed: Config = toml::from_str(&raw).unwrap();
        assert_eq!(parsed.port, 9876);
        assert_eq!(parsed.actions.len(), 3);
        assert_eq!(parsed.actions[0].id, "uptime");
    }

    #[test]
    fn expand_tilde_handles_home_and_relative() {
        let home = home_dir();
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/PocketDeck"), home.join("PocketDeck"));
        assert_eq!(expand_tilde("/tmp/pd"), PathBuf::from("/tmp/pd"));
    }
}
