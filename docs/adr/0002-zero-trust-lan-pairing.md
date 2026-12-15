# ADR 0002: Zero-trust pairing on the LAN/Tailscale and allowlisted commands

## Decision
1. Do not trust the source IP (shared LAN, or a tailnet with friends). Every access to `/api/*` requires a 256-bit `session_token`, verified in constant time (`HttpOnly; SameSite=Strict` cookie or `Authorization: Bearer`).
2. Pairing uses single-use codes (`XXXX-XXXX` via QR or `koudai pair`) with a temporary lockout after 5 failed attempts.
3. Every HTTP mutation validates `Origin` / `Sec-Fetch-Site` against CSRF.
4. Deck button actions are declared in `config.toml` as `program` + `args` (never `sh -c`), and files are strictly confined to the canonicalized `shared_dir` directory.
5. **Transport:** the default plain-HTTP mode (`0.0.0.0:9876`) assumes a trusted home LAN; on shared or untrusted networks, TLS must be terminated in front (e.g. `koudai --bind 127.0.0.1` + `tailscale serve --bg 9876`).
