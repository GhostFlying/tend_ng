# 任务等待与续跑

**已确认。** Issue 保存持续的目标、Owner 和工作事实。Task 是可由 Runner 独立推进的委托。主动等待暂停当前执行并让出 slot，Task 在待续跑期间保持原身份与目标。

Task 的初始派单保留原样。用户后续原话可以更新当前工作阶段和停点，由原 Owner 在续跑输入中读取。普通留言不替代结构化审批。 [Owner 输入与 session 接续](agent-tools.md#session-接续)

时间线里的派发者、历史接手 Agent 和当前 Owner 是不同事实。只在 Server 提交 Runner 的接受回执时展示该 assignment 合同中的接手 Agent。预分配和取件不能提前创建接手事件，后续 Owner 或 Run 也不改写历史。 [派发与投递](server-runner.md#分配与投递)

Issue 详情的「负责 Agent」展示该 Issue 最近确认领取的具名 Owner。首次领取前显示「未领取」。等待、没有活跃 Run 或接续分配尚未确认时保留已生效的归属，子 Issue 不继承父级的 Owner。

## Issue 标题与改名历史

Router 创建或登记 Issue 时，标题写清具体工作和预期结果，不用「调查问题」「处理请求」这类无法辨认的题目。Issue 的标题是当前显示名，不是目标、授权或阶段，但始终保留足以让用户认出原 Issue 的主题或对象。Owner 可在初步调查后修正不准确的题目，也可在用户追加使工作实质变化时扩展或提炼标题。普通追问、一次表格或盘点、对当前交付范围的纠正不单独替换原主线；实质扩展可概括原主线和新增目标；即使用户明确替换下一步或工作目标，标题也保留原主题或对象，必要时提炼措辞，不机械保留旧字词，也不强制另开 Issue。通常不随阶段或日常进度反复修改，不机械堆砌每个历史阶段。没有次数配额，不通过改标题改变实际工作范围。

已在本地持久领取并实际执行的具名 Owner 可调用 `tend_rename_issue`，只传新标题。Runner 从原 Run 确定 Issue，没有跨 Issue 参数。协调、直接、工作和审阅 Owner 都只能改自己实际领取的 Issue。主 Chat 的 Router 可在部署者当次直接请求中指定 Issue 并代理用户改名。单用户可通过共享 Bearer 的 `POST /api/v1/issues/<id-or-number>/title` 提交 `operation_id` 和 `title`，不依赖 Issue 是否已领取。Web 仅通过读接口展示，不接受浏览器会话改名。标题去除首尾空白并拒绝空值或内嵌控制字符。规范化后最多 1024 UTF-8 字节，避免单个标题阻塞同步，仍不限制改名次数。

Server 按原 Runner/Assignment/Task/Run、Issue 和最新已接受的 Assignment 应用 Owner 操作。仅预留或发出后继分配不改变 Owner。后继已领取时，前驱晚到的有效原操作只确认收件，不覆盖后继标题。Server 以提交顺序记录旧题、新题、具名 Agent 或用户以及提交时间。原操作重传和同值请求不追加可见事件。改名只更新 `issues.title` 和相应账本，不产生上级输入、Router 唤醒、用户通知或工作阶段变化。

看板、Issue 详情、短号链接和历史引用上的当前 Issue 标签读取当前标题。原派发请求和回执、已发放的 Assignment 合同、历史正文及原生执行记录是原时点快照，不因改名重写。新建 Assignment 读取当时当前标题。详情的独立「改名历史」以同 Issue 的有界分页显示前后值，不占用讨论台消息游标。同一份改名事实也按实际发生时间投影到「Issue 动态」，只读显示用户或 Owner 把旧题改成新题；按原改名记录去重，同名请求不显示，不生成聊天消息或唤醒 Agent。

## 工作委派与 Issue 结案

直接创建顶层 Issue 默认在同一事务创建首个 Task，也可显式只登记，后续由原开工入口启动。探索与设计讨论以当前回合答复为主，等下一条用户留言时结束回合而不强行登记评阅。得到实施授权后复用 Issue、Owner 工作区和相容的原生线程。正式委托的调查报告仍使用原结算与评阅约定。

直接创建时未指定 category，优先选已启用且与已登记 Runner、具名 Agent 和所选仓库匹配的类别。心跳和空闲 slot 只影响后续分配。没有登记匹配时仍按目录顺序受理，显式选择与重放回执不变。

顶层 Owner 保留用户原目标、授权和停点。单人交付由 Work Agent 在原顶层 Task 执行，不创建占位子 Issue。各级 Work Agent 按需委派可独立推进的目标，根深度为 0，工作子项最深为 3。最深的作者仍可申请自己的绑定审阅子项。Server 按 category 分配具名配置，Runner 持久领取后生效。同一份明确交付默认由一个作者 Task 连续调查、设计或实施、验证、吸收反馈和局部修订，阶段交付不拆新 Task。是否拆分由责任 Agent 按工作能否独立推进和仓库约定决定。

只读调查或待确认建议以一份主报告说明根因证据、推荐以及会影响决定的取舍或未知，备查证据按需提供。需要用户作决定时沿现有 Attention 等待，保持原停点。已直接授权的实现按授权完成，不另设调查或审批阶段。

**已确认。** 子 Issue 之间的先后顺序、代码起点与交付衔接由 Issue Owner 协调。后续子项需要前一项改动时，Issue Owner 可以安排它在共用 workspace 接着做，也可以为独立 worktree 指定前一项交付的分支或提交。需要整合多项交付并验证时，Issue Owner 可以把这项工作交给合适的工作子 Issue。 [新 worktree 的起点](server-runner.md#新-worktree-的起点)

Issue 或绑定群里的追问、解释和局部步骤，若无需正式交接、交付用户要求的文件或交付方案或阶段成果的修订版，用当轮原生 `final_reply` 回答。凡调用 `tend_report_result`，包括追问触发的正式交付，都对照当前标题和 Issue 整体目标说明本次交付、主目标进度、仍未完成的工作和未核实的验收门槛，不用局部步骤的回顾取代正式报告。用户确认整体范围实质变化时，用 `tend_rename_issue` 同步标题，不因单次局部步骤改题。

Work Agent 可以随时提交阶段或最终产物。`tend_submit_artifact` 只用于用户要求的交付物、审阅或提案所需原件，以及截图、验证日志或阻塞操作所需二维码等具体证据。未要求交付的内部计划、草稿和过程日志留在工作区。用户要求交付的 Markdown 计划仍是产物。Owner 也可以显式结算自己负责的 Task。Task 结算可与最终产物同一次提交，也允许无产物结算。各 Issue 的结案由各自 Owner 决定。子 Issue 仍在推进时，父 Issue 可以先结案。子 Issue 的实际状态和 Owner 继续保留，停止与资源归还依据相应控制操作和 Runner 的停妥证据。 [Run 正常结束时的 Task 结算](#run-正常结束时的-task-结算)

结案指引要求顶层 Owner 对照原用户目标说明实际交付、尚存风险和有影响的子项后续安排。产物、Task 结算和 Issue 结案沿原操作持久化，界面按 Server 已应用的事实显示。 [Agent 角色](design.md#agent-角色)

活跃 Run 的 CloseIssue 先保存结案意图。该 Run 正常停妥，原生终答和正式交付在 Tend 可读后，Server 才把 Issue 置为已完成并发布同一条完成事实。正常静默回合不需要额外消息。已停妥、交付齐备的空闲 Issue 可立即结案。失败、取消、停放或后续 Run 不继承旧结案意图。各渠道独立等自己的出站结果就绪后再展示完成，不阻塞 Server 或 Web。 [结案顺序](plans/issue-completion-order.md)

用户明确要求当前 Issue 交付计划、报告或附件后原地等待确认或审阅时，顶层 Owner 用 `tend_report_result` 上报阶段结果和原件，再用 `tend_request_attention` 的 `after_report_id` 引用该次报告操作，登记一个具体、可作答的选择。原 Chat 实际发布该报告后，才可以发布关联问题。独立 Attention 不使用这项依赖。结束当前 Run，停妥后归还 slot，Issue 保持开放。报告或附件回执不等于结案。答复唤醒原 Task 后，Issue Owner 决定继续还是结案。顶层独立调查以报告为约定交付时默认等待评阅，明确要求交报告就关或不用等时照办。子调查向父 Owner 交付，由父 Owner 验收。其他工作无明确等待要求时，Owner 仍可在目标达成后上报并结案。用户只指定阶段终点、未要求原地等待时，不按阶段交付提问；到达终点后再按实际门槛处理。 [结果怎样回来](chat-routing.md#结果怎样回来) · [当前步骤审批门槛](plans/owner-approval-gate-guidance.md) · [等待期间的用户输入](#等待期间的用户输入)

### 用户结束当前评阅并结案

已发布的调查结论若有显式绑定的当前评阅，部署者可以在 Issue 详情直接结案。Server 在同一事务核对 Issue 开放、评阅仍待该用户处理、原件可读且当前 Issue 子树没有实际运行或待执行工作。独立问题即便引用相同报告和具有相同文案，也不是这次评阅。阶段批准、仅链接报告的普通问题和过时版本不提供此操作。

结案记录真实的用户操作和 Issue 关闭状态，只结束当前评阅，不写答复、批准或 Task 结算。重复提交原评阅返回原收据和当前状态。Server 不排入任何工作，不唤醒 Owner、Router 或父 Issue。当前关闭状态是这次手动结案时，独立普通问题仍可从 Issue 作答。真实追问或独立答复仍沿原路径接续，随下一条真实输入向 Runner 同步已结束的评阅事实，运行确实开始时按原规则重开。 [交互和验证](plans/issue-user-close.md)

## 父子 Issue 的等待与唤醒

**已确认。** 各级 Issue Owner 取得 Runner 的本地持久委派回执后，手头工作处理完即可结束当前回合。Runner 确认停妥后归还 slot，待同步的委派留在本机持久记录里。父 Issue 保留当前 Owner 和工作上下文，等待期间由系统保存待处理输入。

同一个尚未结算的协调目标沿原 Task 接续。等待子项时，原 Task 保留协调责任并让出执行 slot 和新任务准入容量。子项回报成为原 Task 的持久输入，Owner 在下一次开工时使用新的 Run。原协调目标结算后，由后到的独立工作建立新的 Task。

Issue Owner 已持久委派子项后，如果这轮 Run 因 API 等原因失败并停妥，沿原 Run 保留失败证据。仍需跟进的协调目标继续等待子项回报，收到后沿原 Task 启动新 Run，由 Owner 判断后续动作。

派发应用失败沿原派发身份送回发起方。子 Issue 的状态改变、显式留言和报告送至直接父项。父项可引用整棵子树已发布的交付文件，在自己的报告中上交原件。Server 在报告所列原件全部发布后持久投递给父 Task，按报告 ID 去重。空闲或等待中的 Owner 由输入重新调度，正在执行的 Owner 在下一轮消费。 [旧 Tend 的回传](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/issue-agent-design.md#L81-L84) · [执行 slot](server-runner.md#执行-slot)

文件交付首次在 Server 完整可读时，沿原交付身份生成新交付输入。先到的 Task 结算和留言按各自事实送达。已交付文件的补回沿原身份恢复可用状态。 [交付副本与全量补回](server-runner.md#交付副本与全量补回)

上级 Issue 已结案时仍按必送规则唤醒。顶层 Issue Owner 自身的 Run 开始时持久重开，读取原结案和新的子项事实后，再决定是否显式结案。子 Issue 的晚到事实和结果始终留在来源子 Issue。纯进展、回执和已有记录或原件的补传只补齐来源事实。新交付以实际发生的交付行为为准。 [Issue Chat 合并展示](chat-routing.md#issue-chat-合并展示)

同一父 Task 的普通输入按固定五分钟窗口调度。第一条普通事实入账时固定截止，窗口内追加不延长。普通包括 Agent 子项留言、正式报告、新文件首次可读、子 Issue 结案和仍开放的子项成功停妥。所有事实立即持久化并可按原来源查看，到期组内一起投递；父 Task 正忙时由后续 Run 读取。用户留言或转发、Attention 请求和答复、取消与停止控制、失败停妥和派发无可用候选属于即时路径。同一目标接受即时操作时，先把先前已受理的普通窗口和已匹配外部批次释放为有序待送，再与该操作一同提交。该操作之后的新事实另起一批。正常读取不释放窗口，释放本身不创建 Run。顺序取自 Server 的持久收件与可核实的因果关系，不比较 Host 时钟。过期重传与现有原件补回不再计新事实。已终结的父 Task 在普通窗口到期前不因该窗创建后继 Task。

## 执行失败后的接手

**已确认。** Runner 保存原 Run 的失败结果和可核实的原因。确认该 Run 实际停妥后，Runner 在本机结束本次执行并归还 slot，随后同步记录。停妥待确认时，保留关联资源的占用并沿原 Run 对账。 [执行 slot](server-runner.md#执行-slot)

模型启动前，Git fetch 明确报告本地引用当前值与预期值不符时，Runner 在同一 Run 持久记录首次诊断并重试一次。Runner 重启时复用已保存的重试结果；若结果未知，确认旧命令停妥后上报中断。对冗长的 Git 输出扫描完整诊断，将关键错误和末尾片段随停妥回执同步。权限、路径或普通锁文件错误直接保留实际失败。Server 在接收失败停妥的事务中按 Run 去重。直接创建的顶层 Issue 只在 Issue 内记录原 Run、原始错误和重试状态，不唤醒主 Router。原先由 Router 派发的顶层 Issue 仍通知主 Router，带阶段、原始错误、重试状态和原 Issue 链接；子 Issue 走上级 Owner 通知。原因解除后可在原 Issue 留言接续。

当前 Owner 接手原失败事实和已完成的进展。已明确的 API 或 Provider 故障沿原错误处理，由 Owner 决定如何恢复、重试或结束。执行系统中的非预期异常作为待修复的缺陷，由 Owner 依据原证据跟进。归因未明时保留已有事实供调查。需要上级决定的事项沿原 Issue 逐级上报。Issue Owner 能决定时用 `tend_answer_child_attention` 回答原子 Attention，确需用户决定时用 `tend_escalate_attention` 传原 ID 并保持原问题未答。仅自己的新问题用 `tend_request_attention`。 [逐级上报与用户决策](chat-routing.md#逐级上报与用户决策)

已开始模型回合并停妥为失败的顶层 Task，在 Issue 仍开放、未停放或停止、且无未答 Attention 时，按 Run 登记一条阻塞 Attention。若已有未消费、可投递的部署者留言或经验证的主 Chat 转发，直接交给后继 Task，不再追问。协作者留言和其他后台输入不能代替部署者决定。直接创建的 Issue 沿 Issue 及已绑定的群或话题发布，主 Chat 派发的 Issue 由 Router 在原对话发布。定时发生点和回合开始前的失败保持各自原路径。工作子项失败立即带 Agent、分类、模型、effort 和原错误通知父 Owner。绑定 Review 仍将结构化裁决送到作者。

发布后若原 Task 已失败且仍是 Issue 最新 Task，真实答复进入同一 Issue 的后继 Task。部署者也可在该 Issue 直接留言，已发布的失败问题随之解除，原话交给后继 Task，不记为正式答复。失败前已接受但未消费的原答复不自动转给后继。改派开工撤回仍待答的旧自动问题，历史仍可查。空闲等待任务改派时，原 Runner 先确认停止及归还工作区，过时等待撤回，未消费的普通输入随新 Task 继续。 [同 Host 改派](agent-selection.md#同-host-改派)

## Run 正常结束时的 Task 结算

旧 Tend 的验收回合正常结束但缺少工具裁决时，Runner 会向原 Agent 补问一次。 [正常回合缺少裁决用例](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/harness/orca/worker_test.go#L549-L562)

**已确认。** Runner 确认工作 Run 正常结束并实际停妥时，归还 slot。已经在本地受理的显式结算沿原操作同步，已登记的 Task 等待或续作沿原安排接续。其余尚未结算的 Task 由 Runner 根据原 Run 补记一次正常完成，允许零份产物。Runner 持久保存结算和原 Run 的关联，重传沿原结算身份去重。失败和取消按各自的处理规则收尾。 [等待和续跑](#命中事件与续跑) · [执行失败后的接手](#执行失败后的接手)

例如 Work Agent 完成一次只需核对现状的工作，Run 正常结束后即可结算 Task。交付记录按 Agent 实际提交的产物展示，执行说明沿原 Run 按需查看。Task 结算沿原委派关系回传，供上级协调；所属 Issue 由其 Owner 决定是否结案。 [Agent 本地受理](agent-tools.md#本地受理与业务结算) · [执行 slot](server-runner.md#执行-slot)

## 已结案 Issue 的追问

用户追问或收到按原约定必须递送的事实时，可按现有规则安排同一 Owner 的新 Task。消息收件、排队、领取以及看板读取不重开 Issue。Server 首次确认本 Issue 的新 Run 实际开始时，若 Issue 已结案，在同一同步事务内持久重开，记录原生 Run 引用并更新时间有变化的看板阶段。重传旧 Started/Stopped 不重复改变业务状态；取消态不自动重开。仅后代的 Run 不重开父 Issue，开放父树仍聚合后代执行。

Run 停妥后按开放 Issue 的普通规则进入待推进、等待等阶段。Owner 处理新事实后显式再次结案；一条无需后续工作的答复也可以在同一 Run 中主动结案。显式重开仍沿原控制操作。 [Owner 回合指引](roles/owner-followup.md) · [看板阶段](plans/issue-board-phases.md)

新 Task 保留自己的分配、输入和 Run 身份；原生会话按同一 Issue、具名 Owner 和相容的执行绑定续接，不依赖旧 Task ID。原 thread 不能复用时，交接最新已接受报告的摘要和稳定引用。 [Codex 原生会话](codex-rollouts.md)

## 取消与逐级停止

**已确认。** 取消整个 Issue 时，预期沿委派关系逐级停止相关工作。Owner 取消自己的 Issue 时，Server 在同一事务向其余尚未结束的子树 Task 提交停止控制，发起取消的 Task 在本轮实际停妥后结束等待。尚处于取消范围的子项停妥回执保留在原 Task；离线委派迟到时登记原身份并结算取消。用户指明子项时，沿该范围处理。

针对 Runner 上执行的停止控制持久投递给目标 Runner。Runner 收到后实际执行停止，停妥证据和控制回执保留原 Task、Run 与操作身份。取消意图、控制送达和实际停妥分别可查。确认停妥后归还 slot，Runner 离线时保留尚待送达的控制。 [Runner 的本地接收](server-runner.md#派发与本地接收)

Server 确认 Task 尚未投递时，可以在本机结束原派发并记录取消。领取结果待确认时，沿原分配核实接收和停止。Runner 已接收的 Task 若仍在本机排队或 `waitfor`，由当前负责该 Task 的 Runner 结束待执行或待续跑安排。原等待和外部事实保留在历史里，相关执行确认停妥后释放目录占用。 [匹配时机与预分配有效期](server-runner.md#匹配时机与预分配有效期)

Issue Owner 显式将父 Issue 标记为业务已取消。Server 应用后，父 Issue 显示「已取消」，子任务仍按实际证据显示运行、停止待确认或已停。原停止控制继续投递和对账。

## 开放 Issue 退回待安排

已开始且仍开放的 Issue 可原地退回待安排。Server 在同一事务暂停所选子树的调度，沿原 Task 提交停止，并从该操作后的状态决定是否可派发。未投递分配可撤回，Runner 已领取、排队、等待或运行的工作按原证据停妥。API 的受理不证明 Run 已停止。已确认停妥后让出 slot 和目录独占，保留目录、原 Issue 短号、工作、对话、历史 Run、等待记录、交付与 PR 关联。退回不改变 Issue 的业务开闭。

待安排仍可接收事实和留言。迟到的旧执行事实仍在原来源入账，不能凭到期窗口、旧委派、旧决定或旧控制重入调度。主 Chat 可按用户请求停放任意来源的 Issue，归档 Chat 的 Router 只处理原 Chat 来源的 Issue。CLI 与 Web 共用用户 API。看板分列不修改业务状态。

等所选子树的旧执行停妥后，显式开工在同一目标 Issue 建立后继 Task，沿原派发要求和当前归属接续。子项仍待安排，由 Owner 决定何时继续。尚未消费的普通事实可交给明确开工的后继。原 Task 的精确等待、Attention 决定和绑定审阅不自动恢复或重投。绑定审阅需由作者明确登记审阅请求。重传原操作 ID 读取原回执，不重放历史操作。

## 重开后的接续

**已确认。** Issue Owner 可以显式重开同一个 Issue，保存新输入或重开原因。即使旧子执行仍为「停止待确认」，也可以记录父 Issue 已重开。已有 Task 和执行保留原状态与历史，停止控制及迟到回执继续沿原执行处理。

重开后的工作由 Issue Owner 决定，在原 Host 按 Issue 树当前归属调度。Runner 不可用时等待恢复，缺 slot 时留在队列。复用原 workspace 写入前，由 Runner 根据实际退出或隔离证据核实旧执行已失去写入权。 [Issue 树的 Runner 归属](server-runner.md#issue-树的-runner-归属)

## 独立审阅

**已确认。** Work Agent 可以在当前原工作 Issue 内调用未参与该范围实现的 Codex 原生 subagent 完成自选独审。由 Tend 单独分配审阅时，创建 `review` 子 Issue，由 Review Agent 承担。用户、仓库或平台明确要求的审阅方式仍作用于相应操作。

调查通常直接交付，用户明确要求复核或新证据可能改变关键结论时，只复核有必要的点。复杂实现建议审阅实际候选。

候选涉及 Token 用量记录、汇总、覆盖、价格估算或相关持久状态时，审阅按 [Token 用量契约](token-usage.md#评审检查) 核对原始记录是否保留、unknown 和部分覆盖是否保持真实、汇总是否可从原始记录重算，以及新增持久汇总或其他持久状态是否说明了用户可见错误和仅靠现有原始数据重算不足的原因。

候选新增防御、校验、拒绝或其他限制时，作者和审阅都按 [共用评审边界](roles/defense-review.md) 核对信任边界、实际支持并运行的入口、边界内可达故障、用户可见后果，以及验收是否覆盖一条代表性正常流程。Tend NG 的具体边界和既有基线见 [工程约定](../AGENTS.md#设计约束)。

Runner 通过 App Server 观察实际执行，记录发起线程和子线程的关联。创建回执记录 subagent 已创建。子回合终态或 `wait` 返回的该子 Agent 状态提供实际完成、失败或中断证据。已持久保存的线程历史按原 thread ID 补读，缺少终态证据时保持待确认。 [原生创建与等待事件](https://github.com/openai/codex/blob/cc7ba33601286a751477832b01de7b6f8de0dd9c/codex-rs/app-server-protocol/src/protocol/event_mapping.rs#L97-L134) · [等待结果的状态](https://github.com/openai/codex/blob/cc7ba33601286a751477832b01de7b6f8de0dd9c/codex-rs/app-server-protocol/src/protocol/event_mapping.rs#L224-L258)

Work Agent 显式登记候选提交或产物、审阅范围及结论，引用 Runner 观察到的子线程和本次审阅结果。记录随原工作 Issue 持久保存，通过现有 Runner 与 Server 同步回传，Issue 详情按需读取。

确需由 Tend 单独安排时，发起方用 `tend_request_review` 绑定候选、范围、原作者 Issue/Task 和审阅 Issue/Task。支持递归的 Runner 将审阅直接挂在作者 Issue 下；旧 Runner 保留顶层协调者作为子作者审阅的父项。审阅在作者所属 Runner 本地排队。作者可在请求被持久受理后继续本轮，Runner 确认实际停妥后才允许审阅取得同一 workspace，即使同轮还登记了 `waitfor`。等待命中或审阅结论可先送达本轮作者 Task，但已排队的绑定审阅优先，审阅 Run 实际停妥后作者才续跑。普通共用目录的 Task 仍不得占用该目录。 [Workspace 分配](server-runner.md#workspace-分配)

`tend_deliver_review` 将结论、证据和来源绑定到本 Run 所审的请求。无结论终结回报对应轮次的原停止或准备失败事实。每轮至多一条直接作者输入，不重开已终结的作者 Task。普通结案和留言仍沿父级投递，用户确认仍走原 Chat Attention。

作者根据结果在原 Task 或同 Issue、同 workspace 的后继作者 Task 内修订。需要复审时，用 `tend_request_review` 提交不同候选并带结果中的 `child_task_id` 作为 `review_task_id`。已有审阅实际停妥并结算且前一结果已消费后，新输入让同一 Review Issue、Task 和 Reviewer 再次排队。若原作者 Task 已终止，后继 Task 也可引用已结算但未消费的结果，前提是没有未完成的审阅轮次。新结果只回到提交该轮请求的作者 Task。两轮间归还 slot。审阅 Issue 保持 Owner 原先决定的 open/closed 状态，复审不代为重开或改变 Owner，已取消的审阅不重新执行。原 Task 的普通讨论继续持久保存，结束后的讨论不代替复审请求。候选、范围、请求、证据及结果身份逐轮保留。

rebase 或冲突解决后，作者保留最近受审的候选、该轮审阅结论及审阅依据，并比较实际补丁或 range-diff、冲突解决及新基线对受审行为的影响；必要时比较合并树或做定向验证。不能只凭 SHA 相同或 patch-id 声称语义相同。无实质变化且该轮审阅仍适用时，记录旧/新候选及沿用理由，不重复例行复审；最近一轮要求修改时，不得退回较早的通过结论。有实质变化时，请原 reviewer 复审增量和影响，不确定时先核对。首次独立审阅、当前候选的必需 CI 和目标仓库硬性审批仍照常；审阅存在或结束本身不等于通过，不得把不适用的已完成审阅或尚未通过的审阅报告为通过。 [复审判断](roles/rebase-review.md)

Server 在应用请求的事务内核对实际作者 Assignment、未完成的停止控制以及作者和审阅两边的 Issue 祖先。取消或正在停止时，迟到的请求保留本轮未运行回执，不重新排队。重开 Issue 不复活已经停止的作者 Task。

在原 Runner 和兼容配置内优先继续同一原生 thread。明确无法读取原 thread 时，从持久的本轮输入和历史回执新开 session，Issue/Task 不变。连接中断、临时异常或未知恢复结果不证明原 thread 不可用，保留相同准备 Run 重试。同机 Runner 接替后，复审等待前驱原审阅 Assignment 的停妥交接证据，继续使用原具名 Reviewer。只换执行 Assignment，保留原 Issue/Task 和审阅历史，不迁移原生 thread。 [Task 结算](#run-正常结束时的-task-结算) · [Session 接续](agent-tools.md#session-接续)

## PR / CI 的 subscribe 和 waitfor

**一次性定时检查。** 已协商 `timer_waits` 的 Owner 也可登记带时区的绝对截止时间和原因。登记本身不释放 slot；即使到期先于本轮停妥，输入也不抢占该 Run。Server 的现有调度器按截止索引认领预约，在同一短事务保存到期事实和原 Task 的有序输入。Runner 断线时保留输入；兼容的同 Host 接替方接收未消费意图并从 Server 重取该 Task 的未消费输入，不单凭交接的排队状态启动空回合。普通消息不解除预约；清除等待、结案或停止不会把过时的定时输入移给后继 Task。

Agent 的等待入口为 `waitfor`。`subscribe` 和 `waitfor` 共用按来源、对象、适用版本及判定条件描述的匹配。首期支持 PR 状态和 CI 检查，例如等待某个 PR 合入，或等待特定提交的指定检查到达终态。需要区分检查的运行或 attempt 时，条件携带对应身份。

- **`subscribe`** 把命中的事实经所属 Runner 送到订阅者的输入队列。当前执行可以继续，事件按 Optional / Required 和合并唤醒约定处理。
- **`waitfor`** 一次提交具体条件和暂停意图。条件通过校验且尚未满足时，Runner 本地持久保存等待条件、已完成的进展和接下来要做的事，工具返回本地回执。Runner 确认本次执行停妥后归还 slot，原 Task 保留已分配的工作目录。只有该 Task 自己的绑定只读审阅可以在等待期间使用目录。同一目录的其他 Task 等原占用释放。Task 保持等待状态，相关事实随后同步。 [Workspace 分配](server-runner.md#workspace-分配)

GitHub 可重跑的 head 汇总和未固定 run 的具名检查在登记后重新采集。重跑的 workflow 按 run ID 和 attempt 精确匹配。等待中的 PR 冲突随原 Task 输入投递，保留 pull 来源和实际 head。Runner 本地已有从 Server 同步的精确轮次或其他固定条件的匹配证据时，`waitfor` 可以返回该证据，当前执行继续。缺少对象或判定条件的调用返回校验错误。

## 命中事件与续跑

Server 持久保存匹配事实，按原等待和 Task 生成直接投递。每一层登记等待的 Agent 都通过当前负责该 Task 接续的 Runner 收到命中事实。同一命中在外部事实批次中按原身份请求一次唤醒。待续跑期间目录占用仍属于原 Task。Runner 确认原占用并取得 slot 后，为原 Task 启动新 Run，在原目录继续。在同一 Runner、兼容配置及原 workspace 内，前一 Run 已停妥时优先恢复同一 Task 的原生 thread。已知不兼容或原 thread 不可用时，从原 Issue、Task、输入、回执和 workspace 新开 session。前次执行未知时不得另启动。若恢复返回旧 thread 仍 active，Runner 持久保留本次预备 Run、未确认消费的输入及原目录独占，重新探测同一 thread，直到可以确认接续。此时丢失 rollout 或更换启动配置不视为停妥证据。 [PR 和 CI 事实的采集与投递](design.md#pr-和-ci-事实的采集与投递) · [同机 Run 交接](server-runner.md#同机接替时的-run-交接)

如果匹配事实先到，Server 仍可在收到等待意图后用该事实匹配。旧执行尚未停妥时先保存已命中事实，待可续跑后调度。条件命中依据所等待对象及对应版本的实际证据记录。

旧 Tend 的精确 PR 等待覆盖先捕获事实、实际停妥后续跑同一 Task 的竞态。 [旧 PR 等待竞态](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/plans/pr-external-waits.md#L7-L10)

同一份结构化方案在修订时保留原 Attention 和历史版本。批准使用原 `AttentionAnswered` 唤醒和责任链。Issue 的批准事件取自同一决定记录，有对应输入的原生回合证据后才算接续。 [结构化方案批准](chat-routing.md#结构化方案批准)

Issue 页显式提交的普通 Attention 答复同样固定在原 Task。提交时拒绝已终止或正在停止的原 Task。答复落盘后若原 Task 尚未实际接续便终止，保留答复原文和输入，不为该答复创建后继 Task，也不把答复迁入其他后继工作。只有对应输入的原生回合证据才能显示已经接续。普通 Chat 答复不改变其既有行为。 [Issue 入口](plans/ordinary-attention-issue-reply.md)

## 等待期间的用户输入

Codebase CQ 的等待固定到登记的 MR 和本轮构建。节点失败输入只恢复原 Task 处理该次进展，不消费终态等待。回合停妥后仍可等待同一构建，不必重新登记；普通留言可先行唤醒，终态输入才解除该笔等待。退出该目标时显式撤回。 [CQ 等待与验证](plans/codebase-cq-wait.md)

普通 Attention 的撤回只解除指定问题的等待。不生成 `AttentionAnswered` 或新的原生 Run，不关闭 Issue。若真实答复先落盘，撤回请求为空操作且答复沿原路径继续。Runner 只在 Server 确认发生撤回后移除本地义务。停妥观测与确认交错时，Server 依据原 Task 剩余待决或待交接答复计算等待，原观测不改写。子项、外部事件或其他 Attention 的等待保留。停妥时若没有其他等待，且剩余 Attention 均有未确认的撤回，Runner 不凭这份未确认的等待开新 Run。成功停妥时已明确登记接续的真实排队输入仍留在原 Task。撤回确认后没有留下等待的，其他未读输入按原终止与后继规则处理。未生效的回执也解除这道隔离，让仍有效的等待可以正常接续。

**已确认。** `waitfor` 用于释放空闲期间的执行 slot。Router 转来的用户补充、工作方向变更和 Attention 答复，以及用户在 Issue Chat 的直接留言，及时沿原收件关系持久入队并请求唤醒 Owner。其他需要唤醒 Owner 的输入按各自的投递时机进入队列。

已有活跃回合时，Queue 消息在下一轮消费。已停妥让出 slot 时，原 Task 在所属 Runner 上排队，取得 slot 后沿已有目录绑定处理可交付输入。原等待条件及当前证据随输入提供给 Owner，由它决定继续推进、等待或调整工作。用户输入和外部事件同时到达时，保留各自身份，沿原 Task 一起处理已可交付的输入。

## 首期验收

复用主链 fixture，并将 Runner A 容量设为一个 slot。增加一台满足子项要求且空闲的 Runner B。Issue Owner 拿到本地委派回执后，子 Issue 在 A 排队，待同一 Runner 归还 slot 后由 Work Agent 领取。子 Issue 结算后，Issue Owner 用原 Issue 责任恢复。核对每一步的实际运行数、Runner 归属和原回传身份。

在同一主链验证父 Issue 结案时仍有子项未结。子 Issue 晚到的原件补传只补齐原记录。随后模拟业务状态改变、Agent 留言及新交付，核对直接上级收到原事件，报告逐级引用同一原件，顶层状态由 Issue Owner 显式决定。父 Issue Chat 可读到原子 Issue 留言并保留其身份。

复用主链中的用户决策场景，用 API 故障和执行系统异常验证同一收尾路径。在没有结果报告且 Server 断联的场景，Runner 确认失败的 Run 停妥后在本机归还 slot，保存原失败证据。恢复通信后核对故障处置归到原 Owner，并覆盖逐级上报、用户决策项及答复回到原工作。

复用断联 fixture 验证取消和重开。停止控制发出后，父 Issue 可以记录业务已取消，也可在子执行报告停妥前重开。原 Runner 离线期间保留待送控制，新工作在原 Runner 等待。恢复后沿原操作和实际停妥证据结算，核对迟到的控制或回执只作用于原执行，后续执行在原 workspace 可安全复用时取得写入权。

在 `waitfor` fixture 中取消已停妥的 Task，核对该 Task 结算与目录释放。随后送达原条件命中的 CI 事实，沿原身份记录外部结果，确认原 Task 的执行历史仍只有原 Run。

用一台只有一个 slot 的 Runner。Task A 对具体 CI 条件调用 `waitfor`，停妥后归还 slot。使用独立 worktree 的 Task B 取得 slot，使用 A 的工作目录的 Task C 等待目录。A 的匹配事件到达后，A 保持目录占用并排队等 slot。B 停妥后，以新 Run 在原目录续跑 Task A。复用同一 fixture 验证事件先到、等待或停妥后到，以及重复投递时的单次续跑。用局部测试核对缺少条件的校验错误和已有匹配证据时的直接返回。

复用该 fixture，在 CI 尚未命中时向 A 发送普通用户补充。A 在 slot 可用时沿原 Task 处理消息，原等待条件仍可查。补充和匹配事件同时成为可交付输入时，核对一次实际续跑读到两份原输入。

用 App Server fixture 验证原生审阅的创建、等待返回时子 Agent 仍在执行、子回合实际结束三个事实。用原父子线程身份重放，核对审阅记录与候选和结果仍归原工作子 Issue。

调查评阅等待沿用普通报告依赖。首次结论、在讨论中引用的消息和评阅依据共用一个 ID；停妥后释放 slot。普通追问或补查沿原 Task 作答，新证据推翻结论时显式关联旧消息。

### Issue 定时任务

定时定义属于一个已有 Issue。同一 Issue 可保留多条定义。部署者可以委托主 Chat 先登记长期 Issue，再建立排程，例如在工作日 09:00 汇总 CI。已领取 Issue 的 Owner 也可以在自身工作范围内安排检查。每次执行沿用固定指令和当期 Owner；时间推移本身不产生新的业务授权。

Server 根据 IANA 时区计算五字段 cron、常用频率或带偏移的一次性时刻。hourly 为整点，daily 为每天 09:00，weekdays 为周一至周五 09:00，weekly 为周一 09:00。发生点和独立 Task 在同一事务内创建并保存当时的指令。已有工作占用原 Issue 时，新的 Task 可查询、可按 ID 单独停止。排队期间输入仍交给当前 Owner，释放后按序使用原 Task ID 准入。长期 Issue 首次开工时校验当期分类目录；分类已停用时该次 Task 记为失败，历史显示原因，后续发生点独立准入。领取沿用 Runner 派发协议，实际开始与停止由 Run 回执确认。一个 Task 内的多次 Run 和一次性 timer wait 继续走原接续流程。独立的一次性排程和立即运行各产生自己的 Task。

同一周期的前次 Task 尚未结束时，本轮记录重叠跳过。Server 重启按日历从当前时间反查最近一次到期点，向前计算下一次；每个排程与计划时刻只能生成一条自动发生记录。暂停单条或全部排程都会保留上次游标、定义和历史，已经到期、已准入或正在运行的工作沿用原生命周期。恢复与改期从未来计算，已错过的一次性时刻在恢复时结束。Issue 进入终态时暂停启用项并取消未准入的发生点；重开后须显式恢复。

未来时刻不参与队列或看板分列。两次发生之间无其他工作时保持 Open / 待安排。到期产生可执行工作后显示待推进，真实 Run 开始后显示进行中。原 Task 等待回复时，排队中的定时 Task 保留原 ID，看板继续显示等待中。Issue 显式停放期间照常记录到期和重叠。旧工作和停止回执停妥后可以显式开工，排队的定时 Task 在开工 Task 结束后依次准入。正常完成一次定时工作后保持长期 Issue 开放。

部署者可逐条开启专属飞书工作群的 Run 停妥通知。设置在创建发生点时冻结，不改变原 Task 准入、重叠记录、等待接续或 Chat 通知。任务在同一发生点内若有多个实际停妥的 Run，按其各自身份结算；没有 Run 回执的发生点不补造 Run 消息。 [群投递契约](chat-routing.md#issue-的飞书关联群)
