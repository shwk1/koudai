use std::env;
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
    backend: Backend,
}

impl ClipboardBridge {
    pub fn new(enable_system: bool) -> Self {
        let backend = if enable_system {
            detect_backend()
        } else {
            Backend::Memory
        };
        Self {
            cache: Mutex::new(String::new()),
            backend,
        }
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.label()
    }

    pub async fn get(&self) -> (String, &'static str) {
        if let Some((prog, args)) = self.backend.read_cmd()
            && let Ok(mut child) = Command::new(prog)
                .args(args)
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
                    truncate_utf8(&mut text, MAX_CLIPBOARD_BYTES);
                }
                if let Ok(mut guard) = self.cache.lock() {
                    *guard = text.clone();
                }
                return (text, self.backend.label());
            }
            let _ = child.start_kill();
        }

        let fallback = self.cache.lock().map(|g| g.clone()).unwrap_or_default();
        (fallback, "memory")
    }

    pub async fn set(&self, mut text: String) -> Result<&'static str, String> {
        if text.len() > MAX_CLIPBOARD_BYTES {
            truncate_utf8(&mut text, MAX_CLIPBOARD_BYTES);
        }
        if let Ok(mut guard) = self.cache.lock() {
            *guard = text.clone();
        }

        if let Some((prog, args)) = self.backend.write_cmd()
            && let Ok(mut child) = Command::new(prog)
                .args(args)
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
                Ok(Ok(status)) if status.success() => return Ok(self.backend.label()),
                _ => {
                    let _ = child.start_kill();
                }
            }
        }
        Ok("memory")
    }
}

fn detect_backend() -> Backend {
    select_backend(
        cfg!(target_os = "macos"),
        env::var_os("WAYLAND_DISPLAY").is_some(),
        env::var_os("DISPLAY").is_some(),
        command_exists,
    )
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
    if has_cmd("wl-copy") && has_cmd("wl-paste") {
        return Backend::Wayland;
    }
    if has_cmd("xclip") {
        return Backend::Xclip;
    }
    if has_cmd("xsel") {
        return Backend::Xsel;
    }
    Backend::Memory
}

fn command_exists(name: &str) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path_var).any(|dir| is_executable(&dir.join(name)))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn truncate_utf8(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    s.truncate(idx);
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
    }
}
