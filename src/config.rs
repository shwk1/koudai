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
    pub quotas: QuotasConfig,
}

/// Opt-in `[quotas]` providers for `GET /api/quotas`; everything is off by default.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct QuotasConfig {
    pub agy: bool,
    pub deepseek: bool,
    pub claude_code: bool,
    pub claude_plan: bool,
    pub cache_ttl_secs: u64,
}

impl Default for QuotasConfig {
    fn default() -> Self {
        Self {
            agy: false,
            deepseek: false,
            claude_code: false,
            claude_plan: false,
            cache_ttl_secs: 90,
        }
    }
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
            quotas: QuotasConfig::default(),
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
/// between actions are not preserved (shortcut: `toml_edit` is a dependency now, so this could keep
/// them too; upgrade when someone asks).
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
    commit_config(path, &new)
}

/// Self-check, `.bak` copy, atomic tmp+rename: shared by every writer of `config.toml`.
fn commit_config(path: &Path, new: &str) -> Result<(), String> {
    // Never write something the server would refuse to start with.
    toml::from_str::<Config>(new).map_err(|e| format!("refusing to write invalid config: {e}"))?;
    let bak = PathBuf::from(format!("{}.bak", path.display()));
    fs::copy(path, &bak).map_err(|e| format!("failed to back up config: {e}"))?;
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    fs::write(&tmp, new).map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("failed to replace config: {e}"))
}

const MAX_UPLOAD_MB_LIMIT: usize = 1_048_576; // 1 TiB: a sanity bound, not a policy

/// The four settings the admin panel edits besides the actions (ADR 0004).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct GeneralSettings {
    pub bind: String,
    pub port: u16,
    pub shared_dir: String,
    pub max_upload_mb: usize,
}

impl From<&Config> for GeneralSettings {
    fn from(c: &Config) -> Self {
        Self {
            bind: c.bind.clone(),
            port: c.port,
            shared_dir: c.shared_dir.clone(),
            max_upload_mb: c.max_upload_mb,
        }
    }
}

/// Reject, never silently fix: the panel shows this message next to the field.
pub fn validate_settings(s: &GeneralSettings) -> Result<(), String> {
    s.bind
        .trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .map_err(|_| format!("bind {:?} is not an IP address", s.bind))?;
    if s.port == 0 {
        return Err("port must be 1-65535".into());
    }
    if !(1..=MAX_UPLOAD_MB_LIMIT).contains(&s.max_upload_mb) {
        return Err(format!("max_upload_mb must be 1-{MAX_UPLOAD_MB_LIMIT}"));
    }
    let raw = s.shared_dir.trim();
    if raw.is_empty() {
        return Err("shared_dir cannot be empty".into());
    }
    let dir = expand_tilde(raw);
    if !dir.is_absolute() {
        return Err("shared_dir must be an absolute path or start with ~/".into());
    }
    if dir.components().count() <= 1 {
        return Err("shared_dir cannot be the filesystem root".into());
    }
    if dir.exists() {
        if !dir.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
    } else if !dir.parent().is_some_and(Path::is_dir) {
        // The server creates the folder at startup, but not its parents.
        return Err(format!("the parent of {} does not exist", dir.display()));
    }
    Ok(())
}

/// Rewrite only `bind`, `port`, `shared_dir` and `max_upload_mb` in `path`, keeping every
/// comment, the key order and the `[[actions]]` tables untouched. Same safety net as
/// `save_actions` (`.bak`, atomic rename, parse-back self-check).
pub fn save_settings(path: &Path, settings: &GeneralSettings) -> Result<(), String> {
    use toml_edit::{DocumentMut, Item, value};
    validate_settings(settings)?;
    let old = fs::read_to_string(path)
        .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
    let mut doc: DocumentMut = old
        .parse()
        .map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
    let max_upload = i64::try_from(settings.max_upload_mb).map_err(|e| e.to_string())?;
    let fields = [
        ("bind", value(settings.bind.as_str())),
        ("port", value(i64::from(settings.port))),
        ("shared_dir", value(settings.shared_dir.as_str())),
        ("max_upload_mb", value(max_upload)),
    ];
    for (key, mut new) in fields {
        // Keep a trailing comment on the same line (`port = 1 # why`).
        if let Some(Item::Value(old)) = doc.get(key)
            && let Some(v) = new.as_value_mut()
        {
            *v.decor_mut() = old.decor().clone();
        }
        doc[key] = new;
    }
    commit_config(path, &doc.to_string())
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

    fn settings_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("koudai-set-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn good(dir: &Path) -> GeneralSettings {
        GeneralSettings {
            bind: "127.0.0.1".into(),
            port: 4321,
            shared_dir: dir.display().to_string(),
            max_upload_mb: 2048,
        }
    }

    #[test]
    fn save_settings_keeps_comments_actions_and_backs_up() {
        let dir = settings_dir("ok");
        let p = dir.join("config.toml");
        let raw = "# top comment\nbind = \"0.0.0.0\" # lan\nport = 9876\n# where files live\nshared_dir = \"~/Koudai\"\nmax_upload_mb = 200\n\n# my deck\n[[actions]]\nid = \"a\"\nlabel = \"A\"\nprogram = \"true\"\n";
        std::fs::write(&p, raw).unwrap();
        save_settings(&p, &good(&dir)).unwrap();
        let new = std::fs::read_to_string(&p).unwrap();
        for keep in [
            "# top comment",
            "# lan",
            "# where files live",
            "# my deck",
            "id = \"a\"",
        ] {
            assert!(new.contains(keep), "lost {keep:?} in:\n{new}");
        }
        let cfg: Config = toml::from_str(&new).unwrap();
        assert_eq!(GeneralSettings::from(&cfg), good(&dir));
        assert_eq!(cfg.actions.len(), 1);
        assert_eq!(
            std::fs::read_to_string(dir.join("config.toml.bak")).unwrap(),
            raw
        );
    }

    #[test]
    fn save_settings_adds_a_missing_key_before_the_tables() {
        let dir = settings_dir("missing");
        let p = dir.join("config.toml");
        std::fs::write(
            &p,
            "port = 1\n\n[[actions]]\nid = \"a\"\nlabel = \"A\"\nprogram = \"true\"\n",
        )
        .unwrap();
        save_settings(&p, &good(&dir)).unwrap();
        let cfg: Config = toml::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(cfg.max_upload_mb, 2048);
        assert_eq!(cfg.actions[0].id, "a");
    }

    #[test]
    fn invalid_settings_are_rejected_and_leave_the_file_untouched() {
        let dir = settings_dir("bad");
        let p = dir.join("config.toml");
        let raw = "port = 1\n";
        std::fs::write(&p, raw).unwrap();
        let file = dir.join("a-file");
        std::fs::write(&file, "x").unwrap();
        let cases: Vec<(&str, GeneralSettings)> = vec![
            (
                "bind",
                GeneralSettings {
                    bind: "not-an-ip".into(),
                    ..good(&dir)
                },
            ),
            (
                "port",
                GeneralSettings {
                    port: 0,
                    ..good(&dir)
                },
            ),
            (
                "upload zero",
                GeneralSettings {
                    max_upload_mb: 0,
                    ..good(&dir)
                },
            ),
            (
                "upload huge",
                GeneralSettings {
                    max_upload_mb: MAX_UPLOAD_MB_LIMIT + 1,
                    ..good(&dir)
                },
            ),
            (
                "empty dir",
                GeneralSettings {
                    shared_dir: "  ".into(),
                    ..good(&dir)
                },
            ),
            (
                "relative dir",
                GeneralSettings {
                    shared_dir: "files".into(),
                    ..good(&dir)
                },
            ),
            (
                "root",
                GeneralSettings {
                    shared_dir: "/".into(),
                    ..good(&dir)
                },
            ),
            (
                "a file",
                GeneralSettings {
                    shared_dir: file.display().to_string(),
                    ..good(&dir)
                },
            ),
            (
                "no parent",
                GeneralSettings {
                    shared_dir: dir.join("x/y").display().to_string(),
                    ..good(&dir)
                },
            ),
        ];
        for (name, s) in cases {
            assert!(save_settings(&p, &s).is_err(), "{name} was accepted");
            assert_eq!(
                std::fs::read_to_string(&p).unwrap(),
                raw,
                "{name} touched the file"
            );
        }
        assert!(!dir.join("config.toml.bak").exists());
        // Brackets around an IPv6 bind are tolerated, like `socket_addr`.
        let v6 = GeneralSettings {
            bind: "[::1]".into(),
            ..good(&dir)
        };
        assert!(validate_settings(&v6).is_ok());
        // A folder that does not exist yet is fine when its parent does.
        let fresh = GeneralSettings {
            shared_dir: dir.join("new").display().to_string(),
            ..good(&dir)
        };
        assert!(validate_settings(&fresh).is_ok());
    }
}
