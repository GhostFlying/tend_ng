# Tend NG

Tend is a single-user assistant for work across repositories. Send work in Chat, receive results in the original conversation, and answer decisions when the responsible Agent needs you. The Router assigns work to Issue Agents, who coordinate Work and Review Agents. The Issue board provides a read-only view of work state, and each Issue has a lightweight discussion with its owner.

Tend runs a Server and one or more independent Runners. A Runner that has accepted work can finish it while the Server is unreachable. Codex App Server executes the Agents, and Tend exchanges complete messages, execution records, and delivery files over the trusted deployment network.

## Build

Open the repository in the devcontainer for Rust, Go, Node, and pnpm. For actual Agent runs, install Codex CLI and make its authenticated App Server available to the Server and Runner service users. The Server service user also needs GitHub CLI read access to the union of repositories whose PR and CI facts Tend should observe. Each Runner needs Git access to the repositories it registers.

For Lynx Codebase CQ waits, install an authenticated `cq` for the **Server** service user (PATH or `--cq-cli <program>`). A service-managed wrapper can supply the CLI's renewable read credentials. An Owner registers the Codebase MR URL, `event: "cq"`, `state: "terminal"`, and the exact CQ build ID as the string `run_id`. No linked MR is scanned for CQ nodes by default. Tend checks each registered build every 600 seconds, delivers newly failed workflow node attempts without waiting for siblings, and keeps the same Task waiting for the build result. `tend pr watches <issue>` shows the next poll and any read error. There are no automatic retries of CQ jobs, submissions, or merges.

```sh
cargo build --release --locked
pnpm --dir web install --frozen-lockfile
pnpm --dir web build
```

## Start

See the [部署与配置指南](docs/deployment.md) for the complete deployment and configuration reference, including operator setup, service flags, platform permissions, verification commands, and rolling Runner upgrades.

Use a local state directory for the Server database and Router working directory. Set the same private `TEND_TOKEN` in the Server, Runner, and CLI environments. Start with loopback, or bind the Server to an address on the trusted network.

```sh
mkdir -p .local/server .local/runner
cp deploy/router.json .local/server/router.json
target/release/tend-server --db .local/server/tend.sqlite \
  --router-config .local/server/router.json --router-cwd .local/server --web-dir web/dist
```

To describe which components or capabilities each repository owns, place an optional JSON object beside the Server database. Replace the database extension with `repo-descriptions.json` (in this example, `.local/server/tend.repo-descriptions.json`). Key each description by the exact registered ID, for example `{"lynx": "Krypton and XElement are components of Lynx."}`. The Router's read-only directory looks up the file on demand, so an atomic file replacement takes effect on the next query. Only IDs reported by current Runner registrations appear. IDs without a description are still available. If descriptions cannot be read or an entry has an invalid type, the tool returns the registered IDs, any readable descriptions and a `description_warning`.

To supply supplemental instructions to Issue Owners, place an optional JSON file beside the Server database, replacing its extension with `repo-guidance.json`. For the command above the path is `.local/server/tend.repo-guidance.json`. The required `repositories` object maps exact Runner registration IDs to plain-text instructions. JSON strings can contain Markdown and escaped newlines.

```json
{"repositories": {"example": "Example repository guidance."}}
```

Replace the file atomically. The Server reads it at startup and on the agent configuration refresh interval (`TEND_AGENT_CONFIG_RELOAD_SECONDS`, default 60). Remove an entry to clear it for future Tasks, or remove the file to clear all entries. A failed read or parse retains the last valid version. Each Task pins the effective version at admission. Its Owner receives only guidance for its assigned, mounted repositories and its own later successful mounts, including across resume and same-host replacement. During rolling upgrades, a Task with a nonempty snapshot and an on-demand mount tool needs a guidance-capable Runner. Legacy heartbeats report only currently usable clones. A fixed-repository Task needs the capability only for a matching entry. A bound review uses the repositories in the current review round. Before replacing a capable Runner with a legacy one, the Server checks the Tasks that would lose guidance delivery. Keep operational content in this deployment file. User authorization, repository `AGENTS.md`, skills and Router ownership descriptions keep their existing roles. [Server and Runner contract](docs/server-runner.md#task-的仓库补充指引)

In a second shell, create `.local/runner/config.json`. Replace the example repository path with a local clone that has an `origin` remote.

```json
{
  "runner_id": "development-runner",
  "host_id": "development-host",
  "slot_limit": 2,
  "workspace_root": "/path/to/runner/workspaces-root",
  "repos": [
    { "id": "example", "path": "/path/to/local/clone", "default_branch": "main" }
  ],
  "agents": [
    { "id": "coordinator", "category": "issue-router", "revision": "1", "reasoning_effort": "low" },
    { "id": "implementation", "category": "implementation", "revision": "1" },
    { "id": "economy", "category": "implementation-economy", "revision": "1", "reasoning_effort": "low" },
    { "id": "investigator", "category": "investigation", "revision": "1" },
    { "id": "reviewer", "category": "review", "revision": "1" }
  ]
}
```

Each Agent may set `model`, `reasoning_effort`, `description`, and verified capabilities such as `image_gen`. Configure the Router independently with `--router-model` and `--router-effort` when needed. Omitted model settings use the local Codex configuration.

The main Router captures the effective native configuration at App Server startup. Send SIGHUP to the Tend Server to explicitly reload it. The Server logs success after preparing the native thread with the accepted configuration. Ordinary Main Chat and restricted background inputs maintain separate thread bindings. A failed reload keeps the active configuration. A running turn finishes on its original process. The next queued input resumes the thread if the effective settings still match, or opens a compatible replacement and reads the same Chat history on demand. The Server keeps an idle ordinary Router process for subsequent inputs.

On Linux with Bubblewrap, util-linux mount/setpriv and user namespaces available, the Router gives its writer a private, read-only view of the accepted native configuration layers at their original paths. These copies live in memory. To recover removed files while preserving writes to the original store, the Linux bundle includes the adjacent `tend-router-view` helper. This recovery path uses `/dev/fuse`. For a source build, run `go build -buildvcs=false -o /path/to/server/bin/tend-router-view .` in `crates/tend-server/config-view` with the output beside `tend-server`. Threads and original rollouts continue to use the configured session store. During a compatible credential rotation, it prepares a successor before handing over the native writer. If the native backend refuses to resume the original thread, the queued input uses the already prepared successor and can read its original Chat history. Custom provider headers select routing by default. Within each header table, names that differ only in case must specify the same value. Conflicting aliases cause the configuration load to fail. Standard Authorization, Proxy-Authorization, Cookie, Api-Key and X-Api-Key headers are credentials. List additional private header names in the comma-separated Server environment variable `TEND_ROUTER_CREDENTIAL_HEADERS` so rotating them preserves compatibility. For a custom credential-bearing URL parameter, list its name in `TEND_ROUTER_CREDENTIAL_QUERY_PARAMS`. Other query parameters participate in routing identity. On Linux, environment-backed routing headers are resolved from the native writer, including values supplied by its launcher. The loader reports failure if it cannot verify that environment. Header values stay out of stored receipts.

To name the main-session Router, add `--router-name <name>` to the Tend Server startup arguments alongside `--router-config`. The agreed name for Tend is `--router-name Tend`. The Server records that name on new main-session dispatches after it starts with the flag. If unset, the UI shows only main-session provenance. The setting does not change Router execution, the `router` profile ID, other Chats or earlier dispatches.

Server startup requires `--router-config <json-file>`. Copy `deploy/router.json` (release archive: `examples/router.json`) to a persistent service configuration directory. Set `router.app_server` to the public ID of one Server-local `app_servers` entry. The selected entry supplies `program`, `args` (default `["app-server","--listen","stdio://"]`), and `codex_home` (defaults to the service's dedicated `CODEX_HOME`). Paths such as `./launch` and relative homes resolve against the JSON file's directory. Bare programs use the service PATH. Keep secrets in service-owned configuration. The Server and each Runner can use different files and credentials.

After editing the file, send SIGHUP to the Server. Check the successful native load and `router.app_server` in `GET /api/v1/agents`. The directory publishes the accepted launcher ID, model and effort. A Main Chat reply retains its own turn's public configuration across future reloads. Older messages without a recorded launcher keep their original attribution. [Ark cutover and rollback](docs/router-ark-cutover.md)

Set a dedicated `CODEX_HOME` for the default Runner. To run selected Agents with a different home, name a local launcher in `app_servers` and set `app_server` on those Agents. This Runner configuration fragment selects an Ark home for the coordinator.

```json
{
  "app_servers": {
    "ark": {
      "program": "/path/to/codex",
      "codex_home": "/path/to/tend-ark-home"
    }
  },
  "agents": [
    {
      "id": "coordinator",
      "category": "issue-router",
      "revision": "1",
      "model": "deepseek-v4.1-flash",
      "reasoning_effort": "max",
      "app_server": "ark"
    }
  ]
}
```

The Runner stores the selected launcher with each accepted assignment and uses it to start work, reconcile native turns, and read rollout history. Update the Agent revision when changing its launcher. `args` can override the launcher's default `app-server --listen stdio://` arguments. Keep each home available for as long as its history is needed. All Tend-managed roles retain native rollout in their configured homes, including restricted Feishu and handoff turns. See the [native session and troubleshooting contract](docs/codex-rollouts.md).

```sh
export TEND_URL=http://127.0.0.1:8832
export CODEX_HOME="$PWD/.local/runner/codex"
target/release/tend-runner --config .local/runner/config.json --db .local/runner/tend.sqlite
```

Open [Tend on loopback](http://127.0.0.1:8832/) and enter the token once to start a Web session. The browser does not store the shared token. Use the CLI with the same environment as before.

```sh
target/release/tend runner list
target/release/tend chat send main 'Read the example repository and return a short quickstart file.'
target/release/tend chat read main
target/release/tend --help
```

Send new ordinary messages to `main`. Use `tend chat list --archived` to find historical ordinary Chats and `tend chat read <id>` to read them in place. Archived Chats are read-only. Issue Owner conversations keep their own send commands and behavior. [Chat routing and archive API](docs/chat-routing.md#默认主-chat-与历史归档)

Register `inspect.listen` and `inspect.url` on a Runner to open its native Run history from the Server. `inspect.url` is the HTTP base address that the Server can reach.

## 运行期更新 Agent 分类与候选

Server 默认检查数据库旁的分类文件，例如 `server.sqlite` 对应 `server.agent-categories.json`。可以在运行中首次创建该文件，也可以用 `--agent-categories /path/to/agent-categories.json` 指定位置。文件内容 `[]` 表示只启用默认分类。例如：

```json
[
  {
    "id": "implementation-complex",
    "display_name": "深度实施",
    "description": "已有实现路径存在实质技术不确定性，例如多个子系统的行为必须一起验证。",
    "role": "work",
    "top_level": true,
    "delegated": true
  }
]
```

同时在准备接单的 Runner **原** `--config` 文件的 `agents` 中加入具名候选。下例假定本机 `app_servers` 中已登记 `codex-ark`。常规实施和经济档可以继续使用各自的具名 Agent。

```json
{ "id": "aspen", "category": "implementation-complex", "revision": "1", "app_server": "codex-ark", "model": "gpt-6.2-astra", "reasoning_effort": "high" }
```

运行时在同一目录写入完整的新 JSON，再原子替换原文件。Server 和 Runner 启动时加载配置，之后默认每 60 秒检查各自的配置文件。可用 `TEND_AGENT_CONFIG_RELOAD_SECONDS` 设置检查间隔（正整数秒）。Runner 在正常同步时发布新候选并接收 Server 的分类快照。然后用 `tend agent categories` 确认分类，用 `tend agent candidates implementation-complex` 核对目标 Runner 有匹配候选。旧 Runner 的快照仍可见，但它们只会领取支持的内置类别。Router 与顶层 Owner 均可用 `tend_agent_candidates` 查当前目录。

更名或改说明用原 ID。停用时设 `"enabled": false`，移除自定义条目也会停用该 ID。要改 ID、角色或派发范围，新增一个 ID 并停用旧 ID。可以原地修改同名 Agent 的 CLI、launcher 参数、Codex home、模型和 effort；Runner 为不同的执行配置保留可区分的版本。只有 `agents` 和 `app_servers` 在运行中刷新，实例 ID、仓库、槽位和其他启动配置不变。无效的热更新保留原快照并记日志。已经受理且有匹配配置的 Task，包括排队、等待和同 Host 换代后的接续，使用原具名 Agent 版本。新 Task 使用更新后的配置。请保留仍有工作或历史记录依赖的 launcher 和 Codex home。详见 [类别与调度契约](docs/agent-selection.md#部署分类目录)。

## Runner 常规升级（默认同机新旧代交接）

按[部署指南的 Runner 常规同机接替](docs/deployment.md#runner-常规同机接替)运行目标 [main-build](https://github.com/GhostFlying/tend_ng/releases/tag/main-build) 的助手。首次接替前，通过 `tend runner list` 确认前驱在线，Server 登记了 `execution_slot_limit` 和 `host_data_policy: 1`，前驱 `slot_limit > 0` 且 `successor` 为 `null`。已有接替须用原 journal 恢复。把归档解压到新版本目录，保留 `bin/` 和 `REVISION`，不要覆盖前驱正在使用的文件。保持前驱运行，用同一 Linux 用户、PID 命名空间和服务环境执行（需要 Python 3.9+）。

如果 systemd 会在前驱正常退出后重启它（如 `Restart=always` 或 `Restart=on-success`），用 `systemctl edit <旧 unit>` 加以下 drop-in，再执行 `systemctl daemon-reload`。用户级 unit 在两条命令中都加 `--user`。不要因此重启正在运行的前驱。升级助手仅会自动传递从前驱进程 cgroup 识别出的 `tend-*.service`。退役清理也只删除 `~/.config/systemd/user/` 下已启用或已停用、状态为 `inactive` 或 `failed`，且实际 unit 文件和 `tend-runner` 启动命令的 DB、配置都匹配前驱的用户 unit。系统级、共享或未识别的启动项由部署方维护。

```ini
[Service]
Restart=on-failure
```

```sh
# 使用前驱实际服务环境中的 TEND_URL、TEND_TOKEN 和 launcher 环境。
# 只有前驱未设置 TEND_URL 时才沿用默认地址，不要把其他地址改成回环。
/path/to/extracted-main-build/bin/tend-runner-upgrade \
  --config /path/to/current/runner.json --db /path/to/current/runner.sqlite
```

如果前驱配置了 `inspect`，同一命令加上 `--inspect-listen <后继监听地址>` 和 `--inspect-url <Server 可达的后继 HTTP 地址>`，两者都不要占用前驱端点。脚本从前驱派生配置，保留 Host、repo、Agent、工作目录和启动参数，使用独立 ID 与 SQLite 库。以前未配 `workspace_root` 的 Runner 按前驱进程原 `--db` 参数和原工作目录推导既有 `.runs`，不按解析软链接后的 DB 路径推导。

脚本先核对前驱数据库的持久 Runner/Host 身份，再启动 standby 后继并在它完成首次同步后登记接替。**前驱退役前由助手启动后继，不要手动或通过服务管理器另起同一后继。**两代共用前驱原有的 slot 预算，同 Host 其他 Runner 的额度不变。已启动的 Run 由前驱自然执行到停妥，未完成的 Task、待处理输入和 workspace 交给后继。确认前驱 drain 已入账、原进程已退出且后继在线后，脚本迁移原件并登记退役。没有待续任务时不人为派发验证任务。

助手将 `<真实 DB 文件名>.upgrade/` 放在解析软链接后的**真实前驱 DB 同目录**。其中保存目标 REVISION、接替状态和 `runner.log`，后继配置和库也放在真实 DB 的父目录。失败或中断后，用同一归档、同一 Server 和原来解析出的规范前驱路径重跑，保留 journal 和生成的配置。尚未登记接替且后继已停时，才可修正 inspect 端点。等待默认一小时，可用 `--timeout <秒>` 调整。已登记的接替不会因超时撤销。

成功回执给出后继配置、数据库、启动目录和记录启动参数的本机状态文件。后继配置和数据库是下一次常规升级的输入。主机重启或同一 Runner 故障恢复时，用该代的原二进制、原参数、同一 Runner ID 和数据库启动。原位重启只用于这种本机恢复。收到旧代最终同步确认后，入口把原件、历史读取索引迁入 Host 共享存储，登记退役，复查原件与回执，再回收该代配置、SQLite 和已迁移的私有文件。Server 保留原 Runner 身份和 Run 归属。已退役的 Runner 从 Web 常用目录移出，CLI 的 `tend runner list` 仍可查看全部代际，`tend runner retirement <id>` 可查看确认时间和原件状态。

### 从旧的每代私有目录迁入

按[部署指南的旧代私有数据与退役文件](docs/deployment.md#旧代私有数据与退役文件)迁移。每个 Host 使用同一个 `workspace_root`，各代在 `.tend-host/<host_id>/artifacts/<file_id>` 保留不可变交付，在 `history/<origin_runner>.sqlite`（同一 Host 数据目录内）按原 thread 记录只读 launcher 和 Codex home。原生 rollout 仍在原 Codex home。共享仓库、workspace、Codex home、升级日志和独立备份均保留。版本目录可能同时供其他服务使用，独立管理。

正在运行的旧格式前驱可直接走常规升级。需要原位保留同一 Runner ID、排队或等待中的 Task 时，在确认无运行中 Run 并停妥该实例后先执行 `adopt`，再用新二进制启动原实例。它也能在隔离的关停快照上演练。已经退役的旧格式实例使用 `prepare` 和 `cleanup`，其中 `--successor` 填当时登记的直接后继。两种入口均要给出**原服务**使用的默认 Codex home 和自定义 App Server 命令（如有）。使用升级辅助脚本的常规路径会从原进程保存这些设置。

若旧服务用了 DB 路径别名，而命令的 `--db` 传的是规范化路径，须另给 `--layout-db` 保留原路径拼法。把原参数按旧进程的 cwd 转为绝对路径，但不要解析掉别名。下面分别用 `RUNNER_LAYOUT_DB` 和 `OLD_LAYOUT_DB` 传此值；未用别名或 `--db` 已保留原绝对路径拼法时可不设置。

```sh
# 使用当前主机的原始配置。避免从运行中的 SQLite 直接复制单个 db 文件。
storage=/path/to/main-build/bin/tend-runner-retire-files
"$storage" adopt --db "$RUNNER_DB" --config "$RUNNER_CONFIG" --runner "$RUNNER_ID" \
  --layout-db "${RUNNER_LAYOUT_DB:-$RUNNER_DB}" \
  --host "$TEND_HOST_ID" --workspace-root "$WORKSPACE_ROOT" --codex-home "$ORIGINAL_CODEX_HOME"

# 对已退役的旧实例，在两个步骤中传入相同的参数和私有 receipt 路径。
for action in prepare cleanup; do
  "$storage" "$action" --db "$OLD_DB" --config "$OLD_CONFIG" --runner "$OLD_ID" \
    --layout-db "${OLD_LAYOUT_DB:-$OLD_DB}" \
    --host "$TEND_HOST_ID" --successor "$IMMEDIATE_SUCCESSOR_ID" --workspace-root "$WORKSPACE_ROOT" \
    --receipt "$UPGRADE_STATE/retirement.json" --codex-home "$ORIGINAL_CODEX_HOME" || break
done
```

自定义启动器在参数末尾加 `--app-server <program> <arg> ...`。手工清理仅对满足上述文件位置、状态和启动命令条件的前驱专用用户 unit 传 `--unit <name>.service`，此选项放在 `--app-server` 前。补传尚未完成时，运行中的后继会从已发布的共享目录继续补传，随后用相同路径重试。准备及清理都需要原 Server 可达，单机 `adopt` 保留原库和旧副本。

## Optional personal chat channels

Start Server with `--main-channels-config /path/to/channels.json` and `--web-origin https://your-tend-host`. Both keys are optional; enable only the private conversations you intend to bind. A normal Server restart loads a configuration change. Each private conversation receives main Chat messages published while its binding is enabled. Existing Issue groups use their separate configuration.

```json
{
  "telegram": {
    "token_file": "/run/credentials/tend-server/telegram-token",
    "user_id": 123456789,
    "chat_id": 123456789
  },
  "feishu": {
    "cli": "/path/to/lark-cli",
    "profile": "tend",
    "app_id": "cli_example",
    "owner_open_id": "ou_example",
    "chat_id": "oc_example"
  }
}
```

Keep the Telegram bot token in a private file readable by Server and start the dedicated bot in your personal DM. Use your numeric Telegram identity and its private chat, and a bot without a competing webhook or updates consumer. Use the Feishu bot profile that has access to this user's P2P history, messaging and file APIs, plus read and write access for message reactions. The open ID belongs to this app; use the bot/user P2P chat ID. Files, delayed reports, quotes and proposal approvals follow the same canonical main conversation.

To give new Telegram Issues a dedicated forum topic, add the numeric, negative `forum_chat_id` to the Telegram configuration. The group must be a forum supergroup that you belong to, with the bot allowed to manage topics. In the private DM, use `/new`, `/new <prompt>`, or the button shown by `/start`. A blank session starts only after your first message in its own topic. CLI and Router admissions can request topics too. In other groups, your structured mention of or reply to the bot can start an Issue without changing the room's title or pins. [Telegram Issue topics](docs/plans/telegram-topics-and-status-titles.md)

`tend chat channels main` shows each channel's backlog and unconfirmed sends. When a provider has accepted a delivery but its receipt was lost, inspect the destination chat first. If the message exists, use `tend chat channels main <delivery-id> received <provider-message-id>` to restore its exact reply mapping. For a Telegram album, supply all `album_size` IDs in photo order in the same command. Use `tend chat channels main <delivery-id> retry` only if the message or all album members are absent. Other messages can be delivered while the original receipt is pending. [Channel contract and platform limits](docs/plans/main-chat-channels.md)

Every Feishu Issue group bridge needs `--web-origin https://your-tend-host`, including when it falls back to the Feishu suggestions profile. For a dedicated bot, also pass `--feishu-issue-groups-config /path/to/groups.json`. Use the dedicated app's `app_id`, `owner_open_id`, `cli`, and optional `profile`. The profile needs the owner's user authorization for group history and threaded search. To switch an ordinary bound work group, first add the new bot to the group and grant it pin permissions. Callback-origin external groups remain bound to their original app, owner, and bot. The suggestions scanner has its own configuration. [Deployment and cutover](docs/deployment.md#飞书-issue-工作群)

With the Web origin set, add `intake` to the dedicated Issue group profile to enable event-driven intake. Without an origin, the bridge stays disabled if `intake` is omitted, and the Server fails to start if `intake` is supplied. Set its `bot_open_id` to the open ID returned by the same app's `/open-apis/bot/v3/info` endpoint and its `verification_token` to the app's Feishu Verification Token. Keep this configuration file private. Configure Feishu to POST unencrypted v2 JSON events over HTTPS to `/api/v1/feishu/group-events` on the Server. The route answers Feishu's URL challenge. Subscribe to `im.message.receive_v1` and grant the bot access to ordinary group messages, sending, editing, and reactions. Subscribe to `im.chat.member.user.added_v1` and `im.chat.member.user.deleted_v1` to invalidate the single-human observation. For on-demand group and thread history, grant the bot message read access and `im:message.group_msg`. Group settings determine which earlier messages it can see. [Feishu history permissions](https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/reference/im-v1/message/list)

For one-click new groups, register `application.bot.menu_v6` with the menu key `tend:new_issue` or `new_issue_group`, and subscribe to `card.action.trigger` at the same HTTPS endpoint. In bound Feishu DMs, the owner can send `/new` or `/new <prompt>` and receive the link there even when the DM and group apps differ. Use the same app and owner for the creation button on the bound DM receipt. Requests from the menu or card buttons receive their link via the group app's bot. Blank shortcuts create a private group and wait for the owner's first message there without launching an empty Agent turn. From CLI, `tend issue create "Discuss queue design" --feishu-group` atomically requests the Issue and private group. [Card callbacks](https://open.feishu.cn/document/event-subscription-guide/callback-subscription/callback-overview)

In external groups not managed through a normal work-group binding, invitations and ordinary conversation are silent. A structured mention from the configured owner opens an interactive Issue and binds the originating group, or continues its existing work Issue. Tend replies in the originating topic. External admissions and follow-ups need live callbacks. The Owner can page through bot-visible history with `tend_read_group_source` for context and mount registered repositories as needed. Reading history does not replay missed callbacks. Existing external group names, avatars and pins are unchanged. [Group intake and migration](docs/plans/retire-standalone-discussions.md)

## Web sign-in over HTTPS

To use Web remotely or enable **Remember this browser (30 days)**, put a trusted TLS endpoint in front of the Server. Give the Web instance a dedicated hostname and configure its exact public origin. For example:

```sh
target/release/tend-server --db .local/server/tend.sqlite \
  --router-config .local/server/router.json --listen 127.0.0.1:8832 --router-cwd .local/server --web-dir web/dist \
  --web-origin https://tend.example.com
```

Terminate TLS with a reverse proxy that preserves the public `Host` header. For a tailnet with MagicDNS and HTTPS enabled, see the [complete tend-tsnet example](docs/deployment.md#https-web-与-tsnet) and set the Web origin to the node's certificate hostname. Forward to the Server over loopback from the same machine. Web session requests from non-loopback peers are rejected. The Server does not infer HTTPS from forwarded headers. Serve the Web and its API from the same origin. Do not log Authorization, Cookie, or Set-Cookie headers at the proxy.

- Remember is off by default. The session Cookie is shared by new tabs on the same entry, and the Server expires it at 12 hours. Some browsers may restore session Cookies when they restore the previous browser session.
- Newly issued remembered sessions expire after 30 days (`Max-Age=2592000`) and survive closing and reopening a browser with the same profile and cookies. Both lifetimes are absolute and are not extended by use. Existing sessions retain their stored expiry. A Server restart with the same token and database does not expire an otherwise valid session.
- Without `--web-origin`, only local HTTP loopback addresses can sign in to Web, with a nonpersistent Cookie. With it, Web sign-in is accepted only on the configured entry. On a remote HTTP page, Web shows HTTPS guidance without collecting a token. Existing Bearer API clients on trusted links are unchanged.
- Disconnect revokes that browser session and signs out other tabs. To invalidate all existing Web sessions, rotate `TEND_TOKEN` and start the Server with the new value. Update the CLI and Runner token when rotating as before.

See the [Web session contract](docs/web-session.md) for API and verification details.

## Ordinary report history

`tend report backfill <old-report-id> <new-report-id> [operation-id] [--old-message <message-id>] [--new-message <message-id>]` explicitly links two ordinary reports already published in the same Issue's original Chat. Supply a publication message ID for each report without a saved mapping. Keep the operation ID for a retry. Check the result with `tend issue read '#123'` without changing Chat or the Issue's execution state. See the [API, idempotency and read-only verification commands](docs/plans/report-version-backfill.md#implemented-contract).

## Issue titles

An Issue Owner can explicitly rename the claimed Issue from its own Run. For a manual change, use `tend issue rename '#123' 'Make Issue title changes auditable' [operation-id]`. Use `tend issue title-history '#123' [before]` or open the read-only title history on the Issue page. The Bearer API accepts `POST /api/v1/issues/123/title` with `operation_id` and `title`. The browser session cannot write titles. Renaming preserves the Issue number, link, objective, messages, and execution state. [Issue title contract](docs/task-lifecycle.md#issue-标题与改名历史)

## Token usage

Open `/token-usage` from Resources on desktop or More on mobile. The page shows the system-wide usage observed for Issue Runs (including their native child Agents), the Main Chat Router, historical Discussion and handoff turns, and Feishu assessments. The source rows show what was observed, not what the provider billed. Token usage is a personal reference panel, not an accounting, settlement, quota, or budget source. Raw request records remain authoritative; unknown fields and incomplete coverage stay unknown or partial rather than zero-filled. Summaries are derived, rebuildable from raw records, and may briefly lag them. See the [Token usage contract](docs/token-usage.md). Browse top-level Issues or expand immediate children to compare direct and subtree values. The Token usage section on Issue detail remains available.

```sh
tend token-usage overview
tend token-usage overview --parent '#123'
# Set NEXT_BEFORE to next_before from the previous page before requesting the next page.
tend token-usage overview --before "$NEXT_BEFORE"
tend token-usage overview --range today --time-zone Asia/Shanghai
tend issue token-usage '#123'
```

The default range is all time. Rolling ranges are `24h`, `7d` and `30d`. Calendar ranges are `today`, `this_week` (starting Monday) and `this_month`. Web uses the browser's time zone and the API defaults to `Asia/Shanghai` when no zone is given. Pass the same range, time zone and `--as-of <window.as_of>` when expanding children or following `next_before` from a range query. Historical requests without a known timestamp remain in all time only. Reads use saved projections and indexes and never start historical collection or rebuild. See the [time range contract](docs/plans/token-usage-time-ranges.md) and [system-wide Agent usage contract](docs/plans/system-agent-token-usage.md).

### Historical maintenance

With the existing `TEND_URL` and `TEND_TOKEN`, start with a narrow backfill and inspect its coverage and audit. Use `--all` explicitly to scan every verified Started Run and Server attempt with retained native evidence. The receipt's `server` section reports status by source and gap. New Feishu assessments are read from the original dedicated home recorded on each attempt. Older ephemeral assessments have no native rollout to backfill. Their recorded request evidence is preserved, with missing model attribution left unknown.

```sh
tend token-usage backfill --issue '#123' --job usage-123
tend token-usage status usage-123
tend token-usage audit usage-123
tend token-usage rebuild --issue '#123'
```

Backfill runs asynchronously where the original Codex rollout is stored. It fills missing request facts and quarantines disagreements by default. Missing or unavailable sources never authorize deletion or imply zero. Rebuild uses stored request facts without reading Rollout files. See the [historical token usage contract](docs/plans/token-usage-backfill.md) for the source, conflict policies, selectors and operational limits.

## Transport and verification

Use a LAN address, the host Tailscale daemon, or the separately built tsnet process. These transports carry the same Tend HTTP API and token. Build the latter from its own Go module.

```sh
cd transport/tsnet
go build -o ../../target/tend-tsnet .
../../target/tend-tsnet --help
```

Run the native workflow smoke using a dedicated authenticated Codex home outside your personal Codex directory. The fixture starts temporary Server and Runner instances on loopback, creates a local Git repository, and checks delivery and Attention in Chat. Add `--image` to exercise native image generation.

```sh
PYTHONDONTWRITEBYTECODE=1 python3 tests/e2e/live_codex.py \
  target/release/tend-server target/release/tend target/release/tend-runner \
  --codex-home .local/tend-smoke-codex
```

Add `--direct-owner` to check that the live Router chooses a single top-level Task from a natural-language request and that its owner works in the assigned repository and returns the original file to Chat.

Set `TEND_SQLITE_TIMING=1` on the Server to report lock acquisition, transaction, and commit times for Chat receipts, Attention answers, and Runner writes.

To inspect automatic Cargo cache retention without changing a workspace, run
`tend workspace preview <issue-id|#number>`. `tend workspace stats` reports
180-day idle workspace counts and measured allocation. The Server's
`TEND_WORKSPACE_RETENTION_DAYS` defaults to 30. Automatic retention preserves
worktrees and files outside verified Cargo targets. Inside a verified target,
the entire cache is eligible, including build-script output and hand-written
untracked files. Git index or HEAD entries protect the whole target. `tend workspace reclaim` is still an explicit
request for the separate whole-workspace operation.

The [Server and Runner contract](docs/server-runner.md) covers reconnects, original Run history, and same-host replacement. See the [phase-one acceptance log](docs/plans/phase-one-closeout.md) for fixture entry points, native Codex checks, and SQLite diagnostics. The [product design](docs/design.md) and [engineering guide](docs/engineering.md) describe the implementation boundaries.

### 交互式 Issue

在 Web 的「新建 Issue」或 CLI `tend issue create "先梳理问题和可选方案"` 开始探讨，不必先选仓库。飞书建议与维护建议也能用所见版本直接打开 Issue。需要实施时，在原 Issue 明确说明即可。

### 飞书建议（可选 Server 配置）

给 Server 传入 `--feishu-suggestions-config <json-file>` 才会启用读取。Server 运行用户需能执行正式 `lark-cli` 并已有飞书用户 OAuth 授权。用 `lark-cli whoami` 核对 profile 与 `onBehalfOf.openId`，填写应用范围内的用户身份。不开通 Bot 授权、不把令牌放进 Tend 或配置文件。

```json
{
  "owner_open_id": "ou_example",
  "profile": "your-lark-cli-profile",
  "agent": {
    "id": "FeishuTriage",
    "home": "./feishu-assessor-home",
    "cwd": "./empty-feishu-assessor-cwd"
  }
}
```

`profile` 可省略，`cli` 默认 `lark-cli`（需在 Server 的 PATH 上）。Server 验证实际 CLI 启动，独立监督进程负责超时和回收，即使 Server 已退出。CLI 文本时间按 UTC 解析。官方 `@larksuite/cli` npm 入口使用包内已安装的二进制，不在采集时下载。自定义 `cli` 应指向实际读取程序，不应再启动包装器。省略 `agent` 时仍发现新的明确提及，群事项和待办由配置的研判 Agent 更新。配置具名研判时，`home` 是独立用户目录（默认 `codex-ark` 从其中的 `.codex-ark` 读取已准备好的 Ark 配置），`cwd` 是单独的空目录。可选覆盖 `program`、`model`、`reasoning_effort`，默认值分别为 `codex-ark`、`deepseek-v4.1-flash`、`high`。`timeout_seconds` 默认 120 秒，限制整个本机研判进程。扫描及研判不使用 Runner，整项同步直接写入主 Chat，不调用模型。用 `tend feishu-suggestions --help` 查 CLI，用 `tend feishu-suggestions list` 查最后一次成功扫描与来源缺口。

首次升级到群看板时，收件箱从切换时刻开始接收新消息，旧建议私有记录按代清理。已交付的讨论或主 Chat 快照、群忽略规则与全系统计量保留。用 `tend feishu-suggestions read <oc_chat_id>` 查看具体群的待办、进展和依据。 [飞书群看板](docs/feishu-suggestions.md)
