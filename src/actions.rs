use crate::config::ActionConfig;
use serde::Serialize;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::Command;

const MAX_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Debug, Serialize)]
pub struct ActionSummary {
    pub id: String,
    pub label: String,
    pub confirm: bool,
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

    let child = match cmd.spawn() {
        Ok(c) => c,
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

    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => {
            let mut combined = String::new();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stdout.is_empty() {
                combined.push_str(&stdout);
            }
            if !stderr.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&stderr);
            }
            if combined.len() > MAX_OUTPUT_BYTES {
                let mut idx = MAX_OUTPUT_BYTES;
                while idx > 0 && !combined.is_char_boundary(idx) {
                    idx -= 1;
                }
                combined.truncate(idx);
                combined.push_str("\n...[truncated]");
            }
            Some(ActionRunResult {
                id: action.id.clone(),
                ok: out.status.success(),
                exit_code: out.status.code(),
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
        Err(_) => Some(ActionRunResult {
            id: action.id.clone(),
            ok: false,
            exit_code: None,
            timed_out: true,
            duration_ms: start.elapsed().as_millis() as u64,
            output: format!("timed out after {}s", timeout.as_secs()),
        }),
    }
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
        }];
        assert!(run_allowlisted(&actions, "rm-rf").await.is_none());
        let res = run_allowlisted(&actions, "echo-ok").await.unwrap();
        assert!(res.ok);
        assert_eq!(res.output.trim(), "hello");
    }
}
