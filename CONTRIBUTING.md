# Contributing to rskit

By participating you agree to the [Code of Conduct](CODE_OF_CONDUCT.md). Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## Prerequisites

- [rustup](https://rustup.rs/); `rust-toolchain.toml` pins the toolchain.
- Python 3.11+ for repository automation.
- [pre-commit](https://pre-commit.com/) 4+ for git hooks and repository checks.
- Linux only: `clang` and `mold` (the configured linker).

## Set up

Fork and clone the repository, then:

```sh
make setup   # toolchains, Cargo tools, Toven, lychee
make hooks   # pre-commit and pre-push hooks
make build
make test
```

There is no root `Cargo.toml`. With Cargo directly, pass the owning manifest:

```sh
cargo test --manifest-path core/Cargo.toml -p rskit-errors
cargo test --manifest-path contrib/Cargo.toml -p rskit-storage-s3
```

## Make a change

1. Branch from `main`.
2. Follow the [engineering standard](.github/engineering.md): test first, fix the root cause, and update every caller, even when a public API changes. Keep unrelated clean-up out.
3. Open an issue first for a large or breaking API change.
4. Add an entry under `## [Unreleased]` in the [CHANGELOG](CHANGELOG.md).

## Validate

```sh
make help              # targets and selectors
make test C=<crate>    # one crate
make test-affected     # crates changed against main, and their dependents
make check-transport   # one module group (`toven groups`)
make lint-repo         # Markdown, links, workflows, scripts, secrets
make check             # everything, before a pull request
```

The commit hook runs fast checks and a secret scan; the push hook runs lint and affected tests. Fix failures rather than bypassing hooks.

## Commit style

[Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/): `<type>(<scope>): <summary>`, where type is `feat`, `fix`, `docs`, `style`, `refactor`, `test`, `build`, `chore`, or `ci`, and scope is the crate short name.

```text
feat(resilience): add sliding-window rate limiter variant
fix(stream): prevent debounce from emitting stale item on cancel
```

## Pull requests

Open a pull request against `main` and fill in the template. `CI Status` must pass. Avoid force-pushing after review starts.

## Add a crate

1. Create `core/rskit-<name>/` or `contrib/<domain>/<name>/` with `cargo new --lib`, and add it to the workspace members (contrib uses `contrib/<domain>/*` patterns).
2. Give it its own `version`, inherit the other workspace metadata, add `[lints] workspace = true`, and add shared dependencies to the workspace manifest.
3. Add it to its layer's `modules` in [`toven.toml`](toven.toml) `[groups.*]` and run `toven run module-index`.
4. Wire it into the `rskit-suite` facade when it belongs there, and document it in [`docs/PACKAGES.md`](docs/PACKAGES.md).

Version bumps and releases are maintainer work; see [versioning](docs/VERSIONING.md) and [releasing](docs/RELEASING.md).
