---
name: release
description: "rskit: Prepare or publish a release through the repository's version, validation, and supply-chain gates."
---

# Release

Follow [releasing](../../../docs/RELEASING.md) and [versioning](../../../docs/VERSIONING.md); publication, tags, and pushes need authorization.

1. Start from a clean, current `main`. Run `make check`, `make release-readiness`, `make release-coverage`, a project [review](../review/SKILL.md), and the [security checklist](../../security-checklist.md).
2. Inspect `make release-plan` and `make release-status`. Run `make release-bump` on clean `main` before editing the changelog, then carry the staged bump and notes to a release branch and pull request.
3. After merge, the maintainer signs, verifies, and pushes the umbrella tag, then publishes the GitHub release that triggers [release.yml](../../workflows/release.yml).
4. Verify every crate version, the signed SBOM assets, and docs.rs builds.

Never move a published tag or replace a published version. Done when every planned crate is published and verified.
