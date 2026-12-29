## State
Open work and claims: `docs/MAP.md`. Decisions: ADRs in `docs/DECISIONS.md` are accepted; search `docs/DECISIONS.md` / `docs/GLOSSARY.md` when a question touches them, do not re-ask. Behavioral rules: `docs/RULES.md`. Historical plans, audits, handoff, and optimization guides: `docs/archive/`.

## Standing Rules
- **No comments:** do not write code comments (`//`, `///`, `//!`, `/* */`, `#`) in code you write. Exceptions: the markers rust-anything requires (`// INFALLIBLE: <why>`, `// SAFETY: <why>`), `#!` shebangs, and files rust-anything generates. Comments drift and mislead agents.
- **Lint configs (user-set, do not loosen):** `pyproject.toml` (ty: all rules error; ruff E,F,B,I,UP,ANN,RUF), clippy `unwrap_used`/`expect_used`/`panic`/`todo`/`unimplemented` = deny in every crate (`clippy.toml` allows them only in tests).
- **Rust:** zero `unsafe`, zero production `.unwrap()` / `.expect()` / `panic!()` (except `// INFALLIBLE:` cases gate accepts), zero pedantic warnings, functions < 100 lines. New crates set `unsafe_code = "forbid"` and `clippy::pedantic` in `[lints]`.
- **Agent reports:** paste the raw last lines of `cargo clippy --all-targets -- -D warnings` and the `test result` lines verbatim; a summary saying "pass" is not accepted (agents twice reported clippy clean while `map_unwrap_or`/`assigning_clones` failed).

## Known Toolchain & Crate Gotchas
- **turso = { version = "=0.9.0-pre.8"**, default-features = false }: MUST keep default-features = false so turso does not enable C-backed mimalloc (#[global_allocator] hijack).
- **reqwest = "0.12"**: stay on 0.12 with default-features = false + rustls-tls (ring, avoiding reqwest 0.13's aws-lc-rs cmake/nasm Windows build requirement, and avoiding native-tls/Schannel's lack of ALPN HTTP/2 on Windows which triggers Cloudflare challenges).


## Verification Gates (Run Before Every Commit)
From the repo root:
```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
## Resume Checklist
1. `git status` on `main`.
2. Check `docs/MAP.md` and relevant ADRs in `docs/DECISIONS.md` / `docs/research/`, then wait for the user's direction.
