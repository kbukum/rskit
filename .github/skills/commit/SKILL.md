---
name: commit
description: "rskit: Commit the authorized staged change with a concise Conventional Commit message; only when asked."
---

# Commit

Commit only when asked.

1. Check `git status --short` and `git diff --cached`. Stage deliberately; one coherent change per commit; no secrets, generated output, or `tmp/`.
2. Write a [Conventional Commit](../../../CONTRIBUTING.md#commit-style) subject under about 72 characters that states the change as it stands. Add a body only when the reason is not obvious.
3. Leave out plan, step, and session narration. Add trailers only when the requester asks for them.
4. Let the hooks run; fix failures instead of bypassing them. Do not amend or rewrite pushed history.

Done when the commit holds only the intended change and hooks pass.
