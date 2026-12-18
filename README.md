# Koudai (口袋) — `v1.2.5 "Akari"`

**Your phone as a remote control for your Linux box — no App Store, no Node, no cloud.**

`koudai` is a single Rust binary (~2.3 MB, `axum` + `tokio`) that serves an embedded Progressive Web App over your LAN or Tailscale tailnet. Pair your phone once by scanning a QR code, add the page to your home screen, and you get:

- a **Deck** of one-tap buttons that run *allowlisted* commands, with live output,
- **two-way file transfer** with a confined shared folder,
- **clipboard sync** between phone and desktop,
- a tiny **status bar** with load, RAM and (optionally) GPU usage.

Why it's different:

- **Zero App Store.** Works on iOS and Android through *Add to Home Screen*. No developer account, no store review.
- **Zero JS toolchain.** The UI (`web/`) is plain HTML/CSS/JS embedded with `include_str!`. No Node, no npm, no bundler, no CDN.
- **Zero trust in the network.** Sharing a Wi-Fi or a tailnet with other people is fine: every API call requires your paired session token, and actions can only run what you listed in `config.toml` — never a shell string.

## Screenshots

Real captures from iPhone Safari (installed as a PWA), the pairing CLI and the admin panel. IPs, pairing code and QR are redacted.

| Deck | Action output | Files | Clipboard |
| :---: | :---: | :---: | :---: |
| <img src="docs/screenshots/deck.webp" alt="Deck tab with allowlisted action buttons" width="200"> | <img src="docs/screenshots/deck-action-output.webp" alt="Deck tab showing streamed action output" width="200"> | <img src="docs/screenshots/files.webp" alt="Files tab with upload, filter and file list" width="200"> | <img src="docs/screenshots/clipboard.webp" alt="Clipboard tab to pull and push text" width="200"> |

`koudai admin`, the local admin panel (demo data):

| Deck | General | Status |
| :---: | :---: | :---: |
| <img src="docs/screenshots/admin-deck.webp" alt="Admin panel Deck tab with the button list and editor" width="300"> | <img src="docs/screenshots/admin-general.webp" alt="Admin panel General tab with the settings form" width="300"> | <img src="docs/screenshots/admin-status.webp" alt="Admin panel Status tab with the doctor report" width="300"> |

`koudai pair` minting a fresh one-time code from the running server:

<img src="docs/screenshots/pair-terminal.webp" alt="Terminal output of koudai pair with redacted code, URLs and QR" width="420">

## Features

### Pairing & security
- **One-time QR pairing.** On startup the server prints a pairing URL, an `XXXX-XXXX` code and a terminal QR. Scanning it sets an `HttpOnly; SameSite=Strict` session cookie (`Secure` when served over HTTPS).
- **`koudai pair`** asks the running server for a fresh code (valid **120 s**) to pair another device, without restarting. The PWA's **+ Device** button does the same.
- **LAN and Tailscale are paired separately.** A phone keeps one session per address, so pairing `192.168.x.x` does not log it in on the Tailscale `100.x` address. `koudai pair` prints a QR for the LAN link; `koudai pair tailscale` prints one for the Tailscale link (the admin panel's Pair tab has a button for each).
- **Brute-force lockout:** 5 failed pairing attempts lock pairing for 60 s for that source IP only, so a stranger on the network cannot lock out your phone. Up to 1,024 addresses are tracked at once; past that, new addresses are refused rather than any lockout being dropped.
- **Persistent or ephemeral sessions:** the 256-bit session token lives in `~/.local/state/koudai/session.token` (`0600`). Use `--ephemeral` to keep it in RAM only, or `--rotate-token` to log out every paired device.

### Deck (allowlisted actions)
- Buttons are declared in `config.toml` as `program` + `args` and executed with `Command::new(program).args(args)`. There is no shell, so no interpolation or injection.
- Per-action `timeout_secs`, optional `confirm = true` prompt, and a 64 KiB output cap.
- **Live output over SSE** (`POST /api/actions/{id}/stream`): long-running actions stream `stdout`/`stderr` into the PWA as they happen.
- **Groups:** set `group = "..."` on an action to organise the Deck into sections.

### Admin panel (`koudai admin`)
- Run `koudai admin` **on the PC**: it prints a one-time `http://127.0.0.1:<port>/login?token=…` URL. The panel has four tabs, so you never need to edit `config.toml` or use the terminal:
  - **Deck**: add, edit, reorder and test buttons, starting from ready-made templates (volume, brightness, lock, suspend…).
  - **General**: edit `bind`, `port`, `shared_dir` and `max_upload_mb` with plain-language help, risk warnings and a confirmation for changes that expose more of your PC.
  - **Status**: what `koudai doctor` reports (version, URLs, clipboard backend, whether each action's program exists) and whether the phone server is running.
  - **Pair**: generates a single-use pairing code and QR for a new phone, the same as `koudai pair`.
- Deck changes rewrite the `[[actions]]` of `config.toml` (a `.bak` copy is kept) and the running server applies them within ~2 s, **no restart**. General settings are read once at startup, so after saving the panel shows "Restart needed" with the command to copy (for example `systemctl --user restart koudai`); **the panel never restarts anything itself**.
- Your phone can only run the buttons that exist; it can never create or edit them. The panel is a separate local process, not reachable through the phone's session or `tailscale serve` (see [ADR 0003](docs/adr/0003-local-admin-panel.md) and [ADR 0004](docs/adr/0004-admin-general-settings.md)).
- Detecting a running server (for the Status tab and the restart notice) relies on `/proc`, so it is Linux-only.

### Files
- Upload from the phone with a **progress bar**; uploads are streamed to disk (temp file + atomic rename, unique names on collision).
- List, **filter**, download and delete files inside `shared_dir` only (default `~/Koudai`).
- Uploads are capped by `max_upload_mb`.

### Clipboard
- Pull from / push to the desktop clipboard. The backend is detected automatically:

  | Environment | Tools used |
  | :--- | :--- |
  | Wayland | `wl-copy` / `wl-paste` |
  | X11 | `xclip`, or `xsel` as fallback |
  | macOS | `pbcopy` / `pbpaste` |
  | Headless / none found | in-memory clipboard |

If `WAYLAND_DISPLAY` / `DISPLAY` are not in koudai's environment (typical for a systemd user service that starts before the compositor exports them), it probes `$XDG_RUNTIME_DIR/wayland-*` and `/tmp/.X11-unix/X*` and passes the display it finds to the helper, so no restart is needed. `PrivateTmp=true` hides the X11 socket from that probe.

### Telemetry
- `GET /api/status` returns 1-minute load average and RAM usage (from `/proc`), plus GPU name, utilization and VRAM when `nvidia-smi` is available. The PWA shows it in a small header bar. No agent, no daemon, nothing extra to install.

### AI Quotas (opt-in)
- `GET /api/quotas` and an **AI Quotas** card on the Deck tab, all off by default (`[quotas]` in `config.example.toml`):
  - **Antigravity** (`agy = true`): remaining 5 h / weekly limits per model group, as rings (runs `agy usage --json`).
  - **Claude Code**: `claude_plan = true` shows the real plan quota (5 h / weekly) using the local Claude Code login; the token only goes to `api.anthropic.com` (undocumented endpoint, may change). `claude_code = true` adds a local token estimate from `~/.claude/projects`.
  - **DeepSeek** (`deepseek = true`): wallet balance; reads `DEEPSEEK_API_KEY` from koudai's environment, never from the config file.
- Results are cached server-side (90 s by default); the phone only ever sees numbers and fixed error strings.

### Offline-ready PWA
- A Service Worker (`web/sw.js`) caches the app shell so the PWA opens instantly, and a badge shows whether the server is reachable.
- Service Workers need a secure context (HTTPS or `localhost`). Over plain `http://<lan-ip>` the app still works, just without offline caching. See [HTTPS with `tailscale serve`](#https-with-tailscale-serve).

## Architecture

The design is recorded in two ADRs: [ADR 0001 — single binary with embedded PWA](docs/adr/0001-single-binary-embedded-pwa.md) and [ADR 0002 — zero-trust LAN pairing and allowlisted commands](docs/adr/0002-zero-trust-lan-pairing.md).

```mermaid
flowchart LR
    subgraph Phone["Phone (iOS / Android)"]
        PWA["PWA<br/>index.html + sw.js<br/>(Add to Home Screen)"]
    end

    subgraph Net["Untrusted network<br/>LAN Wi-Fi / Tailscale tailnet"]
    end

    subgraph Host["Linux / macOS host — single koudai binary"]
        Static["Static assets<br/>embedded via include_str!"]
        Pair["/pair, /api/pair<br/>one-time code + per-IP 5-try lockout"]
        CSRF{{"Same-origin check<br/>Origin / Sec-Fetch-Site<br/>(non-GET requests)"}}
        Gate{{"Auth gate<br/>constant-time token check<br/>cookie or Bearer"}}
        Actions["Actions<br/>Command::new(program).args(args)<br/>timeout + output cap + SSE"]
        Files["Files<br/>sanitize_filename +<br/>canonical containment"]
        Clip["Clipboard<br/>wl-clipboard / xclip / xsel / pbcopy"]
        Status["/api/status<br/>/proc + optional nvidia-smi"]
        Shared[("shared_dir")]
        Cfg[("config.toml<br/>action allowlist")]
    end

    PWA -- "HTTP(S)" --> Net --> Static
    Net --> Pair
    Net --> CSRF --> Gate
    Gate --> Actions
    Gate --> Files --> Shared
    Gate --> Clip
    Gate --> Status
    Cfg -. allowlist .-> Actions
```

**Trust boundaries**

1. **Network → server.** The source IP is never trusted. Everything under `/api/*` (except pairing and logout) goes through the auth gate, which compares the session token in constant time.
2. **Browser → mutation.** Every `POST`/`DELETE` must first pass the same-origin check (before the auth gate), so another site open on the phone cannot trigger actions (CSRF).
3. **Request → OS process.** Actions are looked up by `id` in the TOML allowlist and spawned without a shell. The request body cannot add arguments.
4. **Request → filesystem.** File names are sanitized (no `..`, no separators, no dotfiles), and the resolved path must stay inside the canonicalized `shared_dir`, so symlinks cannot escape it either.

## Install

### With Cargo

```bash
cargo install --path .
```

This puts `koudai` in `~/.cargo/bin`. A release build without installing:

```bash
cargo build --release
./target/release/koudai
```

### With Nix (flakes)

```bash
nix build
./result/bin/koudai
```

Or run it directly with `nix run .`, or open a dev shell (`rustc`, `cargo`, `clippy`, `rustfmt`) with `nix develop`. The flake builds for `x86_64-linux`, `aarch64-linux`, `x86_64-darwin` and `aarch64-darwin`.

### Optional runtime tools

- Clipboard: `wl-clipboard` (Wayland), `xclip` or `xsel` (X11). Nothing on macOS.
- GPU telemetry: `nvidia-smi`.
- Tailscale IP in the pairing output: the `tailscale` CLI.

## Usage

### 1. Configure

On first run `koudai` creates `~/.config/koudai/config.toml` (respecting `XDG_CONFIG_HOME`) and the shared folder. To start from the annotated example instead:

```bash
mkdir -p ~/.config/koudai
cp config.example.toml ~/.config/koudai/config.toml
```

Or write the built-in defaults and exit:

```bash
koudai --init-config
```

A minimal action looks like this (see [`config.example.toml`](config.example.toml) for more):

```toml
bind = "0.0.0.0"
port = 9876
shared_dir = "~/Koudai"
max_upload_mb = 200

[[actions]]
id = "disk"
label = "Disk Free"
group = "System"
program = "df"
args = ["-h", "--output=target,pcent,avail"]
timeout_secs = 5
confirm = false
```

`program` is executed directly. If you need a pipeline or shell features, put them in a script you own and list that script as the `program`.

### 2. Run and pair

```bash
koudai
```

The server prints its listen address, config path, shared folder, a pairing code, a pairing URL (plus a Tailscale URL when `tailscale` is installed) and a QR code. Scan the QR with your phone camera, or open the app and type the code. Then, in iOS Safari, use **Share → Add to Home Screen** (Android Chrome: **Install app**).

To pair another device later while the server is running:

```bash
koudai pair            # QR opens the LAN link
koudai pair tailscale  # QR opens the Tailscale link
```

### CLI reference

```text
USAGE:
  koudai [OPTIONS]
  koudai pair [OPTIONS]     Mint a fresh 120s pairing code & QR (LAN link) from the running server
  koudai pair tailscale     Same, but the QR opens the Tailscale link (pair each address once)
  koudai doctor [OPTIONS]   Print local config, network URLs, and backend diagnostics
  koudai admin [OPTIONS]    Local web panel (127.0.0.1 only): Deck, General, Status, Pair

OPTIONS:
  --config <PATH>   Path to config.toml (default: ~/.config/koudai/config.toml)
  --bind <IP>       Override bind IP (e.g. 127.0.0.1, 192.168.1.10, or Tailscale IP)
  --port <PORT>     Override port (default: 9876)
  --ephemeral       Keep session token only in RAM (re-pair on every restart)
  --rotate-token    Invalidate previously paired devices, write a new token, and exit
  --init-config     Write default config.toml (if missing) and exit
  -h, --help        Show this help
```

### Run as a systemd user service

[`contrib/koudai.service`](contrib/koudai.service) is a user unit with `NoNewPrivileges=true` (`PrivateTmp=true` is commented out so X11 `/tmp/.X11-unix` remains reachable for `xclip`/`xsel`; uncomment it on Wayland-only hosts). Edit `ExecStart` to point at your binary (for example `%h/.cargo/bin/koudai` after `cargo install`), then:

```bash
mkdir -p ~/.config/systemd/user
cp contrib/koudai.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now koudai
```

The pairing QR goes to the journal; read it with `journalctl --user -u koudai`, or just run `koudai pair`.

### HTTPS with `tailscale serve` (recommended on untrusted networks)

Default LAN binding (`0.0.0.0:9876`) serves plain HTTP and is intended for a **trusted home LAN** only. On shared or untrusted Wi-Fi—and whenever you want the Service Worker and `Secure` cookies—bind to loopback and let Tailscale (or another TLS reverse proxy) terminate HTTPS:

```bash
koudai --bind 127.0.0.1
tailscale serve --bg 9876
```

Open `https://<machine-name>.<your-tailnet>.ts.net` on the phone and enter the code from `koudai pair`. (The pairing URLs printed in the terminal point at the loopback address in this mode, so type the code instead of scanning that QR. The **+ Device** QR inside the app is built from the address the browser used, so from an already-paired phone it carries the tailnet name.) Stop serving with `tailscale serve --https=443 off`.

Pairing attempts are rate limited per source address, but behind a local proxy every client arrives from `127.0.0.1`. When the connection comes from loopback and carries the `Tailscale-User-Login` header that `tailscale serve` adds (it strips any copy a client sends), koudai counts the 5-try lockout per Tailscale login instead, so one tailnet member cannot lock everyone else out. The header is ignored from any non-loopback address. Tagged devices have no login and share one bucket. Any local process can set that header itself, which only gives it extra pairing guesses against a code that expires in 120 s.

> `tailscale serve` only exposes the app inside your tailnet. Do **not** use `tailscale funnel` for this: that publishes it to the public internet.

## API overview

| Method | Path | Auth | Purpose |
| :--- | :--- | :---: | :--- |
| `GET` | `/pair?code=…` | — | Redeem a pairing code, set session cookie |
| `POST` | `/api/pair` | — | Redeem a pairing code (JSON) |
| `POST` | `/api/logout` | — | Clear the session cookie |
| `GET` | `/api/me` | ✔ | Session check |
| `POST` | `/api/pair/new` | ✔ | Mint a 120 s pairing code, with its pairing URL and QR (SVG) |
| `GET` | `/api/status` | ✔ | Load, RAM, optional GPU |
| `GET` | `/api/actions` | ✔ | List allowlisted actions |
| `POST` | `/api/actions/{id}` | ✔ | Run an action, return output |
| `POST` | `/api/actions/{id}/stream` | ✔ | Run an action, stream output (SSE) |
| `GET` / `POST` | `/api/files` | ✔ | List / upload files |
| `GET` / `DELETE` | `/api/files/{name}` | ✔ | Download / delete a file |
| `GET` / `POST` | `/api/clipboard` | ✔ | Read / write the clipboard |

Authenticated routes accept the `pd_session` cookie or `Authorization: Bearer <token>`.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs the same checks plus a release build ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)). Security edge cases (path traversal, CSRF, auth bypass, lockout) are covered in [`tests/security.rs`](tests/security.rs) and end-to-end HTTP flows in [`tests/e2e_http.rs`](tests/e2e_http.rs). The roadmap is in [`docs/PLAN.md`](docs/PLAN.md).

**Out of scope by design:** multi-user RBAC, cloud relays, native store apps, and arbitrary remote shell access.

## License

[MIT](LICENSE)
