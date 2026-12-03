# Issue 动态

## 生产来源与归并

|事实|写入来源|身份及边界|
|---|---|---|
|创建、派发、接手、改名|issues、tasks、runner_assignments、issue_messages、issue_title_changes|Issue、Task、assignment、原留言、标题流水号；历史名称沿用原快照|
|Issue 与 Task 流转、取消、重开、重试|issue_activity、issue_transitions、issue_run_reopens、tasks.previous_task_id、task_controls|流转序号、操作与控制 ID；请求、实际停妥分别列出|
|Run 启动、失败和结束|run 留言、runner_run_events|启动沿用原行；停止回执即使没有 thread 也展示，只投影诊断分类|
|等待登记、命中、撤销|external_watches、external_deliveries、owner_timers|watch、匹配的 fact、timer；保留条件、版本、原 Task|
|PR/MR、CI、CQ 与评论|issue_pulls、external_facts、codebase_comment_sightings/facts、mr_state_links|按对象和原事实或评论键归并；只读取持久变化及基线|
|对话、实际投递、收件|原消息、issue_delivery_*、Run 明确的输入或 Steer 回执|保留原条目及源、目标和时间；匹配不证明已收件|
|交付、Attention、复审、用户操作|issue_reports、artifacts、attentions、proposal_versions、issue_reviews、tend_reviews、admission、群关联|取持久业务对象及原操作，保留迭代、交付和决定身份|

## 实施与验收

先在隔离库按上述来源恢复索引，再在同一业务事务增量维护。使用按子树、时间及稳定身份索引的有界页；沿用原消息、改名及投递锚点。可展开查看来源，对旧记录分辨原时间、Server 记录时间及未知时间。无变化的轮询不写入。Run 原始日志和工作区路径不进入动态。实现后以脱敏的 #274、#278、#250、#92 回放和长历史分页验证，实际浏览器检查桌面与移动端，提交截图。独立复审最终候选，PR 通过 CI 后 rebase 合入并核对远端 main。

## 可验收的历史边界

- 历史 Task 重试使用 previous_task_id，接手使用 assignment 接受记录，Run 停止和原生收件各取对应回执。旧控制只有最终状态时可证明请求与最终结果，无法给两者补上精确时刻。无时间的行排在有时间的行之前，同组按固定索引身份排序。
- 同一外部对象的历史包括已持久的状态、检查版本及评论。对象历史可早于它与本 Issue 建立关联。PR 标题、草稿和分支等覆盖式字段在旧库只能恢复最后快照，升级后仅真实变化入账。Agent 收件要求原生输入身份或 Steer 接受证据。群出站使用平台收件 ID，Router 入队和已发布的 Chat 消息各自保留身份。
- 改名仍可从详情独立翻阅。动态页按子树呈现标题变化，重用原操作身份、作者归属和书签。常规执行按同 Issue、同日相邻组折叠；失败、等待和收件可以单独打开。深链接可定位到旧页，中间历史仍能补读。
- 隔离回放替换了人员、仓库、主机、原评论文本和内部 ID，保留各对象间的真实关系及两个 CI 版本的区别。#274 覆盖无 thread 的 git fetch 失败与后继 Task，#278 覆盖同一 PR 两种条件及两个 SHA 的收件，#250 覆盖用户取消、Task 控制停妥和改名，#92 覆盖六次评论观察，其中三条实际绑定 Run。

## PR 验证跟进

模拟飞书提供方在首次命中指定报告时消费丢回执开关，重启回放按正文和附件各自的幂等键检查发送次数。复跑报告复制及正式报告回放，再复审最终提交并等待同一提交的 PR 门禁。

旧的定时等待到期后若在收件前撤回，分别按保留的 fired_ms 和最终状态恢复到期与撤回，并从两条记录定位原登记。用无收件的旧库样例检查时间、书签及去重。
