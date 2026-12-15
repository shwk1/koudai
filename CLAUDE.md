# Instrucciones para agentes — pocket-deck

Lee `AGENTS.md` como fuente de verdad operativa junto con `docs/PLAN.md` y `docs/adr/`.

Reglas rápidas:
1. Un issue = una rama/PR enfocada en los archivos declarados en el ticket.
2. No tocar fronteras de seguridad (auth, allowlist sin shell, sandbox de `shared_dir`, anti-CSRF) salvo para reforzarlas con tests.
3. Antes de cerrar o pedir review: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`.
4. Cero rutas personales hardcodeadas en el código fuente.
