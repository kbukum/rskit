---
name: validate
description: "rskit: Run the repository's build, test, lint, and documentation gates scoped to the change."
---

# Validate

Run the smallest gates that cover the change; `make help` lists targets and selectors (`C=<crate>`, `W=<workspace>`, `G=<group>`, `T=<pattern>`).

| Change | Gates |
|---|---|
| Crate code | `make lint C=<crate>`, `make test C=<crate>`, `make doc C=<crate>`, or `make test-affected` |
| Public API | also `make check-public-api` |
| Features or facade wiring | also `make check-facade-features`, `make test-default C=<crate>` |
| Manifests, lockfiles, new crates | also `make deny`, `make check-locked` |
| `lib.rs` / `mod.rs` or module layout | also `make structure`, `make check-topology` |
| Markdown, workflows, scripts | `make lint-repo` |
| Before a pull request | `make check` |

Done when the covering gates pass on the current tree. Report any gate you skipped. Green gates do not cover the [known gaps](../../engineering.md#known-gaps).
