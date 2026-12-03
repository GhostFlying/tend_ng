# Rebase Merge and Post-Rebase Review Guidance

## Goal and Boundaries

Keep the existing waiting, timer, deployment, and branch-protection behavior unchanged. This change has two independently verifiable outcomes:

1. Tend NG's own delivery convention states that its GitHub `main` PR gate does not require a branch update to the latest `main`. When `main` advances and the PR is still mergeable, retain the reviewed PR head, wait for required CI on that candidate, then use GitHub Rebase and merge while checking that the expected head was merged. A manual rebase is limited to a real conflict, a change that genuinely depends on the new baseline, or a target-repository hard requirement. These rules apply only to Tend NG.
2. Implementation and Issue Owners receive one consistent rule for deciding whether a rebase or conflict resolution invalidates an independent review. The same rule appears in the Router prompt, owner role instructions, and review tool descriptions.

This is guidance, not a new execution mechanism. It does not add automatic Git operations, change existing tools, or alter external facts and waits.

## Post-Rebase Review Rule

The canonical text lives in [the review guidance](../roles/rebase-review.md) and is included verbatim by the runtime prompts and tool descriptions.

- Retain the latest independently reviewed candidate, that review's conclusion, and the evidence it relied on.
- Assess the actual patch or range-diff, the conflict resolution, and the new baseline's effect on reviewed behavior. Compare merge trees or run focused verification when needed.
- Do not infer semantic equivalence from a matching SHA or from `patch-id` alone.
- If the reviewed behavior has no substantive change and that review remains applicable, record the old and new candidates and the carry-over reason. Do not request a repeat review. If the latest review required changes, do not substitute an older passed review.
- If the change is substantive, ask the original reviewer to review the increment and its impact. Verify the comparison first when uncertain.
- The first independent review, required CI on the current candidate, and target-repository hard approvals still apply. A review being present or finished does not itself make it passed; never present an inapplicable or incomplete review as passed.

## Sanitized Scenario Matrix

These cases only borrow the observable shape of prior work. They do not modify or replay the old Issues.

| Scenario | Required observation | Required result |
| --- | --- | --- |
| `#285` | Rebase leaves the reviewed behavior unchanged. | Compare the actual patch or range-diff, conflict state, and baseline effect; record the old/new candidate and retain the applicable completed review instead of scheduling a routine repeat review. |
| `#293` | `Cargo.toml` conflict resolution changes dependency, feature, or build behavior. | Inspect the conflict resolution and range-diff rather than trusting the new SHA; ask the original reviewer about the increment and impact, and carry over the review only when the evidence shows no substantive change. |
| `#290` | SQLite behavior changes semantically. | Treat the change as substantive: recheck the affected SQL semantics and have the original reviewer review the increment and impact; do not reuse the earlier conclusion. |

## Verification

- Unit tests assert the canonical paragraph is present verbatim in the Router instructions, Work/Issue/Review Owner instructions, and review tool descriptions.
- Unit tests assert the repository convention names the no-update gate, expected-head Rebase and merge, the manual-rebase exceptions, and the Tend NG-only scope.
- Unit tests parse each scenario row as a complete case-bound record and reject a label, observation, or result swapped with another row.
- An end-to-end Router check seeds a preceding `tool_revision` thread, verifies the revised prompt starts a new thread with the shared rule, and preserves the prior Chat history.
- Run focused Rust tests and the workspace test suite, then obtain independent review of the exact candidate and complete PR CI before merging through GitHub.
