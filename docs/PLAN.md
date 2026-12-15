# Plan de Desarrollo — pocket-deck

Estado actual: **v0.2.0** (servidor Axum, auth QR de un solo uso, archivos con subida/descarga en streaming, portapapeles Wayland, botonera TOML allowlisted, subcomando `pocket-deck pair`).

## Hito 1 — Experiencia diaria & PWA (`v0.3`)
- **[H1-1]** Service Worker offline + indicador de conexión (`web/sw.js`, `web/index.html`) — paralelo con H1-3, H1-4, H1-5.
- **[H1-2]** UX móvil: progreso de subida, filtro de archivos y grupos en Deck (`web/index.html`) — *bloqueado por H1-1*.
- **[H1-3]** Streaming de salida en vivo (SSE) para acciones largas (`src/actions.rs`, `src/lib.rs`) — paralelo.
- **[H1-4]** Telemetría ligera portable en header: CPU / RAM / GPU opcional (`src/system.rs`, `src/lib.rs`) — paralelo.
- **[H1-5]** Portapapeles multi-entorno: Wayland + X11 + macOS (`src/clipboard.rs`) — paralelo.

## Hito 2 — Empaquetado, CI & Seguridad (`v0.4`)
- **[H2-1]** `flake.nix` + `contrib/pocket-deck.service` + `config.example.toml` — paralelo.
- **[H2-2]** GitHub Actions CI (`fmt`, `clippy -D warnings`, `test`, release build) — paralelo.
- **[H2-3]** Tests de seguridad y bordes (`tests/security.rs`) — paralelo.

## Hito 3 — Portafolio público (`v1.0`)
- **[H3-1]** README final en inglés + diagrama de arquitectura + `LICENSE` — *bloqueado por H1 y H2*.
- **[H3-2]** Capturas reales desde iPhone + GIF de terminal + publicar repositorio — *humano*.
