# Verify the intended Run in the timer handoff fixture

The timer fixture reads the Issue, the fixture Owner's turn log, and the Server database independently. A waiting observation from the previous Run can be combined with the new turn count and a newly started Run, before the new timer registration reaches the Server.

Keep the existing handoff, loss and delivery scenarios. Bind the waiting predicate to the expected Server Run and its stopped observation, then check the rearmed timer by the receipt returned to the Owner. Reproduce the timing window on the failing revision and repeat the offline end-to-end fixture with the fix. Production code and retry behavior are outside this change.
