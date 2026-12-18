# Development Plan — koudai

Current status: **v1.2.5 "Akari"** (Axum server, single-use QR auth, files with streaming upload/download, Wayland clipboard, allowlisted TOML button deck, `koudai pair` subcommand).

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

## Milestone 4 — Full admin panel (`v1.2`, done)
Goal: configure Koudai entirely from `koudai admin`, so people never edit `config.toml` or use the terminal. Design in [ADR 0004](adr/0004-admin-general-settings.md); the panel stays a separate loopback-only process (ADR 0003).
- **[M4-1]** Validated, comment-preserving writer for general settings (`src/config.rs`) — #79 — parallel with M4-2, M4-4.
- **[M4-2]** Running-config snapshot `running.json` to show "restart required" (`src/main.rs`) — #80 — parallel.
- **[M4-4]** Panel shell with tabs: Deck, General, Status, Pair (`web/admin.html`) — #81 — parallel.
- **[M4-3]** Admin API `GET/PUT /api/admin/settings` (`src/admin.rs`, `tests/admin.rs`) — #82 — *blocked by M4-1, M4-2*.
- **[M4-5]** General tab with risk warnings and restart banner (`web/admin.html`) — #83 — *blocked by M4-3, M4-4*.
- **[M4-6]** Status tab, sharing the `doctor` logic (`src/main.rs`, `src/admin.rs`) — #84 — *blocked by M4-4*.
- **[M4-7]** Pair a phone from the panel, code + QR (`src/admin.rs`) — #85 — *blocked by M4-4; human review (pairing flow)*.
- **[M4-8]** Docs, screenshots, v1.2.0 release prep (new minor: ask for the codename) — #86 — *blocked by M4-5, M4-6, M4-7; human*.

## Milestone 5 — Per-device sessions (`v1.3`)
Goal: see, rename and revoke each paired phone. Today all phones share one session token. This changes the authentication boundary, so it is design-first and human-reviewed.
- **[M5-1]** ADR 0005: per-device sessions — #87 — *blocked by M4-8; maintainer approval gate*.
- **[M5-2]** Session store with hashed tokens and migration (`src/auth.rs`) — #88 — *blocked by M5-1; human review*.
- **[M5-3]** Pairing creates a named device; per-device `/api/me` and logout — #89 — *blocked by M5-2; human review*.
- **[M5-4]** Admin Devices tab: list, rename, revoke, revoke all — #90 — *blocked by M5-3, M4-4*.
- **[M5-5]** Phone UI device name, docs, v1.3.0 prep (ask for the codename) — #91 — *blocked by M5-3; parallel with M5-4*.

## Milestone 6 — Phone widgets (`v1.4`)
Goal: a richer phone page: what is playing on the PC (with controls), system rings, battery and clock, and a deck whose output is readable. Media control lets the phone trigger new fixed commands, so it is design-first: [ADR 0006](adr/0006-phone-widgets-and-media.md) (written in M6-1).
- **[M6-1]** ADR 0006: phone widgets and media control — #108 — *maintainer approval gate*.
- **[M6-2]** Now Playing widget, read-only, end to end (`src/media.rs`, `GET /api/media`) — #109 — *blocked by M6-1*.
- **[M6-3]** Album art (`GET /api/media/art`, local files only) — #110 — *blocked by M6-2; human review*.
- **[M6-4]** Media controls: previous, play/pause, next — #111 — *blocked by M6-3; human review*.
- **[M6-5]** System rings: CPU, RAM, GPU and temperatures (`src/system.rs`) — #112 — parallel with M6-2.
- **[M6-6]** Battery, clock and uptime widget — #113 — *blocked by M6-5, M6-1*.
- **[M6-7]** Deck output in a bottom sheet (`web/index.html`) — #114 — parallel.
- **[M6-8]** Readable output: tables, usage bars, key/value lists — #115 — *blocked by M6-7*.
- **[M6-9]** Hide noisy lines per action (`hide_lines`) — #116 — parallel.
- **[M6-10]** Deck buttons with icons, group colors and clearer states — #117 — *blocked by M6-9*.
- **[M6-11]** Order and hide widgets from the admin panel — #118 — *blocked by M6-2, M6-5, M6-6*.
- **[M6-12]** Docs, screenshots, v1.4.0 release prep (new minor: ask for the codename) — #119 — *blocked by M6-4, M6-8, M6-10, M6-11; human*.

## Backlog (not scheduled)
Raw `config.toml` editor tab, clipboard backend override, clipboard size limit, hot-reloading `max_upload_mb`, a "restart" button, config import/export. Each needs a concrete need before it becomes a ticket.

Claude plan quota: the local Claude Code login token expires when Claude Code is not used for a while, and the card then shows "Claude session expired". Koudai must not refresh that token itself; a possible fix is to keep the last good value and show it as stale with its age.
