# Server 与 Runner 的执行和同步契约

新 Task 的 model 与 reasoning_effort 要求、原生能力上报和冻结字段见 [具名 Agent 与派发](agent-selection.md#按-model-和-reasoning_effort-派发新-task)。

Server 和 Runner 是两个独立运行的实例，各自持久化、启动、重启和恢复。两端定期交换任务、控制消息、接收回执、进展和结果。Runner 通过心跳上报联系新鲜度和可用性，供新任务分配参考。本机执行和本机恢复从各自持久记录开始。

## Host 与 Runner 身份

**已确认。** Host 是运行 Runner 的部署主机，使用稳定的 `host_id`。Runner 是独立持有本地数据和执行状态的实例，使用稳定的 `runner_id`，登记时关联所属 `host_id`。一个 Host 可同时登记多个 Runner。Server 可以按 Host 列出各 Runner 的 ID、版本、最近联系和可用容量，派发、控制、工作归属和同步按实际 Runner 记录。两种身份都独立于地址和通道。 [通信通道与独立升级](#通信通道与独立升级)

本机恢复时，Runner 沿自己的本地库和 `runner_id` 接续。常规升级默认同机接替，前驱和后继以各自的 `runner_id` 登记在同一个 Host 下，分别持有本地执行记录。Run 按实际执行的 Runner 查证，workspace 占用沿原 Task 保存。 [同机接替时的 Run 交接](#同机接替时的-run-交接)

执行主机页按 Host 展开各 Runner 的实际活动，沿 Run 的原派发关联 Issue、Task 和具名 Agent。收尾代占用照计，配置容量只计仍可接单的代，已退役不出现在当前页面。已登记 drain 的前驱行显示「已排空 · 待退役」，心跳过期时仍保留该状态。Runner 可随 Started 事实发送本机确认开始时间，旧代仍兼容，历史没有证据时显示未知。CLI 的 `tend runner activity` 读取同一个快照。 [执行主机页](plans/execution-hosts.md)

## 通信通道与独立升级

**已确认。** 外置 tsnet、LAN 直连和宿主机 `tailscaled` 是一期对等的通信方式。部署可按实际可达性配置，任一通道都可承载同一套 Tend API 和同步协议。信道按可信处理，请求用预共享 token 鉴权。业务身份独立于网络入口和 tailnet 节点名、tag、WhoIs。重连或切换通道后沿同一 Runner、Task 和操作身份对账。Runner 同步、原执行实例的 inspect 与交付上传只接受显式 Bearer，不接受 Web 会话 Cookie。浏览器访问 Server 的 rollout 读取入口时，Server 仍用共享 Bearer 向原 Runner 读取。 [Web 会话与 Bearer 边界](web-session.md)

**外置 tsnet。** Go 通信进程独立持有节点状态，负责入网、监听、拨号和转发。它独立于 Rust 业务进程发布和重启。鉴权与业务协议由 Server 和 Runner 的 API 处理，Server 按 `runner_id` 查询对应的执行端点。 [独立 tsnet 进程](engineering.md#独立-tsnet-进程)

Runner 在 Agent 原生工具调用时，通过只读 `GET /api/v1/runners/{runner}/issue-read/{assignment}` 即时读取指定 Issue 的详情、讨论或已交付报告。每次验证 Bearer 和**发起调用方**当前已接受的 Runner assignment。读取目标可以在其他 Issue 树或其他 Runner 上，现有写操作仍按其原有的 Issue 与 Owner 校验。断线、不同步或旧 Server 不支持时只报告读取不可用，不重派工作，也不让 Agent 获取服务凭据。 [Agent 用法](agent-tools.md#操作身份及首次回执丢失)

**独立更新与本机恢复。** Server 重启期间，已领取的工作由原 Runner 本地推进。Runner 常规升级使用目标 main-build 中的 `bin/tend-runner-upgrade`。新代从前驱配置派生，继承同一个 workspace 根和 Host，使用独立身份和本地库。只在同一实例本机恢复时原位重启，从原本地库恢复排队、`waitfor` 和待同步记录。 [部署步骤](../README.md#runner-常规升级默认同机新旧代交接)

**同机并行接替的部署要求。** 前驱仍运行时，前驱和后继须能分别向同一 Server 鉴权和同步，各自保有可查询的 Runner 端点。两代可共用外置 tsnet 通道。禁止把新协议 Runner 接替到旧协议 Runner。接替期间的原执行和 workspace 占用沿原领取证据确认。

**自然退役。** 前驱在原 Run 停妥、未完成 Task 的接续已交接、待回传记录收齐后自然退出。Server 持久确认 drain，升级入口在本机验证前驱进程实际退出及后继可用后调用 `runner retire`，移出其升代预检范围。手工调用 retire 时仍由操作者核对实际退出。常规升级在核对本地最终收件、Server 持久 drain 和原件可用性后迁入共享数据，经退役回读后清理私有执行库。workspace 和原 Codex home 保留。 [同机接替时的 Run 交接](#同机接替时的-run-交接)

### Server 升级兼容窗口

**已确认。** Server 当前协议代为 `N` 时，接受 `N` 和 `N−1` 两代 Runner 通信协议。首次发布只有 `v1`。当前为 `v2`，仍接受 `v1` 的既有同步。绑定审阅分配和回传仅走 `v2`。 新 Runner 只有收到 Server 同步回执的可选 `stage_attention` 声明，才公开并受理普通 Attention 的 `after_report_id` 参数。旧 Server 未声明时不发送该操作，不将其改写为独立提问。阶段操作另有协议类型，使旧 Server 不会在解析过程中丢掉依赖。接替只转交原等待义务，Server 保留已接受的报告绑定。共享目录分配和复审输入还要求 Runner 上报可选的 `shared_reviews` 支持，不向旧 Runner 派发新绑定审阅。既有操作和已发放的原绑定继续沿原身份对账。组内超过旧 Runner 单页上限时须使用 `v2` 才能完整同批收件。Runner 在普通同步请求中声明使用的协议，Server 按同一窗口校验新登记和重连。

改名使用可选 `issue_rename` 同步能力，协议代不变。新 Server 同时接受旧 Runner 的既有操作。新 Runner 从有序增量回执保存该能力，与领取在本地事务内提交，离线重启保留最后确认事实。旧 Server 省略时不提供或受理改名。全量回执不覆盖有序能力快照。独立的 `rename_issue` 操作在两条同步路径沿同一原身份结算，升级后才能重放已经受理的改名，不降级成留言或覆盖分配合同。旧 Server 不支持迁移后的新库。

`independent_group_posts` 同样沿有序回执声明。顶层 Owner 可在显式留言上设置 `independent: true`，表示该留言独立于报告，可在回合中出群。旧操作缺省不带此字段，序列化及原身份重放不变。未确认能力时，Runner 不提供或受理该独立投递标记。

`review_watches` 由 Runner 声明，Server 在同步回执回显。未从有序同步确认能力时，Runner 不公布或受理 `event=review` 的等待与订阅。Server 不把该事件发送给未声明能力的 Runner，已持久收件保留给支持能力的 Runner。协议代不变，仍沿原 Task 接续。已声明的 Runner 不接替到缺少该能力的后继。

以目标 Server 的协议代确定升代窗口。在停止当前 Server 前，预检读取本机数据库中各未退役 Runner 的协议登记，包括暂时离线及仍在收尾的实例。若仍有 Runner 使用 `N−2` 或更早的协议，拒绝本次 Server 升级，报告 Host、Runner、已登记协议和目标兼容范围。窗口内的 Runner 可以带着已领取的工作跨过 Server 重启。

`tend server upgrade-check <target-protocol>` 返回 `target_protocol`、`compatible_range`（含 `min` 和 `max`，两端均包含）、`allowed` 及 `blockers`。每个阻塞项包含 `host_id`、`runner_id` 和已登记的 `protocol`。例如目标 3 的兼容范围为 2–3。

例如当前 Server 为 `v2`，仍有 Runner 使用 `v1`，则升到 `v3` 的请求会被拒绝。先让该 Runner 更新到 `v2` 并完成同步，再切换 Server 到 `v3`。切换后 `v2` Runner 可以继续领取、收控制和回传原工作的结果。 [旧 Tend 滚动升级](https://github.com/GhostFlying/tend/blob/6befc2b8/docs/plans/rolling-runner-generations.md#L3-L9)

## 派发与本地接收

Server 把 Agent 的派发决定保存为一份可独立执行的任务，包含原任务和 Issue 身份、目标、所需输入、授权范围及预期终点。任务需要 workspace 时一并保存绑定。Runner 持久接收后即可执行，接收回执随后补传。相同任务重复送达时，Runner 沿原身份返回接收事实。双方重启后从各自的原任务和接收记录恢复。

Runner 可以与 Server 断开，自行推进已领任务所需的多轮执行，保存原进展、操作回执、结果和终态证据。工具写入落盘即返回操作 ID。Agent 以带事件条件的 `waitfor` 请求暂停当前执行。条件命中或收到需要唤醒的输入时，沿原 Task 调度。 [Agent 工具与本地受理](agent-tools.md) · [等待期间的用户输入](task-lifecycle.md#等待期间的用户输入)

Server 把采集后的待投递 PR / CI 事实保存在实际收件队列。发给 Router 的事实由 Server 本地投递。Runner 通过定期同步持久接收发给自己所托管 Agent 的事实，沿原目标投递。回执沿原事实及收件关系对账。 [PR 和 CI 事实的采集与投递](design.md#pr-和-ci-事实的采集与投递) · [任务等待与续跑](task-lifecycle.md)

Server 可以在 Runner 离线期间接收 Chat、保存新委托和停止请求。主动停止在 Runner 收到控制消息后本地执行，实际停妥根据执行证据确认。接收结果未知时，沿原派发确认领取结果。最后联系、最近工作进展、回传缺口和停妥情况有各自的事实来源。

## 执行 slot

Runner 在启动前为本次实际执行持久记录 Run 身份。同一个 Run 可以包含多个原生回合。恢复同一次执行沿原 Run 对账。确认上次执行停妥并再次启动原 Task 时，使用新的 Run 身份。控制回执和停妥证据沿对应 Run 记录。

slot 的运行统计只包含 Runner 已确认正在执行的 Agent。预分配、排队、等待和待同步各自记录。启动或停止尚待确认时，沿原执行保留待确认状态。Runner 按本机准入和停妥证据上报实际可接单容量。确认执行停妥即可归还对应 slot，业务回执随后同步。Run 正常结束时，Runner 按本地结算和续作记录判定原 Task 是否一并完成。 [Run 正常结束时的 Task 结算](task-lifecycle.md#run-正常结束时的-task-结算)

## 分配与投递

**Server 决定分配，Runner 定期拉取给自己的派发。** 主 Chat 的顶层派发由 Router 发起，直接创建则由 Server 受理。Server 按明确的 repo、工作能力和所选 category 匹配 Runner 与具名 Agent。Issue Agent 通过工作子 Issue 委派，Server 在该顶层 Issue 所属的 Runner 上匹配 Work Agent。每份派发写明目标、归属和优先级。Server 核对任务要求、既有 workspace 归属和 Runner 的可用容量，再持久记录分配。Runner 可在心跳或同步请求中取得派发，核对本地可执行条件后受理并落盘。

建立或交接 Issue 责任时，Runner 持久领取该分配后，所选具名 Agent 的 Owner 责任生效。Server 根据原领取回执更新对外状态。顶层 Issue 和工作子 Issue 分别记录 Owner 和领取回执，续作沿各自的当前 Owner。子 Issue 已领取的任务在本地独立推进，父 Issue 通过同步读取结果。 [Agent 角色](design.md#agent-角色)

任务已分配和 Runner 已持久接收是两个事实。心跳变旧影响后续分配，已接收的任务按本地契约继续。原 Runner 可能已接收时，沿原派发对账。原派发已失效且有证据确认未持久接收时，尚未绑定 Runner 的顶层 Issue 可以重新选择 Runner。

Server 在首次应用 `ClaimDecision::Accepted` 的事务内，按 assignment ID 追加一条只读 Issue 时间线事件，名称取自该 assignment 的冻结合同。增量重传和全量对账沿原回执确认，不重复追加。新接续 assignment 有自己的接受回执，同一 assignment 下的新 Run 不写接手事件。旧库不为既有接受记录推测确认时间或插入历史事件。

Runner 取件按自己的待投递记录查询。心跳可与同步一起上报，按需要保存最新可用性观察。

旧 Tend 的 `runner.claim` 由 Runner 发起，Server 在领取时挑选工作。部分空领取曾进入写事务查找候选与恢复路径，后来添加了只读预查。新设计需保持取件和原任务查询有界，候选计算与实际分配围绕当前任务及 Runner 的事实进行。 [旧领取预查](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/app/claim_preflight.go#L39-L75)

具名 Agent 的选择和 Runner 的候选匹配见 [具名 Agent 与任务分配](agent-selection.md)。

## Issue 树的 Runner 归属

**已确认。** 顶层 Issue 首次由 Runner 持久领取时，确定整棵 Issue 树的 Runner 和 Host。常规派发、审阅、续跑和重开沿该归属调度。缺 slot 时在所属 Runner 排队，Runner 暂不可用时等它恢复。Repo 或 Agent 配置缺失时，保留实际原因并送回负责判断的派发方。不同顶层 Issue 各自选择 Runner，主 Chat 的 Router 沿自己的配置运行。 [无候选时的反馈](agent-selection.md#无候选时的反馈与改选)

Server 应用顶层 Issue 的原领取回执时，同一次持久提交 Owner 和 Runner 归属，直接领取和协调领取使用同一条路径。Runner 以可选 `direct_issue_owners` 上报直接顶层 Owner 支持，旧 Runner 仍可领取原有角色；只要前驱仍负责直接领取的顶层 Issue 树（含已结案后仍可重开的工作），或已有直接派发待确认，接替方也必须支持直接 Owner。Runner 可以先在本地受理子项委派。Server 若先收到子项操作，保留原操作，取得顶层领取事实后再应用子项分配。全量对账和增量同步沿原领取和接替记录恢复归属。

远期如果工作目标本身需要多台设备上的 Agent 协作，再单独设计跨设备子 Issue 的显式派发和结果回传。

### 同机接替时的 Run 交接

**已确认。** Run 边界的交接用于同一个 `host_id` 上已确定的新旧 Runner 接替。切换接单后，后继接新顶层 Issue 和已接替 Issue 树的后续派发。旧派发的领取结果待确认时先沿原分配查证。 [并行接替的 Issue 归属](design-questions.md#并行接替的-issue-归属)

**共享执行预算。** replace 原子记录前驱当时的 `slot_limit`，后继在前驱安装本地 drain 栅栏前没有新执行额度。此后前驱只上报仍占用的 Run slot（包含准备启动、执行和恢复确认中的 Run），Server 按已证实释放的额度单调增加后继预算，取其与后继自身配置的较小值。后继持久保存 Server 下发的上限，在创建本地 Run 时检查，已领取任务或唤醒中的 Task 都不能绕过。Server 重启和 Runner 重连不重新计算原预算。前驱 drain 入账后恢复后继配置的完整预算。普通 `running_slots` 仍只统计实际已启动的进程。

预算只绑定这对接替关系，同 Host 上其他 Runner 仍按各自的 `slot_limit` 独立调度。新旧字段在原 v1/v2 窗口内可选。没有 drain slot 上报的旧前驱占满预算直到 drain 入账。不能执行动态上限的旧后继在前驱 drain 前不收新派发。升级到此版 Server 前宜先收尾已由旧版 Server 登记的接替，已被旧二进制领取的工作无法追溯撤销。手工 replace 同样不能串起尚未退役的第三代，也不能用已经收过派发的 Runner 作新代。

已启动的 Run 由前驱执行到停妥。已领取的 Task 需要继续时，前驱在确认本次执行停妥或尚未启动后，持久交出后续执行权，经普通同步提交给 Server。接续记录携带原 Owner、目录绑定、待处理输入、等待条件及开工所需的回执。后继持久领取后接续原 Task 的待执行或等待状态，实际启动时使用新 Run 和已有的 workspace。处于 `waitfor` 的 Task 可以在条件命中前完成交接，原 Task 的目录保留随交接延续。绑定审阅须与本轮作者在同一 Runner，不能跨代绕过停妥交接证据。 [命中事件与续跑](task-lifecycle.md#命中事件与续跑)

交接期间到达的用户输入或等待命中沿原 Task 持久保存。接续生效后，后继按原身份消费仍待处理的输入。指定旧 Run 的控制、历史和回执沿原执行查证，原文件和回执仍由前驱独立回传。同机接替可以随已停妥并同步的原 Run、操作回执和原件移交可核验的 native thread binding。Server 先确认原 assignment 的停止与交接权，后继仅在原 Task、同 Host、兼容具名 Agent 及执行配置、同 workspace 和专用 Codex home 下 resume。原 Run 和 turn 不变，后继获得新的 Run 和 turn。旧协议、无 binding 或已证实不可恢复时，沿原 Issue、Task、待处理输入和回执开新 session。暂时错误和状态未知不作为新开 thread 的依据。 [Codex 原生会话](codex-rollouts.md)

已结算的绑定审阅不会因交接自动开工。作者显式提交新候选后，若原 Reviewer Assignment 属于前驱，Server 等精确 Assignment 的停妥交接证据，才向作者当前 Runner 分配原 Review Task 和具名 Reviewer。后继保留原 Task 与新轮次输入，另获先前审阅记录作为历史，而非重复收件。

交接中已登记的绑定审阅保留本地队列优先权。即使作者的定时、CI、CQ 或其他输入先于 Reviewer 分配到达，后继也等精确轮次在本地排队或已收到该请求的结算回执，再按本地目录占用调度。取消审阅时，未运行回执同样解除等待。

## 匹配时机与预分配有效期

**已确认。** Server 应用派发后，立即用所需 category、实际工作要求和最近还有效的心跳尝试分配。已有合格候选就记录预分配，缺少候选就记录等待原因。Runner 的下一次心跳或同步可以更新候选事实，并拉取已分配任务。派发工具先返回本地受理，Server 的匹配结果沿原操作异步返回。

| Server 已知事实 | 超时或失联后的处理 |
| --- | --- |
| **已预分配，确认还未交付** | 预分配有取件截止时间。到期或 Runner 可用性过期时，Server 撤回原预分配，用原任务和原要求重新匹配。已绑定的任务沿 Issue 树当前归属匹配。 |
| **任务可能已交付，接收回执未到** | 原分配保持接收待确认。通过后续同步核实原接受或拒收的事实。长时间未确认时向派发方提供一次原任务反馈，心跳超时更新联系状态。 |
| **Runner 已持久接收** | Runner 按本地任务契约继续。结果、停妥及回执由实际事实确认。 |

Server 首次返回任务前，在同一个短事务中确认分配仍可投递、期限有效，并持久记录这次分配可能已交付。到期撤回与首次投递对同一分配做互斥的状态变更。撤回先提交时，迟到的请求读取当前可投递记录。投递先提交时，用原派发身份等待接收对账。若根据未接收证据重分配，还要确认旧派发已失效并会被拒收。

Server 在 Task 受理时确定可用的具名配置版本；Runner 发布新配置前将原启动配置持久化于该 Host。分类停用、模型或 launcher 更新后，之前的 Task 仍可按原配置领取、重送或同机接替。两端以可选能力字段协商运行期目录，保留旧端协议契约。 [部署分类目录](agent-selection.md#部署分类目录)

取件截止时间由 Server 按普通通信周期配置和执行，重启从持久记录恢复到期处理。心跳更新可用性，待取件期限按原分配计算。其他任务照常匹配。执行已开始时的停妥与交接沿原任务证据确认。 [旧离线执行中的心跳与停妥边界](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/plans/offline-runner-execution.md#L11-L19)

### Task 的仓库补充指引

Server 在创建执行 Task 的事务里固定指引版本。尚未开工的记录在创建 Task 时取值，已有 Task 保留当时的版本，包括升级前或尚无配置时的空版本。每次配置实际变化时，Server 为完整的 repo ID 到正文映射生成新的快照 ID。仅凭当前配置文件无法恢复老 Task 尚未挂载仓库的原版正文。

受信任的 Runner 通过常规同步上报各登记仓库的本地版本，Server 只补齐对应仓库的历史。Runner 先把返回的历史和同步位置写入同 Host 私有的 `.tend-host/<host_id>/repo-guidance.sqlite`，再持久领取 assignment。响应丢失可以重放。同机后继沿用同一 Host 目录。已领取的工作可离线读取已同步版本，刚登记的仓库在下一次同步取得历史。

assignment 只携带快照 ID。准备好工作区后，Runner 从该版本为本 Task 已分配并挂载的仓库构造 `owner_repo_guidance` 映射。按需挂载成功的工具回执携带请求仓库的字符串正文、版本与 Task ID。Host 库记录实际领取过指引的 Task 和 repo ID，后续原生回合只投影本 Task 仍挂载的仓库，兄弟 Task 可以共用工作区。列仓和 Git 失败沿用原回执。指引作为回合输入与工具结果交付，线程复用键和工作区文件沿现有机制处理。

部署按可信单用户运行。旧 Runner 的心跳只能证明当前可用的仓库，本机修复 clone 后仍可在原回合挂载。因此快照有正文且 Task 开放按需挂载时，需要支持指引的 Runner。固定仓库的 Task 只检查已分配的 repo ID。绑定审阅使用当前轮次的候选仓库。若一次复审开始涉及带指引的仓库，旧 assignment 无法交付时，复审保留原 Task 和 Reviewer，等待兼容的 assignment。空版本沿用原匹配规则。同机替换从支持指引的前驱转到旧端时，在 drain 前对需要转交的 Task 使用相同检查，检查失败时前驱继续负责工作。两代均为旧端时，原已等待指引能力的 Task 继续等待，其他工作照常转交。[配置文件与字段](../README.md#start)

## Repo 注册

**Repo 在 Runner 注册，Server 读取各 Runner 上报的可分配清单。** Runner 持久保存本机仓库登记，使用自己的 Git 访问配置准备 workspace。注册可以关联已有本地仓库，也可以登记由该 Runner 准备的源。具体目录、访问配置和凭据由本机管理。

需要仓库的任务引用所需 repo 的稳定标识。同一 Runner 须能访问派发所需的全部仓库。Runner 通过普通同步报告 repo 标识和可用状态，可以随心跳上报变化。Server 从各 Runner 的登记构建可分配清单。已绑定 workspace 的续作沿现有归属派发。几个 Runner 可以登记同一个 repo，各自验证本机可用性。收到任务时，Runner 核对所需 repo、原 workspace 和本机条件，并记录实际接收或拒收结果。

例如 Issue 树已绑定 A，且任务需要 repo X，Server 核对 A 的登记和可用状态，再将任务分给 A。A 暂不可用时，新任务等 A，已由 A 接收的任务按本地契约恢复或继续。Server 使用自身的数据来源配置采集 PR / CI，并使用同一 repo 标识关联 Issue。

旧 Tend 将 Server 的逻辑仓库登记与 Runner 的本机绑定分别管理，Server 根据已确认的绑定显示可执行主机。新设计由 Runner 的登记直接生成 Server 的派发视图。 [旧仓库登记与本机绑定](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/deployment.md#L35-L54)

## Workspace 分配

**已确认。** 顶层 Issue 需要代码时，在所属 Runner 上共用一个 workspace。直接 Owner 的首个 Task 绑定顶层 Issue 的 workspace key，按原 repo 和起点挂载，分支沿 Run 事实供同一 PR/MR 发现入口使用。任意深度的工作子 Issue 默认使用树根的工作目录。`isolated_workspace` 使该子项使用自己的 Issue ID 作为目录键，绑定 Review 沿用作者的实际目录。Server 按树根检查接替和整树回收。新 Runner 接续已有 Owner 时，assignment 带上仍可引用的原件、子项、留言和待答问题 ID，支持离线转交。上层 Issue Agent 在拆分时按需为子 Issue 指定独立 worktree，Runner 按派发准备目录并记录实际绑定。续跑或更换 session 时沿原绑定恢复。

角色 Skill 指引 Work Agent 使用已分配的目录。工作中发现需要独立 worktree 时，Work Agent 向上级提出，由上层 Issue Agent 决定并在派发中指定。Git 命令保持可用，Agent 按仓库约定使用。 [Agent 工具与本地受理](agent-tools.md#调用接口)

Runner 以实际目录路径判定独占。`waitfor` 等待及待续跑期间，原 Task 保留该目录。绑定审阅按本轮作者的有效 workspace 绑定复用同一个目录。同一 Review Assignment 的复审从最新 `review_requested` 输入解析作者 Task，首轮沿用分配合同。即使 slot 已满，合格的同 Runner 审阅也可先进入本地队列。确认本轮作者停妥后，只有该绑定 Reviewer 可使用作者保留的目录，普通目录竞争者继续等待。作者即使先收到外部事实，也等已排队的绑定 Reviewer 完成并实际停妥后才重新取得目录。

Reviewer 验证作者原目录和 Git 挂载，从对象库按完整 SHA 读取候选，不新建 worktree、刷新或切换 HEAD。文件候选优先读取本机不可变交付副本。后继没有快照时，经 Server 既有交付下载接口按原 artifact ID 读取已登记的原件，校验长度后原子保存到自己的交付目录，从不使用可变 workspace 文件替代。文件暂时待上传或传输中断时，沿原准备中的 Run 重试。目录、精确提交或原件无法确认时，沿原审阅 Task 报告准备失败。Task 结束后，Runner 根据实际退出或隔离证据释放占用。 [共享 worktree 的占用](design-questions.md#共享-worktree-的占用)

同机并行接替期间，两代 Runner 按同一份 workspace 占用事实准入。前驱仍在使用的目录继续由原 Task 独占。该 Task 交接后，后继以原占用接续，其他需要同一目录的 Task 继续排队。 [同机 Run 交接](#同机接替时的-run-交接)

### 多仓目录布局

**已确认。** 使用旧 Tend 的 Git workspace 布局。在同一 Runner 上，一个 workspace 的挂载清单可以包含一个或多个 repo。每个 repo 有自己的 worktree 子目录。Runner 按挂载项保存 repo 标识、相对路径、实际工作分支和起始提交。Work Agent 从 workspace 根启动。Runner 在根生成 `AGENTS.md`，列出各 worktree 及其起点，引导 Agent 读取并遵循对应仓库自己的说明。单仓使用只有一个挂载项的同一布局。 [旧 Git 布局](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/runner/gitws/gitws.go#L127-L138) · [角色 Skill 与仓库约定](agent-tools.md#角色-skill-与仓库约定)

### 调查中加挂仓库

从飞书建议、群线索等材料开始的调查无需预先指定 repo。Work Agent 或已领取的历史协调 Owner 只有在确需源码时才调用 `tend_mount_repo`。Runner 在该 Run 已独占的实际目录内使用自己的仓库登记，复用 `repos/<id>` worktree、`mounts.json` 和外层 `AGENTS.md`。新挂载按正常 Git 准备方式 fetch 并使用登记主干。有已登记的同源 worktree 时不刷新、不切换、不覆盖已有工作，并保留已记录的起点。不认领未经登记的现有路径，即使它和目标指向同一个 Git 缓存。

新 worktree 在 checkout 前记录已占位目录的身份，checkout 成功且核实后才成为可用的挂载。准备失败仍沿原目录保存可核对的尝试，安全的干净半成品可按既有回收流程清理。调查回合中的 Git 受两分钟预算约束，等待期间原回合仍处理 Steer。Stop 或 Runner 退出使监管进程关闭 Git 进程组。Runner 恢复结算和回收都要等待该组停妥并归还 workspace 目录锁。

挂载对当前原生回合立即可见，仍沿原 workspace 和 session 接续，不派发新 Task、不改原派发的 repo 要求，也不把仅供调查的挂载转成 PR / CI 工作分支。工具不接受任意 URL、磁盘路径、分支或工作目录。材料足够时不必挂载。既有调查权限和飞书转交授权不变。 [工具调用](agent-tools.md#调用接口)

### 新 worktree 的起点

旧 Tend 的 Git 后端在创建 worktree 前刷新远端，按显式分支或提交、已配置候选、远端默认分支等顺序解析起点，并报告实际提交。旧用例已覆盖有本地 clone、但 Git 远端暂时不可达时返回准备失败。 [旧分支选择](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/runner/gitws/base.go#L27-L65) · [旧刷新失败用例](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/runner/gitws/gitws_test.go#L403-L418)

**已确认。** Runner 为每个 repo 登记一条默认主干。用户登记时未指定主干，Runner 从 fetch 得到的远端分支里依次匹配 `main`、`master`、`develop`，保存第一个匹配项作为该 repo 的默认主干。

Runner 在新建 worktree 时按仓库先 fetch，再解析各自的起点。启动准备和回合内挂载在 fetch 期间锁住 Git 的实际 common dir，同机多个登记、worktree 和 Runner 进程共享该锁。解析起点与 checkout 可以并行。用户启动时可以为所需仓库指定分支或提交。独立的子 Issue worktree 由 Issue Agent 在派发时协调起点，可以引用前一项交付的分支或提交。未指定起点时，从该 repo 本次 fetch 后默认主干的最新提交创建。Runner 保存实际起始 SHA 和 workspace 绑定。已有绑定的续跑沿原目录及其中的工作继续。刷新或解析起点失败时，Runner 沿原 Task 报告具体 repo 和原因，由上级 Agent 决定是否重试或调整起点。 [工作委派与 Issue 结案](task-lifecycle.md#工作委派与-issue-结案)

用首个产品切片的临时 Git 仓库验证默认主干的匹配顺序和显式选择。推进远端主干后新建 worktree，核对实际起始 SHA。已有 workspace 的续跑读取原目录及其中的进度。 [首个产品切片](plans/first-product-slice.md#输入到交付)

### 开工前的 workspace 准备

旧 Tend 在 worktree 布置完成后运行已配置的仓库及 workspace profile，按输入缓存成功结果。脚本失败会使当次准备失败，Work Agent 尚未启动。旧回归用例核对了 profile 失败后的任务状态，也验证了环境修好后可以复用当时已经建好的 worktree。 [旧 profile 执行](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/runner/gitws/profile.go#L21-L59) · [旧准备失败验收](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/e2e/runner_test.go#L943-L953) · [旧 worktree 复用用例](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/runner/gitws/gitws_test.go#L421-L436)

PR #185 还处理过一条启动前检查。旧版会提交 Git 改动的任务复用有未提交修改的 worktree 时，需要显式声明是否纳入已有改动。缺少声明时，准备流程在 Worker 启动前结束。修复增加了把原诊断交回当前 Issue Owner 的路径。 [旧负责人修正流程](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/plans/workspace-preparation-recovery.md#L3-L13)

**已确认。** Runner 准备可进入的 workspace，完成所需的 Git worktree、目录绑定和外层 `AGENTS.md`，并按所选配置启动 Agent。项目依赖安装、构建和测试由 Work Agent 结合当前任务按仓库约定执行。仓库可以提供常用初始化命令供 Agent 使用。接手已绑定目录时，Agent 从当前文件和原 Task 的授权范围判断如何继续及提交。若 Git 或目录准备失败，Runner 沿原 Task 保存具体原因并回给上级 Agent，由它决定恢复动作。 [执行失败后的接手](task-lifecycle.md#执行失败后的接手)

初次挂载所需仓库时，Runner 在实际 Git 等待点持久记录准备尝试。尝试内的仓库、拉取、解析起点、检出及终态归并为同一条 Issue 动态，原位置不随进度变化。中断恢复沿本机仍未结束的尝试继续，复用已准备好的工作区不生成新检出进度。只同步登记的仓库 ID、已知阶段及时间，不发送 Git 输出或本机目录。该事实不确认 Run 启动、不改变 Issue 或 Task 分列。 [验证计划](plans/workspace-preparation-progress.md)

## Workspace 保留与回收

**已确认。** 顶层 Issue 结案后保留托管 workspace、Git worktree 和工作内容。整区回收仍只通过 CLI 显式发起，Server 将请求持久投递给所属 Runner。

自动保留策略只拆除可核验的 Cargo 构建缓存。Server 按同 Host、同实际目录绑定中的所有已领取使用者取时钟，并排除开放 Issue、未停妥 Run、排队、领取和等待中的 Task。时钟是最新活动与各使用者本次进入终态中的最晚者。历史缺证从首次可靠确认起算。默认 30 天，Server 环境变量 `TEND_WORKSPACE_RETENTION_DAYS` 接受正整数天数。180 天只有数量和占盘统计，不引入 90 或 180 天自动整区回收。

Runner 按日分页读取候选并核对本机独占、工作区 Git 挂载、Cargo 实际 target-dir、缓存标记及内容边界。有效的 `CACHEDIR.TAG` 签名标识当前输出目录，改址前的默认 target 还须有 Cargo 编译器缓存证据。存量和新建 target 使用同一检查。整棵目录内的普通未跟踪文件（包括唯一一份手放的笔记）和 `build/` 产物随缓存回收。index 或 HEAD 中有已跟踪路径、嵌套 Git 仓库、symlink 或挂载边界时整棵跳过。Server 最终授权和派发使用同一 SQLite 写入边界。授权前到达的新输入或 reopen 使旧候选失效，授权后的输入可落盘，但原操作释放目录前不投递该目录的新工作。Runner 在目录锁内先固定原操作日志和有界树证据，获准后重新核对 Git/Cargo 范围和文件树，再在同一文件系统内原子移走缓存。隔离后的证据仍匹配才允许擦除，发生变化时恢复原目录或保留在 Host 隔离区。Server 收到实际回执后才释放占用。暂时缺失或不可读的日志保留原操作和占用，不阻挡其他目录。重传读取原操作结果，同 Host 后继沿已确认 drain 和同根日志接续。旧 Runner 继续使用原同步，不获自动清理授权。

CLI 用 `tend workspace preview <issue-id|#number>` 读取当前生命周期判断和最近 Runner 预览/结果，用 `tend workspace stats` 读取 180 天统计。预览不发唤醒，也不会同步扫描磁盘。统计用独立有界队列读取元数据，不占用普通 API 的处理环。缓存隔离后，Agent 的自然下一回合可读到当前目录的上一次清理属性，不为终态 Issue 新建通知。 [一期生命周期](plans/workspace-cargo-retention.md) · [整树回收与重建验证](plans/workspace-cargo-retention-phase-two.md)

Runner 核实目标是自己管理的目录，相关 Task 已结束、目录占用已释放，且相关执行已停妥后才回收。回收和同一目录的新占用互斥，结果沿原操作 ID 保存与回传。尚有占用时，记录具体原因供 CLI 查询。

根 Owner 的 Task fallback 目录 `tasks/<task_id>` 只有存在受管 repo 挂载记录时才进入相同回收流程，未挂载的 fallback 目录不受影响。按原 Issue/Task 绑定查找这些目录。路径或 Git 归属不符，外层 `AGENTS.md` 含自有内容，目录内有额外工作，或 worktree 中有未提交、未跟踪或 ignored 文件时，不删除该目录。

普通 Attention 撤回以可选的 `attention_withdrawal` 回执能力协商。新 Runner 在本地持久受理，使用独立的 `withdraw_attention` 工作操作。Server 只用已领取的原 Run 和 Assignment 核对当前 Owner。在同一事务写入原操作和撤回历史，并从 `confirmed_operations` 中在 `applied_attention_withdrawals` 单独确认实际解除等待的操作。已答、已撤回、结构化或其他不适用的目标保留原事实，确认操作收件但不解除等待。丢响应时重传原操作，得到同一结果。接替时不再转交已经确认撤回的等待。来自 Task 全量对账的旧响应不会覆盖后继已收到的同一输入。Runner 按已领取 Assignment 的本地收件顺序，只向后续 Assignment 转移尚未消费的同一输入，不改写已记录的消费 Run。

结构化方案批准的候选版本和决定仅由 Server 解释。同步响应可选地向 Runner 公告创作支持。跨 Runner 交接只传原等待义务，批准仍沿既有 `AttentionAnswered` 载荷传给原 Task，不要求旧 Runner 识别新输入种类。

## 一期同步 API

Runner 持久写入启动、操作、Steer 回执、停妥或完整原生 commentary 后唤醒同步，定期同步仍负责恢复和领取。commentary 经可选字段和 Server 能力确认同步，保留原 Run、turn 和 item 身份，独立确认，未确认时全量可再送。旧版本照常收发原有执行事实。

Runner 每个 Run 只保留最近 12 条未确认的 commentary 正文，确认后清除正文。Server 每个 Run 保留最近 12 条已接收正文，修剪不删除去重身份。全量对账按开始时的 commentary 序号上界发送，之后产生的记录留给后续同步。断联超过显示窗口时不补发被修剪的正文，原生 rollout 不受影响。

工作区准备使用同一同步 API 上的独立可选快照和版本回执。Runner 本机保留每个尝试的最新快照，增量发送未确认版本，全量按原任务分批重放（包括已确认的尝试）。旧版不识别可选字段时照常交换其他事实。Server 从原领取分配核对来源，乱序旧版本和相同版本的重放不改动已显示的记录。

Server 与 Runner 一期通过普通请求完成全量对账与批量增量同步。全量对账可以独立完成同步。增量用于减少重复传输和日常同步延迟，两条路径共用任务、事件、操作和回执身份。

| 路径 | 适用场景 | 契约 |
| --- | --- | --- |
| **全量对账** | 日常通信、离线重连、重启恢复及故障对账 | 按 Task 及关联 Run 枚举领取、控制、进展、终态和停妥证据、业务操作及回执、完整留言和交付文件。按原身份比对并补齐缺项，在增量游标或传输队列缺失时仍可执行。 |
| **API 增量同步** | 正常通信，双方持有已确认进度 | 从接收方已持久确认的位置批量传输新增的完整记录。重试沿原身份去重，确认位置按实际收齐范围推进。 |

Chat 同步以已持久保存的完整对话消息为单位。单次请求可携带多条完整消息以及其他持久事实，任务进行中即可同步。App Server 的 `item/completed` 可以携带完整的原生 `AgentMessage`，`item/agentMessage/delta` 则提供生成中的文本片段。Runner 将成功回合的最终答复与 Agent 主动提交的留言分别按持久记录同步，用户按需读取原生执行过程。 [Codex 通知名称](https://github.com/openai/codex/blob/cc7ba33601286a751477832b01de7b6f8de0dd9c/codex-rs/app-server-protocol/src/protocol/common.rs#L1991-L1996) · [完成与增量通知结构](https://github.com/openai/codex/blob/cc7ba33601286a751477832b01de7b6f8de0dd9c/codex-rs/app-server-protocol/src/protocol/v2/item.rs#L1418-L1448) · [Issue Chat 的留言与执行过程](chat-routing.md#issue-chat-的留言与执行过程)

**已确认。** Server 可以先持久接收 Agent 的完整留言、Task 结算、停妥证据及交付文件引用。原件独立上传，文件引用按实际状态显示为同步中或可下载。需要读取文件的后续工作等该文件可用，同一 Task 的其他独立操作和同一 Runner 的其他 Task 继续同步。 [数据归属](storage.md#建议保存范围)

Runner 请求超过 256 KiB 且含业务记录时，在既有条数上限内缩短记录页，保留原顺序与身份。增量从原 ACK 接续，全量只推进成功请求实际发送的记录前缀。此处不跳过不能单独同步的原记录。

建议每次全量对账先确定一个稳定的记录截止位置。Runner 可继续工作，截止位置以内的记录按原身份比对，缺失内容分批补传。新事实由后续对账纳入，启用增量时也可以从已确认位置接续。Server 对已核实的覆盖范围给出持久回执。遇到原件缺失或同一身份下的事实冲突时，保留证据并报告实际缺口。

**已确认。** 单次请求或回执丢失且持久确认位置仍可用时，沿原记录继续普通同步。Runner 从离线恢复时，按 Server 已登记的原 Task 核对尚未结算、有待同步记录或存在已知缺项的工作。增量位置无法接续时，对受影响的 Task 执行同样的全量对账。已经收齐的历史 Task 在发现具体缺项或显式请求时纳入。某个 Task 对账超时，保留该 Task 的缺项，其余 Task、领取和控制消息继续推进。

Issue 及其关联记录是工作事实的 SoT。来自 Run 的记录按原 Run 和实际执行的 Runner 核对来源。后继领取后，前驱的晚到事实仍沿原执行收件和查阅。Server 根据操作的原授权范围和当前业务条件应用操作。例如前驱迟到的停止回执结算旧 Run，后继的 Run 继续按自己的执行事实更新。持久收齐执行事实和已应用业务操作各有可查回执。批次接收和结算以短事务推进，大原件传输和展示独立进行。

## 交付副本与全量补回

提交交付文件时，Runner 在托管 workspace 之外固定被提交的完整原件，持久保存原文件身份和待同步记录，再返回本地受理回执。Server 完整持久保存文件后更新同一文件的可用状态并确认接收。首次可读的交付按原身份进入父 Task 的五分钟普通窗口。窗内截止固定，重启、重试和补传沿原输入身份消费。Runner 此时可以释放传输临时数据，首期继续保留交付副本与原文件引用。交付副本的自动清理留待后续。 [父子 Issue 的等待与唤醒](task-lifecycle.md#父子-issue-的等待与唤醒)

**已确认。** 原 Runner 下一次与 Server 成功通信的后台同步登记待传文件的引用，并发起独立上传。Run 仍在执行或已经停妥时均适用。连接中断后的第一轮成功同步沿原文件身份继续，已完整保存的文件按原记录返回接收回执。

全量对账按 Server 已登记的 Task 核对交付记录和文件的实际可用性。对账或读取时发现原件缺失，Server 将文件列入原 Runner 的待补清单。原 Runner 或登记在同一条同 Host 接替链上并声明支持共享补件的后继，在后台同步中取得缺项，从 Host 共享目录补回同一文件。全量对账使用相同规则，始终记录最初的产出者。 [数据归属](storage.md#建议保存范围)

全量对账包含 Runner 仍保留的已确认记录。原回执供历史查证，本次补传范围以 Server 当前持有的原记录和文件为准。 [已确认交付的恢复 smoke](plans/full-reconcile-smoke.md#执行结果)

## 按需读取 rollout

Codex rollout 等原生执行原件由实际执行实例保管。Router 原件在 Server 本机保存，工作 Run 原件保存在该 Host 上实际使用的 Codex home。Server 记录实际执行归属和原件引用。Web 或 CLI 打开、刷新执行详情时，通过共用 API 发起当次读取。Router 详情由 Server 读取本机原件，工作 Run 详情按原 Run 查询。前驱仍在收尾时由其本人读取。正式退役后，Server 沿已退役的同机接替链选择后继，把原执行者和持久保存的 thread/turn 交给它。后继查该原执行者的只读 thread 索引，按原 launcher、Codex home 读取该回合。未配置 inspection、不可达、没有绑定和原件缺失均按实返回。

Issue Chat 消息页用已有的 Run 引用呈现折叠入口。用户点开或刷新某段执行过程时，才发起对应 Run 的读取请求。 [Issue Chat 的留言与执行过程](chat-routing.md#issue-chat-的留言与执行过程)

在工作 Runner 配置中可设置 `"inspect": {"listen": "127.0.0.1:8833", "url": "http://127.0.0.1:8833"}`。同机部署可以用回环地址。跨机部署将 `url` 设为 Server 能通过已有可信通道访问的地址，`listen` 由实际转发或绑定方式决定。Runner 心跳公布该地址，Server 按原 Run 使用共用的预共享 token 读取原生回合。未设置地址的 Runner 仍可执行和同步。

## 后续实时流

一期通过普通 API、页面定期查询和 Runner 定期通信完成 Chat、Attention、看板、通知及 Queue 和 Steer。Steer 的实际送达以运行该 Agent 的实例对目标回合的核验和回执为准。

Issue 即时留言随原有序输入带可选 `steer_run_id`；旧 Runner 忽略该提示，继续 Queue。Runner 在原输入上持久记录发送尝试，明确送达才绑定原 Run 并以 `issue_steered` 回传，同一事务写出回执。回执重放不改变确认时间。原生响应不明时用 `clientUserMessageId` 查原 thread/turn 的完整记录，不重发，不因超时转 Queue。只有明确拒收、未尝试，或可核对的终态历史证明未收件时才走原队列。

Issue 投递可携带 Server 持久收件序号 `order_seq`。Runner 判断 Steer 队首和排列新 Run 的输入及对应回执时，沿用 Server 的无序号优先规则。无序号按零排序，彼此维持本地收件顺序，未消费的旧 Queue 输入不会被新 Steer 越过。已知的正序号按 Server 收件顺序排列，不受同步批次先后影响，也不为尚未送达的输入等待。旧 Runner 忽略该字段，Runner 数据库迁移保留已有输入和消费归属。旧 Server 可省略该字段，Runner 不凭本地收件次序推断未知的 Server 序号。 [跨批次排序验证](plans/issue-input-order-across-sync.md)

后续流式 Agent 体验从 App Server 的原生增量事件开始。Router 由 Server 直接转发，工作执行经 Runner 和 Server 转发。SSE 用于订阅指定执行的实时事件，具体转发端点在实现时确定。全屏干预的操作继续走普通 API 和持久投递。完整消息和业务回执按原身份持久保存，重连后可通过普通 API 重读。

## 首期验收

- 领取任务后断开与 Server 的连接，验证 Runner 完成原定工作并保存结果与停妥证据。恢复连接前用本机工具可查原操作。同一故障 fixture 覆盖离线重启与 session 替换。
- 在同一 fixture 中分别只重启 Server 和只替换 Runner。核对已领取的工作、Router 原输入、workspace 归属、等待条件和未同步回执按各自的持久记录接续。
- 将分配 fixture 的两个 Runner 登记到同一 Host，核对 Server 同时列出两个身份并分别更新心跳。一个 Runner 断连后沿原 ID 重连，核对两个实例的任务和回执仍能按原归属查询。
- 同机接替时，让前驱用原 Task 等 CI，在交接期间送达匹配事实，再让后继领取接续。核对后继在原 worktree 只启动一次新 Run，等待期间目录仍由原 Task 独占，前驱按原 Run 补传并自然退役。 [同机接替时的 Run 交接](#同机接替时的-run-交接)
- 仅用全量对账和普通 API 跑完主链。保留 Server 的原任务和派发，模拟部分同步状态缺失。Runner 用持久记录补齐领取、执行进展、完整留言、交付文件、结果和回执。对账期间产生的新事实由下一轮同步补齐。重复发送和丢失回执都沿原身份恢复，用户只看到一次派发和结果。
- 在同一 fixture 中中断交付文件的首次上传。核对来源 Task 的结算和停妥证据可先同步，文件显示同步中，同一 Runner 的另一 Task 可收件和回传。恢复连接后，核对完整文件沿原身份变为可下载。
- 在文件已确认同步并回收 workspace 后，移除 Server 上的该文件原件，保留原交付记录。用全量对账从 Runner 补回，核对原文件身份、完整内容和唯一的可见交付。
- 复用该 fixture，打开详情时核对 rollout 查询读取原 Runner 当时的记录。再断开 Runner，核对 rollout 的读取状态以及 Server 上已同步留言和交付文件的可读性。
- 复用同一 fixture，让 App Server 先发出几段文本，然后完成一条消息，任务继续运行。在生成前后查询，核对 API 只呈现已完整的消息，并在任务进行中同步持久进展。重传同批记录后，每条完整消息只出现一次，最终事实与全量对账一致。
- 用边界测试覆盖乱序、缺口及原归属失效后的晚到事实。Server 保留原执行证据，当前 Issue 状态依据实际适用的操作推进。
- 预分配使用可注入时钟的定向用例。顶层 Issue 未绑定 Runner，A 尚未取件便超过截止时间，此时可改派给合格的 B。A 的取件和撤回并发时，只能有一条转换成功。模拟顶层领取回执丢失、子项操作先到，核对恢复后的子项分配沿原领取回执确定的 Runner。
- 复用主链 fixture，核对同一顶层 Issue 的子项默认使用共用工作目录。上层 Issue Agent 显式指定独立 worktree 时，子项在原 Runner 上使用该目录，续跑保留原绑定。
- 用两个临时 Git 仓库定向验证 workspace 准备，一个从登记主干开工，一个指定起始提交。核对各挂载的路径和实际起始 SHA、Work Agent 的启动目录，以及外层 `AGENTS.md` 能指向各仓库自己的约定。 [多仓目录布局](#多仓目录布局)
- 复用父 Issue 先结案的 fixture，核对结案后 workspace 仍保留，实际目录尚有子 Task 占用时回收请求得到明确结果。待关联 Task 结束且停妥后，用显式请求回收已释放的托管目录。

旧 Tend 的离线执行设计提供了本地执行恢复、持久原件和真实停妥证据的参考。 [旧离线执行设计](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/plans/offline-runner-execution.md#L5-L23)

## 交互式 Issue 的仓库与外部群历史

前一版 Server 查询工作区的 Runner inspection 端点仅为 N / N-1 兼容保留。当前 Server 不再调用它，也无需为独立讨论配置本机 Git 目录。交互式 Issue 的 Owner 在原 workspace 使用标准 `tend_mount_repo`。外部群历史由 Server 验证 Runner assignment 与活跃绑定后，通过原专属 Bot 读取。话题和分页游标限于同一绑定，超长页按 UTF-8 字节分段。若活跃 Runner 正在使用升级前发出的数值游标或字节偏移，从该绑定原先捕获的历史原件继续读取，不重新请求飞书。首次新读仍使用专属 Bot。

Issue 排程由 Server 在现有派发循环处理。Runner 按 Server 宣告的 issue_schedules 能力提供本 Issue 管理工具。定时 Task 的 assignment 包含 scheduled（排程 ID、UTC 毫秒计划时刻）和冻结工作指令。Server 选择准入时的 Owner，Runner 沿用当前 Issue 的独占与恢复机制；下一轮不会占住空闲 slot。 [定时契约](task-lifecycle.md#issue-定时任务)
