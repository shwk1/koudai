# ADR 0003: Local admin panel to edit the button deck

## Context
Defining buttons by hand in `config.toml` is not very accessible. But editing the allowlist is equivalent to running arbitrary commands: if the phone could do it, a lost phone would go from "presses my buttons" to "controls the PC" (breaking ADR 0002).

## Decision
1. The editor is a **separate process**, `koudai admin`, on `127.0.0.1` with an ephemeral port. The phone server gains no new route or capability.
2. "The request is local" is not trusted: `tailscale serve` also arrives from loopback (see `peer_key`). Access requires a **single-use token** printed in the terminal (`HttpOnly; SameSite=Strict` cookie), an exact `Host` (anti DNS-rebinding) and an exact `Origin` on every mutation (anti-CSRF). The phone session is useless here, and vice versa.
3. Saving rewrites only the `[[actions]]` tables (header intact, `config.toml.bak` copy, atomic write, prior validation: unique ids `[a-z0-9_-]`, timeout 1–300).
4. The phone server **reloads only the actions** when the file's `mtime` changes (every 2 s). An invalid file is ignored and the previous list is kept. `bind`, `port` and `shared_dir` still require a restart.

## Consequences
- Comments placed between actions are lost when saving from the panel (the `.bak` copy remains).
- A local process of another user on the same machine cannot use the panel without the token; the token travels through the terminal, not through process arguments.
