use crate::config::ActionConfig;
use serde::Serialize;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::process::Command;
use tokio::sync::mpsc;

const MAX_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Debug, Serialize)]
pub struct ActionSummary {
    pub id: String,
    pub label: String,
    pub confirm: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ActionRunResult {
    pub id: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub output: String,
}

pub fn list_summaries(actions: &[ActionConfig]) -> Vec<ActionSummary> {
    actions
        .iter()
        .map(|a| ActionSummary {
            id: a.id.clone(),
            label: a.label.clone(),
            confirm: a.confirm,
            group: a.group.clone(),
        })
        .collect()
}

pub async fn run_allowlisted(actions: &[ActionConfig], id: &str) -> Option<ActionRunResult> {
    let action = actions.iter().find(|a| a.id == id)?;
    let start = Instant::now();
    let timeout = Duration::from_secs(action.timeout_secs.clamp(1, 300));

    let mut cmd = Command::new(&action.program);
    cmd.args(&action.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = match cmd.spawn() {
        Ok(c) => ChildGuard::new(c),
        Err(e) => {
            return Some(ActionRunResult {
                id: action.id.clone(),
                ok: false,
                exit_code: None,
                timed_out: false,
                duration_ms: start.elapsed().as_millis() as u64,
                output: format!("failed to spawn {}: {e}", action.program),
            });
        }
    };

    // Read both pipes with a cap instead of wait_with_output(), which buffered everything
    // (e.g. a chatty `journalctl` for up to 300 s) before truncating to 64 KiB.
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let run = async {
        let (out, err) = tokio::join!(
            read_capped(stdout_pipe, MAX_OUTPUT_BYTES),
            read_capped(stderr_pipe, MAX_OUTPUT_BYTES)
        );
        child.wait().await.map(|status| (status, out, err))
    };

    match tokio::time::timeout(timeout, run).await {
        Ok(Ok((status, (out, out_cut), (err, err_cut)))) => {
            let mut combined = String::new();
            let stdout = String::from_utf8_lossy(&out);
            let stderr = String::from_utf8_lossy(&err);
            if !stdout.is_empty() {
                combined.push_str(&stdout);
            }
            if !stderr.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&stderr);
            }
            if combined.len() > MAX_OUTPUT_BYTES || out_cut || err_cut {
                truncate_utf8(&mut combined, MAX_OUTPUT_BYTES);
                combined.push_str("\n...[truncated]");
            }
            Some(ActionRunResult {
                id: action.id.clone(),
                ok: status.success(),
                exit_code: status.code(),
                timed_out: false,
                duration_ms: start.elapsed().as_millis() as u64,
                output: combined,
            })
        }
        Ok(Err(e)) => Some(ActionRunResult {
            id: action.id.clone(),
            ok: false,
            exit_code: None,
            timed_out: false,
            duration_ms: start.elapsed().as_millis() as u64,
            output: format!("wait error: {e}"),
        }),
        Err(_) => {
            child.kill_tree();
            let _ = child.wait().await;
            Some(ActionRunResult {
                id: action.id.clone(),
                ok: false,
                exit_code: None,
                timed_out: true,
                duration_ms: start.elapsed().as_millis() as u64,
                output: format!("timed out after {}s", timeout.as_secs()),
            })
        }
    }
}

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Kill the child and, on Unix, its whole process group (it leads its own group via
/// `process_group(0)`), so background descendants don't outlive a timeout or disconnect.
fn kill_tree(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|p| i32::try_from(p).ok())
        && pid > 1
    {
        // SAFETY: plain syscall; negative pid targets the group we created (pgid == pid).
        unsafe {
            kill(-pid, 9);
        }
    }
    let _ = child.start_kill();
}

/// Owns a spawned child and kills its whole process group on `Drop` unless it was already
/// waited. `kill_on_drop` alone only SIGKILLs the direct pid, so a cancelled request future
/// (client abort, shutdown) would leave background descendants alive.
struct ChildGuard {
    child: tokio::process::Child,
    reaped: bool,
}

impl ChildGuard {
    fn new(child: tokio::process::Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    fn kill_tree(&mut self) {
        kill_tree(&mut self.child);
    }

    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let status = self.child.wait().await;
        self.reaped |= status.is_ok();
        status
    }
}

impl std::ops::Deref for ChildGuard {
    type Target = tokio::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.child
    }
}

impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.child
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // A reaped pid may be reused, so never signal its group after a successful wait.
        if !self.reaped {
            kill_tree(&mut self.child);
        }
    }
}

/// Cut `s` to at most `max_bytes`, backing off to a UTF-8 character boundary.
pub(crate) fn truncate_utf8(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    s.truncate(idx);
}

/// True if `prog` resolves to an executable file: used as-is when it has a path separator,
/// otherwise searched in `PATH`. Backs both clipboard backend detection and `koudai doctor`.
pub fn program_exists(prog: &str) -> bool {
    let p = std::path::Path::new(prog);
    if p.components().count() > 1 {
        return is_executable(p);
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| is_executable(&dir.join(prog)))
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &std::path::Path) -> bool {
    path.is_file()
}

/// Read a child pipe to EOF keeping at most `cap` bytes; the rest is drained and dropped so
/// the child never blocks on a full pipe. Returns the kept bytes and whether any were dropped.
pub(crate) async fn read_capped<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    cap: usize,
) -> (Vec<u8>, bool) {
    let Some(mut pipe) = pipe else {
        return (Vec::new(), false);
    };
    let mut kept = Vec::new();
    let mut dropped = false;
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                dropped |= n > room;
                kept.extend_from_slice(&chunk[..n.min(room)]);
            }
        }
    }
    (kept, dropped)
}

#[derive(Debug, Serialize)]
pub struct ActionStreamDone {
    pub id: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
}

async fn write_sse(writer: &mut DuplexStream, event: &str, data: &str) -> bool {
    let frame = format!("event: {event}\ndata: {data}\n\n");
    writer.write_all(frame.as_bytes()).await.is_ok() && writer.flush().await.is_ok()
}

/// Forward each output line, decoding lossily: `lines()` stops at the first invalid UTF-8
/// byte, which silently dropped the rest of the output and SIGPIPE'd chatty children.
/// A line longer than the output cap is forwarded in cap-sized pieces, so a newline-free
/// stream (progress bars, binary) cannot grow `buf` without bound before the cap applies.
async fn forward_lines<R: AsyncRead + Unpin>(pipe: R, tx: mpsc::Sender<String>) {
    let mut reader = BufReader::new(pipe);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let mut piece = (&mut reader).take(MAX_OUTPUT_BYTES as u64 + 1);
        match piece.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                    if buf.last() == Some(&b'\r') {
                        buf.pop();
                    }
                }
                if tx
                    .send(String::from_utf8_lossy(&buf).into_owned())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    }
}

const SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

pub fn spawn_allowlisted_stream(actions: &[ActionConfig], id: &str) -> Option<DuplexStream> {
    spawn_allowlisted_stream_with_heartbeat(actions, id, SSE_HEARTBEAT_INTERVAL)
}

fn spawn_allowlisted_stream_with_heartbeat(
    actions: &[ActionConfig],
    id: &str,
    heartbeat_interval: Duration,
) -> Option<DuplexStream> {
    let action = actions.iter().find(|a| a.id == id)?.clone();
    let (mut writer, reader) = tokio::io::duplex(8192);

    tokio::spawn(async move {
        let start = Instant::now();
        let timeout = Duration::from_secs(action.timeout_secs.clamp(1, 300));
        let deadline = tokio::time::Instant::now() + timeout;

        let mut cmd = Command::new(&action.program);
        cmd.args(&action.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = match cmd.spawn() {
            Ok(c) => ChildGuard::new(c),
            Err(e) => {
                let msg = format!("failed to spawn {}: {e}", action.program);
                let _ = write_sse(
                    &mut writer,
                    "line",
                    &serde_json::to_string(&msg).unwrap_or_default(),
                )
                .await;
                let done = ActionStreamDone {
                    id: action.id,
                    ok: false,
                    exit_code: None,
                    timed_out: false,
                    duration_ms: start.elapsed().as_millis() as u64,
                };
                let _ = write_sse(
                    &mut writer,
                    "done",
                    &serde_json::to_string(&done).unwrap_or_default(),
                )
                .await;
                return;
            }
        };

        let (tx, mut rx) = mpsc::channel::<String>(64);
        if let Some(stdout) = child.stdout.take() {
            tokio::spawn(forward_lines(stdout, tx.clone()));
        }
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(forward_lines(stderr, tx.clone()));
        }
        drop(tx);

        let mut total_bytes = 0usize;
        let mut truncated = false;
        let mut timed_out = false;
        let mut heartbeat = tokio::time::interval(heartbeat_interval);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        heartbeat.tick().await; // consume immediate first tick

        let deadline_timer = tokio::time::sleep_until(deadline);
        tokio::pin!(deadline_timer);

        loop {
            tokio::select! {
                _ = &mut deadline_timer => {
                    timed_out = true;
                    child.kill_tree();
                    let msg = format!("timed out after {}s", timeout.as_secs());
                    let _ = write_sse(&mut writer, "line", &serde_json::to_string(&msg).unwrap_or_default()).await;
                    break;
                }
                _ = heartbeat.tick() => {
                    if writer.write_all(b":\n\n").await.is_err() {
                        child.kill_tree();
                        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                        return;
                    }
                }
                maybe_line = rx.recv() => {
                    let Some(line) = maybe_line else {
                        break;
                    };
                    if truncated {
                        continue;
                    }
                    total_bytes = total_bytes.saturating_add(line.len() + 1);
                    if total_bytes > MAX_OUTPUT_BYTES {
                        truncated = true;
                        let _ = write_sse(&mut writer, "line", "\"...[truncated]\"").await;
                        continue;
                    }
                    if !write_sse(&mut writer, "line", &serde_json::to_string(&line).unwrap_or_default()).await {
                        child.kill_tree();
                        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                        return;
                    }
                }
            }
        }

        let status = if timed_out {
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            None
        } else {
            tokio::time::timeout_at(deadline, child.wait())
                .await
                .ok()
                .and_then(|r| r.ok())
        };

        let done = ActionStreamDone {
            id: action.id,
            ok: !timed_out && status.map(|s| s.success()).unwrap_or(false),
            exit_code: status.and_then(|s| s.code()),
            timed_out,
            duration_ms: start.elapsed().as_millis() as u64,
        };
        let _ = write_sse(
            &mut writer,
            "done",
            &serde_json::to_string(&done).unwrap_or_default(),
        )
        .await;
    });

    Some(reader)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn allowlist_blocks_unknown_and_runs_known() {
        let actions = vec![ActionConfig {
            id: "echo-ok".to_string(),
            label: "Echo".to_string(),
            program: "echo".to_string(),
            args: vec!["hello".to_string()],
            timeout_secs: 5,
            confirm: false,
            group: Some("System".to_string()),
        }];
        assert!(run_allowlisted(&actions, "rm-rf").await.is_none());
        let res = run_allowlisted(&actions, "echo-ok").await.unwrap();
        assert!(res.ok);
        assert_eq!(res.output.trim(), "hello");
    }

    #[tokio::test]
    async fn large_output_is_capped_and_child_still_exits() {
        // ~6.9 MB on stdout: must be cut at MAX_OUTPUT_BYTES and fully drained (no SIGPIPE).
        let actions = vec![ActionConfig {
            id: "big".to_string(),
            label: "Big".to_string(),
            program: "seq".to_string(),
            args: vec!["1".to_string(), "1000000".to_string()],
            timeout_secs: 10,
            confirm: false,
            group: None,
        }];
        let res = run_allowlisted(&actions, "big").await.unwrap();
        assert!(res.ok, "child must exit 0, got {:?}", res.exit_code);
        assert!(!res.timed_out);
        assert!(res.output.starts_with("1\n2\n3\n"));
        assert!(res.output.ends_with("\n...[truncated]"));
        assert!(res.output.len() <= MAX_OUTPUT_BYTES + "\n...[truncated]".len());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_run_allowlisted_mid_flight_kills_background_descendant() {
        let pidfile = std::env::temp_dir().join(format!("koudai-guard-{}", std::process::id()));
        let _ = std::fs::remove_file(&pidfile);
        // The background `sleep` inherits our pipes, so the future stays pending until cancelled.
        let script = format!("sleep 300 & echo $! > '{}'; wait", pidfile.display());
        let actions = vec![ActionConfig {
            id: "bg".to_string(),
            label: "Bg".to_string(),
            program: "sh".to_string(),
            args: vec!["-c".to_string(), script],
            timeout_secs: 60,
            confirm: false,
            group: None,
        }];
        let cancelled =
            tokio::time::timeout(Duration::from_millis(600), run_allowlisted(&actions, "bg")).await;
        assert!(
            cancelled.is_err(),
            "future must still be pending when dropped"
        );
        let pid: u32 = std::fs::read_to_string(&pidfile)
            .expect("script wrote the descendant pid")
            .trim()
            .parse()
            .unwrap();
        let _ = std::fs::remove_file(&pidfile);
        // Gone, or a zombie waiting for its reaper, both mean it was killed.
        let dead = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|s| {
                    s.rsplit(')')
                        .next()
                        .unwrap_or("")
                        .trim_start()
                        .starts_with('Z')
                })
                .unwrap_or(true)
        };
        for _ in 0..50 {
            if dead() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        unsafe { kill(-(pid as i32), 9) };
        panic!("background descendant {pid} survived cancellation");
    }

    #[test]
    fn truncate_utf8_backs_off_to_a_char_boundary() {
        let mut s = "aé".to_string(); // 'é' is 2 bytes: cutting at 2 would split it
        truncate_utf8(&mut s, 2);
        assert_eq!(s, "a");
        let mut s = "abc".to_string();
        truncate_utf8(&mut s, 3);
        assert_eq!(s, "abc");
    }

    #[test]
    fn program_exists_checks_path_and_exec_bit() {
        assert!(program_exists("sh"));
        assert!(program_exists("/bin/sh"));
        assert!(!program_exists("koudai-no-such-program"));
        assert!(!program_exists("/nonexistent/koudai"));
        let plain = std::env::temp_dir().join(format!("koudai-notexec-{}", std::process::id()));
        std::fs::write(&plain, "x").unwrap();
        assert!(!program_exists(plain.to_str().unwrap()), "no exec bit");
        let _ = std::fs::remove_file(&plain);
    }

    #[tokio::test]
    async fn read_capped_keeps_prefix_and_flags_overflow() {
        let (kept, dropped) = read_capped(Some(&b"abcdef"[..]), 4).await;
        assert_eq!((kept.as_slice(), dropped), (&b"abcd"[..], true));
        let (kept, dropped) = read_capped(Some(&b"abc"[..]), 4).await;
        assert_eq!((kept.as_slice(), dropped), (&b"abc"[..], false));
    }

    #[tokio::test]
    async fn forward_lines_bounds_a_newline_free_line_and_loses_nothing() {
        let input = vec![b'x'; 3 * MAX_OUTPUT_BYTES + 7];
        let (tx, mut rx) = mpsc::channel(64);
        let task = tokio::spawn(forward_lines(std::io::Cursor::new(input.clone()), tx));
        let mut joined = String::new();
        while let Some(piece) = rx.recv().await {
            assert!(
                piece.len() <= MAX_OUTPUT_BYTES + 1,
                "piece of {} bytes",
                piece.len()
            );
            joined.push_str(&piece);
        }
        task.await.unwrap();
        assert_eq!(joined.as_bytes(), input.as_slice());
    }

    #[tokio::test]
    async fn stream_truncates_huge_newline_free_output_and_exits_ok() {
        let actions = vec![ActionConfig {
            id: "no-newline".to_string(),
            label: "No newline".to_string(),
            program: "head".to_string(),
            args: vec![
                "-c".to_string(),
                "1000000".to_string(),
                "/dev/zero".to_string(),
            ],
            timeout_secs: 10,
            confirm: false,
            group: None,
        }];
        let mut reader = spawn_allowlisted_stream(&actions, "no-newline").unwrap();
        let mut body = String::new();
        reader.read_to_string(&mut body).await.unwrap();
        assert!(body.contains("...[truncated]"), "missing truncation marker");
        assert!(body.contains("\"ok\":true"), "child did not exit cleanly");
        assert!(
            body.len() < 8 * MAX_OUTPUT_BYTES,
            "stream body {} bytes",
            body.len()
        );
    }

    #[tokio::test]
    async fn stream_keeps_output_after_invalid_utf8() {
        let actions = vec![ActionConfig {
            id: "bad-utf8".to_string(),
            label: "Bad UTF-8".to_string(),
            program: "printf".to_string(),
            args: vec!["before\\n\\377\\nafter\\n".to_string()],
            timeout_secs: 5,
            confirm: false,
            group: None,
        }];
        let mut reader = spawn_allowlisted_stream(&actions, "bad-utf8").unwrap();
        let mut body = String::new();
        reader.read_to_string(&mut body).await.unwrap();
        assert!(body.contains("data: \"before\""), "{body}");
        assert!(body.contains("data: \"\u{fffd}\""), "{body}");
        assert!(body.contains("data: \"after\""), "{body}");
        assert!(body.contains("\"ok\":true"), "{body}");
    }

    #[test]
    fn list_summaries_preserves_fields() {
        let actions = vec![ActionConfig {
            id: "uptime".to_string(),
            label: "System Uptime".to_string(),
            program: "uptime".to_string(),
            args: vec![],
            timeout_secs: 5,
            confirm: true,
            group: Some("System".to_string()),
        }];
        let summaries = list_summaries(&actions);
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, "uptime");
        assert_eq!(summaries[0].label, "System Uptime");
        assert!(summaries[0].confirm);
        assert_eq!(summaries[0].group.as_deref(), Some("System"));
    }

    #[tokio::test]
    async fn run_allowlisted_combines_stdout_stderr_and_truncates_utf8_safely() {
        // Test stderr-only + stdout+stderr separation
        let actions = vec![
            ActionConfig {
                id: "both".to_string(),
                label: "Both".to_string(),
                program: "python3".to_string(),
                args: vec![
                    "-c".to_string(),
                    "import sys; sys.stdout.write('out'); sys.stderr.write('err')".to_string(),
                ],
                timeout_secs: 5,
                confirm: false,
                group: None,
            },
            ActionConfig {
                id: "stderr-only".to_string(),
                label: "Stderr Only".to_string(),
                program: "python3".to_string(),
                args: vec![
                    "-c".to_string(),
                    "import sys; sys.stderr.write('only-err')".to_string(),
                ],
                timeout_secs: 5,
                confirm: false,
                group: None,
            },
            ActionConfig {
                id: "exact-cap".to_string(),
                label: "Exact Cap".to_string(),
                program: "python3".to_string(),
                args: vec![
                    "-c".to_string(),
                    "import sys; sys.stdout.write('x' * 65536)".to_string(),
                ],
                timeout_secs: 5,
                confirm: false,
                group: None,
            },
            ActionConfig {
                id: "big".to_string(),
                label: "Big".to_string(),
                program: "python3".to_string(),
                args: vec![
                    "-c".to_string(),
                    "import sys; sys.stdout.write('a' + 'é' * 40000)".to_string(),
                ],
                timeout_secs: 5,
                confirm: false,
                group: None,
            },
            ActionConfig {
                id: "fail-cmd".to_string(),
                label: "Fail".to_string(),
                program: "false".to_string(),
                args: vec![],
                timeout_secs: 5,
                confirm: false,
                group: None,
            },
        ];
        let both = run_allowlisted(&actions, "both").await.unwrap();
        assert!(both.ok);
        assert_eq!(both.output, "out\nerr");

        let stderr_only = run_allowlisted(&actions, "stderr-only").await.unwrap();
        assert!(stderr_only.ok);
        assert_eq!(stderr_only.output, "only-err");

        let exact = run_allowlisted(&actions, "exact-cap").await.unwrap();
        assert!(exact.ok);
        assert_eq!(exact.output.len(), 65536);
        assert!(!exact.output.contains("[truncated]"));

        let big = run_allowlisted(&actions, "big").await.unwrap();
        assert!(big.ok);
        assert!(big.output.contains("[truncated]"));
        assert!(big.output.len() > 60_000 && big.output.len() < 66_000);

        use tokio::io::AsyncReadExt;
        let mut reader = spawn_allowlisted_stream(&actions, "fail-cmd").unwrap();
        let mut body = String::new();
        reader.read_to_string(&mut body).await.unwrap();
        assert!(body.contains("\"ok\":false"), "{body}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stream_kills_silent_child_after_client_disconnect() {
        let pid_file =
            std::env::temp_dir().join(format!("koudai-test-heartbeat-{}.pid", std::process::id()));
        let _ = std::fs::remove_file(&pid_file);
        let actions = vec![ActionConfig {
            id: "silent".into(),
            label: "Silent".into(),
            program: "sh".into(),
            args: vec![
                "-c".into(),
                format!("echo $$ > {}; exec sleep 30", pid_file.display()),
            ],
            timeout_secs: 30,
            confirm: false,
            group: None,
        }];

        let reader =
            spawn_allowlisted_stream_with_heartbeat(&actions, "silent", Duration::from_millis(50))
                .unwrap();

        // Wait until the child has written its PID.
        let mut pid = None;
        for _ in 0..40 {
            if let Ok(raw) = std::fs::read_to_string(&pid_file)
                && let Ok(p) = raw.trim().parse::<i32>()
            {
                pid = Some(p);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let pid = pid.expect("child should write its PID");
        let _ = std::fs::remove_file(&pid_file);

        // Simulate client disconnect by dropping the SSE reader.
        drop(reader);

        // Heartbeat write fails within ~50ms and kills the child well before the 30s timeout.
        let mut exited = false;
        for _ in 0..40 {
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive {
                exited = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            exited,
            "silent child (pid {pid}) should be killed after disconnect"
        );
    }

    /// Starts `sh` that forks a background `sleep` descendant and records its PID.
    #[cfg(unix)]
    fn bg_action(tag: &str, timeout_secs: u64) -> (Vec<ActionConfig>, std::path::PathBuf) {
        let pid_file =
            std::env::temp_dir().join(format!("koudai-test-{tag}-{}.pid", std::process::id()));
        let _ = std::fs::remove_file(&pid_file);
        let actions = vec![ActionConfig {
            id: "bg".into(),
            label: "Bg".into(),
            program: "sh".into(),
            args: vec![
                "-c".into(),
                format!("sleep 30 & echo $! > {}; wait", pid_file.display()),
            ],
            timeout_secs,
            confirm: false,
            group: None,
        }];
        (actions, pid_file)
    }

    #[cfg(unix)]
    async fn read_pid(pid_file: &std::path::Path) -> i32 {
        for _ in 0..80 {
            if let Ok(raw) = std::fs::read_to_string(pid_file)
                && let Ok(p) = raw.trim().parse::<i32>()
            {
                let _ = std::fs::remove_file(pid_file);
                return p;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("descendant should write its PID");
    }

    #[cfg(unix)]
    async fn assert_dies(pid: i32) {
        for _ in 0..80 {
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
        panic!("background descendant {pid} outlived its action");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stream_disconnect_kills_background_descendant() {
        let (actions, pid_file) = bg_action("disc", 30);
        let reader =
            spawn_allowlisted_stream_with_heartbeat(&actions, "bg", Duration::from_millis(50))
                .unwrap();
        let pid = read_pid(&pid_file).await;
        drop(reader);
        assert_dies(pid).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stream_timeout_kills_background_descendant() {
        let (actions, pid_file) = bg_action("tmo", 1);
        let mut reader = spawn_allowlisted_stream(&actions, "bg").unwrap();
        let pid = read_pid(&pid_file).await;
        let mut body = String::new();
        reader.read_to_string(&mut body).await.unwrap();
        assert!(body.contains("\"timed_out\":true"), "{body}");
        assert_dies(pid).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_allowlisted_timeout_kills_background_descendant() {
        let (actions, pid_file) = bg_action("run", 1);
        let res = run_allowlisted(&actions, "bg").await.unwrap();
        assert!(res.timed_out);
        assert_dies(read_pid(&pid_file).await).await;
    }
}
