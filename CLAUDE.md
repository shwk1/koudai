# Agent instructions — koudai

Read `AGENTS.md` as the operational source of truth, together with `docs/PLAN.md` and `docs/adr/`.

Quick rules:
1. One issue = one branch/PR, focused on the files declared in the ticket.
2. Do not touch security boundaries (auth, no-shell allowlist, `shared_dir` sandbox, anti-CSRF) except to reinforce them with tests.
3. Before closing or asking for review: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`.
4. No hardcoded personal paths in the source code.
5. Everything written in this repo (code, comments, UI text, docs, commits, PRs, issues) is in English.
