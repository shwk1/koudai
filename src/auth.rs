use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use std::collections::HashMap;
use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

const COOKIE_NAME: &str = "pd_session";
const MAX_PAIR_FAILURES: u32 = 5;
const LOCKOUT_SECS: u64 = 60;
/// Bound on peers tracked at once, so a spray of source addresses cannot grow memory.
const MAX_TRACKED_PEERS: usize = 1024;
/// Lifetime of a code minted from a paired session (`koudai pair`, `+ Device`).
pub const PAIR_CODE_TTL: Duration = Duration::from_secs(120);
/// Lifetime of the startup code: longer, to scan the QR, but never immortal, because it is
/// printed to the journal and an already-paired user never redeems it.
const INITIAL_PAIR_CODE_TTL: Duration = Duration::from_secs(300);

pub struct AuthState {
    session_token: String,
    pair_code: Mutex<Option<PairTicket>>,
    /// Failed pairing attempts per peer IP: a stranger on the network locks out only itself,
    /// not the owner (one global counter let anyone block pairing with 5 bad guesses a minute).
    failures: Mutex<HashMap<PeerKey, FailureTracker>>,
}

/// Who a failed pairing attempt is charged to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PeerKey {
    Ip(IpAddr),
    /// Tailscale login behind a local reverse proxy (`tailscale serve`).
    TsUser(String),
}

impl From<IpAddr> for PeerKey {
    fn from(ip: IpAddr) -> Self {
        PeerKey::Ip(ip)
    }
}

/// Header `tailscale serve` adds to tailnet traffic; it strips any client-supplied copy.
const TS_LOGIN_HEADER: &str = "tailscale-user-login";
const MAX_TS_LOGIN_LEN: usize = 256;

/// Key for the pairing lockout. Behind `tailscale serve` every client reaches us from
/// 127.0.0.1, so one stranger's 5 bad guesses would lock out everyone: when the peer is
/// loopback and a Tailscale login is present, charge that login instead. The header is
/// only trusted from loopback; from any other address it is ignored, so a LAN client
/// cannot pick its own bucket. (Tagged nodes carry no login and share the loopback bucket.)
pub fn peer_key(peer: IpAddr, headers: &HeaderMap) -> PeerKey {
    if peer.is_loopback()
        && let Some(login) = headers
            .get(TS_LOGIN_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|l| !l.is_empty() && l.len() <= MAX_TS_LOGIN_LEN)
    {
        return PeerKey::TsUser(login.to_ascii_lowercase());
    }
    PeerKey::Ip(peer)
}

/// True when a local reverse proxy (`tailscale serve`) says the client used HTTPS. Like
/// `peer_key`, the header is only trusted from loopback: a LAN client sending
/// `X-Forwarded-Proto: https` over plain HTTP must not get a `Secure` cookie the browser
/// would then refuse to store, nor `https://` pairing URLs.
pub fn is_proxied_https(peer: IpAddr, headers: &HeaderMap) -> bool {
    peer.is_loopback()
        && headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
}

struct PairTicket {
    code: String,
    expires_at: Option<Instant>,
}

struct FailureTracker {
    count: u32,
    last_failure: Instant,
    locked_until: Option<Instant>,
}

impl FailureTracker {
    /// A lockout that ran out, or failures that stopped a whole lockout period ago.
    fn is_stale(&self, now: Instant) -> bool {
        match self.locked_until {
            Some(until) => now >= until,
            None => now.duration_since(self.last_failure) >= Duration::from_secs(LOCKOUT_SECS),
        }
    }
}

impl AuthState {
    pub fn load_or_init(state_dir: &Path, ephemeral: bool, rotate: bool) -> Result<Self, String> {
        let session_token = if ephemeral {
            random_hex(32)?
        } else {
            let token_path = state_dir.join("session.token");
            if !rotate && token_path.exists() {
                let raw = fs::read_to_string(&token_path)
                    .map_err(|e| format!("failed to read {}: {e}", token_path.display()))?;
                let trimmed = raw.trim().to_string();
                if trimmed.len() >= 32 {
                    trimmed
                } else {
                    create_persisted_token(&token_path)?
                }
            } else {
                create_persisted_token(&token_path)?
            }
        };

        let pair_code = random_pair_code()?;
        Ok(Self {
            session_token,
            pair_code: Mutex::new(Some(PairTicket {
                code: pair_code,
                expires_at: Some(Instant::now() + INITIAL_PAIR_CODE_TTL),
            })),
            failures: Mutex::new(HashMap::new()),
        })
    }

    #[cfg(test)]
    pub fn for_test(session_token: &str, pair_code: &str) -> Self {
        Self {
            session_token: session_token.to_string(),
            pair_code: Mutex::new(Some(PairTicket {
                code: pair_code.to_string(),
                expires_at: None,
            })),
            failures: Mutex::new(HashMap::new()),
        }
    }

    pub fn current_pair_code(&self) -> Option<String> {
        let guard = self.pair_code.lock().ok()?;
        guard.as_ref().and_then(|t| {
            if let Some(exp) = t.expires_at
                && Instant::now() > exp
            {
                return None;
            }
            Some(t.code.clone())
        })
    }

    /// Mint a new short-lived (120s) pairing code for pairing another device/PWA
    /// from an already-authenticated session.
    pub fn mint_pair_code(&self) -> Result<String, String> {
        let code = random_pair_code()?;
        let mut guard = self
            .pair_code
            .lock()
            .map_err(|_| "auth mutex poisoned".to_string())?;
        *guard = Some(PairTicket {
            code: code.clone(),
            expires_at: Some(Instant::now() + PAIR_CODE_TTL),
        });
        Ok(code)
    }

    /// Constant-time check against session cookie or Authorization: Bearer token.
    pub fn is_authenticated(&self, headers: &HeaderMap) -> bool {
        if let Some(auth_val) = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            && let Some(token) = auth_val.strip_prefix("Bearer ")
            && ct_str_eq(token.trim(), &self.session_token)
        {
            return true;
        }
        if let Some(cookie_hdr) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
            for part in cookie_hdr.split(';') {
                let kv = part.trim();
                if let Some((k, v)) = kv.split_once('=')
                    && k.trim() == COOKIE_NAME
                    && ct_str_eq(v.trim(), &self.session_token)
                {
                    return true;
                }
            }
        }
        false
    }

    /// Attempt to redeem the one-time pairing code, rate limited per peer IP.
    pub fn redeem_pair_code(
        &self,
        candidate: &str,
        peer: impl Into<PeerKey>,
    ) -> Result<(), StatusCode> {
        let peer = peer.into();
        let normalized = candidate.trim().to_ascii_uppercase();
        if normalized.is_empty() {
            return Err(StatusCode::BAD_REQUEST);
        }

        {
            let now = Instant::now();
            let mut failures = self
                .failures
                .lock()
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            if let Some(f) = failures.get(&peer) {
                if !f.is_stale(now) && f.locked_until.is_some() {
                    return Err(StatusCode::TOO_MANY_REQUESTS);
                }
                if f.is_stale(now) {
                    failures.remove(&peer);
                }
            }
            if !failures.contains_key(&peer) && failures.len() >= MAX_TRACKED_PEERS {
                failures.retain(|_, f| !f.is_stale(now));
                // Still full: refuse new peers before checking the code. Evicting a live entry
                // instead would hand a source-address spray unlimited guesses.
                if failures.len() >= MAX_TRACKED_PEERS {
                    return Err(StatusCode::TOO_MANY_REQUESTS);
                }
            }
        }

        let mut ticket_guard = self
            .pair_code
            .lock()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

        let matched = match ticket_guard.as_ref() {
            Some(ticket) => {
                if let Some(exp) = ticket.expires_at
                    && Instant::now() > exp
                {
                    false
                } else {
                    ct_str_eq(&normalized, &ticket.code)
                }
            }
            None => false,
        };

        if matched {
            *ticket_guard = None;
            drop(ticket_guard);
            if let Ok(mut failures) = self.failures.lock() {
                failures.remove(&peer);
            }
            return Ok(());
        }

        drop(ticket_guard);
        if let Ok(mut failures) = self.failures.lock() {
            let now = Instant::now();
            let f = failures.entry(peer).or_insert(FailureTracker {
                count: 0,
                last_failure: now,
                locked_until: None,
            });
            f.count = f.count.saturating_add(1);
            f.last_failure = now;
            if f.count >= MAX_PAIR_FAILURES {
                f.locked_until = Some(now + Duration::from_secs(LOCKOUT_SECS));
            }
        }
        Err(StatusCode::UNAUTHORIZED)
    }

    pub fn build_session_cookie(
        &self,
        peer: IpAddr,
        headers: &HeaderMap,
    ) -> Result<HeaderValue, StatusCode> {
        let secure_attr = if is_proxied_https(peer, headers) {
            "; Secure"
        } else {
            ""
        };
        let val = format!(
            "{COOKIE_NAME}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age=2592000{secure_attr}",
            self.session_token
        );
        HeaderValue::from_str(&val).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    }

    pub fn clear_session_cookie() -> HeaderValue {
        HeaderValue::from_static("pd_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")
    }
}

/// Guard against cross-site request forgery on mutating endpoints.
pub fn verify_same_origin(headers: &HeaderMap) -> Result<(), StatusCode> {
    if let Some(sec_site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && sec_site.eq_ignore_ascii_case("cross-site")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let origin_host = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            .unwrap_or(origin)
            .split('/')
            .next()
            .unwrap_or("");
        let req_host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if origin_host.is_empty() || !origin_host.eq_ignore_ascii_case(req_host) {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(())
}

fn ct_str_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    bool::from(ab.ct_eq(bb))
}

fn create_persisted_token(path: &Path) -> Result<String, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create state dir {}: {e}", parent.display()))?;
    }
    let token = random_hex(32)?;
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("failed to create {}: {e}", path.display()))?;
        f.write_all(token.as_bytes())
            .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, &token).map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    }
    Ok(token)
}

fn random_hex(num_bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; num_bytes];
    getrandom::getrandom(&mut buf).map_err(|e| format!("CSPRNG failed: {e}"))?;
    let mut out = String::with_capacity(num_bytes * 2);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

fn random_pair_code() -> Result<String, String> {
    // Unambiguous uppercase alphabet (no O/0/I/1) formatted as XXXX-XXXX (32^8 = 2^40 codes + per-peer 5-try lockout)
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut raw = [0u8; 8];
    getrandom::getrandom(&mut raw).map_err(|e| format!("CSPRNG failed: {e}"))?;
    let mut code = String::with_capacity(9);
    for (i, b) in raw.iter().enumerate() {
        if i == 4 {
            code.push('-');
        }
        code.push(ALPHABET[(*b as usize) % ALPHABET.len()] as char);
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 10));

    #[test]
    fn forwarded_proto_is_trusted_only_from_loopback() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-proto", HeaderValue::from_static("HTTPS"));
        let lo = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        assert!(is_proxied_https(lo, &h));
        assert!(!is_proxied_https(PEER, &h));
        let auth = AuthState::for_test("tok123", "ABCD-2345");
        let secure = |p| auth.build_session_cookie(p, &h).unwrap();
        assert!(secure(lo).to_str().unwrap().ends_with("; Secure"));
        assert!(!secure(PEER).to_str().unwrap().contains("Secure"));
        assert!(!is_proxied_https(lo, &HeaderMap::new()));
    }

    #[test]
    fn pairing_is_single_use_and_rate_limited() {
        let auth = AuthState::for_test("tok123", "ABCD-2345");
        assert_eq!(
            auth.redeem_pair_code("wrong", PEER),
            Err(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(auth.redeem_pair_code("abcd-2345", PEER), Ok(()));
        // Second attempt with same code fails (single-use)
        assert_eq!(
            auth.redeem_pair_code("ABCD-2345", PEER),
            Err(StatusCode::UNAUTHORIZED)
        );
    }

    #[test]
    fn lockout_triggers_after_five_failures() {
        let auth = AuthState::for_test("tok123", "ABCD-2345");
        for _ in 0..5 {
            assert_eq!(
                auth.redeem_pair_code("BAD1-BAD2", PEER),
                Err(StatusCode::UNAUTHORIZED)
            );
        }
        assert_eq!(
            auth.redeem_pair_code("ABCD-2345", PEER),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
    }

    #[test]
    fn lockout_is_per_peer_so_a_stranger_cannot_block_the_owner() {
        let auth = AuthState::for_test("tok123", "ABCD-2345");
        let stranger = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 66));
        for _ in 0..5 {
            assert_eq!(
                auth.redeem_pair_code("BAD1-BAD2", stranger),
                Err(StatusCode::UNAUTHORIZED)
            );
        }
        assert_eq!(
            auth.redeem_pair_code("ABCD-2345", stranger),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        assert_eq!(auth.redeem_pair_code("ABCD-2345", PEER), Ok(()));
    }

    #[test]
    fn full_peer_table_refuses_new_peers_but_keeps_tracked_ones() {
        let auth = AuthState::for_test("tok123", "ABCD-2345");
        for i in 0..MAX_TRACKED_PEERS as u32 {
            let ip = IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000 + i));
            assert_eq!(
                auth.redeem_pair_code("BAD1-BAD2", ip),
                Err(StatusCode::UNAUTHORIZED)
            );
        }
        // A new address gets no guess at all, not even with the right code.
        assert_eq!(
            auth.redeem_pair_code("ABCD-2345", PEER),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        // An already tracked, not locked peer can still pair.
        let tracked = IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000));
        assert_eq!(auth.redeem_pair_code("ABCD-2345", tracked), Ok(()));
    }

    fn hdrs(login: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(l) = login {
            h.insert("tailscale-user-login", HeaderValue::from_str(l).unwrap());
        }
        h
    }

    #[test]
    fn peer_key_trusts_the_tailscale_login_only_from_loopback() {
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let lan: IpAddr = "192.0.2.7".parse().unwrap();
        assert_eq!(
            peer_key(lo, &hdrs(Some(" Alice@Example.com "))),
            PeerKey::TsUser("alice@example.com".into())
        );
        assert_eq!(peer_key(lo, &hdrs(None)), PeerKey::Ip(lo));
        assert_eq!(peer_key(lo, &hdrs(Some(""))), PeerKey::Ip(lo));
        assert_eq!(peer_key(lo, &hdrs(Some(&"a".repeat(257)))), PeerKey::Ip(lo));
        // A LAN client cannot choose its own bucket by sending the header.
        assert_eq!(peer_key(lan, &hdrs(Some("alice"))), PeerKey::Ip(lan));
    }

    #[test]
    fn behind_a_loopback_proxy_one_tailscale_user_cannot_lock_out_another() {
        let auth = AuthState::for_test("tok123", "ABCD-2345");
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let mallory = peer_key(lo, &hdrs(Some("mallory@example.com")));
        let alice = peer_key(lo, &hdrs(Some("alice@example.com")));
        for _ in 0..5 {
            assert_eq!(
                auth.redeem_pair_code("BAD1-BAD2", mallory.clone()),
                Err(StatusCode::UNAUTHORIZED)
            );
        }
        assert_eq!(
            auth.redeem_pair_code("ABCD-2345", mallory),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        assert_eq!(auth.redeem_pair_code("ABCD-2345", alice), Ok(()));
    }

    #[test]
    fn stale_failures_are_forgotten() {
        let now = Instant::now();
        let old = now - Duration::from_secs(LOCKOUT_SECS);
        let quiet = FailureTracker {
            count: 4,
            last_failure: old,
            locked_until: None,
        };
        assert!(quiet.is_stale(now));
        let recent = FailureTracker {
            count: 4,
            last_failure: now,
            locked_until: None,
        };
        assert!(!recent.is_stale(now));
        let expired = FailureTracker {
            count: 5,
            last_failure: old,
            locked_until: Some(now),
        };
        assert!(expired.is_stale(now));
        let locked = FailureTracker {
            count: 5,
            last_failure: now,
            locked_until: Some(now + Duration::from_secs(1)),
        };
        assert!(!locked.is_stale(now));
    }

    #[test]
    fn same_origin_blocks_cross_site_and_mismatch() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("192.168.1.10:9876"));
        h.insert(header::ORIGIN, HeaderValue::from_static("http://evil.tld"));
        assert_eq!(verify_same_origin(&h), Err(StatusCode::FORBIDDEN));

        let mut ok = HeaderMap::new();
        ok.insert(header::HOST, HeaderValue::from_static("192.168.1.10:9876"));
        ok.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://192.168.1.10:9876"),
        );
        assert_eq!(verify_same_origin(&ok), Ok(()));
    }

    #[test]
    fn load_or_init_persists_reuses_rotates_and_validates_codes() {
        let dir = std::env::temp_dir().join(format!("koudai-auth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let a1 = AuthState::load_or_init(&dir, false, false).unwrap();
        let tok1 = a1.session_token.clone();
        // The startup code expires: it lands in the journal and a paired user never redeems it.
        let exp = a1.pair_code.lock().unwrap().as_ref().unwrap().expires_at;
        let exp = exp.expect("initial pair code must expire");
        assert!(exp > Instant::now() && exp <= Instant::now() + INITIAL_PAIR_CODE_TTL);
        assert!(tok1.len() >= 32, "token too short: {tok1}");

        // Reuses persisted token when rotate=false
        let a2 = AuthState::load_or_init(&dir, false, false).unwrap();
        assert_eq!(a2.session_token, tok1);

        // Rotates token when rotate=true
        let a3 = AuthState::load_or_init(&dir, false, true).unwrap();
        assert_ne!(a3.session_token, tok1);
        assert!(a3.session_token.len() >= 32);

        // Replaces corrupted short token file (< 32 chars)
        std::fs::write(dir.join("session.token"), "short").unwrap();
        let a4 = AuthState::load_or_init(&dir, false, false).unwrap();
        assert_ne!(a4.session_token, "short");
        assert!(a4.session_token.len() >= 32);

        // Minting & current_pair_code format (XXXX-XXXX)
        let c1 = a4.current_pair_code().unwrap();
        assert_eq!(c1.len(), 9);
        assert_eq!(c1.as_bytes()[4], b'-');
        // Calling current_pair_code again before expiry returns the same code
        assert_eq!(a4.current_pair_code().unwrap(), c1);

        let c2 = a4.mint_pair_code().unwrap();
        assert_eq!(c2.len(), 9);
        assert_eq!(c2.as_bytes()[4], b'-');
        assert_ne!(c1, c2);
        assert_eq!(a4.redeem_pair_code(&c2, PEER), Ok(()));

        // Expired code is rejected and current_pair_code mints a fresh one
        {
            let mut g = a4.pair_code.lock().unwrap();
            *g = Some(PairTicket {
                code: "EXPD-1234".to_string(),
                expires_at: Some(Instant::now() - Duration::from_secs(1)),
            });
        }
        assert_eq!(
            a4.redeem_pair_code("EXPD-1234", PEER),
            Err(StatusCode::UNAUTHORIZED)
        );
        assert!(a4.current_pair_code().is_none());

        // Alphabet distribution check (kills `%` -> `/` in random_pair_code)
        let mut seen = std::collections::HashSet::new();
        for _ in 0..24 {
            let code = random_pair_code().unwrap();
            for ch in code.chars().filter(|&c| c != '-') {
                seen.insert(ch);
            }
        }
        assert!(seen.len() > 10, "pair code alphabet too narrow: {seen:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn four_failures_do_not_lock_out() {
        let auth = AuthState::for_test("tok123", "ABCD-2345");
        for _ in 0..4 {
            assert_eq!(
                auth.redeem_pair_code("BAD1-BAD2", PEER),
                Err(StatusCode::UNAUTHORIZED)
            );
        }
        assert_eq!(auth.redeem_pair_code("ABCD-2345", PEER), Ok(()));
    }
}
