use pocket_deck::auth::AuthState;
use pocket_deck::clipboard::ClipboardBridge;
use pocket_deck::config::{self, Config};
use pocket_deck::files::ensure_shared_dir;
use pocket_deck::{AppState, build_router};
use qrcode::QrCode;
use qrcode::render::unicode;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::process;
use std::sync::Arc;
use tokio::net::TcpListener;

struct CliArgs {
    config_path: PathBuf,
    bind: Option<String>,
    port: Option<u16>,
    ephemeral: bool,
    rotate_token: bool,
    init_config: bool,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = CliArgs {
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
            "-h" | "--help" => {
                print_help();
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

fn print_help() {
    println!(
        "\
pocket-deck {} — mobile ↔ Linux companion (PWA + files + clipboard + action deck)

USAGE:
  pocket-deck [OPTIONS]

OPTIONS:
  --config <PATH>   Path to config.toml (default: ~/.config/pocket-deck/config.toml)
  --bind <IP>       Override bind IP (e.g. 127.0.0.1, 192.168.1.140, or Tailscale IP)
  --port <PORT>     Override port (default: 9876)
  --ephemeral       Keep session token only in RAM (re-pair on every restart)
  --rotate-token    Invalidate previously paired devices and generate a new token
  --init-config     Write default config.toml (if missing) and exit
  -h, --help        Show this help",
        env!("CARGO_PKG_VERSION")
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

    let shared_dir = match ensure_shared_dir(&cfg.resolved_shared_dir()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(1);
        }
    };

    let state_dir = config::default_state_dir();
    let auth = match AuthState::load_or_init(&state_dir, cli.ephemeral, cli.rotate_token) {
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
    let base_url = format!("http://{display_ip}:{}", local_addr.port());
    let pair_url = format!("{base_url}/pair?code={pair_code}");

    println!("pocket-deck listening on http://{local_addr}");
    println!("config:     {}", cli.config_path.display());
    println!("shared dir: {}", shared_dir.display());
    println!("pair code:  {pair_code}");
    println!("pair url:   {pair_url}");
    if let Some(ts_ip) = detect_tailscale_ip() {
        println!("tailscale:  http://{ts_ip}:{}/pair?code={pair_code}", local_addr.port());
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

    let state = Arc::new(AppState {
        config: cfg,
        shared_dir,
        auth,
        clipboard: ClipboardBridge::new(true),
    });

    let app = build_router(state);
    if let Err(e) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        eprintln!("server error: {e}");
        process::exit(1);
    }
}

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

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    println!("\nshutting down pocket-deck...");
}
