---
name: create-pr
description: "rskit: Open a draft pull request using the repository template; only when explicitly asked."
---

# Open a pull request

Open a pull request only when asked. The branch must be committed and pushed.

1. Read `git diff <base>...HEAD`. If it does not meet the [definition of done](../../engineering.md#definition-of-done), [review](../review/SKILL.md) and fix first.
2. Fill every section of the [template](../../PULL_REQUEST_TEMPLATE.md): a Conventional Commit title naming the change, what and why at the capability level, breaking changes, and only the gates you actually ran.
3. Run `gh pr create --draft --base <base> --title "<title>" --body-file <path>`. Do not request reviewers or post replies.

Done when the draft pull request exists and its URL is reported.
