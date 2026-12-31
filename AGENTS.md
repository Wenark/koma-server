## State
Open work and claims: `docs/MAP.md`. Decisions: ADRs in `docs/DECISIONS.md` are accepted; search `docs/DECISIONS.md` / `docs/GLOSSARY.md` when a question touches them, do not re-ask. Behavioral rules: `docs/RULES.md`. Historical plans, audits, handoff, and optimization guides: `docs/archive/`.

## Standing Rules
- **No comments.** No comments are permitted in Rust or Python source files (except `#!` shebangs).
- **Do not loosen lints:** never weaken `Cargo.toml`, `clippy.toml`, `pyproject.toml`, or add `#[allow(...)]` to silence checks. New crates must set `[lints] workspace = true`.
- **Error handling:** do not silently drop `Result`s (`let _ = ...`, `.ok()`, `.unwrap_or_default()`) on stateful/persistence paths, and propagate typed errors (`?` / `Error::from`) instead of erasing to `String`.
- **Async hygiene:** no blocking I/O (`std::fs`, sync config/prefs writes, `std::thread::sleep`) in `async fn`; use `tokio::fs` or `spawn_blocking`.
- **Rust.** No `unsafe`. Keep functions under 100 lines. No production `unwrap`, `expect`, or `panic!`. Use `cargo add` and `cargo remove` for dependencies.
- **Python.** Use Ruff and ty exclusively. No mypy or Pyright.

## Known Toolchain & Crate Gotchas
- **turso = { version = "=0.9.0-pre.8"**, default-features = false }: MUST keep default-features = false so turso does not enable C-backed mimalloc (#[global_allocator] hijack).
- **reqwest = "0.12"**: stay on 0.12 with default-features = false + rustls-tls (ring, avoiding reqwest 0.13's aws-lc-rs cmake/nasm Windows build requirement, and avoiding native-tls/Schannel's lack of ALPN HTTP/2 on Windows which triggers Cloudflare challenges).

## Verification Gates (Run Before Every Commit)
From the repo root (Windows: `py -3 scripts/check.py` or `python scripts/check.py`):
```sh
python3 scripts/check.py
```
## Resume Checklist
1. `git status` on `main`.
2. Check `docs/MAP.md` and relevant ADRs in `docs/DECISIONS.md` / `docs/research/`, then wait for the user's direction.

## Knowledge Graph (graphify)
- A prebuilt knowledge graph lives in `graphify-out/` (`GRAPH_REPORT.md`, `graph.json`, `graph.html`).
- For architectural, cross-module, or "what calls/connects to X?" questions, check `graphify-out/GRAPH_REPORT.md` or run `graphify query "<question>"` (or `graphify path "<A>" "<B>"` / `graphify explain "<node>"`) before grepping raw files.
- Code changes auto-refresh the graph via the git `post-commit` hook; for doc changes, run `/graphify . --update`.
