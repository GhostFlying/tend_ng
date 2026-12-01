# Main Chat across Web, Telegram and Feishu

The three clients share the existing main Chat. A verified personal DM enters the same durable Router input queue. Public messages and versioned decisions fan out independently to each bound DM. Mirrors of the user's own messages retain their origin, and replies map to the canonical message.

Implement durable per-channel inbox, outbound deliveries and platform reply mappings in Server SQLite, isolated platform adapters, user-supplied image/file storage and exposure to the Router and all clients. Enable the Server adapters only with explicit deployment configuration. Keep existing Feishu Issue groups and discussions independent. Bindings start at activation rather than replaying the existing chat history.

Exercise incoming redelivery, reference translation, producing a report after the initial turn, proposal revision, cross-channel stale/duplicate approvals, independent offline recovery, and inbound/outbound attachment bytes in isolated fixtures. Validate the actual mobile/desktop attachment rendering. Do not send test content to production chats.

## A cross-device conversation

A user sends a question from the Feishu DM, sees its source-marked mirror on Telegram, and receives the same dispatch receipt and eventual answer on all three surfaces. A Telegram quote of the Feishu mirror resolves to the original main Chat message. The sending client retains its native user bubble. Mirrors are authored by the bot with explicit attribution. The user can answer an ordinary question or authorize one exact proposal version from either DM; concurrent or stale choices follow the existing Server decision record. Pictures and ordinary files travel both ways as actual attachments, with their original names and bytes where the platform provides an original. Images sent as compressed photos have the resolution supplied by the platform.

External delivery starts from authenticated, explicitly bound personal conversations. Existing main history remains available in Web. An unavailable DM can catch up independently. Telegram has a 24-hour update retention limit and no client idempotency key for a bot send. A lost remote receipt can leave a displayed copy uncertain; repeating a platform event can never authorize a second run or approval. File sizes the destination cannot accept should have a user-readable outcome and a link to the retained Tend original when available.

## Verification

- Run the real Server and fixture Router with two isolated providers. Quote a cross-channel mirror, deliver a byte-identical attachment, disable one destination, and restart the Server before re-enabling it. Count underlying Router inputs as well as displayed messages.
- Use versioned proposal fixtures to check when the question, a revision and its decision are visible, including after the other channel was unreachable. Verify both native approval paths and that quoting an obsolete version cannot authorize the current one.
- Use Web to upload and preview a picture and a regular file from the same conversation on desktop and mobile. Attach the rendered evidence to delivery. Authenticated credentials and live user messages are not test fixtures.

### Telegram deployment

Use a dedicated bot and start its private chat with the personally bound account. Configure `telegram.token_file` with a private file containing the BotFather token, plus numeric `telegram.user_id` and `telegram.chat_id`. Before starting the worker, use the bot’s getUpdates response to your own private /start to confirm message.from.id equals message.chat.id and use this number for both settings. The bot ID, private chat ID and user ID identify the binding across restarts. Server verifies the bot and checks for an existing webhook before its worker receives or sends messages. Normal operation uses outbound HTTPS to `api.telegram.org`. The optional `api_base` is intended for a Bot API endpoint or a loopback fixture. Set optional `telegram.proxy_url` to an HTTP CONNECT proxy origin to route this adapter’s API calls, uploads and downloads through a dedicated egress. An explicit proxy takes precedence over the environment for this adapter. The normal Telegram API origin and TLS verification still apply. A source mirror requests a silent Telegram notification, which can still be displayed without sound.

Telegram retains unconsumed incoming updates for up to 24 hours. The public Bot API accepts ordinary messages up to 4096 characters; Tend sends long text in ordered parts and recognizes a reply to any part. It downloads documents and the largest available Telegram photo up to 20 MiB. For an original image, send it as a document. Outgoing compatible images use photo preview, with consecutive images in the same public message sent as native albums of 2–10 photos. A pre-send album media parser rejection falls back to ordered individual attachments. A standalone photo explicitly rejected by Telegram is retried as a document. Files over 50 MiB use an authenticated original link when the Web origin is configured.

Telegram exposes no idempotency key for these sends. An album is confirmed only by a full set of ordered, distinct message IDs. If the receipt is missing or incomplete, or the provider may have sent only some members, the delivery is visible for reconciliation with its expected `album_size` and is not automatically replayed. Per-photo errors, server errors and unrecognized rejections do not prove that the whole album failed. Supply the full list of message IDs in photo order to `tend chat channels main <delivery-id> received <id1> <id2> ...`, or use `retry` only after checking that no member was received. Telegram's explicit flood-control retry response sends the same album again without repeating previously confirmed parts. [Implementation and verification](telegram-main-chat-albums.md)

[Updates](https://core.telegram.org/bots/api#getting-updates) · [Files](https://core.telegram.org/bots/faq#handling-media) · [Sending albums](https://core.telegram.org/bots/api#sendmediagroup)


### Feishu deployment

Configure the existing authorized lark-cli profile, verified bot app ID, owner's open ID for that app, and its P2P chat ID. The private chat can be resolved from the owner’s account using the app’s bot open ID and the chat_p2p/batch_query API. The worker checks the application identity and private chat type, reads only that chat, and accepts messages only from the bound owner. It polls the history API and needs no WebSocket or event callback. Normal operation requires permission to read that DM and its attachments, send bot messages, and upload files and images. Reply to the exact proposal message with its visible version, e.g. `/approve v2`, to authorize its displayed version.

### Bot startup links

Telegram may deliver the bot's Start action as `/start`, with an optional deep-link argument, or with an explicit bot username. Consume these control messages in the bound DM so a login or pairing argument cannot enter the Router queue or be mirrored to another client. Confirm genuine Start commands locally, ignore commands addressed to a different bot, and preserve normal messages which merely mention these strings. Verify parameterized commands, retries, addressed commands and ordinary lookalike inputs using synthetic payloads.
