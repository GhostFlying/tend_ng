# Verify Feishu delivery across fixture restarts

The Issue group test deliberately restarts the Server after a provider has accepted an outbound message. A restart while the retry is returning its receipt can generate another attempt with the same key. Check the Server's receipt for that binding, delivery kind and source. Verify the fake provider stored one bot message and used one key across at least two attempts for each dropped reply.

The conversational Attention test also starts the asynchronous Feishu fixture CLI. Join those subprocesses before removing the temporary provider directory using the existing fixture lifetime pipe. Validate both cases against real Server, Runner and CLI binaries in an offline container, then reproduce a delayed reply at the restart boundary and a provider write during shutdown.
