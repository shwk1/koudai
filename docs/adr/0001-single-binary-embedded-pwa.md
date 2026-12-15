# ADR 0001: Binario único en Rust con PWA embebida

## Decisión
Distribuir `pocket-deck` como un único binario en Rust (`axum` + `tokio`) que embebe la interfaz web móvil (`web/index.html`, `web/manifest.webmanifest`, `web/icon.svg`, `web/sw.js`) mediante `include_str!`, sin Node.js ni paso de compilación JS.

## Motivación
- Instalación trivial (`cargo install` o `nix run`) y huella mínima (~2 MB).
- Funciona en iOS y Android sin cuenta de Apple Developer ni App Store (vía *Agregar a inicio* en Safari).
- Cero dependencias de CDN externas: opera 100 % en LAN/Tailscale offline.
