# Retire standalone Discussion

Open ordinary interactive Issues from verified external Feishu owner mentions,
Feishu Suggestion revisions and Maintenance Suggestion revisions. Keep suggestion
sync as deterministic, non-authorizing Main Chat receipts. Remove the standalone
routes, runtime, CLI and Web UI. Keep existing Issue groups and Runner protocol
compatibility with the preceding version.

Deployment removes the Server's retired `--discussion-config` argument.
Dedicated Feishu group configuration uses `intake` with the same bot ID and
verification token. The old `discussion` key is accepted as a config alias.

Tend runs as a trusted single-user deployment. The Feishu callback is an external
entry and verifies the configured application, token, owner and structured Bot
mention. Ordinary group traffic has no admission authority. Scope source reads
to the bound group and observed threads. Repeat callbacks, lost receipts and
restart must not admit duplicate work. The normal supported flow is a verified
owner question followed by an Issue Owner response in the group.

Use one immediate transaction to admit a direct Issue and save its caller's
binding or revision receipt. Keep previously bound Issues and imported provider
identities. Remove retired foreign-key dependents before their parents without
editing the v97 baseline. Preserve every historical Chat message, native
rollout and token attempt including the discussion source. Historical ledger
rebuild and backfill still read original attempt identities and locations.

For live reads, only oversized Feishu history pages need a stored copy for local fragmentation.
The provider page might change between fragment requests, so repeating the
provider fetch cannot guarantee a byte-for-byte continuation. A fragment
cursor belongs to the same active Issue binding, and does not grant access to
another chat or thread.

Verify the released upgrade and foreign keys, historical token usage, callback
and suggestion replay, group history and repo mounts, Main Chat isolation,
Runner protocol compatibility, and the Rust, Web and Go build/test suites.
Capture rendered desktop and mobile navigation, suggestion links and Issue pages.

## Review follow-up

Distinguish an unbound group from stopped and review-only rooms before Issue
admission. Verify explicit resume retains external origin, and callback and
poll replay converge on the original provider message.

Settle pending retired handoffs in the upgrade transaction. A committed
reference-only board receipt needs no model turn. A retired request with an
unconfirmed attempt is marked failed with an explicit cutover reason. Preserve
previously terminal outcomes, Chat messages and native token attempts.

Register numeric provider cursors scoped to a binding so a predecessor Runner
can page without supplying a provider token. Verify numeric and opaque cursors,
including after UTF-8 fragmentation. Keep historical suggestion receipts
replayable. An explicitly sent new revision waits for the linked cancelled
Issue to be reopened, rather than allocating another Issue or failing as an
internal error. Verify the conflict and recovery through the API and Web.

Historical Discussion token backfill reads only original, recorded native
rollout locations. It does not start the retired runtime, rediscover an old
home from configuration or fall back to a personal Codex home. Unavailable
originals remain unknown rather than being replaced with zero or estimates.

## Cutover re-review

A pending manual bind remains on the existing provider membership and privacy
check. Only an explicit resume of a recorded external origin can use a verified
callback from its original application, owner and bot to activate that binding.

Keep a binding-scoped, read-only copy of the pre-cutover Feishu history already
captured for handed-off Issues. In-flight numeric continuations, including byte
fragment offsets, use the old response shape and bytes without fetching new group
history. Allocate new page and provider cursor IDs above the largest legacy cursor.
Verify a public-room bind rejected by the provider and a live predecessor Runner
continuing page and fragment reads across an old-to-new Server restart.
