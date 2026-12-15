use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const MAX_CLIPBOARD_BYTES: usize = 256 * 1024;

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

    pub async fn get(&self) -> (String, &'static str) {
        if self.enable_system
            && let Ok(Ok(out)) = tokio::time::timeout(
                Duration::from_secs(2),
                Command::new("wl-paste")
                    .arg("--no-newline")
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .output(),
            )
            .await
            && out.status.success()
        {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            if text.len() > MAX_CLIPBOARD_BYTES {
                truncate_utf8(&mut text, MAX_CLIPBOARD_BYTES);
            }
            if let Ok(mut guard) = self.cache.lock() {
                *guard = text.clone();
            }
            return (text, "wayland");
        }

        let fallback = self
            .cache
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        (fallback, "memory")
    }

    pub async fn set(&self, mut text: String) -> Result<&'static str, String> {
        if text.len() > MAX_CLIPBOARD_BYTES {
            truncate_utf8(&mut text, MAX_CLIPBOARD_BYTES);
        }
        if let Ok(mut guard) = self.cache.lock() {
            *guard = text.clone();
        }

        if self.enable_system
            && let Ok(mut child) = Command::new("wl-copy")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes()).await;
                drop(stdin);
            }
            // Wait briefly; wl-copy forks a daemon to own the selection and exits 0.
            match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
                Ok(Ok(status)) if status.success() => return Ok("wayland"),
                _ => {
                    let _ = child.start_kill();
                }
            }
        }
        Ok("memory")
    }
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
}
