# pocket-deck

Zero-App-Store mobile ↔ Linux companion over LAN/Tailscale: a single Rust binary (~2.1 MB) serving an embedded PWA for **allowlisted commands**, **bidirectional file transfer**, and **Wayland clipboard sync**.

## Features (v0.1)

- **Deck (allowlisted actions):** Run predefined commands from `config.toml` (`program` + `args` array, no shell interpolation), with per-action timeout and output cap.
- **Files:** Upload from phone (streamed multipart with atomic temp rename and unique naming), list, download, and delete inside a confined `shared_dir` (traversal/dotfile protection).
- **Clipboard:** Pull and push text between your phone and Linux Wayland clipboard (`wl-copy` / `wl-paste`, with in-memory fallback when headless).
- **Zero-trust LAN/Tailscale pairing:** Every request requires a session token (`HttpOnly; SameSite=Strict` cookie or `Authorization: Bearer`), paired via a one-time QR code / `XXXX-XXXX` code with brute-force lockout and same-origin checks on mutations.

## Quick start

```bash
cargo build --release
./target/release/pocket-deck
```

On first run, `pocket-deck` creates:
- `~/.config/pocket-deck/config.toml`
- `~/PocketDeck` (shared folder)
- `~/.local/state/pocket-deck/session.token` (`0600`, persistent across restarts unless `--ephemeral` is passed)

Scan the terminal QR code with your phone camera (or open the printed URL) to pair. In iOS Safari, use **Share → Add to Home Screen** to install it as a standalone PWA.

> If you share a Tailscale node/tailnet with friends, `pocket-deck` still requires your paired session token before serving any API endpoint or action.

## CLI options

```text
--config <PATH>   Path to config.toml (default: ~/.config/pocket-deck/config.toml)
--bind <IP>       Override bind IP (e.g. 127.0.0.1, LAN IP, or Tailscale IP)
--port <PORT>     Override port (default: 9876)
--ephemeral       Keep session token only in RAM (re-pair on every restart)
--rotate-token    Invalidate previously paired devices and generate a new token
--init-config     Write default config.toml (if missing) and exit
```

## Example `config.toml`

```toml
bind = "0.0.0.0"
port = 9876
shared_dir = "~/PocketDeck"
max_upload_mb = 200

[[actions]]
id = "uptime"
label = "System Uptime"
program = "uptime"
args = []
timeout_secs = 5
confirm = false
```

## Tests

```bash
cargo test
```

## License

MIT
