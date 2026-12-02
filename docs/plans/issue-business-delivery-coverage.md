# Issue 树业务投递逐路径清单

| 业务入口 | 持久送达目标链及权威事实 | 展示与负边界 |
| --- | --- | --- |
| GitHub PR / CI 显式订阅、required、waitfor、可确认观察失败 | external / external_routing 写 watches、facts、deliveries，实际释放到指定或接续 Task 的 `issue_inputs`；Runner 回传原 Run input IDs | 按 fact ID 归并，分列 mode/watch、来源 Issue、原等待 Task、收件 Task 和 Run。单纯观测、匹配暂存、取消分支和仅发 Router 不冒充 Issue 入队 |
| Codebase MR 线程评论与 Review Note | codebase_comments 的 `stage_inputs` 将 sighting 成为实 Input；原 comment 支持作者、原时刻、MR / thread / 文件位置；Run 按精确输入确认 | 同 MR + provider 来源 + ID 归并，按每个直接关联 Issue 展开。未入队 sighting、基线、recheck、无目标/无能力暂存不冒充；已入队无 Run 仍可见 |
| Codebase MR 生命周期 | 同一已观测变化共用 fact ID，各直接绑定分别持久化必送 ID；与评论共享窗口，在真实 `issue_inputs` 入队后展示，按原 Run 收件确认 | 关闭未合入、已合入和重新打开分列；基线、状态轮询、绑定和未释放的变化都不是收件回执 |
| Issue 直接留言、指定子 Issue 回复、上级到子项转交、子项显式留言、Router 转交 | issue_chat / coordination 写原消息和各收件 Input；forwarded_from、原 Chat 源 ID、原 Assignment/Run 均保留 | 已有消息行附接收细节。不同内容的生成转交不按纯 text 或原 Chat ID 混并。自动显示的 native 最终答复没有独立入队 |
| 飞书群已投递留言 | feishu_groups 收件行与真实 `enqueue_with_window` 分开，开工前积累的留言在真实入队后才有 receipt；普通窗口和立即放行都走已存在的 Task | 保留原作者、群名片正文、消息 ID。纯采集、机器人回声、出群同步和绑定待开工没有 Agent 收件状态 |
| Attention 请求、答复、批准 | attention 将子请求提交直接父 Task；答复/纠正范围由 `attentions.answer_input_id` 和原输入定义；proposals 的精确 version、report、artifact 关联同一原答复 input | 顶层请求/升级转交 Router 的步骤不冒充 Issue 投递；不按文字推断谁答复；批准沿原状态行显示一次；撤回只有原撤回事实，不造新 wake |
| 子 Issue 结案、Task 停妥、取消、无候选 | coordination / control 的真实 `IssueClosed` / `TaskStopped` / `TaskCancelled` / `NoCandidate` 给既有父路由或任务；保持原操作 / 原 Run | 看板变化、未收到控制、准备失败与实际原生停妥不混写；并不凭所有祖先存在推导多收件者；控制 Stop 是 Runner 控制而非 Agent 业务正文 |
| 产物 | artifacts 首次成功发布后给实际父 Task 的 `ArtifactAvailable`，原 file ID 指向原件 | 不凭上传、文件存在或补回做新投递；可用性读取以现在原件为准 |
| 独立审阅申请/回传 | 首轮经绑定审阅派发与接受回执；复审经 `ReviewRequested`；结论或未运行结果经 `ReviewFinished` 按 request ID 和原精确 Run | 首轮复用派发/接手；没有原生结果不显示通过；原作者与审阅 Issue 可为同级；原生自选审阅记录没有独立 Task 入队时不造收件 |
| 普通报告 | reports 的原始记录与 Chat 发布时间、Router 输入、飞书分段回执 | 报告及原件仍按原语义展示。没有独立 Issue Input 时不造业务投递；同轮的真实留言/File/Review 各算原事实 |
| Steer / 改排队 | control 的精确 control、目标 Assignment 和 Run。Runner 的原生 Steer ACK 给出 delivered / undelivered / unknown；改排队是新的真实 IssueMessage input | 独立真实 Steer 展示原生回执，改排队合并在普通原文行并保留两笔证据；Stop 命令、内部 payload 同步和单纯 Server offer 不等于 Agent 收到 |


## 窗口、关联及历史判定

- GitHub 一批从本次真实 Task 投递记录保存当时的调度截止及分组。与 MR 或普通窗口共用唤醒时使用实际保存的 Task 和 wake 时刻。提前放行从 `issue_input_flushes` 保留成员及触发留言，单独显示为「同次提前放行」。旧 GitHub 记录若只剩释放时间，不补推原截止或成员。
- 一条父转子转达保留原文归属及子 Issue 的转交记录，发件 Issue 由原工具操作、原留言、Assignment 和来源 Run 核实。真实事件的源 Task/Run 和接收 Task/Run 分列，Agent 身份缺绑定保持未确认。树外同级审阅派发为只读引用。
- 审批历史沿 `after_issue_seq` 恢复原先的前置留言关系，原决定时刻仍独立显示。已确认原生收件仅表示相符 Task 的原生开始/Steer 接受，不能据此说已读、执行完毕或通过。
