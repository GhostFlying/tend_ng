# Tend NG 部署与配置指南

Tend NG 面向一个可信部署者。先跑通一台 Server、至少一代 Runner 和 CLI，再按需接入 HTTPS、飞书或 Telegram。Server 保存 Issue、Chat 和同步事实，Runner 保存自己的执行账本和工作区，两边使用各自的 SQLite WAL 库。Server 暂时不可达时，Runner 仍可推进已领取的工作。 [总体设计](design.md) · [执行与同步契约](server-runner.md)

- 基础部署：[分工与准备](#分工与准备) · [Server](#server) · [HTTPS Web 与 tsnet](#https-web-与-tsnet) · [Runner](#runner)
- 可选集成：[主 Chat 私聊与 Telegram](#主-chat-私聊与-telegram) · [飞书 Issue 工作群](#飞书-issue-工作群) · [飞书建议](#飞书建议) · [外部研发平台](#外部研发平台)
- 日常运维：[运行期环境变量](#运行期环境变量) · [配置生效速查](#配置生效速查) · [升级与迁移](#升级与迁移)

## 分工与准备

| 谁负责 | 要做什么 |
| --- | --- |
| 部署 Agent，在对应服务用户的本机环境 | 核对版本和端口，构建或解包；准备 `tend-router-view`、`tend-tsnet` 等辅助程序；建立持久目录和服务配置；在同目录写入完整 JSON、校验后原子替换；按下文重载、升级并只读验收。以实际服务用户的 PATH、HOME 和凭据验证，不用当前交互 shell 的成功替代服务验收。 |
| 部署者，在外部控制台或客户端 | 决定域名、TLS 入口、证书及平台可达性；在飞书开放平台开启应用能力、授予权限、配置事件和回调、发布版本并完成可能的审批；本人完成 `lark-cli` 用户 OAuth；在 Telegram 的 `@BotFather` 配置 Bot，并由超级群管理员授予群内权限。Agent 可准备参数和核验结果，但本机改文件不能替代这些操作。 |

Linux amd64 部署可用 [main-build 归档](https://github.com/GhostFlying/tend_ng/releases/tag/main-build)。核对对应 `.sha256` 和解包后的 `REVISION`，解到新版本目录。包内有 `bin/tend-server`、`bin/tend-runner`、`bin/tend`、`bin/tend-tsnet`、`bin/tend-router-view`、两个 Runner 升级/退役辅助脚本、`examples/router.json` 和 `web/`（此目录直接作为 `--web-dir`）。发布脚本检查二进制所需 glibc 不高于 2.36。Runner 升级脚本另需 Linux、可读取同服务用户的 `/proc` 和 Python 3.9+。 [打包清单](../.github/scripts/package-main-build.sh)

源码构建使用仓库 devcontainer。从仓库根执行下面命令，Go 模块分别构建，Router helper 必须与实际执行的 Server 二进制相邻。源码构建的 Web 根为 `web/dist/`。Codex CLI、Git 和可选的外部 CLI/凭据需要单独准备。 [工程结构](engineering.md) · [开发环境](../.devcontainer/Dockerfile)

```sh
cargo build --workspace --release --locked
pnpm --dir web install --frozen-lockfile
pnpm --dir web build
(cd transport/tsnet && go build -buildvcs=false -o ../../target/release/tend-tsnet .)
(cd crates/tend-server/config-view && go build -buildvcs=false -o ../../../target/release/tend-router-view .)
```

把版本目录与持久数据目录分开。给 Server、Runner、CLI 使用同一个非空私有 `TEND_TOKEN`，由服务环境注入。SQLite 库、workspace、原生会话和凭据留在原实例/Host 的持久目录中。备份时使用一致的 SQLite 快照，勿从运行中的实例只复制裸 `.sqlite` 文件。配置、凭据和升级状态仅给需要的服务用户访问。JSON 的相对路径基准不是一律相同，服务管理器配置优先用绝对路径。

## Server

```sh
/opt/tend/current/bin/tend-server \
  --db /srv/tend/server/tend.sqlite --listen 127.0.0.1:8832 \
  --router-config /srv/tend/server/router.json --router-cwd /srv/tend/server/router-work \
  --web-dir /opt/tend/current/web
```

先创建 DB 父目录和 Router 工作目录。用同一服务环境运行 `tend runner list`、`tend agent list` 查验 API；即使尚无 Runner，仍可核对 Router。以下为 [Server 参数解析与启动](../crates/tend-server/src/main.rs) 的参数。

| 参数 | 必填或默认 | 用途 |
| --- | --- | --- |
| `--db <sqlite-file>` | 必填 | Server 独占业务库。交付副本目录将 DB 扩展名替换为 `artifacts`。 |
| `--listen <addr>` | `127.0.0.1:8832` | HTTP 监听。远程 Web 按下一节配置，CLI 和 Runner 可走可信 LAN 或隧道。 |
| `--router-config <json-file>` | 必填 | Server 本地 Router launcher 定义。 |
| `--router-cwd <dir>` | Server 启动工作目录 | 须可解析的 Router 工作目录。 |
| `--router-name <name>` | 未设置 | 设置公开 Router profile 的 `name`（`tend agent list` 可见）及新主 Chat 派发的署名，不改变 `router` 身份或已有历史。 |
| `--router-model <model>` | 不覆盖 | Router 的模型覆盖。省略使用原生配置。 |
| `--router-effort <effort>` | 不覆盖 | Router 的推理力度覆盖。省略使用原生配置。 |
| `--web-dir <dist-dir>` | 不服务 Web 静态包 | 构建产物根，启动时先检查 `index.html` 是文件，再固定解析符号链接后的真实目录。只改发布软链接不会切换在线 Web 根，需重启 Server。 |
| `--web-origin <https-origin>` | 仅允许本机 HTTP 登录 | 浏览器使用的 Web origin，用于渠道链接，也是所有飞书 Issue 群桥接的前提。填规范化的 `https://tend.example.com`，不带默认端口、尾斜杠、路径、查询或片段。 |
| `--agent-categories <json-file>` | DB 旁按约定找，可不存在 | Server 部署分类目录。显式指定时文件应存在。 |
| `--main-channels-config <json-file>` | 关闭 | 主 Chat 私聊渠道。 |
| `--feishu-suggestions-config <json-file>` | 关闭 | 飞书本人消息扫描、可选隔离研判及 Owner 按需读取的首选本人身份。 |
| `--feishu-issue-groups-config <json-file>` | 不启用专属群配置 | 选择飞书 Issue 群专用应用。未指定时可用建议 profile 作为旧群桥接身份，仍需 `--web-origin`。专用配置默认启用长连接。 |
| `--github-cli <program>` | `gh` | GitHub PR、审阅与 CI 事实读取。 |
| `--codebase-cli <program>` | `bytedcli` | Lynx Codebase MR、评论与检查事实读取。 |
| `--cq-cli <program>` | `cq` | 已登记的 CQ build/节点读取，不是群配置中的同名字段。 |
| `--help` | — | 打印用法。 |

`tend-server reconcile-feishu-usage --db <migrated-sqlite-file> [--apply]` 是单独的离线飞书用量对账入口，不启动服务，要求数据库已迁移至当前 schema。省略 `--apply` 以只读模式审计，`--help` 或 `-h` 打印用法。它不是在线的 `tend token-usage backfill/rebuild`。程序还有私有 `--internal-feishu-provider` 与 `--internal-feishu-event-consumer` 子进程协议，部署不直接调用。Server 退出后，后者回收订阅消费者的进程组，不停止 CLI 独立的共享事件总线。 [离线对账实现](../crates/tend-server/src/store/feishu_usage/reconcile.rs) · [常规在线回填](../README.md#historical-maintenance) · [CLI 监督实现](../crates/tend-server/src/feishu/provider_process.rs)

### 路径解析与 JSON 校验

Server 启动参数中的相对路径从 **Server 进程工作目录** 解析，不从 `--router-cwd` 解析。后者在启动时单独解析为 Router 子进程的工作目录。Runner 的 `--config` 和 `--db` 等相对参数则从 Runner 自己的进程工作目录解析。

| 配置或参数 | 文件及内部路径的解析 |
| --- | --- |
| Server 的研发 CLI、相邻数据文件 | `--github-cli`、`--codebase-cli`、`--cq-cli` 的裸程序名走 Server 的 `PATH`，带目录的相对路径基于 Server cwd。DB 的相邻路径从原 `--db` 参数替换扩展名得到，不从解析后的 DB 软链接目标推导。 |
| Router JSON、Runner JSON | 首次加载会解析 JSON 文件本身的符号链接。相对 `app_servers.*.program` 带目录时，以及相对 `app_servers.*.codex_home`，都基于 JSON 目标文件的父目录；裸程序名按服务的 `PATH` 查找。Runner 的相对 `repos[].path`、`workspace_root` 也基于这个目录。launcher 的 `args` 是原样传给子进程的字符串数组，里面的路径不重写。Runner 命令行 `--app-server` 不走 JSON 路径重写，优先使用绝对程序路径并同样按原样传参。 |
| Router 重载、Runner inventory 热加载 | Router 在 `SIGHUP` 时重新解析原 `--router-config` 路径及其目标目录。Runner 热加载读取原 `--config` 参数指向的文件，但相对 `agents` 所用 launcher 路径仍基于**进程启动时**固定的目标目录。把配置软链接指向另一目录不改变这个基准，要换基准需启动新 Runner 进程。 |
| 主 Chat 渠道 JSON | 文件从 Server cwd 打开，不把内部路径改相对于配置文件。`telegram.token_file` 在启动时从 Server cwd 读取；带目录的 `feishu.cli` 在调用时从 Server cwd 解析，目标须存在。裸 `feishu.cli` 用服务 `PATH`。 |
| 飞书 Issue 群与建议 JSON | 启动时解析 JSON 本身的符号链接。带目录的路径相对于各自 JSON 目标文件的父目录。建议配置的 `cli`、群配置的 `cq_cli` 和研判的本机路径须已存在。专用群的 `cli` 可晚于 Server 安装，存在后按实际可执行文件归并订阅。裸程序名按 `PATH` 查找。 |

Router 和 Runner 的 JSON 文件本身须在相应的加载或重载阶段可解析且可读。`--router-cwd` 必须在 Server 启动时可解析。共用 launcher 解析只拼接带目录的相对 `program`，不会在 JSON 解码时验证它存在，选中的程序仍须在实际启动子进程时可执行。 [Server 启动](../crates/tend-server/src/main.rs) · [Runner 解析与热加载](../crates/tend-runner/src/config.rs) · [飞书 CLI 解析](../crates/tend-server/src/feishu/provider_process.rs)

分类数组的条目、主 Chat 渠道根与两个 provider 对象、飞书 Issue 群根与 `intake`、飞书建议根与 `agent` 都拒绝未知键。Runner 根、inventory、repo、Agent、inspect、Router 根及其 `router` 对象、共用的 launcher 对象则不会因未知键拒绝配置。JSON 语法正确不代表这些宽松配置没有拼错键，发布后还应核对实际生效的目录、程序和身份。下文标为可空的字段可以省略或填 `null`，仅有默认值的具体类型字段用省略取默认，不用 `null`。

### Router 与相邻文件

```json
{
  "router": { "app_server": "default" },
  "app_servers": {
    "default": {
      "program": "codex",
      "args": ["app-server", "--listen", "stdio://"],
      "codex_home": "/srv/tend/server/codex"
    }
  }
}
```

Router 根必填 `router` 和 `app_servers` 对象，`router.app_server` 是必填字符串，必须指向表中的一个 ID。Router 与 Runner 共用 launcher 结构，表的键是 launcher ID（1–128 个 ASCII 字母、数字、横线或下划线）。每项必填非空白字符串 `program`，可省略字符串数组 `args`（默认如上）。`codex_home` 是可空路径，未设时用服务环境 `CODEX_HOME`。Server 与 Runner 的 launcher 表、凭据和 home 各自独立。 [Router 配置](../crates/tend-server/src/router/launcher.rs) · [共用 launcher 解析](../crates/codex-app/src/launcher.rs)

对 `tend.sqlite` 而言，下列文件均替换 DB 的扩展名，不是追加到完整文件名。

| 相邻文件 | 内容与生效方式 |
| --- | --- |
| `tend.repo-descriptions.json` | 可选对象，如 `{"lynx":"负责 Krypton 与 XElement"}`，键严格匹配已注册 repo ID。Router 查询时读取；坏值/不可读会报告 `description_warning`，不隐藏其余可读目录。 |
| `tend.agent-categories.json` | 可选 JSON 数组，也可由 `--agent-categories` 替换路径。原子更新后默认 60 秒检查。分类条目及停用方式见下文。 |

分类条目必填字符串 `id`、`display_name`、`description` 和枚举 `role`（`coordinator`、`work`、`review`）。ID 限 1–128 个 ASCII 字母、数字、横线或下划线，不可重复。显示名和说明都不可只含空白，长度分别不超过 128 和 1024 字节。`top_level`、`delegated` 是布尔值，默认均为 `false`，至少一个为 `true`，协调仅顶层、审阅仅委派。`enabled` 是布尔值，默认 `true`。内置及已登记分类的身份（ID、角色、派发范围）不可重定义，变更角色或派发范围要新建 ID 并停用旧 ID。

退役可在数组中给原条目设 `enabled: false`，也可原子写入不含该条目的有效数组。写入 `[]` 恢复内置分类，自定义 ID 保留停用记录。**删除文件不会停用分类**。默认路径缺文件静默跳过并保留原目录；显式路径缺失或内容无效会报错。启动时有已保存快照便沿用，无已保存快照则启动失败（默认路径缺文件是正常情况，首次启用内置分类）。运行时读到无效更新不会覆盖原目录。 [分类字段](../crates/protocol/src/categories.rs) · [分类快照实现](../crates/tend-server/src/store/categories.rs)

Server 数据库 v121 在启动事务中回填 Issue 的树根、深度与待处理 Attention 的负责父项。按既有顺序先升级 Server，再升级 Runner；两端声明 `recursive_issue_trees` 后可用递归委派。旧 Runner 的子作者仍在原树根下创建绑定审阅，沿原路处理问题与同机接替。用 `sqlite3 -readonly "$SERVER_DB" "SELECT depth,count(*) FROM issues GROUP BY depth"` 核对层数。回退 v120 前恢复升级前的 Server 数据库备份。

Server 数据库 v120 将已保存目录中的 `issue-router` 设为停用，升级后用 `tend agent categories` 核对分类。已领取的历史任务保留绑定并使用 Work Agent 指引。显式分类配置仍按部署者的声明加载，普通决策仅列 Work 分类。回退 v119 二进制前须恢复升级前的数据库备份。

在 Linux 上部署原生 Router 配置的固定视图时，服务环境需要能运行 `bwrap`（Bubblewrap、用户命名空间）、`/bin/mount` 和 `/usr/bin/setpriv`。可以用 `command -v bwrap`、`test -x /bin/mount`、`test -x /usr/bin/setpriv` 和 `test -c /dev/fuse` 做只读前检；存在不代表服务沙箱允许实际 mount。旧配置文件被移除后的恢复还需服务可打开 `/dev/fuse` 并执行相邻的 `tend-router-view`，以便保持旧文件可读，同时让该目录的其他文件仍写入原位置。helper 由 Server 内部执行，不是独立服务。没有固定视图能力的平台不要依赖这条旧配置恢复路径。 [固定视图实现](../crates/tend-server/src/router/config_view.rs) · [挂载脚本](../crates/tend-server/src/router/config_view.sh) · [FUSE helper](../crates/tend-server/config-view/main.go)

修改 `router.json` 或原生配置后向 Server 主进程发 `SIGHUP`，核对日志的原生配置加载结果和 `tend agent list`（`GET /api/v1/agents`）里的 `router.app_server`、模型与 effort。失败不替换已接受配置。运行中的回合用原配置结束，下一条排队输入按兼容性续用原线程或启动可读原 Chat 的替换线程。轮换供应商头或 URL 参数时，凭据名和路由值的区别见[环境变量表](#运行期环境变量)。 [Router 切换与回退](router-ark-cutover.md)

## HTTPS Web 与 tsnet

远程浏览器走同源 HTTPS。部署者设置专用域名和可信证书，Agent 配置同机 TLS 入口保留来访 `Host`，上游指向回环 HTTP（如 `127.0.0.1:8832`），Server 传入与浏览器完全一致的 `--web-origin`。Server 不靠转发头推断 HTTPS，Web 会话从非回环 peer 到达或 Host 不符都会被拒绝。代理不要记录 `Authorization`、`Cookie` 或 `Set-Cookie`。私有 tailnet 可用于默认的飞书长连接部署，origin 只需用户浏览器能到达。只有显式使用飞书 webhook 时，才另设飞书云端可达的公共 HTTPS 入口，不暴露 Runner 端口。

不配 `--web-origin` 时，只允许 `localhost`、`127.0.0.1`、`[::1]` 的本机 HTTP 入口，用非持久 Cookie。配置后仅认指定入口。Server 校验浏览器登录提交的共享 token 后签发 HttpOnly 会话，浏览器不持久存储共享 token。HTTPS 默认会话 12 小时，主动勾选记住时固定 30 天。同库同 token 重启不主动注销，轮换 token 会使旧会话失效，需同时更新 CLI 和 Runner。浏览器主 Chat 和 Issue 讨论的文件上传（`PUT`）可用同源会话 Cookie，写请求须带匹配入口的 `Origin` 和 `X-Tend-Web: 1`，代理和浏览器都不需要为上传附加部署 token。CLI、Runner 同步与交付原件上传、Server 对 Runner 的 inspect 继续用 Bearer。 [Web 会话契约](web-session.md) · [上传路由](../crates/tend-server/src/routes.rs)

Issue 讨论附件随正常 Server 和 Web 版本一并更新，无需新 token、第三方权限或 Runner 配置。已有 Runner 仍能收取讨论和附件引用，正常升级到含 `tend_read_issue_attachment` 的版本后，Owner 才可在回合中取原字节，无需给 App Server 共享 token。Runner 读取原件的连接时限为 5 秒，套接字无读写进展时限为 8 秒；持续传输可用 90 秒预算，复制时按读取边界检查。下载未完成不交付部分文件。TLS 入口需允许对应 Issue 上传路径的 PUT（单文件最多 16 MiB，不含 HTTP 开销）、同路径 GET 回执及原件 GET；旧页面需刷新才会显示入口。保留 Server DB 相邻的同名 `.artifacts/issue-discussion/` 子目录，与数据库配套备份；不要手工清理已关联的原件。默认 2 GiB 和 4096 件包含已发送原件，容量用尽返回 507，未关联草稿到期后由 Server 回收。部署 Agent 可运行 `sqlite3 -readonly /srv/tend/server.sqlite 'PRAGMA user_version;'` 核对 schema 至少为 130，并用 `du -sh /srv/tend/server.artifacts/issue-discussion`（按实际 DB 路径替换）检查占用。已知原件可在已登录页面打开，或用 `tend issue messages '#123'` 只读核对关联。 [存储边界](storage.md#讨论附件)

可用可信 LAN、宿主机 `tailscaled`，或独立的 `tend-tsnet`。以下参数来自 [Go 入口](../transport/tsnet/main.go)。两代 Runner 可共用出站拨号，但各自的 inspect 入站地址必须可区分。

| `tend-tsnet` 参数 | 含义 |
| --- | --- |
| `--state-dir <dir>` | 必填，节点身份持久目录。每个节点保留自己的状态。 |
| `--hostname <name>` | 必填，tailnet 节点名。 |
| `--control-url <url>` | 可选。非空值优先，否则读 `TS_CONTROL_URL`，都未设置时走 Tailscale 默认控制服务。 |
| `--inbound <tailnet-listen>=<local-target>` | TCP 从 tailnet 进本机。 |
| `--inbound-tls <tailnet-listen>=<local-target>` | 在 tailnet 上终止 HTTPS，原 HTTP 字节（含 Host）转发到本机。用节点证书对应的 HTTPS 域名作为 `--web-origin`。 |
| `--outbound <local-listen>=<tailnet-target>` | 本机 TCP 监听，由 tsnet 拨 tailnet 对端。例 `127.0.0.1:9882=tend-server.example.ts.net:8832`，Runner 侧 `TEND_URL=http://127.0.0.1:9882`。 |

三个转发项各可重复，总计至少一项。地址均要有端口，目标还须有主机。例 `tend-tsnet --state-dir /srv/tend/tsnet --hostname tend-server --inbound-tls :443=127.0.0.1:8832`。使用 `--inbound-tls` 时，部署者须在 tailnet 管理后台同时启用 MagicDNS 和 HTTPS 证书，确认节点入网、ACL 和证书域名可用；缺少任一项都会使 TLS 监听失败。把对应节点证书域名设为 Server 的 `--web-origin`。Agent 可用 `curl -fsS -o /dev/null https://tend.example.com/`（换成实际入口）验证 HTTPS 静态入口，用配置了正确 token/URL 的 `tend runner list` 验证 API。匿名 `GET /api/v1/web/session` 返回 401 是预期，已登录的同源请求返回 204。 [Web 会话接口](web-session.md) · [tsnet 持久状态](https://tailscale.com/docs/features/tsnet/how-to/create-basic-tsnet-app#control-the-directory-for-persistent-data)

## Runner

普通服务用 `tend-runner --config /srv/tend/runner/runner.json --db /srv/tend/runner/runner.sqlite`。Runner 服务环境需有 `TEND_TOKEN`，`TEND_URL` 可省略并使用本机默认地址。实际执行或恢复时，若所选 launcher 未给独立 `codex_home`，必须有进程环境的独立 `CODEX_HOME` 作为回退。仅启动、注册 Runner 不代表 launch 已通过 home 校验。一个 Runner 用一个 DB，配置及 DB 路径在本代生命周期保持稳定。首次起动后 `tend runner list` 应显示正确的 Host、Runner、在线状态、repo、候选和 slot。配了 inspect 后，用已有 Run 的历史读取来验证 Server 到 Runner 的反向通道。

跨 Issue 查阅不新增凭据、配置或第三方权限。Server 与 Runner 均更新后，在隔离 Task 里让 Agent 用 `tend_read_issue` 查询另一个隔离 Issue 的原报告，检查结果与原报告一致且 Agent 环境不含 `TEND_TOKEN`。部署者可用原 CLI 环境执行 `tend issue read '#123'`、`tend issue messages '#123'` 只读核对公开的报告投影和讨论。旧 Server 不影响普通 Task 执行，但不支持新 Runner 的跨 Issue 只读请求。

| Runner 参数 | 用法 |
| --- | --- |
| `--config <json-file>`、`--db <sqlite-file>` | 正常运行及下面的专用模式均需指定，计算默认 workspace 和查看帮助除外。 |
| `--app-server <program> <args>...` | 覆盖默认 launcher，默认 `codex app-server --listen stdio://`。一旦显式指定，该程序之后全部是子进程参数，必须放最后；如需默认 stdio argv 请显式补齐。 |
| `--once` | 跑一次同步和交付上传后退出，不启动常驻执行，用于定向运维/测试。与 `--reconcile` 互斥。不是只读命令。 |
| `--reconcile <task-id>` | 按原 Task 做本地及 Server 对账并上传，与 `--once` 互斥。需要认证，非只读。 |
| `--import-predecessor-launches <sqlite-file>` | 升级内部入口，导入前驱 launcher 绑定后退出。与 `--once`、`--reconcile`、`--ready-file` 互斥。 |
| `--ready-file <path>` | 升级使用，首次成功同步后写 PID，不与一次性同步/对账并用。 |
| `--default-workspace-root <sqlite-file>` | 单独调用，打印绝对路径的 JSON 字符串。 |
| `--help` | 打印用法。另有私有 `--run-mount-git` 启动路径，部署不直接调用。 |

`runner.json` 完整示例（按实际模式保留需要的候选）：

```json
{
  "runner_id": "runner-aurora",
  "host_id": "host-aurora",
  "slot_limit": 2,
  "workspace_root": "/srv/tend/runner/workspaces",
  "repos": [{ "id": "example", "path": "/srv/git/example", "default_branch": "main" }],
  "app_servers": {
    "local": {
      "program": "codex",
      "args": ["app-server", "--listen", "stdio://"],
      "codex_home": "/srv/tend/runner/codex-local"
    }
  },
  "agents": [
    { "id": "investigator", "category": "investigation", "revision": "1" },
    {
      "id": "builder",
      "category": "implementation",
      "revision": "1",
      "app_server": "local",
      "model": "gpt-6.2-sol",
      "reasoning_effort": "medium",
      "capabilities": [],
      "description": "在已登记仓库内实施并验证"
    },
    { "id": "economy", "category": "implementation-economy", "revision": "1" },
    { "id": "investigator", "category": "investigation", "revision": "1" },
    { "id": "reviewer", "category": "review", "revision": "1" }
  ],
  "inspect": { "listen": "127.0.0.1:9883", "url": "http://127.0.0.1:9883" },
  "standby": false
}
```

- 根必填 `runner_id`、`host_id`（均为 1–128 个 ASCII 字母、数字、横线或下划线的字符串）、`slot_limit`（`u32` 整数）、`repos` 和 `agents`（数组）。后两个可以分别填 `[]`，但不能省略或填 `null`。每代 `runner_id` 唯一，`host_id` 在同机换代时保持不变。`slot_limit` 为 0 不启动执行调度。
- `workspace_root` 是可空路径。未设时，从 Runner 原始 `--db` 参数替换扩展名为 `.runs`，以 Runner 的 cwd 为基准，不换成解析软链接后的 DB 路径。同 Host 要保留实际使用的 workspace 根。`standby` 是布尔值，默认 `false`，交接脚本派生的 `true` 不能手改。
- `repos` 每项必填字符串 `id`（非空白且唯一）和 `path`（路径字符串），`default_branch` 是可空字符串。登记可用的本机 clone（含 `origin`），Runner 负责 Git 访问。未指定 `default_branch` 且未指定起点时，按 `main`、`master`、`develop` 顺序找已 fetch 的 `origin` 分支。空 repo 数组不阻止无预选仓库的任务。
Server 的 `--agent-categories` 沿用原文件和热加载周期，接受原分类数组，也接受同时声明两种目录的对象。例如仅声明内置生图能力的说明可写为：

```json
{"categories":[],"capabilities":[{"id":"image_gen","description":"原生生图","enabled":true}]}
```

部署者在 Server 配置能力 ID、说明及启停，在相应 Runner 具名配置中声明已验证可用的工具。内置 `image_gen` 默认启用。删除自定义条目保留停用记录，任一声明无效则保留整份上次有效快照。用 `tend agent categories` 读取两个目录，用 `tend agent candidates implementation '{"required_capabilities":["image_gen"]}'` 核对组合。目录文件与具名配置独立生效。

- `agents` 每项必填字符串 `id`（同一 Runner 内唯一，且遵循上述 ID 字符范围）、`category`（有效分类 ID）、`revision`（非空字符串）。`model`、`reasoning_effort`、`description` 和 `app_server` 是可空字符串，未设模型和 effort 时不作覆盖。`capabilities` 是字符串数组，默认 `[]`，可填已验证能力（如 `image_gen`）。`app_servers` 是 launcher 对象表，默认 `{}`。不选 `app_server` 时用命令行默认 launcher；选择时须为表中已定义的 ID。所选 launcher 没有 `codex_home` 时回退到 Runner 进程的 `CODEX_HOME`。
- `inspect` 是可空对象。设置后须同时提供可解析为 Runner 本机监听 socket 的 `listen` 字符串和 Server 可达的 `http://` 基地址 `url` 字符串。示例要求 Server 同机；异机时改为可信网络可达的转发地址。inspect 供 Server 读原 Run 记录，不用于 Runner 向 Server 的同步。

已登记模型的具名 Agent 可接受新 Task 的精确模型要求。Runner 按每个 launcher 的原生 `model/list` 上报该模型支持的 effort。部署者可用只读命令 `tend agent candidates implementation '{"model":"shared","reasoning_effort":"high"}'` 核对实际候选及无匹配原因。升级 Server 时 SQLite 迁移在既有 Task 上保留空条件。带条件的首次派发需要支持该功能的 Server 和 Runner。创建 Issue 及首次开工可选 `--model` 和 `--reasoning-effort`，例如 `tend issue create "核对样例" op-1 --category implementation --model shared --reasoning-effort high`。覆盖只用于本次新 Task。 [派发契约](agent-selection.md#按-model-和-reasoning_effort-派发新-task)

**Codex home**：Router、各 Runner 及单独的研判/转交角色使用明确配置的持久独立 home。最终路径必须为绝对路径，不可与服务用户个人 `~/.codex` 或其链接目标重叠，`sessions` / `archived_sessions` 不可是软链接。按实际 launcher 在对应 home 预先登录或放置供应商配置。标准 Codex 登录方案可先在同一服务用户和 home 下运行 `CODEX_HOME=/srv/tend/runner/codex codex login status`，用 API 凭据或 wrapper 时按该 launcher 验证。Tend 不改用 ephemeral，不从个人目录回退读取。换代可沿原绑定使用同 Host 的原 home，保留它供续跑与历史读取。 [Runner 参数](../crates/tend-runner/src/main.rs) · [Runner 配置](../crates/tend-runner/src/config.rs) · [原生会话契约](codex-rollouts.md)

Runner 启动执行用 App Server 时自动追加原生交互的 `-c` 覆盖项，自定义 launcher 应原样转发。无需修改 `config.toml` 或外部控制台。部署 Agent 可在临时专用 home 用 `codex app-server --print-startup-config` 检查自定义 launcher 是否接受相同覆盖项，或初始化 stdio 连接后调用只读 `config/read` 核对有效 feature，不需提交 turn。 [覆盖项和原生会话](codex-rollouts.md#配置与保留)

### 开工与同 Host 改派

已停妥 Issue 可用 `tend issue assign #N --agent <id> --model <model>` 显式同 Host 改派，也可选 `--category`、`--reasoning-effort`、`--prompt` 或 `--no-start`。`tend issue start #N` 开工时也支持 `--agent` 和 `--category`。无需 SQLite 迁移或外部平台权限变更。用 `tend issue read #N` 查看实际领取的 Agent、Runner 和 Host，用 `tend agent candidates <category>` 核对候选。父 Owner 工具仅在 Server 公告改派能力后可用。 [同 Host 改派](agent-selection.md#同-host-改派)

## 主 Chat 私聊与 Telegram

用 `--main-channels-config /srv/tend/server/channels.json`。根对象的 `telegram` 和 `feishu` 均可省略或填 `null`，只绑定部署者自己的私聊。建议同时配 `--web-origin`，确保回执里的 Tend 链接可用。根对象及 provider 对象都拒绝未知键。配置或 token 文件变化后重启 Server。

```json
{
  "telegram": {
    "token_file": "/run/credentials/tend-server/telegram-token",
    "user_id": 123456789,
    "chat_id": 123456789,
    "forum_chat_id": -1001234567890,
    "api_base": "https://api.telegram.org",
    "proxy_url": null
  },
  "feishu": {
    "cli": "/opt/tools/lark-cli",
    "profile": "tend",
    "app_id": "cli_example",
    "owner_open_id": "ou_example",
    "chat_id": "oc_example"
  }
}
```

- Telegram 必填路径字符串 `token_file` 和 `i64` 整数 `user_id`、`chat_id`，两者必须等于同一个正整数。可空 `forum_chat_id` 如设置，须是负数 `i64` 超级群 ID。`api_base` 是 URL 字符串，默认 `https://api.telegram.org`，须含主机，不得含用户名、密码、查询或片段；可以有路径前缀。仅回环 IP 或 `localhost` 允许 HTTP，其他主机须用 HTTPS。`proxy_url` 可为空，显式值是以主机名或 IPv4 为主机的 HTTP CONNECT 代理 origin，路径只能是 `/`，不能带查询或片段。非回环 API 也可按 HTTP 客户端的代理环境配置。相对 token 路径从 Server cwd 读取，不从 JSON 所在目录读取。
- 飞书必填字符串 `app_id`、`owner_open_id`、`chat_id`。`cli` 是路径字符串，默认 `lark-cli`；`profile` 是可空字符串，未设时用 CLI 当前 profile。私聊 `chat_id` 是该 app 与本人之间的 `oc_…`，不是本人 `ou_…`。`event_mode` 可省略，默认 `"long_connection"`，用 Bot 身份接收 `im.message.receive_v1`。订阅已就绪且 CLI 报告 WebSocket 在线时约每 30 秒扫描历史。初连、重连或收到丢事件信号时立即对账，并在历史可见后补扫。未确认在线、断线或设为 `"poll"` 时约每 2 秒轮询，不需订阅事件即可用轮询。ID、权限及控制台设置见下一节。

Telegram 部署实操：

1. 部署者用 [@BotFather](https://t.me/BotFather) 准备专用 Bot，在本人私聊发送 `/start`。把 token 存在私有凭据文件，不与 webhook 或另一份 `getUpdates` 消费者共用。首次接管前可用 [Bot API](https://core.telegram.org/bots/api) 的 `getMe`、`getWebhookInfo` 核对身份及空 webhook；在 Server 未启动且无其他消费者时，用一次不带推进 offset 的 `getUpdates` 从本人私聊取 `message.from.id` 与 `message.chat.id`，不要在运行中另起消费者。Bot token 位于 API URL 内，不把真实 URL 放入日志、截图、命令历史或交付回执。
2. 若需 Issue 独立话题，部署者创建专用超级群并开启 Topics，自己须为能发言的成员。将 Bot 设为群管理员并授予管理话题（`can_manage_topics`），以通过 Tend 的 forum 校验。另授予 `can_pin_messages` 供 Tend 置顶导航，这不是 forum 校验条件。可从该群更新取得负数 `message.chat.id`；用 `getChat` 核对 `type=supergroup`、`is_forum=true`，用 `getChatMember` 核对本人及 Bot 权限。可在客户端把这个超级群整体静音。只有配置了可用的 `forum_chat_id` 才能创建独立话题。部署者在绑定私聊或配置的 forum 可用 `/new` 或 `/new <prompt>`，私聊也可点按钮。空话题等部署者在该话题发来第一条有效输入才开工。 [Bot API 置顶权限](https://core.telegram.org/bots/api#pinchatmessage)
3. 外部群的新 Issue 或已有 Issue 的定向跟进可来自部署者对 Bot 的回复、指向 Bot 用户名的结构化提及或带 `@Bot用户名` 的命令实体。要让**非管理员** Bot 收到普通消息上的 `@Bot` 提及，请在 `@BotFather` 执行 `/setprivacy` 并选 **Disable**，已加入的群须移除并重新添加 Bot 以生效。回复 Bot、明确寻址的命令、管理员 Bot 和私聊的相应收件路径不需要关闭隐私模式。Tend 不改变外部群的标题或置顶。 [Telegram Privacy Mode](https://core.telegram.org/bots/features#privacy-mode) · [Telegram 话题与外部群契约](chat-routing.md#issue-的-telegram-话题与外部群)
4. Agent 重启后只读执行 `tend chat channels main`，核对绑定、积压和未确认出站。已有 Issue 可用 `tend issue telegram-topic '#123'` 查绑定。回执不明时先在原目的地查证；确已送达才用 `tend chat channels main <delivery-id> received <provider-message-id>...` 补回执（相册按顺序传全部 ID）。确认未送达才用同入口的 `retry`。这两者会写状态，不能当只读探针。 [渠道故障对账](plans/main-chat-channels.md)

专属 Issue Topic 的同一只读命令返回 `topic_url` 和 `unconfirmed_deliveries`。部署者先在该原话题查证，进展已存在时执行 `tend issue telegram-topic '#123' reconcile progress <run-id> received <message-id>`，Tend 用该原消息收尾。没有原进展才用 `absent`。已收到结果分段时执行 `tend issue telegram-topic '#123' reconcile part <delivery-id> <part> received <message-id>`，只确认该分段。确未收到才用 `retry` 重发该分段。建议用原话题复制的 `https://t.me/c/...` 私有消息链接代替数字 ID，以一并核对目标群及链接中携带的话题。命令也会拒绝同群已登记给其他消息的 ID。可附加原操作 ID 幂等重放，命令不更改业务 Issue 状态，也不替其他目标补回执。首次升级到 schema 126 时，旧版正在运行的 Run 若有未确认的 Telegram 首发，也会保留在原绑定上。暂停同步或暂缺原 Forum 配置时不发送，显式恢复后可按原消息对账，不重发旧进展，也不改动已停妥历史。

### 飞书主 Chat 转发原图

此功能沿用主渠道配置中的飞书 `cli`、`profile`、`app_id` 和 `owner_open_id`，不新增配置字段、Runner 凭据或回调。Bot 仍负责收件与验证转发包。取图复用 Server 的飞书用户 Provider，但 OAuth 必须是**同一主会话应用下的绑定本人**。不同应用的建议 profile 的 open ID 不能用于证明该绑定，不自动切换；建议应用与主会话共用已配置的本人 profile 时，可直接复用现有授权。

部署 Agent 在 Server 服务用户下用相同的 CLI 和 profile 只读检查 `whoami --as user`。要求 `brand=feishu`、`identity=user`、`available=true`，且 `appId` 和 `onBehalfOf.openId` 与主渠道绑定吻合。用已授权样本中明确返回的直属子项 ID 精确验收，不扫描原对话或重放转发。

```sh
lark-cli --profile tend whoami --as user
lark-cli --profile tend api GET /open-apis/im/v1/messages/mget --as user \
  --params '{"message_ids":["om_EXACT_CHILD_ID"],"with_sender_name":true}'
# 在私有临时目录内执行。从匹配的原消息取原 image_key，不从转发详情取 key。
lark-cli --profile tend api GET /open-apis/im/v1/messages/om_EXACT_CHILD_ID/resources/img_ORIGINAL_KEY \
  --as user --params '{"type":"image"}' --output resource.bin
```

验收只记录原消息匹配、图片数量和类型，不将原件或 OAuth 写入日志。现有授权可用时无需做任何权限变更。若不足，由部署者在同一应用下核对消息批量回读和资源下载的用户权限，并由绑定本人完成该 Server profile 的 OAuth，私聊回读参考 `im:message.p2p_msg:get_as_user`。见下表及目标租户接口列出的等价权限。只读正文功能无需补 OAuth。原图收件共享单次 60 秒 Provider 预算，每张沿用消息资源 100 MiB 上限，同条转发接收的图片总计至多 100 MiB。未读到的图片不补发，不影响普通图片的 Bot 收件。 [飞书消息资源接口](https://open.feishu.cn/document/server-docs/im-v1/message/get-2)

## 飞书 Issue 工作群

部署者用飞书开放平台的应用机器人，开启机器人能力和应用可用范围；群自定义 webhook 机器人不能替代。建议私聊与 Issue 群用同一应用，飞书建议扫描仍可用独立应用和 profile。不要把 `cli_…`、本人的 `ou_…` 与 Bot 的 `ou_…` 混用，同一人的 open ID 在不同应用下也不同。

### 配置及身份

给 Server 同时传 `--web-origin https://tend.example.com` 和 `--feishu-issue-groups-config /srv/tend/server/groups.json`。专用群配置在没有 `--web-origin` 时拒绝启动，因为群导航要生成用户能打开的链接。长连接的 origin 不需对飞书云端开放，可用 Tailscale HTTPS（含 `tend-tsnet`）或用户浏览器可访问的本机 HTTPS origin。省略专用配置时，有 origin 的部署可继续用飞书建议的用户 OAuth profile 轮询旧群，不会启动 Bot 事件消费者。

```json
{
  "cli": "/opt/tools/lark-cli",
  "profile": "tend",
  "app_id": "cli_example",
  "owner_open_id": "ou_example_owner",
  "cq_cli": "/opt/tools/dev-lynx"
}
```

`app_id`、`owner_open_id` 是必填字符串。路径字符串 `cli` 默认 `lark-cli`，可空路径 `cq_cli` 未设时用 `dev-lynx`，`profile` 是可空字符串。省略 `intake` 或设为 `null` 都默认长连接。旧键 `discussion` 是兼容别名，新文件只写 `intake`。

- `intake.mode: "long_connection"` 默认。不需要且不接受 `verification_token`。`bot_open_id` 可省略，自动使用已验证 profile 的 Bot 信息，有瞬时错误时重试。只有已核对 app 且 Bot 信息成功返回、但缺失 open ID 时，才退回显式填写的 `ou_…`。Bot 信息提供不同的 ID 时不会接纳对应入口。
- `intake.mode: "poll"` 只运行约 30 秒历史对账及原有出站，无长连接或 webhook 群入口。
- `intake.mode: "webhook"` 保留旧入口，必填 `bot_open_id` 和非空白的 `verification_token`，要求飞书云端可达的公共 HTTPS。旧配置只有这两个字段、没有 `mode` 时仍按 webhook 运行。Verification Token 不是 App Secret 或 Tend token。

同一 Server 中，私聊和工作群在使用相同解析后 CLI、profile 和 app ID 时共用消息订阅。生产建议每个 app 只运行一份长连接消费实例。飞书长连接会竞争投递，多个进程或主机不能作为各收一份的广播。共享 app 的非生产副本应同时将私聊的 `event_mode` 和专用群的 `intake.mode` 设为 `"poll"`。

Agent 用 Server 的服务用户配置 CLI profile。若使用现有自建应用，可用 `lark-cli profile add --name tend --app-id "$FEISHU_APP_ID" --brand feishu --app-secret-stdin < "$FEISHU_APP_SECRET_FILE"`，以私有文件传 App Secret。部署者完成该 profile 的 `lark-cli --profile tend auth login` 设备 OAuth 授权，选齐下表需要的用户 scopes；也可用 `--scope "<以空格分隔的完整 scope 集>"`。用 `auth status` 检查实际授予的 scope 和续期状态。长期运行要允许 CLI 持续刷新（平台 `offline_access`），不能把一次登录成功当作续期已可用。Bot 启用权限不等于用户已经授权，用户 OAuth 也不授予 Bot 群管理员权限。 [官方 lark-cli](https://github.com/larksuite/cli)

```sh
lark-cli --profile tend auth status
lark-cli --profile tend whoami
lark-cli --profile tend whoami --as bot
lark-cli --profile tend api GET /open-apis/bot/v3/info --as bot
lark-cli --profile tend api POST /open-apis/im/v1/chat_p2p/batch_query --as user \
  --params '{"chatter_id_type":"open_id"}' --data '{"chatter_ids":["ou_example_bot"]}'
```

`whoami` 要显示 Feishu、可用的 `user`、目标应用及 `onBehalfOf.openId`，后者填 `owner_open_id`。自动识别结构化 @Bot 使用 Bot 信息的 `data.open_id` 或 `data.bot.open_id`。建议 `lark-cli >= 1.0.94`，旧版本可能省掉该字段，无法升级时可显式填同应用的 `intake.bot_open_id`。与 Bot 已有私聊时，最后一条只读查询（HTTP POST）返回的 `data.p2p_chats[].chat_id` 可用于主 Chat 私聊配置。不要填其他应用的 open ID 或将 `app_id` 当作 `bot_open_id`。 [CLI Bot 输出修复](https://github.com/larksuite/cli/pull/2601)

### 权限按调用身份配置

下表的 IM 路径均以 `/open-apis/im/v1` 开头。范围按实际启用功能申请，在开放平台分别检查应用身份和用户身份选项。平台同一接口可能列出等价权限，以接口及租户显示为准。只有 Bot 能读的群历史不会自动成为本人 OAuth 可读，反之亦然。

| Bot 身份（应用权限） | 所用 API 与平台设置 |
| --- | --- |
| 机器人身份、单聊及群可见性 | 启用机器人能力，用 `GET /open-apis/bot/v3/info` 校验。私聊及群信息读取用 `GET /chats/{chat_id}`（如 `im:chat:read` 或 `im:chat:readonly`），群成员身份用 `GET /chats/{chat_id}/members/is_in_chat`，检查群读取和成员查看（`im:chat.members:read`）及实际在群状态。 |
| 工作群创建、改名和置顶 | `POST /chats`（`im:chat:create`，请求设 Bot 为群管理员），`PUT /chats/{chat_id}`（`im:chat:update`，仍需实际群权限），`POST /chats/{chat_id}/top_notice/put_top_notice`（`im:chat.top_notice:write_only`，这是群置顶，不是消息 Pins API）。既有群由群主授予操作权限。 |
| 发消息、按原消息回复、编辑导航/回执 | `POST /messages`、`POST /messages/{message_id}/reply`、`PUT /messages/{message_id}`。使用 `im:message:send_as_bot`（或 API 列出的等价发送权限）及 `im:message:update`，Bot 在目标群中且可发言。 |
| 消息回读及事件 | `GET /messages`（含当前绑定/话题的历史）、`GET /messages/{message_id}`（确认父消息）。读权限如 `im:message:readonly`，群内完整历史和普通收件还须 `im:message.group_msg`；仅 “群聊中 @ 机器人” 不覆盖普通工作群。私聊消息事件用 `im:message.p2p_msg:readonly`。平台对入群前历史的可见性仍由群和应用设定。 |
| 图片、文件与表情 | `POST /images`（群头像及消息图片）、`POST /files`、`GET /messages/{message_id}/resources/{file_key}`（私聊附件），使用 `im:resource` 及已有消息读取权限。消息表情用 `GET/POST /messages/{message_id}/reactions`、`DELETE /messages/{message_id}/reactions/{reaction_id}`，开通 `im:message.reactions:read` 和 `im:message.reactions:write_only`。 |

| 本人身份（`lark-cli` 用户 OAuth） | 所用 API 与场景 |
| --- | --- |
| 搜索与批量回读 | `POST /messages/search`（`search:message`）搜群及话题回复，建议扫描还查全局明确 @ 本人；`GET /messages/mget` 批量回读原文。`GET /messages` 读取群或话题历史。授予 `im:message:readonly` 及 `im:message.group_msg:get_as_user`；若扫描/读取本人私聊，再给 `im:message.p2p_msg:get_as_user`。Owner 按需读和建议扫描共享本人身份，但群范围由 Feishu 对该身份的可见性决定，显式读取不套用建议扫描筛选。 |
| 群信息、成员资格、本人单聊定位 | `GET /chats/{chat_id}`、`GET /chats/{chat_id}/members/is_in_chat`，授权群信息读取（如 `im:chat:read`）和成员查看（`im:chat.members:read`）。`POST /chat_p2p/batch_query` 为本人身份查询单聊，用于定位绑定私聊以及回执恢复，确认 profile 可查目标 Bot 的 P2P 会话。 |
| 为评审群邀请专属应用 | 只在评审群发现路径，以本人身份 `POST /chats/{chat_id}/members`，需 `im:chat.members:write_only`（或 API 列出的等价群权限）及本人群内邀请权。平台审批中保留原邀请，需管理员处理时由部署者跟进。建议扫描 profile 不需要此写权限，不需要用户代发消息权限。 |

用 `lark-cli schema im.chats.get`、`lark-cli schema im.chat.members.create` 核对安装版的权限声明。检查现有群时分别用 `--as user` 和 `--as bot` 请求 `GET /open-apis/im/v1/chats/<oc_chat_id>/members/is_in_chat`；用消息列表 API 对一个已授权群读取一页（`--params '{"container_id_type":"chat","container_id":"oc_example","page_size":1}'`）。这些检查不邀请成员、不发布消息。 [飞书历史权限](https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/reference/im-v1/message/list) · [应用机器人权限与外部群](https://open.feishu.cn/document/develop-robots/add-bot-to-external-group?lang=zh-CN) · [官方 CLI 搜索权限](https://github.com/larksuite/cli/blob/main/shortcuts/im/im_messages_search.go) · [运行期调用](../crates/tend-server/src/feishu/issue_group_provider.rs) · [私聊媒体](../crates/tend-server/src/main_channels/feishu/media.rs)

### 实时事件、回调与一键群入口

1. Agent 先启动使用长连接配置的 Server，让它通过 `lark-cli event consume` 建立在线 WebSocket。Tend Server 不读取或存储 App Secret，只有 CLI profile 管理应用凭据。
2. 部署者在飞书开放平台的事件与回调中选择「使用长连接接收事件」，启用 `im.message.receive_v1`。仅接主 Chat 私聊时到此即可。接入群时还需群普通消息权限和 `im.chat.member.user.added_v1`、`im.chat.member.user.deleted_v1`，后两种事件使 Server 的单人群观察失效。设置一键建群时，订阅 `application.bot.menu_v6`，在机器人菜单配置事件 key `tend:new_issue`（也识别 `new_issue_group`），并选「使用长连接接收回调」订阅 `card.action.trigger`。 [卡片回调设置](https://open.feishu.cn/document/event-subscription-guide/callback-subscription/callback-overview)
3. 部署者提交并发布应用版本，完成租户要求的审批。只在控制台保存草稿不算上线。Agent 在 Server 服务用户下检查 CLI 订阅、私聊绑定及已有群状态。核对当前应用的消息订阅及所启用的成员、菜单和卡片键。CLI 显示本地消费者在线不代表上游连接正常或控制台订阅已发布，仍需从飞书发送实际私聊消息核对收件。

   ```sh
   lark-cli --profile tend event status --current --json
   tend chat channels main
   tend issue feishu-group '#123'
   ```

   未指定 profile 的部署可去掉 `--profile tend`。
4. 本人可在绑定私聊用 `/new` 或 `/new <prompt>`，也可用工作群应用的机器人菜单或卡片按钮。**从已绑定的私聊发命令，回执回该私聊**，即使私聊和群由不同应用承接。同 app、同本人身份且回调已启用时，绑定私聊的建群回执带「+ 新建会话群」按钮。**菜单或卡片点击发起的建群**由群应用 Bot 私信该应用下的部署者，回执不会转给另一应用的主 Chat 私聊。空会话先建私有群，由部署者在原群的首条非空消息定目标并启动 Task；普通待安排 Issue 不因群消息开工。

若显式使用 webhook，部署者改选「将事件发送至开发者服务器」，将事件订阅和卡片回调均指向飞书可达的 `https://tend.example.com/api/v1/feishu/group-events`。Tend 接收未加密 v2 JSON（不解密 Encrypt Key 包装），以 `header.token` 及 `header.app_id` 校验普通事件。URL 验证用 `type: "url_verification"`、`token` 和 `challenge`，不需要 Tend Bearer，不经 Web 登录。以下只读验证预期返回 `{"challenge":"tend-check"}`。长连接和轮询下，此路由返回 404。同一 app 的事件订阅仍配置成 webhook 时，私聊用 `event_mode: "poll"` 保留约 2 秒的历史轮询。

```sh
jq -c '{type:"url_verification", token:.intake.verification_token, challenge:"tend-check"}' \
  /srv/tend/server/groups.json |
  curl -fsS -H 'Content-Type: application/json' --data-binary @- \
    https://tend.example.com/api/v1/feishu/group-events
```

兼容性：推荐 webhook 使用上面列出的 v2 入口。解析器也接受 v2 信封内的 `card.action.trigger_v1`，以及没有 `schema`（或为 `null`）、有顶层 `action` 对象的旧式卡片回调。旧式回调核对顶层 `app_id` 和 `verification_token`（缺键时用 `token`）；菜单/卡片还校验操作者和事件/操作标识。旧式回调若用 `token` 充当验证凭据，不能同时用它当操作标识。

专属工作群和已激活的外部协作群由长连接或已配置的 webhook 即时收件，也按原飞书消息 ID 周期补收与去重。仅轮询模式同样支持评审群激活。自动发现的 Codebase MR 群完成入群后显示 `dormant`，部署者首次结构化 @Tend 后才收件。手动绑定经群类型和成员检查后直接激活。外部协作群不设导航、不发进展气泡。已绑定群的 Owner 回读默认优先走 Bot，显式读取其他群、话题和原消息可走本人身份，均不改变群收件状态。 [群收发](chat-routing.md#issue-的飞书关联群)

想集中查看又不被工作群打扰，可在飞书客户端创建消息标签规则，匹配群标题中的 `· Tend` 并开启「免打扰」。这不影响 Tend 收件，也不修改群设置。

### 既有群就地接替与只读验收

**Tend 自建的专属工作群**可在原群接替。先把新 Bot 加入这些群，确认本人及新 Bot 都在群、Bot 可发言与置顶，且新用户 profile 可读原导航、群历史及话题。用旧桥核对未确认出站后，保持同一 Server DB，带 `--web-origin` 和专属群配置重启。切换不换群、不重置 Issue 或游标；新 Bot 在原群发布自己的导航并请求置顶。用 `tend issue feishu-group '#123'`（不加 `create`、`bind` 或 `stop`）核对绑定、激活和导航，在飞书查实际链接与置顶，再由部署者移除只用于旧桥接的机器人。

**回调接入的外部群**绑定原应用、本人和 Bot 身份，把新 Bot 加进群不能迁移绑定。若这些绑定还要继续工作，保留原群桥接身份，不用新 profile 替换它。手动绑定、提及接入的外部群及评审群都不参与专属工作群导航接替，不期待新置顶。外部群用同一条只读命令核对绑定与已有收发记录，按原 Bot 可见范围核对来源；评审群看 `review_groups` 的状态、`activated_at_ms`、`activated_by_message_id` 及已有出站。 [接替契约](plans/issue-group-identity.md) · [渠道路由](chat-routing.md#issue-的飞书关联群)

停止同步使用 `tend issue feishu-group <issue> stop [<oc_chat_id>]`。未指定群时先停止未停止的非评审绑定，再尝试唯一的评审绑定；有多个评审绑定时按返回的群 ID 指定。已发起的出站可完成，Stop 提交后不会为该绑定再发起新发送。

## 飞书建议

可单独启用 `--feishu-suggestions-config /srv/tend/server/suggestions.json`。建议读的是本人 `lark-cli` OAuth 的可见群及人对人普通私聊，不需 Bot 写入或事件回调。按上表授权搜索、消息批量读、历史及群信息，使用 `lark-cli --profile tend-scan whoami` 核实该应用下的 `onBehalfOf.openId`。

仅配置飞书建议也可以使用 Owner 的 `tend_read_group_source`。同时配置两种入口时，按需本人读取用建议配置的 profile，否则用 Issue 群配置的本人 profile。关键词检索需要本人身份，普通历史和精确回读也可按各自顺序使用已配置的群 Bot。部署 Agent 在 Server 上用相同 profile 执行上面的 `whoami` 和历史验收，再以 `lark-cli api POST /open-apis/im/v1/messages/search --as user --profile tend-scan --params '{"page_size":1}' --data '{"query":"已知关键词","filter":{"chat_ids":["oc_example"]}}'` 验收搜索。若返回 `feishu_user_auth_unavailable`，由部署者为 Server 的 profile 恢复授权，不要求各 Runner 单独登录。 [Owner 飞书读取](agent-tools.md#按需读取飞书原文)

```json
{
  "owner_open_id": "ou_scan_owner",
  "cli": "/opt/tools/lark-cli",
  "profile": "tend-scan",
  "agent": {
    "id": "FeishuTriage",
    "home": "/srv/tend/feishu-assessment-home",
    "cwd": "/srv/tend/feishu-assessment-empty",
    "program": "codex-ark",
    "model": "deepseek-v4.1-flash",
    "reasoning_effort": "high",
    "timeout_seconds": 120
  }
}
```

`owner_open_id` 是必填字符串，`profile` 是可空字符串，路径字符串 `cli` 默认 `lark-cli`。`agent` 是可空对象，未设时仍扫描明确提及和普通私聊，不运行研判 Agent。开启研判时须给字符串 `id`、已存在的独立 `home` 路径和另一个已存在的空 `cwd` 路径。两个目录不能互相包含，不能与 Router home 重叠，`home` 不得等于 Server 进程的 HOME。相对路径按解析后的 JSON 文件目录解析。隔离进程将 `HOME` 设为配置的 `home`，显式 `CODEX_HOME` 为其下真实的 `.codex-ark`，提前准备 launcher 的独立登录和配置。上面路径字符串 `program`、字符串 `model` 和 `reasoning_effort`、整数 `timeout_seconds` 为默认值，超时允许 1–3600 秒。扫描默认 180 秒间隔，不占 Runner，CLI 调用由独立进程监督，平台文本时间用 UTC。用正式已安装的实际 CLI，不能依赖运行时下载二进制的包装器。

`tend feishu-suggestions list` 查上次扫描和来源缺口，`tend feishu-suggestions read <oc_chat_id>` 查已保存的群看板，`tend feishu-suggestions --help` 查操作范围。首次迁入群看板以切换时刻作为新收件下界，保留既有冻结交付和群忽略规则。

普通私聊使用同一个已验证的本人 OAuth profile。应用及用户须允许 `search:message`（带 P2P 和时间过滤的 `POST /open-apis/im/v1/messages/search`）、`im:chat:read`（`POST /open-apis/im/v1/chats/batch_query` 核实人对人私聊）及消息读取权限 `im:message:readonly`、`im:message.p2p_msg:get_as_user`（`GET /open-apis/im/v1/messages/mget`）。部署者在开放平台开通缺失的权限并用该 profile 完成本人 OAuth，Agent 无需扩大到 Bot、发送权限或他人凭据。用服务用户执行以下只读检查，其中时间替换为已授权且有代表性消息的短窗口，内容和实际 ID 留在服务环境，不贴到日志或报告。

```sh
lark-cli --profile tend-scan auth status
lark-cli --profile tend-scan im +messages-search --as user --chat-type p2p --sender-type user \
  --start "$WINDOW_START_ISO" --end "$WINDOW_END_ISO" --page-size 1
tend feishu-suggestions list | jq '.scan.peer_dm'
```

搜索快捷命令的附加 reaction 权限或环境用法不作为 Tend 的权限要求。安装版提供 `--no-reactions` 时可用于上述只读预检，或直接用原生接口分步检查。建议页面现有扫描时间和缺口来自旧的全局 @ 扫描。核对普通私聊请使用 CLI 列表的 `scan.peer_dm.start_at` 和 `checkpoint_at` 查看首启下界与最后完整窗口。初始水位在首次启动已配置建议扫描的 Server 时写入，即使授权检查失败也不会在重启时前移。无成功窗口时 `checkpoint_at` 为空。权限不足或未完整返回分页、会话核实或消息时，`gap` 保留故障类型，私聊水位不推进，不影响既有群 @ checkpoint。空页只表示该 profile 在该窗口没有返回可见记录，不证明全租户或不可搜索消息已覆盖。 [建议契约](feishu-suggestions.md) · [配置解析](../crates/tend-server/src/feishu.rs) · [研判进程](../crates/tend-server/src/feishu/agent.rs)

## 外部研发平台

由 Server 服务用户读取已关联或已明确登记的对象。为该用户提供可续期、覆盖目标仓库/记录的凭据。不要求给采集进程合入、重试或写代码权限。实际 Repo clone/fetch 则由 Runner 的 Git 身份负责。下表命令为已有认证的只读检查，按实际 repo、PR/MR 和 SHA 替换示例变量。凭据失效先由部署者授权，不从交互式 Agent 的个人态推断成功。

| 入口 | 认证与只读核对 |
| --- | --- |
| GitHub `--github-cli`（默认 `gh`） | 配置 Server 服务用户的 GitHub CLI 登录，或注入访问 `github.com` 对应 Repo 的 `GH_TOKEN`。需读 PR（含 mergeable）、审阅、head commit、检查和状态；精确 workflow attempt 还需对应仓库的 Actions 只读权限（使用细粒度凭据时分别核对 base/head 仓库的实际可读范围）。用 `gh auth status --hostname github.com`、`gh pr view "$PR" -R "$GH_REPO" --json number,headRefOid,mergeable,reviewDecision,latestReviews,statusCheckRollup`，以及 `gh api "repos/$GH_HEAD_REPO/commits/$HEAD_SHA/check-runs" --jq '.total_count'` 核对。对已登记轮次用 `gh api "repos/$GH_REPO/actions/runs/$RUN_ID/attempts/$ATTEMPT" --jq '{id,run_attempt,head_sha,status,conclusion,pull_requests}'` 只读验收。Server 通过 `gh api graphql` 和 REST 查询，子进程禁用交互提示。 |
| Lynx Codebase `--codebase-cli`（默认 `bytedcli`） | 按部署使用的身份授权 `bytedcli auth login`，用 `bytedcli --json auth status`、`bytedcli --json codebase mr get "$MR" -R "$LYNX_REPO"`，`bytedcli --json codebase mr status "$MR" -R "$LYNX_REPO"`，以及 `bytedcli --json codebase checks mr "$MR" -R "$LYNX_REPO" --commit "$HEAD_SHA" --no-step-logs` 检查。Server 固定调用 `--json codebase`，关闭自动升级。只需 MR、评论与检查读权限。 |
| CQ build/节点 `--cq-cli`（默认 `cq`） | 为 Server 安装认证后的 CQ CLI，使用该 CLI 支持的 SSO 登录（如 `cq login`）或服务管理 wrapper 提供续期的只读凭据。用 `cq job build-changes --build-id "$CQ_BUILD_ID" --json` 核对 build 与 MR。Server 仅按已登记 MR 与精确 build ID 轮询（600 秒），失败节点不是整轮结束，也不会重试 CQ。用 `tend pr watches <issue>` 查下次轮询和读取错误。 |
| CQ 评审群发现（群配置的 `cq_cli`，默认 `dev-lynx`） | `dev-lynx auth login` 为 service 身份建立授权。用 `dev-lynx cq change show --repo "$LYNX_REPO" --change "$MR"` 核对 `Web URL`、`External ID` 和 `Review Groups`。该入口只读 MR 的群关联，实际入群是前述飞书用户 OAuth 流程。不要把接受 `cq` 前缀的 `dev-lynx` 直接填作 Server 的 `--cq-cli`，后者传入的是 `job …`。 |

Runner 可用 `git ls-remote origin HEAD` 从目标 clone 只读核对访问。 [GitHub 查询](../crates/tend-server/src/github.rs) · [GitHub CLI 环境](https://cli.github.com/manual/gh_help_environment) · [Codebase 查询](../crates/tend-server/src/codebase.rs) · [CQ build](../crates/tend-server/src/cq.rs) · [评审群发现](../crates/tend-server/src/feishu/issue_groups/discovery.rs)

## 运行期环境变量

以下区分 Tend 直接读取、传给依赖/子进程的环境，以及测试变量。变量按进程环境读取，修改 systemd `EnvironmentFile` 或在另一个 shell 里 `export` 不会改变正在运行的服务。

| 变量 | 使用方 | 取值、默认和作用 |
| --- | --- | --- |
| `TEND_TOKEN` | Server、Runner、CLI、两个 Runner 辅助脚本（退役的 `adopt` 本地阶段不需 API） | 共享 Bearer，无默认，设非空。Server 用其派生 Web 会话凭据代次。Router/Runner 原生执行、飞书与研发平台采集不应使用此 token，相关子进程启动边界会剥离它。 |
| `TEND_URL` | Runner、CLI、两个 Runner 辅助脚本的网络操作 | Server 基地址，默认 `http://127.0.0.1:8832`。不控制 Server 监听。升级时必须与前驱实际使用的地址一致。 |
| `CODEX_HOME` | Server、Runner 及各自 Codex 进程，升级脚本捕获原绑定 | 绝对的专用路径，无个人目录默认。Router launcher 的 `codex_home` 优先，Runner 也可按具名 launcher 覆盖，飞书研判进程由 `agent.home` 定位其独立 home。 |
| `TEND_AGENT_CONFIG_RELOAD_SECONDS` | Server、Runner | 正整数秒，默认 60。控制部署分类和 Runner inventory 的检查间隔，不控制 Router `SIGHUP` 或平台轮询。 |
| `TEND_WORKSPACE_RETENTION_DAYS` | Server | 正整数天，默认 30。到期为已验证的 Cargo target 缓存签发保留期回收，保留 worktree 及目标外文件。不等于整 workspace 自动删除。只读 `tend workspace preview <issue>`、`tend workspace stats`（180 天统计）核验。 |
| `TEND_ROUTER_CREDENTIAL_HEADERS` | Server Router | 追加凭据头名，逗号分隔、不区分大小写、空项忽略。内置 `Authorization`、`Proxy-Authorization`、`Cookie`、`Api-Key`、`X-Api-Key`、`X-Auth-Token`、`X-Goog-Api-Key`、`Ocp-Apim-Subscription-Key`。其余自定义头值默认参与路由兼容判断；同表内仅大小写不同的头名不能给冲突值。 |
| `TEND_ROUTER_CREDENTIAL_QUERY_PARAMS` | Server Router | 同样追加凭据参数名。内置 `key`、`api_key`、`api-key`、`access_token`、`token`、`signature`、`sig`、`password`、`x-amz-signature`、`x-amz-credential`、`x-amz-security-token`、`x-amz-date`、`x-amz-expires`，其余影响路由身份。只填名称，不填值。 |
| `TEND_SQLITE_TIMING` | Server | 仅设为 `1` 时启用 SQLite 定向计时，诊断收件、Attention 和 Runner 写事务的锁等待、事务或提交耗时。默认关闭。 |
| `PATH`、`HOME` | 本机服务及 launcher/CLI | 裸程序名、服务用户配置/登录及个人 Codex home 排除检查。升级脚本保留前驱 PATH、cwd 及默认 Codex home；仍须用原服务环境提供其余 launcher 所需变量。 |
| `ARK_API_KEY`、`SSL_CERT_FILE`、`SSL_CERT_DIR`、`HTTPS_PROXY`、`NO_PROXY` | 飞书隔离研判子进程 | 清空继承环境后，仅把存在的这些变量与 `PATH` 传给进程，并显式设置专用 `HOME`、`CODEX_HOME`。其他需要的认证配置留在该 launcher 的独立 home。 |
| `GH_TOKEN`、`GITHUB_TOKEN` | `gh` 的可选凭据 | 不是 Tend 鉴权，Router 不继承。Server 给其 GitHub 调用设置 `GH_PROMPT_DISABLED=1`。 |
| `ALL_PROXY`、`all_proxy`、`HTTPS_PROXY`、`https_proxy`、`HTTP_PROXY`、`http_proxy` | Telegram HTTP 客户端（ureq） | 配置未显式指定代理时，非回环调用允许代理环境；回环调用关闭该探测。显式 `proxy_url` 优先。 |
| `TS_AUTHKEY`、`TS_AUTH_KEY` | Tailscale tsnet 库 | 第一个非空值生效，`TS_AUTHKEY` 优先。首次入网可提供普通 auth key；无 key 时可按日志完成交互注册。节点身份保存在 `--state-dir`，不是 Tend token。已有登录通常忽略新 key。 |
| `TS_CONTROL_URL` | Tailscale tsnet 库 | 仅在 `--control-url` 为空时用，均未设置时使用默认控制服务。 |
| `TSNET_FORCE_LOGIN` | Tailscale tsnet 库 | 默认关闭。设 `1` 可在节点已有登录时强制进入登录流程。常规重启不需要设置。 |

本 wrapper 的入网路径是现有节点状态、普通 auth key 或交互登录。不提供直接用 OAuth client secret 换 key 所需的标签配置，也没有接入 WIF resolver。 [锁定版本的 tsnet 实现](https://github.com/tailscale/tailscale/blob/v1.104.1/tsnet/tsnet.go)

程序自己设置的子进程环境包括 `BYTEDCLI_NO_AUTO_UPGRADE=1`、`GH_PROMPT_DISABLED=1`、部分 Git 调用的 `GIT_TERMINAL_PROMPT=0`、`GIT_NO_REPLACE_OBJECTS=1`、`GIT_NO_LAZY_FETCH=1`、解析用的 `LC_ALL=C` 及飞书/原生读路径的 `TZ=UTC`。不要求部署者设置这些内部值。Router 原生 TOML `env_http_headers` 可以另外指向部署自行定义的变量，Linux 从原生 writer 验证其值；它们不是 Tend 预置变量。 [凭据兼容实现](../crates/codex-app/src/router_session.rs) · [隔离子进程](../crates/tend-server/src/feishu/agent.rs) · [tsnet 首次入网](https://tailscale.com/docs/features/tsnet/how-to/create-basic-tsnet-app)

全仓里的其他 `TEND_*` 不作为服务选项。`TEND_NO_UPDATE` 是 Router 内部文本标记，不是环境变量；`TEND_ACTIVITY_302_FIXTURE`、`TEND_REQUEST_PRICING_FIXTURE_DB`、`TEND_REQUEST_START_FIXTURE_DB`、`TEND_TOKEN_USAGE_BENCH_DB` 是 Rust 测试导出，其他如 `TEND_FIXTURE_*`、`TEND_WEB_TEST_*`、`TEND_*_SCREENSHOTS`、`TEND_HOST_ID` 分属测试、设计预览或 README shell 示例。打包的 `GITHUB_SHA` 是 CI 修订标识，不是运行参数。

## 配置生效速查

Agent 修改文件时用同目录临时文件（保留服务所需权限），校验完整 JSON 后原子 rename，再按下表操作。换配置路径、服务环境或二进制不是更新原文件内容。

| 改动 | 生效方式 | 只读验收 |
| --- | --- | --- |
| Server 邻近 repo 描述文件 | 下次 Router 查询读取。 | 通过 Router repo 目录看描述或 `description_warning`。 |
| Server 原分类文件内容、Runner 原 JSON 的 `agents` / `app_servers` | 自动，默认每 60 秒检查，Runner 随正常同步发布。退役分类须写入有效数组，删除文件不会停用。无效更新保留最后成功快照。新任务用新目录，已受理任务保留原 launcher/Agent 执行版本。 | `tend agent categories`、`tend agent candidates <category>`。 |
| 原 `router.json`、Router 原生 TOML/可由 launcher 重新加载的凭据文件 | 发 `SIGHUP` 给 Server 主进程，如 `systemctl kill --kill-who=main --signal=HUP tend-server.service`（用户 unit 加 `--user`）。不是重启，也不更改启动参数。 | 读 Server 日志和 `tend agent list`。 |
| Server 启动参数（含配置路径、`--router-cwd/name/model/effort`、Web origin、外部 CLI 路径）、`--web-dir` 的软链接新目标、主渠道和两份飞书配置内容、Telegram token 文件，或 Server 环境 | 正常重启 Server。新 `TEND_TOKEN` 启动时同时切换 CLI、Runner 凭据。飞书平台权限/事件变更另需完成发版与 OAuth，不靠重启授予。 | `tend agent list`、`tend chat channels main`、`tend issue feishu-group <issue>`、`tend feishu-suggestions list`，按启用功能选用。 |
| Runner 二进制/代际升级 | 用目标归档 `bin/tend-runner-upgrade` 同机接替，默认保留前驱配置，只能按助手接口指定后继 inspect 端点。 | `tend runner list`、`tend runner retirement <旧 ID>`，查已保存的历史。 |
| Runner 非热加载字段（如 repo、slot、inspect、workspace、身份、启动参数或进程环境），或 inventory 相对路径基准 | 需要新进程。常规接替脚本不是任意改配置的入口：除 inspect 端点外，按变更的身份/存储边界单独安排配置迁移，不偷改接替状态或正在执行的前驱配置。 | 比对注册的 Host、Runner、repo、slot、inspect；同机接替必须保留原工作和原件路径。 |
| tsnet flags、节点运行环境；CLI 的 URL/token | 独立重启 tsnet，保留节点状态；CLI 在下一次调用读取新环境。 | 复查 HTTPS、可信通道与 `tend runner list`。 |

## 升级与迁移

### Server 版本升级

先留可恢复的 SQLite 备份及对应二进制、配置、交付副本。用旧服务的 `tend server upgrade-check <目标协议代>` 预检，目标协议 `N` 是正 `u32` 整数，兼容范围为 `max(1, N−1)` 到 `N`（含两端）。包括离线/退役前收尾在内的不兼容 Runner 会阻塞。目标版本的协议代见 `RUNNER_PROTOCOL`。确认 `allowed` 为真后，保持 Runner 已领取工作继续执行，切换单一 Server 服务到目标版本，让 Server 按程序自动迁移原库。重启后查 API、Runner 注册和积压。不要让旧 Server 打开新版本已迁移的库；版本回退须按快照的恢复范围决策。 [兼容窗口](server-runner.md#server-升级兼容窗口) · [协议常量](../crates/protocol/src/runner.rs)

Server schema 114 随常规启动自动迁移飞书进展记录。它保留升级前未确认的发送及原消息 ID，后续由 Server 在相关会话和话题历史中核实，不要求部署者改配置或应用权限。可对 Server 库执行 `sqlite3 -readonly /srv/tend/server.sqlite 'PRAGMA user_version;'` 核对 schema 版本，并用 `tend issue feishu-group <issue>` 核对原群绑定。

Server schema 115 随启动迁移，为首次创建的专属群保存历史队列边界和分段发送的查证位置。已有绑定沿用原投递进度和消息回执。使用上面的只读命令核对版本和绑定。

Server schema 117 随启动事务自动为 Issue 动态创建并补齐当前可见位置的稀疏索引。大库首次启动可能需要更多时间。不改原动态、Runner 协议、平台权限或部署配置。用 `sqlite3 -readonly /srv/tend/server.sqlite 'PRAGMA user_version;'` 核对返回 `117`。旧 Server 不应直接打开已升级的库，回退沿用上述快照约定。

Server schema 119 随启动迁移。既有 Codebase MR 群回到静默状态，保留已交付的原文和回执。阻止其旧未消费输入继续派发，仅由这些输入造成的未开始接续仍按原任务发停止命令。较旧 Runner 已收到的输入与 Steer ID 不删除，已经发生的 Run 启动或 Steer 回执仍可重放。已激活的手动或提及绑定保留出站队列。旧版已准备的单条或分段发送保留原请求键与父消息，并沿 v117 的定位方式查证重试。未保存话题时查询原父消息当前的归属，无法恢复未记录的历史首发选项，查证失败则稍后重试。飞书和 Telegram Issue Topic 中未确认的旧静默标记不再发送，原文和已确认回执不删。新飞书出站走群主线。部署者须在每个要继续工作的评审群重新结构化 @Tend。无需新增权限。用上面的只读 SQLite 命令核对版本 `119`，再用 `tend issue feishu-group <issue>` 查激活状态。

Server schema 122 随启动迁移，位于递归 Issue 树的 schema 121 之后。既有排程及已记录发生点的飞书 Run 停妥通知默认关闭。升级不修改排程规则、游标、权限或 Runner 配置。需要同步某条排程时，由部署者在主 Chat 明确开启。使用 `tend issue schedules <issue>` 只读核对 `group_notify`，使用 `tend issue feishu-group <issue>` 查看原专属群绑定。用上述只读 SQLite 命令核对版本 `122`。旧 Server 不应直接打开升级后的库。

Server schema 124 随启动事务分批重算开放 Issue 的看板投影，不补写未知的历史入列时间，不改变任务、停放或排期。部署者不需要修改配置或平台权限。用上述只读 SQLite 命令核对版本 `124`，并用 `tend issue list --scope=all` 核对已开工、未停放且无排期的空闲 Issue 显示等待中。旧 Server 不应直接打开升级后的库。

Server schema 125 随启动迁移，保留既有 Attention 与历史输入，不回溯扫描留言。此后新收到的经验证部署者 Issue 留言可自动撤回符合条件的普通 Attention。无需更改配置或平台权限。旧 Runner 仍可按协议窗口同步，随同升级 Runner 才能根据输入中的 `cleared_attentions` 停止等待并在接续回合看到原问题。可用上述只读 SQLite 命令核对版本 `125`，用 `tend attention read <chat-id> <attention-id>` 对照 `withdrawal.feedback_message_id` 与 `tend issue messages <issue>` 的原留言。

Server schema 126 随常规启动迁移，记录新的 Run 结案意图和飞书完成编辑的重试证据，不补造旧 Issue 的结案记录。无需修改 Runner 协议、配置或平台权限。用上述只读 SQLite 命令核对版本 `126`，用 `tend issue read <issue>` 和 `tend issue messages <issue>` 核对同一次结案及终答。旧 Server 不应直接打开升级后的库。

Server schema 127 随启动为飞书保存新进展占位的群收件水位，以及进展和报告分段回执中的原发送时间。保留旧进展的原消息、回执和结算状态，不补写未知历史位置。无需修改 Runner 协议、配置或平台权限。用上述只读 SQLite 命令核对版本 `127`，用 `tend issue feishu-group <issue>` 或 `tend issue telegram-topic <issue>` 核对原绑定。

Server schema 128 随启动为已关联的 GitHub PR 和 Codebase MR 建立人工批准观察基线，不补发升级前的批准。无需新增凭据或写权限。Agent 先按上表核对 Server 身份可读取当前 head 和审阅，再用只读 SQLite `PRAGMA user_version` 核对版本 `128`，用 `tend pr list <issue>` 核对当前 `review` 与 `approved_by`。Runner 正常有序同步后自动协商 `review_watches`，旧 Runner 仍能继续原工作。

Server schema 131 随常规启动自动迁移，在主 Chat 渠道映射中保存飞书合并转发的只读引用标记。旧映射和旧待决引用默认为未标记，保留原消息、绑定、游标和回执，不回放历史。无需新权限、配置或 Runner 协议。部署 Agent 可用 `sqlite3 -readonly /srv/tend/server.sqlite "PRAGMA user_version; SELECT name,dflt_value FROM pragma_table_info('main_channel_map') WHERE name='feishu_forward';"` 核对 schema 至少为 131 且该字段默认值为 0。旧 Server 不应打开迁移后的库，回退沿用本节的快照恢复范围。

Server schema 132 随常规启动迁移，保存部署者结束评阅并结案的事实，不补写旧结案。现有凭据和平台权限不变。可用 `tend issue read '#123'` 只读检查 `user_close`，已登录 Web 和 CLI `tend issue close '#123' <review-attention-id>` 共用 Server 门禁。由于结案没有执行输入，随常规升级 Runner 后，下一条真实接续输入才附带已结束的评阅事实。旧 Runner 忽略这项附带元数据，仍可正常同步与接续。迁移后用只读 SQLite `PRAGMA user_version` 核对至少为 132，回退沿用本节的快照约定。

### Runner 常规同机接替

1. 先确认 Server 支持共享接替预算和退役确认，`tend runner list` 可见前驱在线、`execution_slot_limit` 和 `host_data_policy: 1`。首次接替要求前驱配置里的 `slot_limit` 大于 0，且注册记录里的 `successor` 为 `null`；已有接替则按原 journal 恢复。解出目标 main-build，保留完整 `bin/` 与 40 位提交 `REVISION`，不覆盖前驱二进制。必须在前驱所在 Linux 主机、相同服务用户和 PID 命名空间运行，保持前驱运行。
2. 不要让 supervisor 在前驱正常 drain 退出后再拉起它。systemd 的旧 unit 若会在正常退出后重启（如 `Restart=always` 或 `Restart=on-success`），用 `systemctl edit <旧 unit>` 写入下面的 drop-in，再执行 `systemctl daemon-reload`（用户 unit 两条命令均加 `--user`），**不要重启前驱**。可用 `systemctl show <旧 unit> -p Restart -p ActiveState` 核对。系统级 unit 或其他 supervisor 的启动项由部署 Agent 管理。可由助手清理的用户 unit 范围见下文。

   ```ini
   [Service]
   Restart=on-failure
   ```

3. 在原服务环境（`TEND_TOKEN`、`TEND_URL`、Codex/launcher 凭据）执行目标归档的命令。`--config` 和 `--db` 必须解析到前驱实际配置和数据库，建议传它们的绝对真实路径，避免用后来指向别处的软链接。下面示例为前驱已有 inspect 的情况；若前驱未启用且后继也不需启用，可省略两个 inspect 参数。两参数必须成对提供；监听地址和 Server 可达 URL 均不能与前驱相同，比较 URL 时忽略尾斜杠。脚本等待默认 3600 秒，必要时用正整数 `--timeout <秒>` 调整。

   ```sh
   /opt/tend/releases/next/bin/tend-runner-upgrade \
     --config /srv/tend/runner/runner.json --db /srv/tend/runner/runner.sqlite \
     --inspect-listen 127.0.0.1:9884 --inspect-url http://127.0.0.1:9884
   ```

4. 脚本核对前驱库及实际进程，从原配置派生新 ID、独立库和 standby 后继，保持 Host、repo、Agent、原 workspace 根与 launcher 环境。若前驱未配 workspace 根，脚本按**前驱原始 `--db` 参数和原 cwd** 推导既有 `.runs`，即使这个参数是软链接也不改用数据库的真实路径推导。后继由助手直接启动，首次同步成功并写入助手创建的就绪文件后才登记接替。**在前驱退役之前，不要用 systemd 或手动另起同一后继。**两代共用前驱原有 slot 预算。前驱已启动的 Run 自然停妥，待续工作沿原领取、workspace 和相容的原生线程归后继。只有 Server 确认 drain、前驱实际退出、后继在线后，才迁移/核验原件、登记退役并清理旧代私有文件。不要求人为派发新任务等退役。
5. 核对 `tend runner list` 中后继在线、前驱退役，`tend runner retirement <旧 ID>` 中最终确认和原件情况，以及脚本 JSON 的 `state: "retired"`。核对返回的后继 config、db、cwd 和 `journal`，将后续服务恢复指向同代原参数，避免服务管理器误拉起前驱或重复启动后继。若开启 inspect，可用 `tend run rollout <原 run ID>` 核对历史读取。

脚本解析 `--config` 和 `--db` 的真实路径后，把 `<真实 DB 文件名>.upgrade/` 放在**真实前驱 DB 同目录**，不是 DB 参数软链接所在目录。保留原目录里的 `upgrade.json`、`runner.log` 和退役回执，以及同在真实 DB 父目录生成的后继配置与库。中断/超时后按错误定位，用同一归档、Server 与同一规范前驱路径重跑，复用原 journal；即使文件已在退役时清理，也不要挪动或删掉 journal。后继 inspect 仅在尚未登记接替且后继已停时可更改。已登记接替不会因命令超时撤销；旧代未确认 drain 就异常退出时，先用原二进制、原配置、原 cwd 与同一个 Runner ID/DB 恢复本机旧代，再续跑助手。**原位重启用于本机故障恢复或主机重启后的同代恢复，常规发布不用原位覆盖。** [升级实现](../scripts/tend-runner-upgrade) · [同机交接契约](server-runner.md#同机接替时的-run-交接)

### 旧代私有数据与退役文件

常规助手自动调用归档 `bin/tend-runner-retire-files`（源码在 `scripts/`）。其手工入口只用于明确的旧数据迁移/退役恢复。Host 共享数据在 `<workspace_root>/.tend-host/<host_id>/` 的 `artifacts/<file_id>` 与 `history/<origin_runner>.sqlite`，原生 rollout 留在原 Codex home。不要删除共享仓库、workspace、Codex home 或升级日志。

| 子命令 | 何时用、核对什么 |
| --- | --- |
| `adopt` | 旧布局必须保留同一 ID/库做迁入时，先让原 Runner 实际停妥且无运行中 Run，再用它发布共享原件、历史索引。保留旧库及原副本，本地阶段无需可达 Server。 |
| `prepare` | 有已确认 drain 和直接后继的旧实例，验证没有仍打开旧库的进程，读取原配置和原库，迁移共享数据并写私有回执。若 Server 尚缺交付，等待后继补传，再用原路径重试。 |
| `cleanup` | 仅在 `prepare` 成功、已确认退役且完整原件可用后执行。重查回执、库身份及共享历史/交付后，删除该代配置、库及 WAL/SHM、已迁移的旧文件；不会删除原 Codex home 和 workspace。 |

三个子命令均需原 `--db`、`--config`、`--runner`、`--host`、`--workspace-root`、`--codex-home`（原默认 home 的绝对路径）。原 DB 用别名时传 `--layout-db`，保留从前驱原 cwd 拼接原 `--db` 得到的绝对路径，不解析掉路径别名。对于 `prepare`、`cleanup`，再给同一个 `--successor <直接后继-ID>` 及 `--receipt <私有回执路径>`，并提供原 Server 的 `TEND_URL` / `TEND_TOKEN`。有原自定义 launcher 时，在末尾带 `--app-server <program> <args>...`。

`cleanup` 可用 `--unit <旧用户服务名>.service`（放在 `--app-server` 前）清理 `~/.config/systemd/user/` 下的文件。只有同一路径的已启用或已停用用户 unit、状态为 `inactive` 或 `failed`，且 `ExecStart` 是 `tend-runner` 并指向匹配的原 DB 和配置，助手才会删除。已启用的先停用。系统级或共享 unit 另行管理，不传给这个选项。先用 `tend runner retirement <旧 ID>` 和服务状态确认，再决定执行写操作。 [手工迁移命令示例](../README.md#从旧的每代私有目录迁入) · [退役实现](../scripts/tend-runner-retire-files)
