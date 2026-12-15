# Development Plan — koudai

Current status: **v1.1.2 "Kaze"** (Axum server, single-use QR auth, files with streaming upload/download, Wayland clipboard, allowlisted TOML button deck, `koudai pair` subcommand).

## Milestone 1 — Daily experience & PWA (`v0.3`)
- **[H1-1]** Offline Service Worker + connection indicator (`web/sw.js`, `web/index.html`) — parallel with H1-3, H1-4, H1-5.
- **[H1-2]** Mobile UX: upload progress, file filter and Deck groups (`web/index.html`) — *blocked by H1-1*.
- **[H1-3]** Live output streaming (SSE) for long actions (`src/actions.rs`, `src/lib.rs`) — parallel.
- **[H1-4]** Lightweight portable telemetry in the header: CPU / RAM / optional GPU (`src/system.rs`, `src/lib.rs`) — parallel.
- **[H1-5]** Multi-environment clipboard: Wayland + X11 + macOS (`src/clipboard.rs`) — parallel.

## Milestone 2 — Packaging, CI & Security (`v0.4`)
- **[H2-1]** `flake.nix` + `contrib/koudai.service` + `config.example.toml` — parallel.
- **[H2-2]** GitHub Actions CI (`fmt`, `clippy -D warnings`, `test`, release build) — parallel.
- **[H2-3]** Security and edge-case tests (`tests/security.rs`) — parallel.

## Milestone 3 — Public portfolio (`v1.0`)
- **[H3-1]** Final README in English + architecture diagram + `LICENSE` — *blocked by M1 and M2*.
- **[H3-2]** Real screenshots from an iPhone + terminal GIF + publish the repository — *human*.
