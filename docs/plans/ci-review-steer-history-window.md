# Synchronize the review steer fixture with Feishu history

The Telegram mixed-review scenario writes a synthetic message at millisecond precision, then triggers a single history scan by activating a separate work group. The provider accepts whole-second history bounds and excludes the upper bound. When the test wakes the scan in the same second as the write, the message is eligible only on a later scan. The proxy can then time out before it sees the Runner input.

Wait until the fixture message's creation second has elapsed before waking the history worker. Keep the separate receipt and delivery gates and their current deadlines. The production scan interval, source attribution, routing and wake rules remain outside this test change.

Use the original Server, Runner and CLI in an offline devcontainer. Re-run the mixed scenario at the boundary and the complete Telegram topic suite, including checks that review text stays in its thread.
