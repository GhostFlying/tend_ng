# Existing Issue topics and cross-Issue Agent reads

## Goal and boundary

- An explicit Main Chat request to open a dedicated Telegram topic for an existing Issue targets that record by its short number or ID. Reuse the CLI/API topic transaction, saved topic state and provider worker. Do not dispatch, start, reopen, or relay work as a substitute, including when forum creation is unavailable.
- Runner-hosted Agents can read another Issue's details, discussion and delivered reports on demand. Use a read-only dynamic tool and a GET under the calling Runner's current accepted assignment. Reuse the existing detail, message and published-report projections, but read the authored report body where its publication is linked to the original. Keep historical publications labeled when the original cannot be identified.
- Tend NG is a trusted single-user deployment. The source assignment verifies the execution requesting the read, not ownership of the target. The Runner service keeps its existing Bearer and proxies only these specific reads. Do not give the Agent the deployment credential, a general HTTP proxy, or a write scope on the target.

## Implementation and acceptance

- Register a Main Chat topic tool and route it directly to the existing topic store operation under the verified native turn of an ordinary user input. Key retries to that original input and the canonical Issue ID and read back the real state. Preserve existing external group bindings and normal new-Issue creation behavior.
- Register the Runner read tool with explicit sections and bounded pages. Keep the target selector separate from the calling assignment and leave all existing ownership checks for writes unchanged.
- Use real Server and Runner binaries with isolated databases, fixture App Server and mock Telegram Bot API. Verify unavailable, pending and active topic results, duplicate requests, and unchanged Issue/Task counts and prior discussion. Verify the Runner tool reads originals across two independent Issues by number and ID, the Agent process has no deployment token, and the read grants no target write capability. Document both results separately in the PR. Do not touch live #343/#344 or deploy.

## Review follow-up

An ordinary published report can have enough separate revisions to exceed the Runner read limit even at `limit=1`. Page Runner reports by individual publication/version, preserve their revision IDs and edges, and respect both the requested count and the serialized byte budget. Keep the Web and operator CLI projection grouped as before. Extend the real-runner fixture with five independently synchronized long reports, chain them using the normal backfill CLI, and read the current version and every previous version through the dynamic tool without losing any body or references.

The next review reproduced a single oversized publication with a valid authored body and 700 delivery references. Retain the same byte bound and the outer publication cursor. For an oversized version, return its stable publication identity and as much complete content as fits. Use read-only continuation tokens scoped to that publication for remaining UTF-8 text or artifact references. Verify that the actual Runner can finish the version and independently continue to an earlier, smaller publication. No report data, publication semantics, write scopes, or deployment settings change.

A legacy publication can acquire its exact authored mapping through the supported backfill CLI while a reader is paging it. Bind part cursors to the publication and the specific source (legacy relay or original report ID). On a source change, return a stale-cursor result with an exact position to restart that publication. Test the transition from older persisted records through real CLI backfill without mixing the two artifact orders.
