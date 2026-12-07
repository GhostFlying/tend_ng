# 具名 Agent 与任务分配

**一期范围。** 具名 Agent 有稳定的选择身份和实际执行配置，核心字段是 harness、模型和 reasoning effort，可附简短的用途或成本说明。首期使用 Codex App Server。Server 在本机配置并执行 Router，Runner 配置并执行 Work Agent 和 Review Agent。支持 `image_gen` 作为明确的任务能力要求。

## 默认按要求派发，必要时指名

**已确认。** 主 Chat 的 Router 使用独立的 Server 配置，显示名可选，不参与 Runner 候选匹配。Router 按原交付选择顶层 category。根据本轮目录明确选择启用的 Work 分类。顶层 Owner 默认直接执行，可按需委派独立工作。API 或 CLI 首次省略分类时，在符合要求且已登记的顶层 Work 分类中优先选择 `implementation`，其余按 ID 排序。无匹配配置时按相同顺序确定默认分类，实际启动仍按准入契约执行。旧记录和回执保留原分类。实际工作子 Issue 只在该顶层 Issue 所属 Runner 上匹配。派发方可以查询合格候选并指名。按要求派发和指名派发共用匹配逻辑。 [Issue 树的 Runner 归属](server-runner.md#issue-树的-runner-归属)

1. **Runner 上报具体配置。** 本机保存执行与访问配置，Server 从 Runner 上报构建清单。顶层 Issue 首次选择时，多台 Runner 提供的合格配置可以共同参与匹配。同名配置有差异时按 Runner 和配置区分。
2. **派发方提交任务要求。** 顶层 Issue 的派发携带目标、约束及已知的工作要求。实际使用 repo 或既有 workspace 的子 Issue 填写相应条件。用 `category` 表达用途和配置的默认选择，用 `required_capabilities` 提出实际必需的能力。用户明确指名时保留原选择及其来源。
3. **Server 分配。** 在允许调度的 Runner 上，核对角色对应的 category、实际派发所需的 repo 或 workspace、必需能力、具名选择及可用容量。选定 Runner 后，按配置的默认顺序选择合格的 Agent，或使用指名的 Agent。Server 持久记录实际分配与配置版本。Runner 接收时核对本机条件，无法满足时保留具体原因。

候选查询可以按这项任务筛选，只提供会影响选择的名字、用途、模型、effort、能力及可用状态。派发方通过本机工具读取最近同步的清单，Server 落实分配时核对当前事实。执行端也可通过工具本地受理按要求派发，由 Server 应用时选择执行配置。Agent 的操作范围按实际角色和已领取的 Issue 校验。

已接收的任务在本地保存所选配置版本、实际启动参数和可核对的执行身份。对账和恢复沿这次执行的记录查证。新 Issue 按目标选择 Agent，已有 Issue 持续沿用当前 Owner，换人走 Issue 交接。Session 的复用是成本优化，Issue 的责任和工作事实由持久记录接续。

## 按 model 和 reasoning_effort 派发新 Task

主 Router 的派发与待安排记录、顶层 Owner 的子委派及两端候选查询均接受可选字符串 `model`、`reasoning_effort`。Server 按具名 Agent 登记的 `model` 精确匹配，大小写有别。两个字段同时出现时取交集。显式 Agent、角色、仓库、能力、树归属和 workspace 条件继续生效。通过这些条件后仍按原 Host 负载和配置顺序选择。

| 新 Task 要求 | 选择及启动 |
| --- | --- |
| 均省略 | 沿用原资格、排序和具名配置默认值 |
| 仅 model | 选择登记该模型的具名 Agent，使用其默认 effort |
| 仅 reasoning_effort | 选择自身 launcher 和实际模型支持该档位的候选，本 Task 用指定 effort 启动 |
| 同时提供 | 在精确模型的候选中检查指定档位 |

飞书看板的「现在处理」使用默认模型和档位。所选待办正文、引用及群历史用于描述工作内容。

已记录但尚未开工的 Issue 由定时任务首次开工时，使用该 Issue 记录的模型条件。后续独立定时 Task 沿用已有 Owner 路由，一次性 effort 仅适用于首次开工的 Task。

Runner 使用配置的程序、参数和专用 home 调用原生 `model/list`，读取对应模型的 `supportedReasoningEfforts`。每轮清单刷新按 launcher 去重查询。心跳和回执复用已发布的探测结果，能力目录过滤后仍使用该配置的启动程序。目录证据只用于判断请求的档位，执行配置相同的后上线 Runner 也能领取排队的普通任务。原生目录无法证实某档位时，该 Agent 仍可承接使用默认 effort 的工作。目录中其他可用模型不进入具名配置的 model 候选。具名配置省略模型时，具体模型可能随 workspace 变化；该配置可以继续接默认任务，管理员可登记明确模型以参与按档位筛选。仅指定模型且具名配置没有显式 effort 时，Runner 从实际工作目录的原生线程响应解析默认档位，在发送首个 turn 前写入本地 Task 绑定。原生响应没有值时核实该目录的有效配置与确切模型的默认档位。Run 回执把确认值同步给 Server，供历史展示、后续 Task 接续和同 Host 接替使用。后续 workspace 默认值变化时仍发送首次冻结的档位。

Server 在首次选择前将原要求写入 Task。Runner 离线受理的委派把要求和当时匹配的版本放在同一份持久操作里。分配契约中的 `placement.agent` 保存登记版本，`placement.reasoning_effort` 保存本次生效的覆盖值。重投、原 Task 接续和同 Host 接替读取该绑定，历史署名与启动参数均采用生效值。新字段受 Server/Runner 特性协商保护。新派发缺少匹配时返回具体原因，有合格配置但缺少 slot 时继续排队。

CLI 的 `tend agent candidates implementation '{"model":"shared","reasoning_effort":"high"}'` 使用 `POST /api/v1/agent-candidates/with-requirements`。带新条件的 CLI 调用走专用路径，旧 Server 会在创建 Task 前拒绝。直接创建可用 `tend issue create "核对样例" op-1 --category implementation --model shared --reasoning-effort high`，CLI 在携带条件时使用 `POST /api/v1/issues/with-requirements`。首次启动待安排 Issue 可使用 `tend issue start '#42' op-1 --model shared --reasoning-effort high`，对应 `POST /api/v1/issues/{id}/start-with-requirements` 的同名 JSON 字段。首次开工可以补充已存要求，冲突条件及对既有绑定的覆盖请求返回冲突。同一操作 ID 重试沿原回执。

## 顶层 Issue 首次选 Runner

**已确认。** Router 在顶层派发时带上已经明确必需的 repo 和 capability。Server 筛选能访问全部所需 repo、支持所选顶层 category 的 Runner。直接 Owner 的必需 capability 匹配实际工作的具名配置。对历史 `issue-router`，则核对同一 Runner 是否有满足工作能力的 Work Agent。`image_gen` 等工作能力按该 Runner 上符合用途的具名 Agent 配置核对。例如工作需要 repo X 和 Y，Runner B 能同时访问两仓并有合适的配置，就可以成为候选。

对于未显式指定 Runner、没有前序 Task 或既有 Runner 归属的顶层 Issue 首次派发，Server 在满足全部资格的候选中选占用比例最低的 Runner。占用数等于最新上报的 `slot_limit - available_for_assignment`，再加上 Server 尚未收到领取结论的 `reserved` 和 `issued` 分配数。分母通常为 `slot_limit`，接替期间使用 Server 当前授予后继的执行上限。占用数达到执行上限时，该 Runner 不参与首次派发。

比例相同时，优先选择最久未获此类自动预分配的 Runner。没有这类记录时优先，仍并列才按 Runner ID。轮换顺序与预分配同一事务持久化，跨 Server 重启保留。显式指定 Runner、子 Issue、已绑定接续和交接不参与轮换，继续沿原选择和归属调度。

尚未明确的要求在具体子 Issue 派发时核对。领取后新增工作能力要求时，仍在所属 Runner 上匹配。所属 Runner 缺少合格配置时，新委派在本地返回原因，Owner 可在原授权内改选。

## 部署分类目录

Server 的候选 API、CLI 和 Router 为每一项返回稳定的 `host_id` 与本代 `runner_id`。用户指定机器时按 Host 匹配，再用候选的 Runner 和 Agent 身份派发。Owner 的候选来自同一台本机 Runner，因此在结果顶层返回两项身份。

Server 从数据库旁的 `<db stem>.agent-categories.json` 发布权威快照，也可通过 `--agent-categories` 指定路径。文件仅覆盖部署声明的条目，既有五个 Runner 分类仍作为默认项。分类由稳定 ID、显示名、用途、角色、顶层/委派范围和启停状态组成。角色及范围是 ID 的不可变属性。整份声明验证后才替换快照，删除自定义 ID 时保留禁用记录。保留内置 ID 及角色/范围，内置项可显式覆盖显示名、说明或启停状态。`router` 和 `feishu-router` 只作为 Server 本机目录项展示，不是 Runner 候选，也不改变已有本机服务配置。

Runner 角色是有限集合。`coordinator` 只能作为顶层协调 Owner，`work` 可分别加入顶层或委派范围，`review` 只可作为审阅子项。顶层 Work Agent 仍可按原约定报告和委派独立子项，子 Work Agent 不会获得顶层工具。分类 ID、描述和候选名称不授予权限。独立审阅使用绑定审阅工具及 `review` 分类。普通委派只接收 Work 分类。Server 上的写入检查和 Runner 原生工具均以领取契约里的角色和 Issue 归属为准。

在 Server 用 `GET /api/v1/agent-categories` 与 `tend agent categories` 读目录，在现有候选 API/CLI 中按 ID 查候选。主 Router 的 `tend_agent_candidates {}` 返回顶层目录，已领取的顶层 Owner 同名工具返回委派目录。候选带筛选结果，查询不到时说明未配置、停用、范围不合、无匹配或不可用。Router 和 Owner 的动态工具用稳定类别字符串，部署更新不会改变线程的工具 schema。当前版本首次上线时，旧 Router 工具版本仍走既有的一次性 session 迁移，之后热更新不换 session。活跃回合内不重启 Codex。空闲 Router 及已停妥的 Runner Run 仍按既有生命周期释放 App Server；后续正常回合可复用原 thread，等待 Task 保持其原 Task 和领取身份。

Server 和 Runner 在启动时加载本机配置，默认每 60 秒复读。Runner 通过下一次正常同步发布具名 Agent 并收取目录。各实例按自己已接收的有效目录受理新工作；离线时已在 Runner 持久受理的委派可以在恢复连接后补交。N−1 端继续使用原内置类别和匹配规则。

**何时生效。** 临时停用分类会阻止下一次顶层派发、新子项委派和首次申请独立审阅。Backlog 在开始工作时检查分类。已经受理的 Task 可以继续排队、领取、重送、复审和在同 Host 接替。继续既有 Issue 的 Owner 工作沿用原执行身份。工具查询实时反映新工作可选择的类别。

**具名 Agent 配置。** 对当时已登记且匹配的 Runner，Server 在 Task 受理时记录 Host、Runner 与具名 Agent 版本，空闲槽位稍后再分配。同 Host 的独立 Runner 仍须提供合格配置。正式接替可沿原 Runner 的冻结版本接续。升级前仅有 Host 绑定的记录保留原归属。历史上没有绑定版本的 Task 继续使用原首次匹配路径。Runner 在对外发布前保存可恢复的启动配置。调整同名 Agent 的模型、effort、CLI、参数或 Codex home 后，新 Task 使用新版；旧 Task 在后续 Run 以及同机换代时按原配置启动。运行旧版本期间应保留其程序、依赖及 Codex home。 [运行与验证计划](plans/runtime-agent-categories.md)

## Category 与 capability

内置目录保留以下五个 Runner category。

| Category | 角色 | 派发场景 |
| --- | --- | --- |
| `issue-router` | 历史 Coordinator | 默认停用。既有绑定按统一 Work 指引恢复。 |
| `implementation` | Work Agent | 常规实现，包括方案尚需探索、涉及多组件或需要较多技术判断的工作。 |
| `implementation-economy` | Work Agent | 范围小、路径明确、验收直接的实现，由派发方结合这项工作主动选择。 |
| `investigation` | Work Agent | 独立交付调查结论、复现结果、证据，或先给用户评审的方案和设计稿。 |
| `review` | Review Agent | 通过绑定审阅工具创建审阅子 Issue，交付指定候选和范围的审阅结果。 |

`investigation` 和 `review` 按实际需要派发。新派发缺少合格配置时，调用方收到拒绝原因。派发方决定是否改选。模型取自实际具名配置，effort 可由本次 Task 指定，顶层或子项角色不覆盖该配置。

旧 Tend 用跨 Runner 的 category 表达工作分类，Runner 本机定义具名 Agent、runtime、模型和 effort。后来普通派发用 `category_id` 和 `required_capabilities` 说明要求，由调度器解析为具体执行配置。共享 PR 审阅出现过真实执行已选出 Agent、报告也已持久保存，登记入口仍因创建时缺少 `spec.agent_id` 无法使用的回归。修复沿实际执行的冻结配置登记原报告。 [旧 Agent 定义](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/agent-definitions.md#L3-L25) · [旧工作要求](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/plans/task-work-requirements.md#L3-L21) · [审阅身份绑定回归](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/plans/category-shared-review-binding.md#L3-L14)

任务可以叠加必需 capability，例如用 `image_gen` 请求原生生图。Codex 源码会根据配置、模型和 provider 条件决定工具可用性。Runner 按具体 App Server 配置上报，接收时核对所选版本和实际能力。 [Codex 的工具可用性判定](https://github.com/openai/codex/blob/cc7ba33601286a751477832b01de7b6f8de0dd9c/codex-rs/core/src/tools/spec_plan.rs#L800-L825)

## 无候选时的反馈与改选

Router 每项输入和顶层 Owner 每个 Run 的决策快照同时列出分类和启用的能力。技能、技术栈和验收方式写入目标，只有确实必需且已登记的执行能力才填入 `required_capabilities`。普通派发直接提交选择。派发错误时可以在同轮修正自行推断的条件，用户明确要求的能力或验收方式继续约束工作。

| 条件 | 新派发结果 |
| --- | --- |
| 能力未知或已停用 | 返回 `unknown_capability` 或 `disabled_capability` 和具体 ID。 |
| 完整条件没有配置能满足 | 返回 `no_matching_configuration`。分类、仓库、全部能力、Host 归属和显式 Agent 要求必须同时满足。协调类 Owner 的工作能力由同 Runner 上一个合格的工作配置提供。 |
| 配置匹配，Runner 暂时离线或容量已满 | 受理并冻结执行版本，恢复后在原 Task 上分配。 |

主 Chat 在原派发事务中核对，首次开工的 Backlog 在启动时核对。Owner 用本机最近同步的目录和实际配置受理。同步重放与已受理 Task 的调度保留原操作和执行版本。只读候选查询依旧返回列表，可以区分空列表与有配置但暂不可用。

历史未发出的原派发可以由主 Chat Router 纠正能力要求。工具参数、并发边界和回读见 [Agent 工具契约](agent-tools.md#纠正未发出的派发)。

## Web 定义链接

署名仅凭原领取、Run 或操作回执定位到同一 Host 与 Runner 的具名 ID。后来的配置版本可以打开同一现行定义，但面板另列来源分配快照，不将现行配置说成历史实际配置。未登记、已退役或无法确认来源的署名保留原样，不跳到同名配置或后继 Runner。Server 的具名 Router 只从明确记录的主会话派发署名链接到该单例定义。

公共署名支持鼠标悬停和键盘聚焦预览。用户读接口将可确证的来源配置和链接分别投影，不为单个署名额外请求目录。原 Runner 已退役、定义已删除或现行身份不唯一时，原分配快照仍可预览，署名不再导航。仍可链接时，配置有差异则分列历史与现行；Server 本机的具名 Router 只展示现行配置。没有可靠分配证据的旧署名保留原名。触屏上的普通链接仍直接打开定义。

Issue Web 的概要轮询可同时获取精简的现行定义名册。已加载的旧消息和改名历史也按原 Host、Runner 与具名 ID 复核现行字段及链接。名册不更改原分配快照，不能为没有已证实链接的署名新增链接。

## Agents 页实施档位选用

Agents 页以主 Chat Router 首派顶层 Issue 和上级 Owner 新委派子 Issue 分列，列内仅以实际选用的实施档位为分母。持久领取证实实际选用，统计归属及时间来自该 Issue 的原始派发。仅记录待安排且没有原始派发的 Issue、未获领取的试派、后来接替的 Owner、Task 或 Run 不产生额外统计。调查、普通协调和审阅不进入两列分母。

本统计将目录中 Work 角色的 `implementation` 和 `implementation-*` 识别为实施档位。这是 Server 读侧的统计约定，不影响运行期类别声明、匹配、权限和 Runner 协议。启用的零使用档位仍可见，停用时保留其已有历史。下钻沿同一时间窗口读取原始 Issue，可以打开 Issue 自行判断，不产生建议、阈值、调度或唤醒。 [实施档位统计计划](plans/implementation-selection-usage.md)

Agents 页默认打开具名 Agent 目录。只有选中与 Agents、Categories 并列的「派发统计」时才读取统计。统计默认显示近 7 天，也可以切换到全部。命令行用 `tend agent implementation-usage --help` 查看同一 API 的汇总和下钻用法。

Agents 页由 `GET /api/v1/agents` 同时读取目录和实际 Agent。筛选使用稳定类别 ID，并保留仍有登记 Agent 可以查看的停用或尚未纳入目录的类别。Categories 页显示目录的启停和派发范围，单凭 Runner 登记不能确认两者。旧响应缺少目录时仍可按该响应中的实际 Agent 类别筛选。

具名 Agent 行只在同一响应的类别目录明确将其类别设为 `enabled: false` 时显示「分类已停用 · 不接新任务」。目录或条目缺失、启停值不可判定时不显示标记。刷新后按新目录重新计算。该标记与 Runner 在线观测、运行任务数和既有任务接续独立。

### 决策输入和追加后重新委派

主 Chat Router 首派的决策输入直接列出当前部署启用的顶层类别 ID 和用途。顶层 Issue Owner 的新委派决策输入只列启用的委派 Work 类别。两者都要求结合原始委托，从该次输入或 Run 提供的 ID 和 description 选择，不假定任何固定档位或三档组合存在。派发和委派工具的 category 说明同样只引用该决策输入；候选查询只用于实时可用性、部署变化或具名配置，不能替代本次快照。独立审阅使用原审阅工具。目录说明不是具名候选或空闲承诺，具名配置、即时可用性及有疑问的匹配仍可查候选。部署可更换类别或说明。Router 按原输入、Runner Owner 按准备 Run 固定投影，重读不随热更新变化，下一轮新选择可见新目录。静态选档指令随版本上线只触发一次 Router thread 迁移，沿既有路径恢复持久 Chat 上下文。新 Task 的真实准入仍检查有效目录，已经受理的具名执行配置、原生 thread 与静态提示前缀不从目录投影重算。

内置默认类别的适用范围写在各自默认 description 中。常规实施类别承接未匹配更具体实施说明的直接交付；经济实施类别承接复用已有模式且位置、做法和验收均明确的小改动。部署自定义、停用或替换类别后，相应决策只使用运行时目录提供的 ID 和 description，公共提示不写死本部署的档位口径。没有目标使用比例。小追加沿原 Task 和 session 推进。只有新增工作有独立验收边界且当前档不合适时，才由顶层 Work Owner 决定是否创建新子委派，并在 `tend_delegate_work` 的 `additional_work_reason` 说明难点及验收。普通拆分不加标记，子 Work Agent 可向上级报告新难点。原 Task 不因追加自动换档、换 Agent 或另开会话。

Agents 的「追加后重新委派」是独立的领取指标。Server 从原 Run、原已领取 Work assignment 和带追加理由的普通子派发确定来源，只在实际接手的原子 Task 获得 Work 领取时记一次。拒领、尚未领取、普通拆分、独立复审、重送和续 Run 不产生额外记录。历史无可信标记不补计。该指标不改变原 Router / Owner 首派统计。下钻使用领取时间和独立序列上界，可打开原 Issue 和接手 Issue。同档不算上调，经济、常规和复杂约定 ID 可比较，其他跨 ID 的档位顺序显示未知。CLI 使用 `tend agent implementation-usage --source additional` 查询明细。


### 主 Router 的本机启动定义

Server 以 `--router-config` 指定本机文件，Router 以其中的 `router.app_server` 选择 `app_servers`；Runner 的 Agent 继续从 Runner 配置作同样选择。两端共用启动定义的解析与相对路径规则，各自保管凭据。主 Chat 在原生配置捕获与 thread 准备成功后发布目录身份，启动期间无已接受配置时 `router` 为空。SIGHUP 验证期间继续显示上次接受的身份。后台 provider、模型与 effort 可以在多个 launcher 间相同。原生 thread 沿原配置兼容指纹接续。

主 Chat 的原生回复及 Router 主动进展、受理回执携带该 attempt 的公开署名。悬停显示本轮选择的 ID、模型和 effort；点击进入当前目录。在途旧回合和恢复后补写的回复保留原来源。没有当轮来源的历史消息保留已有署名。Issue 时间线的具名 Router 派发仍按 #285 查看现行定义。[部署说明](router-ark-cutover.md)

## 同 Host 改派

`tend issue assign #N --agent <agent-id> --category <category> --model <model> --reasoning-effort <effort>` 可选择其中所需条件。`--prompt` 记录新指令，`--no-start` 仅保存安排。已停放 Issue 在不带新指令时默认只保存安排，显式开工可用 `tend issue start #N --agent <agent-id> --category <category>`。主 Chat Router 和直属父 Owner 分别用 `tend_assign_issue` 和 `tend_assign_child_issue`。

未领取时按当前可用候选更新准入。已领取时限定原 Host 与原工作区，复用仓库、能力和起点；另一 Runner 必须登记相同的工作区根路径。重新选择 Agent 或分类时，不继承不再适用的模型及 effort。只改模型或 effort 时保留当前 Agent 和分类。开工创建新 Task，旧 Task 和原 Run 不变。执行、领取或停止尚未确认时返回冲突，等待停妥后可重试。已取消 Issue 和绑定 Review 不接受改派。关闭的 Issue 等后继实际开工时按原规则重开。

共用目录仍按原占用排队，不让两个 Runner 同时执行。历史顶层协调 Task 若使用 `tasks/<id>` 目录，只由能识别该续接绑定的 Runner 领取，不在新目录悄悄重开。
