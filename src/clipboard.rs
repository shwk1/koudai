use std::env;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const MAX_CLIPBOARD_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    Wayland,
    Xclip,
    Xsel,
    MacOs,
    Memory,
}

impl Backend {
    fn label(self) -> &'static str {
        match self {
            Backend::Wayland => "wayland",
            Backend::Xclip | Backend::Xsel => "x11",
            Backend::MacOs => "macos",
            Backend::Memory => "memory",
        }
    }

    fn read_cmd(self) -> Option<(&'static str, &'static [&'static str])> {
        match self {
            Backend::Wayland => Some(("wl-paste", &["--no-newline", "--type", "text"])),
            Backend::Xclip => Some(("xclip", &["-selection", "clipboard", "-o"])),
            Backend::Xsel => Some(("xsel", &["--clipboard", "--output"])),
            Backend::MacOs => Some(("pbpaste", &[])),
            Backend::Memory => None,
        }
    }

    fn write_cmd(self) -> Option<(&'static str, &'static [&'static str])> {
        match self {
            Backend::Wayland => Some(("wl-copy", &[])),
            Backend::Xclip => Some(("xclip", &["-selection", "clipboard", "-i"])),
            Backend::Xsel => Some(("xsel", &["--clipboard", "--input"])),
            Backend::MacOs => Some(("pbcopy", &[])),
            Backend::Memory => None,
        }
    }
}

pub struct ClipboardBridge {
    cache: Mutex<String>,
    enable_system: bool,
}

impl ClipboardBridge {
    pub fn new(enable_system: bool) -> Self {
        Self {
            cache: Mutex::new(String::new()),
            enable_system,
        }
    }

    /// Re-detected on every call (cheap env + PATH probes) so a late display or a newly
    /// installed helper is picked up without restarting. `new(false)` stays in memory.
    fn backend(&self) -> (Backend, Vec<(&'static str, OsString)>) {
        if self.enable_system {
            detect_backend()
        } else {
            (Backend::Memory, Vec::new())
        }
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend().0.label()
    }

    pub async fn get(&self) -> (String, &'static str) {
        let (backend, display_env) = self.backend();
        if let Some((prog, args)) = backend.read_cmd()
            && let Ok(mut child) = Command::new(prog)
                .args(args)
                .envs(display_env)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
        {
            let stdout = child.stdout.take();
            let res = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(
                    crate::actions::read_capped(stdout, MAX_CLIPBOARD_BYTES),
                    child.wait()
                )
            })
            .await;

            if let Ok(((bytes, _), Ok(status))) = res
                && status.success()
            {
                let mut text = String::from_utf8_lossy(&bytes).into_owned();
                if text.len() > MAX_CLIPBOARD_BYTES {
                    crate::actions::truncate_utf8(&mut text, MAX_CLIPBOARD_BYTES);
                }
                if let Ok(mut guard) = self.cache.lock() {
                    *guard = text.clone();
                }
                return (text, backend.label());
            }
            let _ = child.start_kill();
        }

        let fallback = self.cache.lock().map(|g| g.clone()).unwrap_or_default();
        (fallback, "memory")
    }

    pub async fn set(&self, mut text: String) -> Result<&'static str, String> {
        if text.len() > MAX_CLIPBOARD_BYTES {
            crate::actions::truncate_utf8(&mut text, MAX_CLIPBOARD_BYTES);
        }
        if let Ok(mut guard) = self.cache.lock() {
            *guard = text.clone();
        }

        let (backend, display_env) = self.backend();
        if let Some((prog, args)) = backend.write_cmd()
            && let Ok(mut child) = Command::new(prog)
                .args(args)
                .envs(display_env)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes()).await;
                drop(stdin);
            }
            // Wait briefly; clipboard daemons (wl-copy/xclip) fork and exit 0.
            match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
                Ok(Ok(status)) if status.success() => return Ok(backend.label()),
                _ => {
                    let _ = child.start_kill();
                }
            }
        }
        Ok("memory")
    }
}

/// Backend plus any display variables discovered by probing sockets, to pass to the helper.
/// A user service started before the compositor exports `WAYLAND_DISPLAY`/`DISPLAY` never
/// sees them in its own environment, so fall back to the live session sockets.
fn detect_backend() -> (Backend, Vec<(&'static str, OsString)>) {
    let mut extra = Vec::new();
    let mut wayland = env::var_os("WAYLAND_DISPLAY");
    if wayland.is_none()
        && let Some(rt) = env::var_os("XDG_RUNTIME_DIR")
        && let Some(sock) = probe_wayland(Path::new(&rt))
    {
        extra.push(("WAYLAND_DISPLAY", sock.clone()));
        wayland = Some(sock);
    }
    let mut x11 = env::var_os("DISPLAY");
    if x11.is_none()
        && let Some(disp) = probe_x11(Path::new("/tmp/.X11-unix"))
    {
        extra.push(("DISPLAY", disp.clone()));
        x11 = Some(disp);
    }
    let backend = select_backend(
        cfg!(target_os = "macos"),
        wayland.is_some(),
        x11.is_some(),
        crate::actions::program_exists,
    );
    (backend, extra)
}

#[cfg(unix)]
/// Lowest `wayland-N` socket in `dir`, as the value for `WAYLAND_DISPLAY`.
fn probe_wayland(dir: &Path) -> Option<OsString> {
    use std::os::unix::fs::FileTypeExt;
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_socket()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))
        .collect();
    found.sort();
    found.into_iter().next().map(OsString::from)
}

#[cfg(unix)]
/// Lowest `X<n>` socket in `dir`, as a `DISPLAY` value (`:n`).
fn probe_x11(dir: &Path) -> Option<OsString> {
    use std::os::unix::fs::FileTypeExt;
    let mut found: Vec<u32> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_socket()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|n| n.strip_prefix('X')?.parse().ok())
        .collect();
    found.sort_unstable();
    found.first().map(|n| OsString::from(format!(":{n}")))
}

#[cfg(not(unix))]
fn probe_wayland(_: &Path) -> Option<OsString> {
    None
}

#[cfg(not(unix))]
fn probe_x11(_: &Path) -> Option<OsString> {
    None
}

fn select_backend<F>(is_macos: bool, has_wayland: bool, has_x11: bool, has_cmd: F) -> Backend
where
    F: Fn(&str) -> bool,
{
    if is_macos && has_cmd("pbcopy") && has_cmd("pbpaste") {
        return Backend::MacOs;
    }
    if has_wayland && has_cmd("wl-copy") && has_cmd("wl-paste") {
        return Backend::Wayland;
    }
    if has_x11 {
        if has_cmd("xclip") {
            return Backend::Xclip;
        }
        if has_cmd("xsel") {
            return Backend::Xsel;
        }
    }
    Backend::Memory
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_clipboard_roundtrip() {
        let cb = ClipboardBridge::new(false);
        assert_eq!(cb.set("hola mundo".to_string()).await, Ok("memory"));
        assert_eq!(cb.get().await, ("hola mundo".to_string(), "memory"));
    }

    #[test]
    fn backend_selection_respects_environment() {
        assert_eq!(
            select_backend(true, false, false, |c| c == "pbcopy" || c == "pbpaste"),
            Backend::MacOs
        );
        assert_eq!(
            select_backend(false, true, true, |c| {
                matches!(c, "wl-copy" | "wl-paste" | "xclip")
            }),
            Backend::Wayland
        );
        assert_eq!(
            select_backend(false, false, true, |c| c == "xclip"),
            Backend::Xclip
        );
        assert_eq!(
            select_backend(false, false, true, |c| c == "xsel"),
            Backend::Xsel
        );
        assert_eq!(
            select_backend(false, false, false, |_| false),
            Backend::Memory
        );
        // Helpers installed but no display in the environment: headless -> memory.
        assert_eq!(
            select_backend(false, false, false, |_| true),
            Backend::Memory
        );
    }

    #[cfg(unix)]
    #[test]
    fn probes_find_live_session_sockets() {
        use std::os::unix::net::UnixListener;
        let dir = env::temp_dir().join(format!("koudai-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(probe_wayland(&dir), None);
        assert_eq!(probe_x11(&dir), None);
        std::fs::write(dir.join("wayland-0.lock"), "").unwrap(); // lock file, not a socket
        let _w1 = UnixListener::bind(dir.join("wayland-1")).unwrap();
        let _x2 = UnixListener::bind(dir.join("X2")).unwrap();
        let _x0 = UnixListener::bind(dir.join("X0")).unwrap();
        assert_eq!(probe_wayland(&dir), Some("wayland-1".into()));
        assert_eq!(probe_x11(&dir), Some(":0".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
