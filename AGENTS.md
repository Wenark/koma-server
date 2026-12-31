## State
Open work and claims: `docs/MAP.md`. Decisions: ADRs in `docs/DECISIONS.md` are accepted; search `docs/DECISIONS.md` / `docs/GLOSSARY.md` when a question touches them, do not re-ask. Behavioral rules: `docs/RULES.md`. Historical plans, audits, handoff, and optimization guides: `docs/archive/`.

## Standing Rules
- **No comments:** never write code comments (`//`, `///`, `//!`, `/* */`, `#`); only `// INFALLIBLE: <why>`, `// SAFETY: <why>`, and `#!` shebangs are allowed.
- **Do not loosen lints:** never weaken `Cargo.toml`, `clippy.toml`, `pyproject.toml`, or add `#[allow(...)]` to silence checks. New crates must set `[lints] workspace = true`.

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
