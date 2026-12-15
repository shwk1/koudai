use koudai::auth::AuthState;
use koudai::clipboard::ClipboardBridge;
use koudai::config::{self, Config};
use koudai::files::ensure_shared_dir;
use koudai::{AppState, build_router};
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

const CODENAME: &str = "Sora";

fn print_help() {
    println!(
        "\
koudai {} \"{}\" — mobile ↔ Linux companion (PWA + files + clipboard + action deck)

USAGE:
  koudai [OPTIONS]
  koudai pair [OPTIONS]     Mint a fresh 120s pairing code & QR from the running server
  koudai doctor [OPTIONS]   Print local config, network URLs, and backend diagnostics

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
        match config::write_default_config(&cli.config_path, &Config::default()) {
            Ok(()) => {
                println!("wrote {}", cli.config_path.display());
                return;
            }
            Err(e) => {
                eprintln!("error: {e}");
                process::exit(1);
            }
        }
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
            .filter(|prog| !program_in_path(prog))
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

    let bind_addr: SocketAddr = match format!("{}:{}", cfg.bind, cfg.port).parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("invalid bind address {}:{}: {e}", cfg.bind, cfg.port);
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

    let pair_code = auth.current_pair_code().unwrap_or_default();
    let display_ip = match local_addr.ip() {
        ip if ip.is_unspecified() => detect_lan_ip().unwrap_or_else(|| "127.0.0.1".to_string()),
        ip => ip.to_string(),
    };
    println!("koudai listening on http://{local_addr}");
    println!("config:     {}", cli.config_path.display());
    println!("shared dir: {}", shared_dir.display());
    print_qr_block(&display_ip, local_addr.port(), &pair_code);

    let state = Arc::new(AppState {
        config: cfg,
        shared_dir,
        auth,
        clipboard: ClipboardBridge::new(true),
    });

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
}

const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

fn detect_lan_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip.to_string()),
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

fn print_qr_block(display_ip: &str, port: u16, pair_code: &str) {
    let pair_url = format!("http://{display_ip}:{port}/pair?code={pair_code}");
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

    let connect_ip = if cfg.bind == "0.0.0.0" || cfg.bind == "::" {
        "127.0.0.1"
    } else {
        cfg.bind.as_str()
    };
    let addr: SocketAddr = format!("{connect_ip}:{}", cfg.port)
        .parse()
        .map_err(|e| format!("invalid address {connect_ip}:{}: {e}", cfg.port))?;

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

    let display_ip = if cfg.bind == "0.0.0.0" || cfg.bind == "::" {
        detect_lan_ip().unwrap_or_else(|| "127.0.0.1".to_string())
    } else {
        cfg.bind.clone()
    };
    println!("fresh pairing code (valid 120s):");
    print_qr_block(&display_ip, cfg.port, code);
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

fn program_in_path(prog: &str) -> bool {
    let p = std::path::Path::new(prog);
    if p.components().count() > 1 {
        return p.is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(prog).is_file())
}
