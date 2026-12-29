---
name: create-branch
description: "rskit: Create a change-named kbukum/ branch from an up-to-date main when starting new work."
---

# Create a branch

1. Check `git status`; uncommitted edits follow you onto the new branch, so confirm that is intended.
2. Run `git fetch origin`, then `git switch -c kbukum/<change> origin/main`. Base on another branch only when asked to stack.
3. Name the change in short kebab case (`kbukum/typed-cycle-detection`), never a plan, step, or ticket number.

Done when the branch starts from the intended, current base. Committing and pushing need separate authorization.
