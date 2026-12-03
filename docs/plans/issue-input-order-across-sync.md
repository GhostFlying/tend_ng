# Preserve Issue input order across sync batches

Ordinary child updates can be recorded before a matched external fact and released after it. If both arrive during the same active Run, the next Run must receive them in Server intake order even when the external fact was the first to reach the Runner. The order applies to inputs available when the next Run claims them. Release timing and already-consumed input remain unchanged.

- Add the optional Server intake sequence to `IssueDelivery` without changing the protocol window. Persist it in a nullable Runner schema column because local delivery order cannot reconstruct Server intake order. Preserve the sequence across retries and same-Runner reassignment of unconsumed inputs.
- Use the Server's legacy-first ordering for the next Run's input list and its observation, and for the Steer queue head. Treat a missing sequence as zero and break ties by local receipt order. An older unconsumed legacy Queue input must stay ahead of a new sequenced message, while known positive sequences retain exact Server intake order across batches.
- Verify two interleaved sync replies during an active Run, then check the subsequent Run and emitted observation. Check mixed-version replay and migration of an existing Runner database. Run the locked Rust workspace tests, the release build, and the Owner continuation and protocol-window fixtures in the devcontainer.

For the legacy-prefix correction, update both Runner queries without changing the wire, schema, replay, or claim boundaries. Regress a sequenced Steer behind an older unsequenced Queue item and verify that the continuation and its observation both keep the legacy prefix. Keep the interleaved batch test for positive sequences and rerun the locked Rust workspace tests in the devcontainer.

The preceding Server cannot open the upgraded Server database in place. If an upgraded Runner reconnects to a preceding Server restored from a snapshot, that Server omits every sequence on the wire. Inputs without a known sequence still use the legacy tier. The Runner does not infer an exact cross-version intake order from receipt time.
