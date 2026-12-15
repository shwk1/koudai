# ADR 0002: Emparejamiento Zero-Trust en LAN/Tailscale y comandos por allowlist

## Decisión
1. No confiar en la IP de origen (LAN compartida o tailnet con amigos). Todo acceso a `/api/*` exige `session_token` de 256 bits verificado en tiempo constante (`HttpOnly; SameSite=Strict` cookie o `Authorization: Bearer`).
2. El emparejamiento usa códigos de un solo uso (`XXXX-XXXX` vía QR o `koudai pair`) con bloqueo temporal tras 5 intentos fallidos.
3. Toda mutación HTTP valida `Origin` / `Sec-Fetch-Site` contra CSRF.
4. Las acciones de la botonera se declaran en `config.toml` como `program` + `args` (nunca `sh -c`) y los archivos se confinan estrictamente al directorio `shared_dir` canonicalizado.
5. **Transporte:** el modo HTTP plano por defecto (`0.0.0.0:9876`) asume una LAN doméstica confiable; en redes compartidas o no confiables debe terminarse TLS delante (p. ej. `koudai --bind 127.0.0.1` + `tailscale serve --bg 9876`).
