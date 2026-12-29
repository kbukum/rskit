# rskit engineering standard

The rules every rskit change follows. Read only the section your task needs. Gates enforce formatting, lints, layering, licenses, and pinning; this file covers what they cannot.

## Principles

- **Pre-stable redesign.** Fix root causes with Redesign, Align, Enhance, or Drop. No compatibility shims. Update dependent callers in the same change. Keep sound code.
- **Simplest complete design.** Current idiomatic Rust, consistent across the project. Complexity must earn its place.
- **Keep code current.** Prefer the standard library or an existing owner over a new dependency.

## Placement and ownership

- Code goes in the lowest layer that owns the concern. Layers are the `[groups.*]` in [`toven.toml`](../toven.toml); see [design notes](../docs/DESIGN.md#group-layers) and [ADR 0001](../docs/adr/0001-layered-crate-architecture.md).
- When a lower layer needs a higher service, it declares a trait and the higher layer implements it.
- Before writing shared logic, find its owner in [concern owners](../docs/CONCERN-OWNERS.md). Consume it or enhance it; never fork it.
- Adapters are opt-in contrib crates selected by config through explicit, injected registries. Inject telemetry, clients, and policies.
- Provider shapes are `RequestResponse`, `Stream`, `Sink`, and `Duplex`.
- Naming and file layout follow [naming and structure](../docs/naming-and-structure.md).

## Security and runtime

- Validate input at every trust boundary. Secure defaults and least privilege.
- No secrets in code, logs, errors, or URLs. Tokens go in headers. Redact and bound retention of sensitive data.
- Parameterized queries only. Subprocesses use argv, never a shell string. Use crypto from [`rskit-encryption`](../core/rskit-encryption/) and [`rskit-security`](../core/rskit-security/).
- Paths confined to a root use `rskit-fs` `confine_path`, which also rejects symlink escapes.
- Every remote call has a timeout. Retry only idempotent operations, with bounded jittered backoff. Degrade explicitly.
- Every task has an owner, cancellation, and shutdown. Bound queues, buffers, and concurrency, document backpressure, and drain on shutdown.
- No runtime `unwrap`, `expect`, or `panic!`, and no swallowed errors or success-shaped fallbacks. Tests may unwrap.
- `unsafe` is only for FFI that has no safe alternative, each block with a `// SAFETY:` comment.
- The threat model lives in the [security model](../docs/security-model.md); proofs live in the [security checklist](security-checklist.md).

## Public API and stability

- Typed, minimal public APIs. No `Box<dyn Any>` or stringly typed escape hatches.
- Return `AppResult<T>`; build `AppError` with an `ErrorCode` and keep the cause. Say what failed and what to do. gRPC status mapping belongs in `rskit-grpc`.
- Mark public enums and structs that may grow `#[non_exhaustive]`, and `with_*` builders `#[must_use]`. Use builders or parameter structs for related or same-typed inputs.
- Hide implementation types; prefer `pub(crate)` and re-export the call-site API from the crate root.
- Record every break under `Changed` with a **Breaking** prefix in the [CHANGELOG](../CHANGELOG.md). The [SemVer](../docs/policy/SEMVER.md) and [deprecation](../docs/policy/DEPRECATION.md) policies own the details.
- Keep facade default features small so users adopt one crate at a time.

## Code style

- New crates inherit the workspace lints with `[lints] workspace = true`.
- `lib.rs` and `mod.rs` hold declarations and re-exports only. Split modules by responsibility, not line count.
- Use `parking_lot::Mutex`; use an async lock only when the guard crosses `.await`. Never hold a lock across unrelated I/O.
- Shut down with `CancellationToken`, never `std::process::exit`.

## Tests

- Test first: a failing test, the smallest fix, then refactor while green. Every fix gets a regression test.
- Run git in tests and tools without inherited repository variables (`rskit_git::REPOSITORY_ENV_VARS`); hooks export them, and they redirect git away from the intended directory.
- Cover failure paths. Tests are deterministic in any order and in parallel: `tokio::time::pause()` and `advance()`, never sleep; no real network by default.
- Serialize environment mutation; use `rskit_testutil::CurrentDirGuard` for the working directory.
- Reuse and extend the doubles in `rskit-testutil`. A double proves a contract, not a real integration.
- Placement follows [test layout](../docs/TEST-LAYOUT.md). Coverage floors live in [`toven.toml`](../toven.toml); do not copy the numbers.

## AI features

- Model output and retrieved context are untrusted input. Validate structured output.
- Tool calls get least privilege. Destructive actions need a human gate.
- Version prompts with `rskit-ai` `PromptTemplate` and gate prompt or model changes on evaluations.

## Dependencies and supply chain

- Add shared dependencies through the owning workspace manifest, keep versions in sync across workspaces, and commit the lockfiles.
- New dependencies are maintained, allowed by `deny.toml`, and free of advisories.
- Releases follow [releasing](../docs/RELEASING.md): trusted publishing, signed SBOMs, no stored registry token.

## Documentation and consumer experience

- Lead with the reader's task, then the shortest working example. Describe the code as it is, not its history or plans.
- Public items have rustdoc, with an example when use is not obvious. Crate READMEs show how to adopt the crate on its own.
- Changelogs record outcomes. Stable docs never link to `tmp/`.

## Validation

Run the smallest gate that covers the change (`make test C=<crate>`, `make lint C=<crate>`, `make doc C=<crate>`), then `make check` before a pull request; `make deny` for dependency or topology changes. The [validate skill](skills/validate/SKILL.md) maps changes to gates.

## Known gaps

Written but not enforced:

- Many crates do not inherit the workspace lints yet, so `unsafe_code = "forbid"`, `missing_docs`, and the pedantic lints do not apply to them. `rskit-process` needs `unsafe` for libc calls and has no ADR for that exception.
- `make check-public-api` reports API diffs but does not fail on breaking changes.
- `#[non_exhaustive]`, `#[must_use]` on builders, and test-first are review-only.
- Race, shuffle, and repeated-run test modes are not gated.
- `docs/MODULE-INDEX.md` and dependency graphs are regenerated by hand with no freshness check.
- New crates need a manual first publish before [trusted publishing](../docs/RELEASING.md#trusted-publishing) covers them.

## Definition of Done

- [ ] Code sits in the right layer and reuses the concern owner.
- [ ] Trust boundaries, bounds, cancellation, and shutdown are handled.
- [ ] Public API is minimal and typed; breaking changes are in the changelog.
- [ ] Tests came first, cover failure paths, and are deterministic.
- [ ] Rustdoc, READMEs, and docs match the code.
- [ ] `make check` passes.
