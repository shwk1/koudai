# Agent Instructions — pocket-deck

- **Source of truth:** `docs/PLAN.md` (roadmap & parallel tracks) and `docs/adr/` (architecture & security decisions). Do not invent unrequested scope.
- **Language & style:** Idiomatic Rust (edition 2024), minimal dependencies, zero runtime JS/Node build step. Frontend lives in `web/` and is embedded via `include_str!`.
- **Non-negotiable security boundaries (ADR 0002):**
  - Never execute shell strings (`sh -c`, `bash -c`). Actions run strictly via `Command::new(program).args(args)` from the TOML allowlist.
  - Never expose `/api/*` without constant-time session token verification (`pd_session` HttpOnly cookie or `Authorization: Bearer`).
  - Keep `verify_same_origin` on all mutating endpoints (`POST`, `DELETE`).
  - Keep `sanitize_filename` + canonicalized containment inside `shared_dir` (no `..`, no symlinks escaping `shared_dir`, no dotfiles).
  - Never hardcode personal paths (`~/nixos-config`, `/mnt/data`, user-specific scripts) in source code.
- **Verification before marking any ticket done:**
  1. `cargo fmt --check`
  2. `cargo clippy --all-targets -- -D warnings`
  3. `cargo test`
  4. Real-consumer check against compiled binary when changing HTTP/CLI behavior.
- **Out of scope:** Multi-user RBAC, cloud relay servers, native iOS/Android app store builds, arbitrary remote shell access.
- **Issue tracker:** GitHub Issues (`shwk1/pocket-deck`) via `gh`. Labels: `ready-for-agent`, `ready-for-human`, `hito-1`, `hito-2`, `hito-3`.
