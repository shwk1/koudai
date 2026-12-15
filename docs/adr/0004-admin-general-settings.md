# ADR 0004: Editing general settings from the admin panel

## Context
`koudai admin` (ADR 0003) edits only the button deck. To configure Koudai entirely from the panel, people also need to change `bind`, `port`, `shared_dir` and `max_upload_mb`. These are not harmless: they decide who can reach the phone server and which files it can expose. Only `[[actions]]` hot-reloads today; the rest is read once at startup.

## Decision
1. **Editable, with warnings.** The four settings are editable in the panel. Anything that increases exposure (`bind` beyond loopback, `0.0.0.0`, a privileged port, a `shared_dir` outside the home directory) shows a plain-language warning and asks for confirmation before saving. Invalid values are rejected with a readable message, never silently corrected. `shared_dir = "/"` is always rejected.
2. **Applied on restart, and the panel never restarts anything.** Restarting a service is a system action, so the panel shows a "restart required" banner with the exact command to copy (for example `systemctl --user restart koudai`). Hot-reloading `bind`/`port` would mean re-binding a live socket and is out of scope.
3. **The panel knows what is running.** The server writes a small `running.json` snapshot (pid, version, the four settings, start time; mode 0600, no secrets) in the state directory and removes it on clean shutdown. The admin process compares it with the file on disk to decide whether a restart is pending. A snapshot whose pid is not alive is ignored.
4. **Same trust model as ADR 0003.** The admin process stays separate and loopback-only; the phone server gains no route or capability. Every new admin route sits behind the existing guards: single-use login token, `kd_admin` session cookie, exact `Host`, exact `Origin` on mutations.
5. **Writer.** Saving rewrites only the scalar keys and keeps the header comments, with a `.bak` copy, an atomic write and a parse-back self-check, like `save_actions`. Whether to use `toml_edit` or a minimal line rewrite is decided by measuring binary size (issue #79).
6. **No speculative settings.** New options are added only with a concrete need. Candidates, not committed: a clipboard backend override, a clipboard size limit, hot-reloading `max_upload_mb`, a raw `config.toml` editor tab.

## Consequences
- A person with local access to the panel can expose the server more widely, exactly as they could by editing `config.toml` by hand. The warnings protect against mistakes, not against the local user.
- The server writes one more file in the state directory, and must clean it up on shutdown.
- Per-device sessions (revoking one phone) are a separate, auth-boundary change and get their own ADR (0005, milestone 5).
