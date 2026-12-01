# Telegram-specific HTTPS egress

Allow the Server's Telegram adapter to use a dedicated HTTP CONNECT proxy. This deployment needs the Telegram Bot API and attachment downloads to exit through the same route while other Server clients continue using their existing network paths. Keep the HTTPS API origin and certificate verification in the Telegram client.

Add an optional `telegram.proxy_url` in the existing main-channel configuration. Explicit selection takes precedence over ambient proxy settings for this client. Without a selection, preserve the current proxy detection and direct loopback fixture behavior. Validate the configuration without including credentials in error text. Verify both API and file requests choose the configured tunnel using an isolated listener and run the existing Telegram adapter checks in the development container.
