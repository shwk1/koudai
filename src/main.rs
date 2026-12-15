use koudai::auth::AuthState;
use koudai::clipboard::ClipboardBridge;
use koudai::config::{self, Config};
use koudai::files::ensure_shared_dir;
use koudai::{AppState, build_router, spawn_actions_reload};
use qrcode::QrCode;
use qrcode::render::unicode;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

struct CliArgs {
    pair_only: bool,
    doctor: bool,
    admin: bool,
    config_path: PathBuf,
    bind: Option<String>,
    port: Option<u16>,
    ephemeral: bool,
    rotate_token: bool,
    init_config: bool,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = CliArgs {
        pair_only: false,
        doctor: false,
        admin: false,
        config_path: config::default_config_path(),
        bind: None,
        port: None,
        ephemeral: false,
        rotate_token: false,
        init_config: false,
    };

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "pair" => args.pair_only = true,
            "doctor" | "--doctor" => args.doctor = true,
            "admin" => args.admin = true,
            "-h" | "--help" => {
                print_help();
                process::exit(0);
            }
            "-V" | "--version" => {
                println!("koudai {} \"{}\"", env!("CARGO_PKG_VERSION"), CODENAME);
                process::exit(0);
            }
            "--config" => {
                let val = it.next().ok_or("--config requires a path")?;
                args.config_path = PathBuf::from(val);
            }
            "--bind" => {
                args.bind = Some(it.next().ok_or("--bind requires an IP")?);
            }
            "--port" => {
                let raw = it.next().ok_or("--port requires a number")?;
                let p: u16 = raw.parse().map_err(|_| format!("invalid port: {raw}"))?;
                args.port = Some(p);
            }
            "--ephemeral" => args.ephemeral = true,
            "--rotate-token" => args.rotate_token = true,
            "--init-config" => args.init_config = true,
            other => return Err(format!("unknown argument: {other} (try --help)")),
        }
    }
    Ok(args)
}

const CODENAME: &str = "Kaze";

fn print_help() {
    println!(
        "\
koudai {} \"{}\" — mobile ↔ Linux companion (PWA + files + clipboard + action deck)

USAGE:
  koudai [OPTIONS]
  koudai pair [OPTIONS]     Mint a fresh 120s pairing code & QR from the running server
  koudai doctor [OPTIONS]   Print local config, network URLs, and backend diagnostics
  koudai admin [OPTIONS]    Local web panel (127.0.0.1 only) to edit the Deck's buttons

OPTIONS:
  --config <PATH>   Path to config.toml (default: ~/.config/koudai/config.toml)
  --bind <IP>       Override bind IP (e.g. 127.0.0.1, 192.168.1.10, or Tailscale IP)
  --port <PORT>     Override port (default: 9876)
  --ephemeral       Keep session token only in RAM (re-pair on every restart)
  --rotate-token    Invalidate previously paired devices, write a new token, and exit
  --init-config     Write default config.toml (if missing) and exit
  -V, --version     Print version and exit
  -h, --help        Show this help",
        env!("CARGO_PKG_VERSION"),
        CODENAME
    );
}

#[tokio::main]
async fn main() {
    let cli = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(2);
        }
    };

    if cli.init_config {
        match config::init_config(&cli.config_path) {
            Ok(true) => {
                println!("wrote {}", cli.config_path.display());
                return;
            }
            Ok(false) => {
                println!(
                    "config already exists, left untouched: {}",
                    cli.config_path.display()
                );
                return;
            }
            Err(e) => {
                eprintln!("error: {e}");
                process::exit(1);
            }
        }
    }

    if cli.admin {
        run_admin(cli.config_path.clone()).await;
        return;
    }

    if cli.rotate_token {
        let state_dir = config::default_state_dir();
        match AuthState::load_or_init(&state_dir, false, true) {
            Ok(_) => {
                println!(
                    "rotated session token at {}",
                    state_dir.join("session.token").display()
                );
                if try_restart_user_service() {
                    println!("restarted koudai.service");
                } else {
                    println!(
                        "restart koudai to invalidate active sessions (e.g. systemctl --user restart koudai)"
                    );
                }
                return;
            }
            Err(e) => {
                eprintln!("error: {e}");
                process::exit(1);
            }
        }
    }

    let mut cfg = match config::load_or_create(&cli.config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(1);
        }
    };

    if let Some(b) = cli.bind {
        cfg.bind = b;
    }
    if let Some(p) = cli.port {
        cfg.port = p;
    }

    if cli.doctor {
        let shared = cfg.resolved_shared_dir();
        let writable = ensure_shared_dir(&shared)
            .and_then(|dir| {
                let probe = dir.join(".koudai-doctor-probe");
                std::fs::write(&probe, b"ok")
                    .and_then(|_| std::fs::remove_file(&probe))
                    .map_err(|e| e.to_string())
            })
            .is_ok();
        let clip = ClipboardBridge::new(true);
        println!(
            "koudai {} \"{}\" doctor",
            env!("CARGO_PKG_VERSION"),
            CODENAME
        );
        println!("config:     {}", cli.config_path.display());
        println!(
            "shared dir: {} ({})",
            shared.display(),
            if writable {
                "ok, writable"
            } else {
                "NOT writable"
            }
        );
        println!("bind:       {}:{}", cfg.bind, cfg.port);
        if let Some(lan) = detect_lan_ip() {
            println!("lan url:    http://{lan}:{}", cfg.port);
        }
        if let Some(ts) = detect_tailscale_ip() {
            println!("tailscale:  http://{ts}:{}", cfg.port);
        }
        println!("clipboard:  {}", clip.backend_name());
        let missing: Vec<&str> = cfg
            .actions
            .iter()
            .map(|a| a.program.as_str())
            .filter(|prog| !koudai::actions::program_exists(prog))
            .collect();
        if missing.is_empty() {
            println!("actions:    {} (all binaries found)", cfg.actions.len());
        } else {
            println!(
                "actions:    {} (missing in PATH: {})",
                cfg.actions.len(),
                missing.join(", ")
            );
        }
        if !writable {
            process::exit(1);
        }
        return;
    }

    if cli.pair_only {
        if let Err(e) = request_and_print_pair_qr(&cfg) {
            eprintln!("error: {e}");
            process::exit(1);
        }
        return;
    }

    let shared_dir = match ensure_shared_dir(&cfg.resolved_shared_dir()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(1);
        }
    };

    let state_dir = config::default_state_dir();
    let auth = match AuthState::load_or_init(&state_dir, cli.ephemeral, false) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(1);
        }
    };

    let bind_addr = match cfg.socket_addr() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(1);
        }
    };

    let shutdown = match Shutdown::install() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to install signal handlers: {e}");
            process::exit(1);
        }
    };

    let listener = match TcpListener::bind(bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("failed to bind {bind_addr}: {e}");
            process::exit(1);
        }
    };
    let local_addr = listener.local_addr().unwrap_or(bind_addr);

    let snapshot = koudai::running::RunningSnapshot::for_current_process(
        local_addr.ip().to_string(),
        local_addr.port(),
        shared_dir.display().to_string(),
        cfg.max_upload_mb,
    );
    if let Err(e) = koudai::running::write(&state_dir, &snapshot) {
        eprintln!("warning: could not write running.json: {e}");
    }

    let pair_code = auth.current_pair_code().unwrap_or_default();
    println!("koudai listening on http://{local_addr}");
    println!("config:     {}", cli.config_path.display());
    println!("shared dir: {}", shared_dir.display());
    print_qr_block(display_addr(local_addr, detect_lan_ip()), &pair_code);

    let state = Arc::new(AppState::new(
        cfg,
        shared_dir,
        auth,
        ClipboardBridge::new(true),
    ));

    spawn_actions_reload(
        state.clone(),
        cli.config_path.clone(),
        Duration::from_secs(2),
    );
    let app = build_router(state);
    let (fired_tx, fired_rx) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown.wait().await;
        let _ = fired_tx.send(());
    });
    // Graceful shutdown waits for in-flight requests; a stalled upload or a long stream
    // would otherwise hold `systemctl stop` until systemd's SIGKILL. After the grace period
    // we return from main, so the runtime drops the remaining handlers (and their temp-file guards).
    tokio::select! {
        res = async { server.await } => {
            if let Err(e) = res {
                eprintln!("server error: {e}");
                process::exit(1);
            }
        }
        _ = async {
            let _ = fired_rx.await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            eprintln!("grace period over, dropping remaining connections");
        }
    }
    koudai::running::remove(&state_dir);
}

/// `koudai admin`: serve the local editor until Ctrl-C. Never binds anything but loopback.
async fn run_admin(config_path: PathBuf) {
    if let Err(e) = config::load_or_create(&config_path) {
        eprintln!("error: {e}");
        process::exit(1);
    }
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: cannot bind 127.0.0.1: {e}");
            process::exit(1);
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let (app, token) = match koudai::admin::router(config_path.clone(), port) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(1);
        }
    };
    println!("koudai admin — editing {}", config_path.display());
    println!("Open this one-time URL in your browser (Ctrl-C to stop):\n");
    println!("  http://127.0.0.1:{port}/login?token={token}\n");
    println!("Changes apply to the running server within ~2 s (no restart).");
    let _ = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
}

const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

fn detect_lan_ip() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        ip @ IpAddr::V4(_) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

fn detect_tailscale_ip() -> Option<String> {
    let out = process::Command::new("tailscale")
        .args(["ip", "-4"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let ip = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    if ip.is_empty() { None } else { Some(ip) }
}

/// Ctrl-C / SIGTERM listener. `systemctl --user stop/restart` sends SIGTERM, which without a
/// handler kills the process before graceful shutdown (and the drop guards of in-flight
/// uploads) can run. tokio registers handlers lazily on first poll, so `install` must run
/// before the server prints "listening", or an early signal still hits the default action.
struct Shutdown {
    #[cfg(unix)]
    int: tokio::signal::unix::Signal,
    #[cfg(unix)]
    term: tokio::signal::unix::Signal,
}

impl Shutdown {
    #[cfg(unix)]
    fn install() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            int: signal(SignalKind::interrupt())?,
            term: signal(SignalKind::terminate())?,
        })
    }

    #[cfg(not(unix))]
    fn install() -> std::io::Result<Self> {
        Ok(Self {})
    }

    async fn wait(self) {
        #[cfg(unix)]
        {
            let Self { mut int, mut term } = self;
            tokio::select! {
                _ = int.recv() => {}
                _ = term.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        println!("\nshutting down koudai...");
    }
}

/// Address to show in pairing URLs: a wildcard bind is replaced by the LAN IP (or loopback).
/// `SocketAddr`'s `Display` brackets IPv6, which a hand-built `"{ip}:{port}"` would not.
fn display_addr(bound: SocketAddr, lan: Option<IpAddr>) -> SocketAddr {
    if bound.ip().is_unspecified() {
        SocketAddr::new(lan.unwrap_or(loopback_for(bound.ip())), bound.port())
    } else {
        bound
    }
}

/// Address `koudai pair` dials on this host when the server listens on a wildcard.
fn connect_addr(bound: SocketAddr) -> SocketAddr {
    if bound.ip().is_unspecified() {
        SocketAddr::new(loopback_for(bound.ip()), bound.port())
    } else {
        bound
    }
}

fn loopback_for(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        IpAddr::V6(_) => IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
    }
}

fn print_qr_block(display: SocketAddr, pair_code: &str) {
    let pair_url = format!("http://{display}/pair?code={pair_code}");
    let port = display.port();
    println!("pair code:  {pair_code}");
    println!("pair url:   {pair_url}");
    if let Some(ts_ip) = detect_tailscale_ip() {
        println!("tailscale:  http://{ts_ip}:{port}/pair?code={pair_code}");
    }
    if let Ok(qr) = QrCode::new(pair_url.as_bytes()) {
        let rendered = qr
            .render::<unicode::Dense1x2>()
            .dark_color(unicode::Dense1x2::Light)
            .light_color(unicode::Dense1x2::Dark)
            .quiet_zone(true)
            .build();
        println!("\n{rendered}");
    }
}

fn request_and_print_pair_qr(cfg: &Config) -> Result<(), String> {
    let token_path = config::default_state_dir().join("session.token");
    let token = std::fs::read_to_string(&token_path)
        .map_err(|e| {
            format!(
                "cannot read {} ({e}); is koudai running? (note: `koudai pair` is unavailable in --ephemeral mode; use + Device in the web UI)",
                token_path.display()
            )
        })?
        .trim()
        .to_string();

    let bound = cfg.socket_addr()?;
    let addr = connect_addr(bound);

    // Brief retry handles `systemctl --user restart koudai && koudai pair` before bind completes.
    let mut stream = {
        let mut last_err = None;
        let mut connected = None;
        for attempt in 0..5 {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                Ok(s) => {
                    connected = Some(s);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused && attempt < 4 => {
                    last_err = Some(e);
                    std::thread::sleep(Duration::from_millis(150));
                }
                Err(e) => {
                    last_err = Some(e);
                    break;
                }
            }
        }
        match connected {
            Some(s) => s,
            None => {
                let e = last_err.expect("at least one connect attempt");
                return Err(format!("cannot connect to running koudai at {addr}: {e}"));
            }
        }
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));

    let req = format!(
        "POST /api/pair/new HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write failed: {e}"))?;

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("read failed: {e}"))?;

    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed HTTP response")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status_line = head.lines().next().unwrap_or("");
    if !status_line.contains(" 200 ") {
        return Err(format!("server rejected pair request: {status_line}"));
    }

    let body = &raw[split + 4..];
    let parsed: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("invalid JSON response: {e}"))?;
    let code = parsed
        .get("code")
        .and_then(|v| v.as_str())
        .ok_or("missing 'code' in response")?;

    println!("fresh pairing code (valid 120s):");
    print_qr_block(display_addr(bound, detect_lan_ip()), code);
    Ok(())
}

fn try_restart_user_service() -> bool {
    let active = process::Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", "koudai"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !active {
        return false;
    }
    process::Command::new("systemctl")
        .args(["--user", "restart", "koudai"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sa(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn wildcard_binds_show_lan_ip_or_loopback_and_dial_loopback() {
        let lan: Option<IpAddr> = Some("192.168.1.5".parse().unwrap());
        assert_eq!(
            display_addr(sa("0.0.0.0:9876"), lan),
            sa("192.168.1.5:9876")
        );
        assert_eq!(display_addr(sa("0.0.0.0:9876"), None), sa("127.0.0.1:9876"));
        assert_eq!(display_addr(sa("[::]:9876"), None), sa("[::1]:9876"));
        assert_eq!(display_addr(sa("10.0.0.2:1"), lan), sa("10.0.0.2:1"));
        assert_eq!(connect_addr(sa("0.0.0.0:9876")), sa("127.0.0.1:9876"));
        assert_eq!(connect_addr(sa("[::]:9876")), sa("[::1]:9876"));
        assert_eq!(connect_addr(sa("[fd7a::1]:9876")), sa("[fd7a::1]:9876"));
    }

    #[test]
    fn ipv6_pair_url_is_bracketed() {
        let url = format!(
            "http://{}/pair?code=X",
            display_addr(sa("[fd7a::1]:9876"), None)
        );
        assert_eq!(url, "http://[fd7a::1]:9876/pair?code=X");
    }
}
