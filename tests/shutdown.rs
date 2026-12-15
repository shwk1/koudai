//! Real-consumer check: the compiled binary must exit cleanly (status 0) on SIGTERM,
//! which is what `systemctl --user stop/restart koudai` sends.
#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn sigterm_shuts_the_server_down_gracefully() {
    let dir = std::env::temp_dir().join(format!("koudai-sigterm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "bind = \"127.0.0.1\"\nport = 0\nshared_dir = \"{}\"\n",
            dir.join("shared").display()
        ),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_koudai"))
        .args(["--ephemeral", "--config"])
        .arg(&cfg)
        .env("HOME", &dir)
        .env("XDG_STATE_HOME", dir.join("state"))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // The first line proves the listener is bound and the signal handler is installed.
    // Keep the reader alive: closing the pipe would make the shutdown `println!` panic.
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    stdout.read_line(&mut first).unwrap();
    assert!(first.contains("listening"), "unexpected output: {first:?}");

    let sent = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("server did not exit within 5s of SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // `code() == Some(0)` (not killed by signal) means graceful shutdown ran.
    assert_eq!(status.code(), Some(0), "exit status: {status:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stalled upload must neither hold shutdown past the grace period nor leave its
/// hidden `.uploading-*` temp file in the shared folder.
#[test]
fn sigterm_with_stalled_upload_exits_and_leaves_no_temp_file() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let dir = std::env::temp_dir().join(format!("koudai-sigterm-up-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shared = dir.join("shared");
    let cfg = dir.join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "bind = \"127.0.0.1\"\nport = 0\nshared_dir = \"{}\"\n",
            shared.display()
        ),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_koudai"))
        .args(["--ephemeral", "--config"])
        .arg(&cfg)
        .env("HOME", &dir)
        .env("XDG_STATE_HOME", dir.join("state"))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let (mut port, mut code) = (0u16, String::new());
    for _ in 0..8 {
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        if let Some(rest) = line.trim().strip_prefix("koudai listening on http://") {
            port = rest.rsplit(':').next().unwrap().parse().unwrap();
        }
        if let Some(rest) = line.trim().strip_prefix("pair code:") {
            code = rest.trim().to_string();
            break;
        }
    }
    assert!(port != 0 && !code.is_empty(), "no port/code in output");

    // Pair over raw HTTP to obtain the session cookie.
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        s,
        "GET /pair?code={code} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let cookie = resp
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim().split(';').next().unwrap().to_string())
        .expect("session cookie");

    // Start an upload and stall: headers + partial body, never finished.
    let mut up = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        up,
        "POST /api/files HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie}\r\n\
         Content-Type: multipart/form-data; boundary=B\r\nContent-Length: 1000000\r\n\r\n\
         --B\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a.txt\"\r\n\r\npartial"
    )
    .unwrap();
    up.flush().unwrap();

    let temp_files = || -> Vec<String> {
        std::fs::read_dir(&shared)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with(".uploading-"))
                    .collect()
            })
            .unwrap_or_default()
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    while temp_files().is_empty() {
        assert!(
            Instant::now() < deadline,
            "upload never created its temp file"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let sent = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());

    let deadline = Instant::now() + Duration::from_secs(12);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("server held shutdown open on a stalled upload");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0), "exit status: {status:?}");
    assert_eq!(temp_files(), Vec::<String>::new(), "temp file left behind");
    drop(up);
    let _ = std::fs::remove_dir_all(&dir);
}
