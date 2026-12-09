# Agent 工具与本地受理

GitHub PR CI 的 `tend_waitfor` 可省略 state，默认 `terminal`。例如重跑 run 123 的第 2 轮，登记 `{"event":"ci","url":"https://github.com/example/guide/pull/82","head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","run_id":"123","run_attempt":2}`。使用双方已协商的 `github_attempts`。Server 读取指定轮次并核对 PR 与 head；请求时该轮已经完成也能收到。具名检查的 `run_id` 仍为 check-run ID。显式 `tend_subscribe` 保留 state 过滤，订阅 success 时仅收成功。开放 PR 确认冲突时，等待者可收到 `event=pull, state=conflicting`。若已核对 run、attempt、head 但 GitHub 未提供关联 PR，原 Task 收到一次带身份的 `pr_association_unknown` 诊断。原等待保持 active，关联恢复后可接收真实终态。Owner 也可预约单次复查。已确认的精确终态在 PR 暂时不可读期间仍可供新订阅匹配。

Owner 的 `tend_waitfor` / `tend_subscribe` 也支持已协商的 Codebase `cq`：提供规范 MR URL、`run_id`（正整数 CQ build ID）及 `state: "terminal"`，不填 `head_sha` 或 `check`。无需为同一构建后来失败的节点或最终结果再登记。程序仅陈述事实，是否调查、重试、修复或请用户介入由 Owner 按当前授权决定。可登记等待时停止本轮，不循环读终端。

协商 `review_watches` 后，Owner 可用 `tend_waitfor` 或 `tend_subscribe` 登记 `{"event":"review","state":"approved","url":"https://github.com/example/guide/pull/82"}`，也可用 Codebase MR URL。可指定完整 `head_sha`，不填 `check`、`run_id` 或 `run_attempt`。至少一人已批准且当前整体审阅门槛满足才命中。等待会请求新观察，不重放历史批准。用 `tend_link_pull_request` 关联 Issue 后，新增批准者（即使门槛仍未满足）和门槛满足也会作为必送事实进入自动批次。首次观察建立基线，不补发历史。事实带完整批准者名单和候选 head，不扩大用户授权。

只有 Owner 的 `tend_waitfor` 可预约一次检查，例如 `{"event":"timer","due_at":"2026-12-03T10:30:00+08:00","reason":"只读检查 TTP 审核是否已有结论"}`。提供带时区的 RFC 3339 时间和非空原因（最多 2048 字节），无需 URL。每次新登记独立；同一调用重放复用操作 ID。工具受理后结束回合。同步时已过期的预约无需重设。到期输入 `timer_due` 带原 `watch_id`、时间和原因；它不是平台结论或新的授权。`tend_clear_waits` 撤回当前 Task 尚未消费的定时等待，`tend pr watches <issue>` 可核对登记和到期事实。

一期采用 **Skill + 本机注入 Tend 工具**。Agent 以非沙箱模式运行。Router 的工具由本机 Server 处理，Work Agent 和 Review Agent 的工具由运行它们的本机 Runner 处理。需要代码的工作使用上层派发所分配的目录。Skill 按角色说明工具、参数、回执和建议的工作方式。Agent 结合项目的实际要求决定步骤。用户 CLI 覆盖全部公开能力，与 Web 使用同一套 Server API。Agent 调用与用户 API 共用业务处理、权限校验和回执，各自携带实际调用身份。

## 调用接口

直属父 Owner 可用 `tend_assign_child_issue` 为已停妥子项改派。传原 `child_issue_id`，指定所需的 `agent_id`、`category`、`model`、`reasoning_effort` 或 `prompt`。工具持久受理后按原操作同步；Server 核对直属归属、停妥状态和同 Host 可用候选，并将拒绝原因直接递回父 Issue。操作不会另建子 Issue，也不授权跨 Host 搬迁。

主 Chat Router 按部署者的当次直接请求管理任意来源的 Issue。按 UUID 或编号调用 `tend_set_issue_state` 取消或重开，`tend_backlog_issue` 停放开放工作，`tend_rename_issue` 改名。`tend_manage_feishu_group` 可建群、绑定或停止同步，`tend_manage_telegram_topic` 可创建、查询或停止 Topic 同步，`tend_reclaim_workspace` 向 Runner 提交回收请求。Server 用原消息、动作、Issue 和规范化参数关联操作回执，同一输入重试只办理一次。飞书待办转交和后台回报保留各自的授权范围。

顶层调查 Owner 用 `tend_request_attention(after_report_id, report_review=true)` 登记该版报告的收件验收。Runner 在同一 Task 的同一报告上复用首次验收回执（含其原回复位置），其他问题沿各自的调用身份受理。修订版上报并登记新验收后，Owner 通过 `tend_withdraw_attention` 撤回过时的待答验收；其余问题继续等待。

- **调用和身份。** 注入工具声明可执行的业务动作与参数。运行 Agent 的实例根据原生调用和持久化的执行关联确认角色及责任归属，Server 应用时校验实际来源及目标。用户 CLI 提供帮助和结构化输出。
- **角色指引。** Router 按需查询 Chat 历史、Issue、Attention、仓库与具名候选。Work Agent 直接工作，各级 Owner 在深度上限内可委派独立子项。绑定 Review Agent 只读检查候选，Tend 工具仅有 `tend_deliver_review`、`tend_request_attention` 和 `tend_submit_artifact`。 [Router](roles/router.md) · [Work Agent](roles/work-agent.md) · [Review Agent](roles/review-agent.md)
- **工作目录。** 父项 Owner 在拆分时按需为子 Issue 指定独立 worktree。Work Agent 使用分配的目录，如需独立 worktree 先向上级提出，日常 Git 操作遵循项目约定。 [Workspace 分配](server-runner.md#workspace-分配)
- **调查中按需读源码。** Work Agent 和已领取的历史协调 Owner 可以调用 Runner 本地的 `tend_mount_repo`。省略 `repo_id` 只列本机登记 ID。指定 ID 时，成功结果给出当前目录中的绝对 `path` 和起始提交 `base`，立即可读。未登记返回 `not_registered`，准备失败返回 `unavailable` 及原因。无新的 Server 操作或同步回执。重复请求按本地 worktree 和清单原位复用。 [调查中加挂仓库](server-runner.md#调查中加挂仓库)
- **PR 关联。** Agent 可以登记本次工作的 GitHub PR 或 Codebase MR URL，也可以引用已有 Task 或 worktree 发起分支补查。两种操作都沿目标 Issue 保存关联，并沿原操作 ID 查询结果。 [PR 与 Issue 关联](design.md#pr-与-issue-关联)
- **信息来源。** Router 在 Server 本地查询 Issue 及其持久关联记录。Runner 上的 Agent 断线时可读随输入带来的工作快照和本地回执。若需要最新的 Server 事实，查询可以异步提交，并按原请求读取结果。工具结果标明事实的来源和待同步状态。
- **逐级上报。** Agent 可以沿 Issue 的委派关系上报具体问题，附原 Issue、已有证据和影响。当前负责的 Owner 用 `tend_answer_child_attention` 将决定直接送回提问 Task，或用 `tend_escalate_attention` 将原 `attention_id` 上报一层。根项上报后沿原 Chat 路由提问。各级 Owner 用 `tend_request_attention` 登记自己的问题，用 `tend_report_result` 向父项交付，顶层报告沿原 Chat 路由交付。 [逐级上报与用户决策](chat-routing.md#逐级上报与用户决策)
- **正式报告与附件。** Issue 或绑定群的追问、解释和局部步骤，若无需正式交接、交付用户要求的文件或交付方案或阶段成果的修订版，用当轮原生 `final_reply`。凡调用 `tend_report_result`（包括追问触发的正式交付），`summary` 都对照 Issue 的整体目标和当前标题，写清本次交付、主目标进度、仍未完成的工作及未核实的门槛，不只复述局部步骤。用户确认整体范围实质变化时，用 `tend_rename_issue` 更新标题。`tend_submit_artifact` 提交和 `artifact_ids` 引用的文件都只限于用户要求的交付物、审阅或提案所需原件，或截图、验证日志、阻塞二维码等具体验证证据的原件。未要求交付的内部计划、草稿或过程日志留在工作区。
- **人工 Attention 的门槛。** `tend_request_attention` 只用于当前步骤确实需要用户本人决定、执行或扩大授权的事项。平台或工具返回 approval 等字样时，先核实当前步骤实际生效的门槛、责任方和是否可等待；后续阶段审批、含糊提示及已被最新用户原话更新的旧要求不单独构成提问理由。GitHub PR/CI 条件可用 `tend_waitfor` 或 `tend_subscribe`；其他平台使用其已授权等待或只读观察，无法等待时保持真实未决状态。问题中写明具体动作、处理人和证据。最新用户原话已在当前 Issue 范围内授权普通提交时，直接推进并用 `tend_withdraw_attention` 收掉尚未撤回且已过时的普通 Attention，不等待重复命令，也不把它当成结构化提案。 [当前步骤审批门槛](plans/owner-approval-gate-guidance.md)
- **取消转达。** 取消本 Issue 会向子树尚未结束的其他 Task 请求停止；只需停止指定 Task 时使用该 Task 的停止工具。按原操作查询受理、送达及实际停妥证据。 [取消与逐级停止](task-lifecycle.md#取消与逐级停止)
- **审阅记录。** Work Agent 在当前工作子 Issue 登记原生 subagent 审阅的候选、范围和结论，并关联 Runner 观察到的子 thread 和结果。Runner 依据 App Server 的原生终态或历史确认执行状态。 [独立审阅](task-lifecycle.md#独立审阅)

- **撤回自己的普通问题。** 当本 Issue 已不需要原决定时，当前 Owner 用 `tend_withdraw_attention` 传原 `attention_id`，可附 `reason`（最多 4096 UTF-8 字节）或同一 Issue 已有反馈的 `feedback_message_id`。如有相关反馈，可传原 Issue 留言的 `message.id` 作为 `feedback_message_id`。部署者普通留言自动撤回的问题已在 `message.cleared_attentions` 中标明，无须再次撤回。绑定飞书群的 `owner_source.message_id` 对应飞书平台原件。工具沿已领取的 Owner 身份操作。只在 Server 声明支持时提供工具。原生调用重传沿原 operation ID 查询，回执只说明本地受理。Server 同步后，用户可用原 Chat 的状态、`tend attention read <chat-id> <attention-id>` 或 `tend issue messages` 核对撤回事实。已答、已撤回、越界或结构化问题不发生变化。读取撤回状态须使用支持 `withdrawn` 的新版 CLI，旧 CLI 可能无法解析包含该状态的 Chat 或 Attention 列表。

收到 `attention_answered` 不等于用户亲答。Work Agent 只有在输入中有 `user_message_id`、`user_text` 等直接证据时才将决定归因给用户，否则只报告决定本身。

`tend_request_review` 由作者提交非空候选和范围。Git 审阅只接受作者已分配 repo 的完整提交 SHA（`base_refs`），不把原目录的 HEAD 当作候选。提交文件可用 `artifact:<file_id>` 引用作者 Task 的不可变交付副本，Reviewer 从持久回合上下文的 `bound_review_artifact` 读取。作者取得回执后可以继续收尾，也可在同轮登记 `tend_waitfor`。实际停妥后绑定 Reviewer 才能取得同一目录，外部等待不阻塞这次只读审阅。

`tend_read_issue_attachment` 在 Owner 回合提供已收 Issue Web 留言的原件。传入同一条输入的 `message.id` 与 `message.artifacts[].id`，得到当前 Run 的 `read_only_file`。由 Runner 代取，不把共享 token 或任意路径暴露给 App Server。只按当前 assignment 的实际收件（含原 Steer）授权，不以模型给出的 Issue、原件链接、其他 Issue 的历史或报告关联做授权。断线、停滞或超过传输预算时可重试，不发布部分文件。同轮完整副本可复用，Run 实际停妥后清理。

如需复审，原作者 Task 或同 Issue、同 workspace 的后继作者 Task 提交新候选，并传入已结算结果中的 `child_task_id` 作为 `review_task_id`，不传 `agent_id`。该输入进入原 Review Issue、Task 和 Reviewer。Reviewer 用 `tend_deliver_review` 回传结论和证据，Runner 从当前 Run 填入确切的请求身份。重复调用沿原回执对账，只有本轮第一条结果产生本轮作者 Task 的输入。普通讨论或结案不替代结构化证据，用户授权也不走该工具。

rebase 或冲突解决后，保留最近受审的候选、该轮审阅结论及依据，先比较实际补丁或 range-diff、冲突解决及新基线对受审行为的影响，必要时比较合并树或做定向验证；不能只凭 SHA 或 patch-id 判断语义相同。无实质变化且该轮审阅仍适用时，记录旧/新候选和沿用理由，不重复例行复审；最近一轮要求修改时不得退回较早的通过结论；有实质变化时请原 reviewer 复审增量和影响。首次独立审阅、当前候选的必需 CI 和目标仓库硬性审批仍照常执行。 [复审判断](roles/rebase-review.md)

后继作者 Task 或同机 Runner 接替的 Assignment 可附 `review_history`，包括同一作者 Issue 各 Review Task 最近已消费的结果，以及前任作者 Task 已终止时符合复审条件的未消费结果。同 Runner 已验证更新轮次停妥时，以该轮为准。历史和停妥记录都不是本轮输入。如果复审请求本地受理后因候选未变、轮次冲突或取消而无法派发，Server 确认原操作并返回未运行回执，不改写原审阅轮次。接替不授权跳过原审阅停妥检查，也不自动发起复审。

派发方可以直接提交工作要求，也可以用本机工具查询合格候选再指名。候选信息来自已同步的清单，Server 应用时按当前事实确认。 [具名 Agent 与任务分配](agent-selection.md)

## 角色 Skill 与仓库约定

旧 Tend 的 Git 后端从多仓库共用的外层目录启动，Runner 生成一份 `AGENTS.md` 来说明目录、起始提交和各仓库的指令位置。Orca 路径直接使用实际仓库的 worktree，把 Tend 的说明放进任务简报。 [旧外层目录指引](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/runner/gitws/agents.go#L12-L41) · [旧仓库简报](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/runner/gitws/agents.go#L44-L59)

**已确认。** Work Agent 从分配的 workspace 根启动，需要源码时可用 `tend_mount_repo` 加挂已登记仓库。Runner 在根准备外层 `AGENTS.md`，记录各仓库的挂载目录和起始提交，指引 Agent 读取需要操作的仓库自己的 `AGENTS.md`。本轮目标、范围及预期交付由原 Task 输入提供，角色指引和 Tend 工具用法由对应 Skill 提供。 [多仓目录布局](server-runner.md#多仓目录布局)

复用首个切片的真实 App Server 验收，在示例仓库放一条可核对的工作约定。验证 Agent 从 workspace 根启动，能沿外层指引读取仓库约定，也能读取对应角色 Skill。注入的 Tend 工具按实际 Agent 身份受理。 [首个产品切片](plans/first-product-slice.md#最少验收)

## Codex 注入 Tend 工具

**已确认。** 受管 Agent 调用 Codex App Server 注入的 Tend 业务工具，例如派发、留言、交付和 `waitfor`。工具描述单项业务动作，Agent 根据 Skill 和工作事实决定怎样组合使用。

App Server 以 `item/tool/call` 交给执行端，回调携带 `threadId`、`turnId` 和 `callId`。执行端依据持久的回合关联确认发起方。Server 找到原 Router 输入，Runner 找到原 Issue、Task 和 Run。工具参数描述动作和目标。复用 thread 后的工具调用按它自己的 `turnId` 归属。启动响应丢失时，沿此前保存的原生尝试和可查事件找回原关联。 [Router 输入的恢复边界](chat-routing.md#router-输入的恢复边界)

本机受理时保存原生调用和业务操作 ID 的关联。状态、回执及待投递记录由所属实例在短事务中持久提交，再给 App Server 返回工具结果。重复递送同一原生调用沿原操作查证。Router 的调用在本机 Server 结算，工作 Agent 的调用由本机 Runner 受理、再异步同步。工具返回的回执显示当前已到的阶段。 [本地受理与业务结算](#本地受理与业务结算)

旧 Tend 按原生调用身份找到回合和责任，部分 Runner 工具跨实例发出事件后等待回包。新版沿用回调携带的执行身份，把工作 Agent 的回执定在 Runner 本地持久提交。已用实际 App Server 验证同一 thread 内的新回合归因、启动响应丢失时的关联，以及重新加载原 thread 后的工具调用。 [旧工具调用身份](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/mainthread/mainthread.go#L1096-L1135) · [旧跨实例回调](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/harness/coordination/session.go#L834-L877) · [动态工具实测](plans/rust-offline-smoke.md#codex-动态工具的执行身份验证)

## 本地受理与业务结算

1. **本地已受理。** 工具由运行 Agent 的实例处理。本机完成持久受理后返回可查证的操作 ID。Runner 受理时保存原意图和待发送记录，Server 离线时保持待同步。Router 的请求在 Server 本地受理，可以从同一短事务返回已提交的业务结果。
2. **Server 已结算。** Server 按原操作 ID 去重，应用业务变化并保存回执。主 Chat 的派发或已有 Issue 的补充入队与可见受理消息共用事务和重试身份。受理不表示实际领取。异步匹配和领取沿持久派发记录推进。

`tend_publish_progress` 是 Router 对主 Chat 当前直接用户输入发布完整进展消息的工具。它按原 Router 输入保存首条进展，返回已发布的消息 ID。同一工具重复调用或原输入因丢失回合而重放时，返回同一 ID，不改写已发布内容。它不用于后台回报或仅供参考的同步，不等待本轮最终输出。
3. **原操作可查。** 用户 API 重传沿原操作 ID，App Server 重递送原生调用时按持久关联读回原操作。新 session 可以读取相同的输入和回执。执行历史用于追踪原调用，业务操作身份在整个生命周期内保持稳定。

## 操作身份及首次回执丢失

**已确认。** 用户操作 ID 在第一次发出请求前由 Web 或 CLI 确定。Web 在发送时保留原 ID 和对应输入。CLI 默认管理 ID，也允许调用方显式提供 ID。CLI 内部的请求重试沿用同一 ID，超时时返回原 ID 供后续查询。注入工具的操作 ID 由执行端关联到原生调用，工具回执供 Agent 查询。

同一发起方沿原 ID 重传相同动作、目标和参数，读取已提交的收件或结算结果。原 ID 带来不同意图时报告冲突，保留原记录。消息 ID、Issue ID 和回执由拥有其写入权的实例在受理或应用时关联到原操作。Runner 将同一操作 ID 带到 Server，Server 按实际来源校验后应用。CLI 进程或 Agent session 丢失原 ID 时，可以沿原输入和 Issue 查当前权限范围内的已受理操作。查询时接收结果仍无法判定的操作保留待查状态。

旧 Tend 已为逻辑请求固定 `request_id`，Web 发消息前会生成并保存到发送记录。#393 记录了负责人事件已被处理、SQLite ACK 写入超时后原执行中止的情况。新版收件与推进所需记录一起提交，各入站操作的回执从已提交记录生成，故障恢复沿原身份读取。 [旧请求身份](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/protocol/envelope.go#L16-L32) · [旧 Web 发送记录](https://github.com/GhostFlying/tend/blob/83bc15ae/web/src/queue/sendQueue.ts#L182-L217) · [负责人 ACK 恢复](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/plans/manager-run-timeout-recovery.md#L1-L8) · [首个切片的定向验收](plans/first-product-slice.md#最少验收)

Server 启用 Issue 飞书群后，Owner 可用 `tend_manage_feishu_group` 为本 Issue 创建群、绑定指定群或停止同步。Runner 只持久受理原操作，Server 同步后执行并记录群状态。若同一个物理群正在改名，Server 持久等待，改名释放后按原操作 ID 执行并重新核对当前绑定。用户通过 `tend issue feishu-group <issue>` 查看状态，在该命令后加 `create`、`bind <oc_chat_id>` 或 `stop [<oc_chat_id>]` 发起对应操作。未指定停止目标时先选择未停止的非评审绑定，否则要求唯一评审绑定。多个评审绑定会返回群 ID 供选择。Owner 工具可以在 `stop` 时指定同一个 `chat_id`。直接 CLI 绑定遇到改名可沿同一操作 ID 重试。群成员的讨论可在既定目标内采纳，扩大范围或需要本人决定时交给用户。

Router 用户明确要求建立新 Issue 并拉群时，用 `tend_dispatch_issue` 的可选 `create_feishu_group: true`。常规派发默认不建群。派发与创建请求一起持久受理，工具回执的 `feishu_group` 给出当前状态，确认后可用原操作 ID 的 `tend_read_dispatch` 查链接。建群不需要预选仓库，按实际工作决定 `repo_ids`，Owner 可后续用 `tend_mount_repo`。只有 Tend 自建的专属工作群会把 Owner 的原生 commentary 显示为一条临时进展消息，显式正式交付与独立留言不需要改用 commentary。 [群收发与入口](chat-routing.md#issue-的飞书关联群)

主 Chat 用户明确要求给已有 Issue 开专用 Telegram Topic 时，Router 用 `tend_manage_telegram_topic`，传 `{"issue_id":"#343","action":"create_dedicated"}`（也接受 Issue ID）。沿原用户消息和实际 Issue 重试，仅操作同一个话题绑定。用 `action=status` 回读状态及已确认链接。尚未配置 Forum、待确认或结果未知时如实说明，不记录、派发、重开或另起调查。

为**新** Issue 同时建专用 Telegram Topic 时，Router 用 `tend_create_issue` 或 `tend_dispatch_issue` 创建 Issue 时可传 `create_telegram_topic: true`。Direct Issue API 使用同一可选字段，CLI 使用 `tend issue create --telegram-topic`。用 `tend issue telegram-topic <issue>` 查绑定及链接，附 `create` 或 `stop` 管理同步。Issue 详情的 `telegram_topic` 显示当前状态；工具创建回执仅证明已受理。未启用 Forum 时普通 Topic 申请不可用，私聊快捷入口仍可创建 Issue。 [Telegram 契约](chat-routing.md#issue-的-telegram-话题与外部群)

Runner 上的 Agent 用 `tend_read_issue` 按需查本 Issue 或其他 Issue，接受 `#N`、纯编号或 ID。默认 `section=details`，`discussion` 读取 Issue 讨论，`reports` 读取已发布报告的原作者正文和交付引用。例如交接前调用 `{"issue_id":"#343","section":"reports"}`。用相同 Issue 和 section 的 `next_before` 续页，未提供则从最近发布结果开始，`limit` 可设为 1 到 10。每个报告版本各占一条，保留前后版本 ID。报告页达到字节上限前会提前分页。单个版本超限时，`next_text_part` 和 `next_artifact_part` 分别续读该版本的正文和文件引用。用相同的 Issue 和 `section=reports`，把返回的值原样传给 `report_part`，不同时传 `before` 或 `limit`。外层的 `next_before` 可以独立推进到较早的报告。若两页之间补录了原报告映射，旧续读请求会返回 `restart_before`。丢弃旧片段，用该值作为 `before` 重新读取该报告，避免混合转述与原文。CLI 和 Web 仍按版本组展示。历史报告仅在无法证明原报告身份时保留已发布的文本，不把它当成可核对的作者原文。这些材料是参考，不改变本任务授权。Runner 服务代读，不交出部署 token，不把已读目标变成写工具的对象。 [Server 验证调用身份](server-runner.md#通信通道与独立升级)

### 按需读取飞书原文

当前已领取的各层 Issue Owner 可用 `tend_read_group_source` 按需读取飞书原文，无须绑定来源群。Server 用已配置身份代读，不把凭据交给 Runner。群消息仅供参考，不替代部署者授权。需要仓库时用 `tend_mount_repo` 挂载登记仓库。 [外部群收件](chat-routing.md#issue-的飞书关联群)

- `source="history"` 读取任意可见的 `chat_id`（`oc_*`）或 `thread_id`（`omt_*`）。话题可独立指定，两者都省略才用当前 Issue 的活动绑定群。支持 `page_size`（1–50，默认 20，绑定群 Bot 默认 10）、`sort_type`（默认降序，`asc` 或 `desc`）。群历史可用 Unix 秒数指定 `start_time` 和 `end_time`。无时间筛选的已绑定群优先用 Bot，带时间筛选的已绑定群用本人身份。其他显式目标优先用本人身份，必要时回退 Bot 并保留筛选条件。
- `source="messages"` 按 1–20 个 `message_ids`（`om_*`）精确回读，传 `chat_id` 时只返回该群的消息。优先用本人身份，必要时回退 Bot。`missing_message_ids` 表示未返回的原 ID。
- `source="search"` 用本人身份全局搜关键字，或传 `chat_id`、`chat_ids`（1–20 个）及时间范围缩小搜索。无关键字时至少给一个群或时间条件。时间支持 Unix 秒数或 RFC 3339。返回命中按搜索原顺序批量回读的原文，以及未能回读的 ID。

返回的 `identity` 表明实际使用 `user` 还是 `bot`。后续页保留相同目标与筛选条件，把 `next_page_token` 传为 `page_token`。非分片读取超长消息时保留定位和部分正文，并标记 `truncated`。已绑定 Bot 群历史的字节片段仍用 `next_before` 和 `next_offset` 读完并拼接再解析 JSON，升级前给同一绑定的数值游标仍可续读。遇到 `feishu_user_auth_unavailable` 时，由部署者在 Server 恢复本人授权，不在工作区另起 OAuth。

新回合不提供 `tend_post_issue_message`。普通问答、讨论和跟进统一使用原生 `final_reply`，Server 按实际消费的输入保留引用，并把 Attention 答复中的追问送回原对话。空白终答和独立标记 `<silent/>` 不产生公开留言或群投递。进展使用原生 commentary，报告、文件、审阅和决策继续使用各自的工具。旧 Runner 的显式留言、原回执及引用保持可查。

Runner 为 Work / Coordinator 开启原生 `send_message_to_user_async`，不向绑定 Review 开放。完成的 `agentMessage` 若标记 `delivery: "async"`，在回合执行中按原 Run、turn 和 item 持久收件，不计入 `final_reply`。顶层独立留言投递至 Issue 时间线及适用的已绑定飞书群或 Telegram 话题，不替代同回合的终答或正式交付。子 Issue 留言留在原时间线并唤醒父 Owner。失败或中断的回合仍保留已知异步留言。

Runner 不提供原生 `request_user_input` 与 `request_user_input_async`。OAuth 链接、设备码、扫码等阻塞操作使用 `tend_request_attention`，二维码先用 `tend_submit_artifact` 保存，在问题内给出所需链接、代码或文件 ID，随后结束回合归还 slot。异步留言只用于不需阻塞工作等待答复的交流。

`tend_propose_approval` 由支持该能力的 Server 开启。顶层 Issue Owner 可以引用具体的正式报告操作和 Markdown 原件登记待批准版本。修订以原 Attention ID 和下一个版本提交，不登记第二个等待义务。回执仍是 Runner 本地受理。 [结构化方案批准](plans/inline-proposal-approval.md#implemented-contract)

Owner 的 `tend_rename_issue` 只接受新标题。原生回调关联到正在执行的已领取 Run 后，Runner 将当前 Issue 和原操作一起持久受理。同一原生调用返回原回执，Server 对账后生效。 [Issue 标题契约](task-lifecycle.md#issue-标题与改名历史)

## Session 接续

所有角色的原生会话都在所属服务或 launch profile 显式配置的独立 Codex home 落盘，包括受限研判与交接。启动或恢复均不使用个人默认 home。 [排障与原件归属](codex-rollouts.md)

**已确认。** 新 session 收到本轮输入和接续所需的工作摘要。摘要从持久的 Chat、Issue、Task 和操作记录读取。Agent 通过工具把会影响后续行动的事实写入 Issue。同一 Task 的兼容且已停妥的原生 thread 优先续用，默认只补本轮输入和相关变化。缺失或已知不兼容时，新 session 带原工作契约、当前输入与近期已持久化原输入和受理回执。线程是执行上下文，不能代替 Issue、Task 或业务回执。

- Router 从原 Chat 输入和相关工作摘要接续，可以查询该输入已提交的派发和回复。
- 顶层 Owner 的摘要可额外带上子 Issue 的当前状态、交付概况和待协调事项。具体子项按引用查询。
- Work Agent 从原 Task、已收补充和原 workspace 绑定接续。开工必需的输入随 Task 保存在 Runner，可在本机读取。 [派发与本地接收](server-runner.md#派发与本地接收)

Runner 上负责 Issue 的 Coordinator 和 Work Agent（包括直接拥有顶层 Issue 的 Work Agent）先收到标记为 `initial_dispatch` 的原派单，再收到按持久收件顺序排列的 `current_inputs`。原派单保留初始授权与未被更新的约束。普通用户原话可以更新工作阶段。子项事实、飞书其他群成员的建议及生成材料不等同于用户指令。原消息、转投记录、作者、渠道和时间分别可追溯。结构化审批仍沿原 Attention 唤醒，只在确有决定记录时附原版本、报告、原件与决定时间。 `message.cleared_attentions` 保留由这条部署者留言自动撤回的普通问题 ID 与原问题，Runner 接收后不再将它们纳入待答恢复。它不代表用户已答或批准；阅读留言后仍需决定时，用 `tend_request_attention` 更新问题并重新等待。

替换 session 最多前置 8 条已送达的用户原话（合计不超过 64 KiB 序列化正文）。若复用原 session 但本轮没有新的用户指令，仅前置最近一条。Runner 经当前已领取的 assignment 读取 Server 核实的原 Issue 已送达记录，并补上 Server 前沿之后已在本机送入的消息。Server 不可达或不支持时沿已有本机记录恢复，已失去来源证据的旧转达不冒充用户。超限的最新原话以内联引用保留原身份，并在原件可读时提供本轮专用临时只读文件。当前批次不截断。其他背景附录各自最多 32 条及 64 KiB，原讨论、交付和回执仍沿已有入口按需查阅。此投影不修改原消息、队列、审批或线程复用规则。 [Owner 续跑实施与验收](plans/owner-continuation-input.md)

Server 前沿之后如果存在本地已送入但来源仍未核实的旧转达，输入会单列身份引用，早期已核实正文不被当成最新指令。临时只读原件按 Runner 和原 Run 存放在本机数据库旁。重启仍能查找原 Run 的停妥记录，清理不越过原 Runner 或未停妥的 Run。

新 session 按需查询完整讨论、交付文件、操作回执和执行原件。旧 Tend 的 Issue 上下文曾内联历史工具结果，连续调用时会把上次查询结果再次包入正文。后来修复为保留原件引用及按 ID 读取完整正文。 [旧 Tend 故障记录](https://github.com/GhostFlying/tend/blob/83bc15ae/docs/plans/native-event-ingress-and-context-projection.md#L3-L8) · [修复及回归用例](https://github.com/GhostFlying/tend/blob/83bc15ae/internal/app/context_tool_originals_test.go#L12-L59)

这条边界沿用首个产品切片的断线 fixture 验证。Work Agent 持久领取后切断 Runner 与 Server 的通信，使用新 session 接续。Fixture 核对新回合收到原目标和约束，实际工作目录与原 Task 一致，原本地操作回执仍可查。完成后沿原 Task 对账并下载交付。 [首个产品切片](plans/first-product-slice.md#最少验收)

## 首期验证

- 用主链 fixture 让 Router 在 Server 本地派发，顶层 Owner 委派，Work Agent 回交结果。断开工作 Runner 与 Server 的连接，核对 Router 仍可提交派发，Runner 上的 Agent 仍获得本地受理回执。丢失回执并替换 session 后，用原输入、Issue 和操作 ID 接续。重连并重复递送后，派发、结果和可见状态各只结算一次。
- 用定向工具测试核对身份作用域和回执语义，用真实 App Server 验证 Skill 可见、工具可调用及同一 thread 续跑后的归因。

## 普通报告版本关系

`tend_report_result` 的 `artifact_ids` 顺序用于同批交付，重复 ID 保留第一次出现的位置。Router 发布正文时沿用该顺序挂接新原件，已投递到原话题的同一原件不再作为新附件发送。

现有 `tend_report_result` 的操作 ID 是普通报告身份。操作者可以用 Server API 或 CLI 补录两个已发布报告之间的版本关系。未来如扩展 `tend_report_result` 允许显式传入前版 ID，应复用 Server 的同 Issue、普通报告、原 Chat 与发布身份、单前驱/后继、无环及原操作幂等规则。只能在两份报告及其精确发布身份均可校验后提交关系，不凭文本、时间或附件猜配，不把版本关系另行投递为消息或等待。本次不新增 Agent 工具参数、不改变 Runner 协议或 Agent 路由。 [普通报告补录](plans/report-version-backfill.md#implemented-contract)

顶层 Owner 的 `tend_publish_investigation(text, corrects?, artifact_ids?)` 返回已保存消息和正式结论共用的操作 ID。评阅以此 ID 调用 `tend_request_attention(after_report_id, report_review=true, question)`。首发及每一条被更正消息分别只接受一份结论。子调查通过原责任链向父 Owner 交付。

### 管理 Issue 定时

主 Chat 的 `tend_manage_schedule` 接受已有 Issue 的 ID 或编号，核对当前直接部署者输入及其原生 turn。Owner 的同名工具由已领取的 Run 调用，目标由所属 Issue 决定，Server 对账时验证当前 Owner。Runner 本地受理后同步。Issue 动态以同一操作 ID 记录 Server 已生效或拒绝的原因，包括 Owner 已变更的情况。绑定候选的独立 Review Issue 只接受原有的复审轮次，不接受普通定时 Task。创建保留具名创建者及来源消息或 assignment 身份。排程管理支持 create、reschedule、pause、resume、pause_all、resume_all 和 run_now。create 使用 Issue 内稳定的 schedule_id、固定 objective、timezone、rule 和 notify。主 Chat 通过 tend_read_issue 查看定义。

`notify: "each"` 保留每次正式报告向主 Chat 的投递；`notify: "exceptions"` 将普通报告和留言留在 Issue 及其专属群或话题，不为普通报告启动 Router。失败、取消和周期重叠仍进入通知流，Attention 仍沿原路径投递，并先补发其依赖的报告。部署者可在主 Chat 要求 `set_notify`，提供 `schedule_id` 和新的 `notify`。该动作仅主 Chat 开放，同时更新排程定义及已排队或已准入的发生点，不撤回已入队的报告或改写已结束的发生点。

部署者可在主 Chat 明确要求把某条排程的 Run 状态同步到该 Issue 专属飞书工作群，Router 在 `create` 传 `group_notify: true`，或在 `set_group_notify` 传 `schedule_id` 和 `group_notify` 更新已有排程。默认关闭，只影响后续发生点，不改变原 Chat 的 `notify` 设置。此出站订阅选项不在 Owner 的 Runner 工具中开放，已有 Owner 排程动作不受影响。主 Chat 查询与 CLI 的排程详情返回 `group_notify`。

Web 在全局定时页、Issue 详情与看板提供只读视图。看板显示启用项中最近的下次时间和暂停数量。详情按排程时区展示规则、创建者、状态、下次时间、最近结果和可翻页的执行历史。CLI 可使用 `tend schedule list`、`tend issue schedules <issue>` 和 `tend issue schedule-history <issue> <schedule-id> [before]` 查询。

### 挂载时的仓库补充指引

部署为登记 repo ID 配置补充指引后，`tend_mount_repo` 的成功回执在原有 `repo_id`、`path`、`base` 之外返回 `owner_repo_guidance`、`repo_guidance_version`、`task_id` 和 `guidance_scope`。重复挂载使用当前 Task 固定的版本。无匹配配置、列仓和 Git 失败沿用原回执。配置文件和同步方式见 [Server 与 Runner 契约](server-runner.md#task-的仓库补充指引)。

## 纠正未发出的派发

主 Chat Router 的 `tend_correct_dispatch_capabilities` 接受 `issue_id`（可用 `#N`）、`task_id`、`previous_capabilities` 和 `required_capabilities`。Router 先用 `tend_read_issue` 回读原正文、原 Task 和当前能力列表。用原列表作预期值，只替换误填的标签，保留正文里的验收和明确要求。没有必需的已登记工具能力时传空数组。

Server 将条件核对、更新、修正回执和重新调度放在同一写事务里。仅可针对本主 Chat 的开放原始派发，且须能证实该 Task 从未发出、领取或运行。未发出的预留可原子撤销。已发出、已拒领、运行过或无法确认时返回 `dispatch_not_correctable`。修正条件无法匹配时返回同一准入错误，原记录保留。成功回执含原 Issue、Task、前后要求；原派发回执保留其原要求，Issue 读取显示当前有效要求。按原调用重试返回同一修正回执。
