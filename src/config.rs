use serde::{Deserialize, Serialize};
use std::fs;
use std::net::{IpAddr, SocketAddr};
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
            shared_dir: "~/Koudai".to_string(),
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

    /// Listen address. Parsing `bind` as an `IpAddr` (not `"{bind}:{port}"`) keeps IPv6 working.
    pub fn socket_addr(&self) -> Result<SocketAddr, String> {
        let ip: IpAddr = self
            .bind
            .trim_matches(['[', ']'])
            .parse()
            .map_err(|e| format!("invalid bind address {:?}: {e}", self.bind))?;
        Ok(SocketAddr::new(ip, self.port))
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
        return PathBuf::from(xdg).join("koudai/config.toml");
    }
    home_dir().join(".config/koudai/config.toml")
}

pub fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("koudai");
    }
    home_dir().join(".local/state/koudai")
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

const MAX_ACTION_TIMEOUT_SECS: u64 = 300; // run_allowlisted clamps to this anyway

/// Rules every action must meet before the file is written or a reload is accepted.
pub fn validate_actions(actions: &[ActionConfig]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for a in actions {
        let ok_id = !a.id.is_empty()
            && a.id.len() <= 64
            && a.id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !ok_id {
            return Err(format!("id {:?}: use 1-64 chars of a-z, 0-9, - or _", a.id));
        }
        if !seen.insert(a.id.as_str()) {
            return Err(format!("id {:?} is duplicated", a.id));
        }
        if a.label.trim().is_empty() || a.program.trim().is_empty() {
            return Err(format!("{}: label and program cannot be empty", a.id));
        }
        if !(1..=MAX_ACTION_TIMEOUT_SECS).contains(&a.timeout_secs) {
            return Err(format!(
                "{}: timeout_secs must be 1-{MAX_ACTION_TIMEOUT_SECS}",
                a.id
            ));
        }
    }
    Ok(())
}

/// Parse `path` and return its validated actions (used by hot reload).
pub fn load_actions(path: &Path) -> Result<Vec<ActionConfig>, String> {
    let content = fs::read_to_string(path)
        .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
    let cfg: Config =
        toml::from_str(&content).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
    validate_actions(&cfg.actions)?;
    Ok(cfg.actions)
}

/// Replace the `[[actions]]` tables of `path`, keeping everything before the first one
/// (bind, port, comments) verbatim. The old file is kept as `<path>.bak`; comments placed
/// between actions are not preserved (shortcut: no `toml_edit` dependency for a few lines).
pub fn save_actions(path: &Path, actions: &[ActionConfig]) -> Result<(), String> {
    validate_actions(actions)?;
    let old = fs::read_to_string(path)
        .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
    let header = old
        .lines()
        .take_while(|l| l.trim() != "[[actions]]")
        .collect::<Vec<_>>()
        .join("\n");
    #[derive(Serialize)]
    struct Out<'a> {
        actions: &'a [ActionConfig],
    }
    let body = toml::to_string_pretty(&Out { actions })
        .map_err(|e| format!("failed to serialize actions: {e}"))?;
    let new = format!("{}\n\n{body}", header.trim_end());
    // Self-check: never write something the server would refuse to start with.
    toml::from_str::<Config>(&new).map_err(|e| format!("refusing to write invalid config: {e}"))?;
    let bak = PathBuf::from(format!("{}.bak", path.display()));
    fs::copy(path, &bak).map_err(|e| format!("failed to back up config: {e}"))?;
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    fs::write(&tmp, new).map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("failed to replace config: {e}"))
}

/// `--init-config`: write the defaults only if `path` does not exist. Returns whether it wrote.
/// Never replaces an existing file (it holds the user's action allowlist).
pub fn init_config(path: &Path) -> Result<bool, String> {
    if path.exists() {
        return Ok(false);
    }
    write_default_config(path, &Config::default())?;
    Ok(true)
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
    fn save_actions_keeps_header_backs_up_and_validates() {
        let dir = std::env::temp_dir().join(format!("koudai-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.toml");
        let raw = "# my header\nbind = \"127.0.0.1\"\nport = 1234\nshared_dir = \"/tmp\"\nmax_upload_mb = 5\n\n[[actions]]\nid = \"old\"\nlabel = \"Old\"\nprogram = \"true\"\n";
        std::fs::write(&p, raw).unwrap();
        let act = |id: &str, t| ActionConfig {
            id: id.into(),
            label: "L".into(),
            program: "true".into(),
            args: vec![],
            timeout_secs: t,
            confirm: false,
            group: None,
        };

        assert!(save_actions(&p, &[act("Bad Id", 5)]).is_err());
        assert!(save_actions(&p, &[act("a", 5), act("a", 5)]).is_err());
        assert!(save_actions(&p, &[act("a", 0)]).is_err());
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            raw,
            "rejects write nothing"
        );

        save_actions(&p, &[act("new-1", 5)]).unwrap();
        let after = std::fs::read_to_string(&p).unwrap();
        assert!(after.starts_with("# my header\nbind"));
        assert_eq!(
            std::fs::read_to_string(dir.join("config.toml.bak")).unwrap(),
            raw
        );
        let ids: Vec<_> = load_actions(&p)
            .unwrap()
            .into_iter()
            .map(|a| a.id)
            .collect();
        assert_eq!(ids, ["new-1"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn socket_addr_supports_ipv4_ipv6_and_rejects_garbage() {
        let with = |bind: &str| Config {
            bind: bind.to_string(),
            port: 9876,
            ..Config::default()
        };
        assert_eq!(
            with("0.0.0.0").socket_addr().unwrap().to_string(),
            "0.0.0.0:9876"
        );
        assert_eq!(
            with("192.168.1.10").socket_addr().unwrap().to_string(),
            "192.168.1.10:9876"
        );
        assert_eq!(with("::").socket_addr().unwrap().to_string(), "[::]:9876");
        assert_eq!(
            with("[::1]").socket_addr().unwrap().to_string(),
            "[::1]:9876"
        );
        assert_eq!(
            with("fd7a:115c:a1e0::1").socket_addr().unwrap().to_string(),
            "[fd7a:115c:a1e0::1]:9876"
        );
        assert!(with("not-an-ip").socket_addr().is_err());
        assert!(with("").socket_addr().is_err());
    }

    #[test]
    fn init_config_never_overwrites_an_existing_file() {
        let dir = std::env::temp_dir().join(format!("koudai-init-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("nested/config.toml");

        assert_eq!(init_config(&path), Ok(true));
        assert!(toml::from_str::<Config>(&fs::read_to_string(&path).unwrap()).is_ok());

        let custom =
            "port = 1234\n[[actions]]\nid = \"mine\"\nlabel = \"Mine\"\nprogram = \"true\"\n";
        fs::write(&path, custom).unwrap();
        assert_eq!(init_config(&path), Ok(false));
        assert_eq!(fs::read_to_string(&path).unwrap(), custom);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expand_tilde_handles_home_and_relative() {
        let home = home_dir();
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/Koudai"), home.join("Koudai"));
        assert_eq!(expand_tilde("/tmp/pd"), PathBuf::from("/tmp/pd"));
    }
}
