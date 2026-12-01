# Telegram albums in main Chat

## Goal and boundary

Send consecutive photo-compatible originals from one public main Chat message (including the attachments of one published report) as native Telegram albums, in original order. Keep text and standalone documents in the same order and retain the existing single-photo, upload fallback and report semantics. Never gather images across messages, wait for future images or rewrite historical deliveries. Web previews, Feishu, Issue groups and the board are outside this change.

## Implementation

- Plan groups when preparing a new Telegram message event, using the existing photo format and size rules. Split runs into groups of at most ten, leaving singleton runs on the existing path. A document or unavailable original ends a run. Keep pre-existing outbox rows unchanged.
- Preserve the report author's attachment sequence at the Runner tool and Server publication boundaries. Deduplicate by first occurrence, not by sorted artifact ID, and project newly attached originals in report order.
- Keep each original in its own ordered outbox row and persist the album anchor on its members. One worker request claims all members, and a complete receipt array commits each remote ID, source message and original ID in one transaction. Keep the canonical reply target as the source message.
- Retry definite send failures using the same ordered membership. Only a known pre-send media parser rejection can release the grouping in place and use the existing attachment path. An HTTP error class or per-photo error does not prove that no other photo was sent. Treat unrecognized provider errors, lost, malformed or incomplete receipts as one unconfirmed album, without automatic replay. Explicit reconciliation requires the complete ordered receipt list or a retry after checking that none of the album arrived. Previously confirmed deliveries are not replayed.

## Verification and delivery

Use the real Server worker with a loopback Bot API fixture to inspect request methods, multipart bytes and order for one, three and twelve photos, adjacent independent messages, document interleaving and a long report. Quote each album member and inspect its persisted original mapping. Inject a retryable flood rejection after a confirmed batch, a pre-send parser rejection, incomplete receipts and partial publication followed by both per-photo 400 and structured 500 errors. Check restart/retry, exact ordered reconciliation, and that confirmed parts are sent only once. Run focused Server and channel regressions in the devcontainer, seek independent review of the candidate, then fast-forward origin/main and verify its full SHA. Do not send test content to the user's Telegram or deploy.
