---
name: fix-reviews
description: "rskit: Evaluate PR review comments and fix valid patterns across the affected change; only when asked."
---

# Fix review comments

Act on reviews only when asked.

1. Collect reviews, inline comments, and threads (`gh pr view`, `gh api repos/{owner}/{repo}/pulls/<n>/comments`, GraphQL `reviewThreads` for thread IDs).
2. Judge each comment against the [engineering standard](../../engineering.md). Reject suggestions that lower it and report why.
3. Treat a valid comment as a pattern: fix every instance in the change set, test-first when behavior changes.
4. Run the gates from the [validate skill](../validate/SKILL.md).
5. Commit and push only with authorization, using the [commit skill](../commit/SKILL.md). Resolve a thread (`resolveReviewThread`) only after its fix is pushed. Never post replies under the maintainer's name.

Done when every valid pattern is fixed and validated, and rejected or undecided comments are reported.
