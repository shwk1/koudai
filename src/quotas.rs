//! `GET /api/quotas`: opt-in usage/quota readouts for agy, DeepSeek and Claude Code.
//!
//! Security: no shell, secrets only on curl's stdin (never argv), and clients only ever see
//! fixed error strings (no stderr, no paths).

use crate::config::{QuotasConfig, home_dir};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::future::Future;
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::RwLock;

const MIN_TTL_SECS: u64 = 15;
const MIN_REFRESH_GAP: Duration = Duration::from_secs(10);
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(5);
const DEEPSEEK_URL: &str = "https://api.deepseek.com/user/balance";
const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

type Fail = &'static str;

struct Entry {
    at: Instant,
    report: Value,
}

/// In-memory TTL cache. `?refresh=1` skips the TTL but never more than once per 10 s.
#[derive(Default)]
pub struct QuotasCache(RwLock<Option<Entry>>);

impl QuotasCache {
    pub async fn get(&self, cfg: &QuotasConfig, refresh: bool) -> Value {
        let ttl = Duration::from_secs(cfg.cache_ttl_secs.max(MIN_TTL_SECS));
        let limit = if refresh { MIN_REFRESH_GAP } else { ttl };
        let hit = |e: &Option<Entry>| {
            e.as_ref()
                .and_then(|e| (e.at.elapsed() < limit).then(|| e.report.clone()))
        };
        if let Some(v) = hit(&*self.0.read().await) {
            return v;
        }
        // The write lock doubles as a single-flight gate: later callers re-check after it.
        let mut slot = self.0.write().await;
        if let Some(v) = hit(&slot) {
            return v;
        }
        let report = fetch_all(cfg).await;
        *slot = Some(Entry {
            at: Instant::now(),
            report: report.clone(),
        });
        report
    }
}

async fn fetch_all(cfg: &QuotasConfig) -> Value {
    let (agy, ds, cc, cp) = tokio::join!(
        provider(cfg.agy, agy()),
        provider(cfg.deepseek, deepseek()),
        provider(cfg.claude_code, claude_code()),
        provider(cfg.claude_plan, claude_plan()),
    );
    let mut m = Map::new();
    m.insert("fetched_at".into(), json!(unix_now()));
    for (name, v) in [
        ("agy", agy),
        ("deepseek", ds),
        ("claude_code", cc),
        ("claude_plan", cp),
    ] {
        if let Some(v) = v {
            m.insert(name.into(), v);
        }
    }
    Value::Object(m)
}

/// `None` = provider disabled (omitted from the report).
async fn provider(on: bool, f: impl Future<Output = Result<Value, Fail>>) -> Option<Value> {
    if !on {
        return None;
    }
    let res = match tokio::time::timeout(PROVIDER_TIMEOUT, f).await {
        Ok(r) => r,
        Err(_) => Err("timed out"),
    };
    Some(match res {
        Ok(data) => json!({"ok": true, "data": data}),
        Err(e) => json!({"ok": false, "error": e}),
    })
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Run a command without a shell; stderr is discarded so it can never reach a client.
async fn run(mut cmd: Command, stdin: Option<String>) -> Result<Vec<u8>, Fail> {
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|_| "command unavailable")?;
    if let (Some(data), Some(mut si)) = (stdin, child.stdin.take()) {
        si.write_all(data.as_bytes())
            .await
            .map_err(|_| "command failed")?;
    } // stdin closed here
    let out = child
        .wait_with_output()
        .await
        .map_err(|_| "command failed")?;
    out.status
        .success()
        .then_some(out.stdout)
        .ok_or("command failed")
}

// ---------- agy ----------

#[derive(Deserialize)]
struct AgyOut {
    command: AgyCommand,
}
#[derive(Deserialize)]
struct AgyCommand {
    data: AgyData,
}
#[derive(Deserialize)]
struct AgyData {
    #[serde(default)]
    groups: Vec<AgyGroup>,
}
#[derive(Deserialize, Serialize)]
struct AgyGroup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default)]
    buckets: Vec<AgyBucket>,
}
#[derive(Deserialize, Serialize)]
struct AgyBucket {
    id: Option<String>,
    name: Option<String>,
    window: Option<Value>,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
}

fn parse_agy(raw: &[u8]) -> Result<Value, Fail> {
    let out: AgyOut = serde_json::from_slice(raw).map_err(|_| "unexpected response")?;
    serde_json::to_value(out.command.data.groups).map_err(|_| "unexpected response")
}

async fn agy() -> Result<Value, Fail> {
    let mut cmd = Command::new("agy");
    cmd.args(["usage", "--json"]);
    parse_agy(&run(cmd, None).await?)
}

// ---------- DeepSeek ----------

#[derive(Deserialize)]
struct DsOut {
    is_available: bool,
    #[serde(default)]
    balance_infos: Vec<DsBalance>,
}
#[derive(Deserialize, Serialize)]
struct DsBalance {
    currency: String,
    total_balance: String,
    granted_balance: String,
    topped_up_balance: String,
}

fn parse_deepseek(raw: &[u8]) -> Result<Value, Fail> {
    let o: DsOut = serde_json::from_slice(raw).map_err(|_| "unexpected response")?;
    Ok(json!({"is_available": o.is_available, "balances": o.balance_infos}))
}

/// Split out of `deepseek()` so tests need not mutate the process environment.
fn deepseek_key(var: Result<String, std::env::VarError>) -> Result<String, Fail> {
    let key = var.map_err(|_| "DEEPSEEK_API_KEY not set")?;
    // The key lands inside a quoted curl-config value: refuse anything that could break out.
    if key.is_empty() || key.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
        return Err("DEEPSEEK_API_KEY invalid");
    }
    Ok(key)
}

async fn deepseek() -> Result<Value, Fail> {
    let key = deepseek_key(std::env::var("DEEPSEEK_API_KEY"))?;
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "--max-time", "5", "-K", "-"]);
    let cfg = format!("header = \"Authorization: Bearer {key}\"\nurl = \"{DEEPSEEK_URL}\"\n");
    parse_deepseek(&run(cmd, Some(cfg)).await?)
}

// ---------- Claude Code ----------

#[derive(Default, Serialize, PartialEq, Debug)]
struct Totals {
    messages: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_input_tokens: u64,
    cache_creation_input_tokens: u64,
}

#[derive(Default, Serialize, Debug)]
struct ClaudeUsage {
    #[serde(rename = "5h")]
    h5: Totals,
    #[serde(rename = "24h")]
    h24: Totals,
}

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<String>,
    message: Option<Msg>,
}
#[derive(Deserialize)]
struct Msg {
    usage: Option<Usage>,
}
#[derive(Deserialize)]
struct Usage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
}

impl Totals {
    fn add(&mut self, u: &Usage) {
        self.messages += 1;
        self.input_tokens += u.input_tokens;
        self.output_tokens += u.output_tokens;
        self.cache_read_input_tokens += u.cache_read_input_tokens;
        self.cache_creation_input_tokens += u.cache_creation_input_tokens;
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)` → unix seconds.
fn parse_iso(s: &str) -> Option<u64> {
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    if s.len() < 20 || s.as_bytes()[10] != b'T' {
        return None;
    }
    let days = days_from_civil(num(0..4)?, num(5..7)?, num(8..10)?);
    let mut secs = days * 86_400 + num(11..13)? * 3600 + num(14..16)? * 60 + num(17..19)?;
    let tz = s[19..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    match tz.as_bytes().first()? {
        b'Z' => {}
        sign @ (b'+' | b'-') => {
            let off =
                tz.get(1..3)?.parse::<i64>().ok()? * 3600 + tz.get(4..6)?.parse::<i64>().ok()? * 60;
            secs -= if *sign == b'+' { off } else { -off };
        }
        _ => return None,
    }
    u64::try_from(secs).ok()
}

fn add_line(acc: &mut ClaudeUsage, line: &str, now: u64) {
    if !line.contains("\"assistant\"") {
        return; // cheap pre-filter: most lines are not assistant turns
    }
    let Ok(l) = serde_json::from_str::<Line>(line) else {
        return;
    };
    let (true, Some(ts), Some(Msg { usage: Some(u) })) = (
        l.kind == "assistant",
        l.timestamp.as_deref().and_then(parse_iso),
        l.message,
    ) else {
        return;
    };
    let age = now.saturating_sub(ts);
    if ts > now || age > 24 * 3600 {
        return;
    }
    acc.h24.add(&u);
    if age <= 5 * 3600 {
        acc.h5.add(&u);
    }
}

fn scan_claude(root: &std::path::Path, now: u64) -> ClaudeUsage {
    use std::io::{BufRead, BufReader};
    let mut acc = ClaudeUsage::default();
    let cutoff = UNIX_EPOCH + Duration::from_secs(now.saturating_sub(24 * 3600));
    let Ok(projects) = std::fs::read_dir(root) else {
        return acc;
    };
    for dir in projects.flatten() {
        let Ok(files) = std::fs::read_dir(dir.path()) else {
            continue;
        };
        for f in files.flatten() {
            let p = f.path();
            let recent = f
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= cutoff);
            if !recent || p.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            if let Ok(file) = std::fs::File::open(&p) {
                for line in BufReader::new(file).lines().map_while(Result::ok) {
                    add_line(&mut acc, &line, now);
                }
            }
        }
    }
    acc
}

async fn claude_code() -> Result<Value, Fail> {
    let root = home_dir().join(".claude/projects");
    let usage = tokio::task::spawn_blocking(move || scan_claude(&root, unix_now()))
        .await
        .map_err(|_| "scan failed")?;
    serde_json::to_value(usage).map_err(|_| "scan failed")
}

// ---------- Claude plan (OAuth usage) ----------

/// Token from the contents of `~/.claude/.credentials.json`. Pure: never refreshes or writes.
fn claude_token(raw: &str, now_ms: u64) -> Result<String, Fail> {
    let v: Value = serde_json::from_str(raw).map_err(|_| "Claude login not found")?;
    let oauth = v.get("claudeAiOauth").ok_or("Claude login not found")?;
    let tok = oauth
        .get("accessToken")
        .and_then(Value::as_str)
        .ok_or("Claude login not found")?;
    if oauth
        .get("expiresAt")
        .and_then(Value::as_u64)
        .is_some_and(|e| e <= now_ms)
    {
        return Err("Claude session expired, open Claude Code");
    }
    // Same rule as `deepseek_key`: the token lands inside a quoted curl-config value.
    if tok.is_empty() || tok.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
        return Err("Claude token invalid");
    }
    Ok(tok.to_string())
}

fn parse_claude_plan(raw: &[u8]) -> Result<Value, Fail> {
    let v: Value = serde_json::from_slice(raw).map_err(|_| "unexpected response")?;
    let win = |k: &str| {
        let w = v.get(k)?;
        let used = w.get("utilization")?.as_f64()?;
        let reset = w.get("resets_at").and_then(Value::as_str);
        Some(json!({"used_pct": used, "resets_at": reset}))
    };
    let (five, seven) = (win("five_hour"), win("seven_day"));
    if five.is_none() && seven.is_none() {
        return Err("unexpected response");
    }
    Ok(json!({"five_hour": five, "seven_day": seven}))
}

async fn claude_plan() -> Result<Value, Fail> {
    let path = home_dir().join(".claude/.credentials.json");
    let raw = tokio::fs::read_to_string(path)
        .await
        .map_err(|_| "Claude login not found")?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    let token = claude_token(&raw, ms)?;
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "--max-time", "5", "-K", "-"]);
    let cfg = format!(
        "header = \"Authorization: Bearer {token}\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\nurl = \"{CLAUDE_USAGE_URL}\"\n"
    );
    parse_claude_plan(&run(cmd, Some(cfg)).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_parses_groups_and_buckets() {
        let raw = br#"{"command":{"data":{"groups":[{"name":"g","buckets":[
            {"id":"b1","name":"Pro","window":"5h","remaining_fraction":0.25,"reset_time":"2026-12-18T10:00:00Z"}]}]}}}"#;
        let v = parse_agy(raw).unwrap();
        assert_eq!(v[0]["buckets"][0]["remaining_fraction"], 0.25);
        assert_eq!(v[0]["buckets"][0]["id"], "b1");
        assert_eq!(parse_agy(b"nope"), Err("unexpected response"));
    }

    #[test]
    fn deepseek_parses_balance() {
        let raw =
            br#"{"is_available":true,"balance_infos":[{"currency":"USD","total_balance":"9.5",
            "granted_balance":"1.0","topped_up_balance":"8.5"}]}"#;
        let v = parse_deepseek(raw).unwrap();
        assert_eq!(v["is_available"], true);
        assert_eq!(v["balances"][0]["total_balance"], "9.5");
        assert!(parse_deepseek(br#"{"error":"x"}"#).is_err());
    }

    #[test]
    fn iso_timestamps_parse_with_zone_and_fraction() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso("2026-12-18T10:00:00.123Z"), Some(1_797_588_000));
        assert_eq!(parse_iso("2026-12-18T12:00:00+02:00"), Some(1_797_588_000));
        assert_eq!(parse_iso("garbage"), None);
    }

    #[test]
    fn claude_lines_aggregate_into_windows() {
        let now = parse_iso("2026-12-18T12:00:00Z").unwrap();
        let line = |ts: &str, kind: &str| {
            format!(
                r#"{{"type":"{kind}","timestamp":"{ts}","message":{{"usage":{{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":100,"cache_creation_input_tokens":1}}}}}}"#
            )
        };
        let mut acc = ClaudeUsage::default();
        add_line(&mut acc, &line("2026-12-18T11:00:00Z", "assistant"), now); // 5h + 24h
        add_line(&mut acc, &line("2026-12-18T02:00:00Z", "assistant"), now); // 24h only
        add_line(&mut acc, &line("2026-12-16T02:00:00Z", "assistant"), now); // too old
        add_line(&mut acc, &line("2026-12-18T11:00:00Z", "user"), now); // not assistant
        add_line(&mut acc, "not json \"assistant\"", now);
        assert_eq!(
            (
                acc.h5.messages,
                acc.h5.input_tokens,
                acc.h5.cache_read_input_tokens
            ),
            (1, 10, 100)
        );
        assert_eq!((acc.h24.messages, acc.h24.output_tokens), (2, 10));
    }

    /// Plant a cache entry of the given age; the `marker` key tells it apart from a fresh fetch.
    async fn seed(c: &QuotasCache, age_secs: u64) {
        let at = Instant::now()
            .checked_sub(Duration::from_secs(age_secs))
            .unwrap();
        *c.0.write().await = Some(Entry {
            at,
            report: json!({"marker": true}),
        });
    }

    fn cached(v: &Value) -> bool {
        v.get("marker").is_some()
    }

    #[tokio::test]
    async fn cache_honors_ttl_and_debounces_refresh() {
        let cfg = QuotasConfig::default(); // all providers off: fetch is instant and offline
        let c = QuotasCache::default();
        assert!(c.get(&cfg, false).await.get("fetched_at").is_some()); // cold: fetches

        seed(&c, 0).await;
        assert!(cached(&c.get(&cfg, false).await)); // within TTL
        assert!(cached(&c.get(&cfg, true).await)); // refresh debounced (< 10 s)

        seed(&c, 11).await;
        assert!(cached(&c.get(&cfg, false).await)); // still within the 90 s TTL
        assert!(!cached(&c.get(&cfg, true).await)); // refresh allowed after 10 s

        seed(&c, 91).await;
        assert!(!cached(&c.get(&cfg, false).await)); // TTL expired

        // cache_ttl_secs below the floor is clamped to MIN_TTL_SECS (15 s).
        let short = QuotasConfig {
            cache_ttl_secs: 1,
            ..QuotasConfig::default()
        };
        seed(&c, 14).await;
        assert!(cached(&c.get(&short, false).await));
        seed(&c, 16).await;
        assert!(!cached(&c.get(&short, false).await));
    }

    #[test]
    fn deepseek_key_rejects_missing_and_unsafe_values() {
        use std::env::VarError::NotPresent;
        assert_eq!(
            deepseek_key(Err(NotPresent)),
            Err("DEEPSEEK_API_KEY not set")
        );
        for bad in ["", "a\"b", "a\\b", "a\nb", "a\rb"] {
            assert_eq!(
                deepseek_key(Ok(bad.into())),
                Err("DEEPSEEK_API_KEY invalid"),
                "{bad:?}"
            );
        }
        assert_eq!(
            deepseek_key(Ok("sk-abc123".into())).as_deref(),
            Ok("sk-abc123")
        );
    }

    #[test]
    fn claude_token_validates_credentials_fixture() {
        let now = 1_000_000;
        let ok = |t: &str, exp: u64| {
            format!(
                r#"{{"claudeAiOauth":{{"accessToken":"{t}","refreshToken":"r","expiresAt":{exp}}},"x":1}}"#
            )
        };
        assert_eq!(claude_token("{}", now), Err("Claude login not found"));
        assert_eq!(claude_token("nope", now), Err("Claude login not found"));
        assert_eq!(
            claude_token(r#"{"claudeAiOauth":{}}"#, now),
            Err("Claude login not found")
        );
        assert_eq!(
            claude_token(&ok("tok", now), now),
            Err("Claude session expired, open Claude Code")
        );
        for bad in ["", "a\\\"b", "a\\\\b", "a\\nb"] {
            assert_eq!(
                claude_token(&ok(bad, now + 1), now),
                Err("Claude token invalid"),
                "{bad:?}"
            );
        }
        assert_eq!(
            claude_token(&ok("sk-ant-x", now + 1), now).as_deref(),
            Ok("sk-ant-x")
        );
    }

    #[test]
    fn claude_plan_parses_usage_fixture() {
        let full = br#"{"five_hour":{"utilization":14.0,"resets_at":"2026-12-18T15:40:00+00:00","x":null},
            "seven_day":{"utilization":64.0,"resets_at":"2026-12-19T22:00:00+00:00"},"seven_day_opus":null}"#;
        let v = parse_claude_plan(full).unwrap();
        assert_eq!(v["five_hour"]["used_pct"], 14.0);
        assert_eq!(v["seven_day"]["resets_at"], "2026-12-19T22:00:00+00:00");

        let one = br#"{"five_hour":null,"seven_day":{"utilization":3.5,"resets_at":null}}"#;
        let v = parse_claude_plan(one).unwrap();
        assert!(v["five_hour"].is_null());
        assert!(v["seven_day"]["resets_at"].is_null());

        let err = br#"{"type":"error","error":{"type":"authentication_error"}}"#;
        assert_eq!(parse_claude_plan(err), Err("unexpected response"));
        assert_eq!(parse_claude_plan(b"x"), Err("unexpected response"));
    }

    #[test]
    fn scan_claude_reads_only_recent_jsonl_fixtures() {
        let now = parse_iso("2026-12-18T12:00:00Z").unwrap();
        let line = |ts: &str, kind: &str| {
            format!(
                r#"{{"type":"{kind}","timestamp":"{ts}","message":{{"usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
            )
        };
        let root = std::env::temp_dir().join(format!("koudai-quotas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (p1, p2) = (root.join("proj-a"), root.join("proj-b"));
        std::fs::create_dir_all(&p1).unwrap();
        std::fs::create_dir_all(&p2).unwrap();
        let a = [
            line("2026-12-18T11:00:00Z", "assistant"), // 5h + 24h
            line("2026-12-18T02:00:00Z", "assistant"), // 24h only
            line("2026-12-10T02:00:00Z", "assistant"), // too old
            line("2026-12-18T11:00:00Z", "user"),      // not assistant
            r#"{broken "assistant""#.into(),           // malformed
        ];
        let recent = line("2026-12-18T10:00:00Z", "assistant");
        std::fs::write(p1.join("a.jsonl"), a.join("\n")).unwrap();
        std::fs::write(p2.join("b.jsonl"), &recent).unwrap(); // 5h + 24h
        // Wrong extension and a stray top-level file must be ignored.
        std::fs::write(p2.join("c.txt"), &recent).unwrap();
        std::fs::write(root.join("d.jsonl"), &recent).unwrap();

        let u = scan_claude(&root, now);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            (u.h5.messages, u.h5.input_tokens, u.h5.output_tokens),
            (2, 20, 10)
        );
        assert_eq!((u.h24.messages, u.h24.input_tokens), (3, 30));

        // A missing root yields empty totals rather than an error.
        assert_eq!(scan_claude(&root, now).h24, Totals::default());
    }
}
