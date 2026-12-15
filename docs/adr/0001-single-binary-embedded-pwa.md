# ADR 0001: Single Rust binary with an embedded PWA

## Decision
Ship `koudai` as a single Rust binary (`axum` + `tokio`) that embeds the mobile web interface (`web/index.html`, `web/manifest.webmanifest`, `web/icon.svg`, `web/sw.js`) via `include_str!`, with no Node.js and no JS build step.

## Rationale
- Trivial installation (`cargo install` or `nix run`) and a minimal footprint (~2 MB).
- Works on iOS and Android without an Apple Developer account or an app store (via *Add to Home Screen* in Safari).
- Zero external CDN dependencies: runs 100 % offline on the LAN/Tailscale.
