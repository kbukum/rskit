# rskit

Pre-1.0 Rust infrastructure library. `core/rskit-*` holds foundations and the `rskit-suite` facade, `contrib/<domain>/<name>` holds adapters, `examples/` holds consumers. Each is its own Cargo workspace; there is no root `Cargo.toml`, so use `make` or pass `--manifest-path`.

## Non-obvious rules

- Pre-stable: fix the root cause (Redesign, Align, Enhance, or Drop), update every caller, add no compatibility shims.
- Find the [concern owner](../docs/CONCERN-OWNERS.md) before writing shared logic. Imports point down the `toven.toml` layers.
- Errors are `AppError` / `AppResult` and keep their cause. No runtime `unwrap`, `expect`, `panic!`, or success-shaped fallbacks.
- Config selects explicitly registered adapters. No import-time I/O or global mutable registries.
- `lib.rs` / `mod.rs` hold declarations and re-exports only.
- Test first, with paused Tokio time and `rskit-testutil` doubles.
- Never hard-wrap Markdown, rustdoc, or comment prose.
- Commit, push, or open pull requests only when asked.

## Commands

| Task | Command |
|---|---|
| Set up tools, install git hooks | `make setup`, `make hooks` |
| While working | `make test C=<crate> T=<pattern>`, `make lint C=<crate>`, `make doc C=<crate>` |
| Markdown, links, workflows, scripts, secrets | `make lint-repo` |
| Before a pull request | `make check` |
| Dependencies and topology | `make deny` |

## Where to read

Load only the matching [skill](skills/README.md) and the [engineering standard](engineering.md) section it needs. Security-relevant changes also follow the [security checklist](security-checklist.md).
