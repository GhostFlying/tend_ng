# Issue Owner withdrawal of an ordinary Attention

## Scope

A claimed Issue Owner may explicitly withdraw one of the ordinary questions owned by that Issue, including an unanswered question still in routing. The ID remains stable. Record the optional reason and the exact reference to existing Issue feedback, together with the frozen actor, Task, Run and operation identity. No ordinary message becomes an answer. No withdrawal grants authorization, replaces a proposal decision, deletes history, closes an Issue or acts on another Issue's question. #188 is context only and #190 is independent.

## Implementation

1. Inject a scoped Runner tool for the normal Owner session and gate the new work action on the Server's advertised support. Validate the native Run, bound Issue, input limits and already-known ineligible targets locally. Use the existing durable outbox, call identity and ACK handling. Keep CLI reads on their existing authenticated paths. Do not inject a user Bearer token or add an impersonating user write path.
2. In the ordered Server sync transaction validate the frozen claimed Owner, exact Issue, live operation origin, question type and optional original feedback reference. Apply once before an answer wins, and preserve a distinct withdrawal fact. Settle expected semantic races as stable no-ops so they cannot block the outbox. Server ACK identifies whether the request actually removed a wait. Guard publication, Chat/Issue replies and parent answer/escalation against a withdrawn target.
3. Runner stops follow native evidence. Remove the exact wait only on confirmed withdrawal, without an artificial answer, new input or new Run. Reconcile a stop received while the action ACK was in flight using the same original wait identities. Retain other Attention, child, external, and queued-input obligations and preserve a real answer that won the race. Handoff must not reintroduce a settled wait.
4. Project one consistent terminal status on the original Chat question, Issue decision history and CLI, and remove only that item's pending board/count contribution. Keep history reads bounded. Update Owner and Router guidance, tool and lifecycle contracts.

## Acceptance

Use a standalone fixture with real Server, Runner, CLI, and the normal injected tool inside a synthetic App Server session. Check distinct Owner roles and scope, original actor and reference, publication and wait transitions, lost-response replay, unaffected questions and proposals, same-Task real answer delivery, and old-Server negotiation. Add focused Rust and Web tests and capture the actual rendered Chat and Issue. Review the immutable candidate, follow repository gates and verify the exact full remote main SHA. No deployment.

## Existing waiting Owner sessions

A saved Codex thread keeps its original tool catalogue on resume. Reuse the existing native execution fingerprint and recovery path. A different catalogue starts a compatible new native thread on the next normal turn of the same Task, from the original wait, feedback and exact pending Attention ID. Cover the real pre-change Runner/Server with disposable databases for both same-Runner restart and same-host replacement. Exercise capability gating with the same fixture in CI. The fixture retains an idle, resumable old thread whose catalogue never changes on resume. No real Issue or rollout is used.

## Independent review follow-up

Keep a failed Run's normal successor routing independent of whether its withdrawal ACK arrived before or after native stop. If every remaining Attention wait is covered by an unacknowledged withdrawal and there is no independent wait, do not admit another native Run from that provisional wait. A successful stop that already admitted a real input keeps its original queued-input proof. Late deliveries may be stored for reconciliation without starting a Run against the provisional wait. Apply both positive and no-effect ACKs before making old-assignment inputs runnable. Once the last wait is confirmed gone, preserve any unread input for the Server's normal successor routing rather than consuming it from the stopped assignment. Neither path changes the original stop observation or fabricates an input.

Add isolated successful and failed stops with ACK before and after stop. Include real messages already stored before stop, late delivery while the original ACK is unresolved, and a no-effect ACK that must unblock a valid wait. Assert native starts, durable input identity, exact consumption, increment/full replay and no sync conflicts. Keep the first review verdict and send the new candidate through the same review.

## Out-of-order reconciliation follow-up

Task-scoped reconciliation and Runner-wide incremental sync can return snapshots out of order. Task-scoped responses do not issue assignments. For the same authenticated Runner database, established assignments are received by its single ordered Runner-wide stream. A local input can first arrive on the old assignment or on its successor, and can move to a later received assignment only while it is unread and its immutable payload matches. A replay may neither move it back to an earlier received assignment nor change a consumed Run. This uses the existing local assignment receipt order and does not change the wire contract.

Hold a real old Task-scoped reply while the incremental path consumes the withdrawal and durably delivers the same user message to a successor. Release the old reply before the successor starts, then run with networking fenced and check that the very first native Run already owns the exact message. Restore networking and verify one matching Server and Runner Run, no side-effect Attention, and successful replay after consumption.
