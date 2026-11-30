# 已绑定飞书群的 Issue Queue 路由（#206）

## 目标与边界

- 单人群指当轮群信息确认恰有一名真人，应用和机器人不计入。真人发言及话题回复在 Server 收件时立即放行到普通 Issue Chat Queue。多人群或人数未知时，只有飞书结构化 mention 确认 @ 当前 Tend 应用的真人消息立即放行。其余讨论即时显示，沿原 Task 首条待投递输入的 Server 收件时间共用固定五分钟窗口。`/now`、显示名、正文和只引用机器人均不改路由。
- 只处理已有绑定，沿用当前的分页和话题补读、去重、群停止及 Task/Runner 连续性。飞书 Worker 的轮询不是推送，轮询与 Server 收件后的 Queue 放行分开。系统状态行与当前应用回声不进入人类队列。其他已有自动事件保持原投递策略。
- 即时输入使用普通 Web Issue Chat 的目标选择与窗口 flush，按持久收件次序交给 Runner，当前 Run 或 slot 不足时仍等待。不改 Web、Steer、Runner、协议或 schema，不改 #205 的延时批次展示与窗口投影。#205 可继续以原 `wake_at` 为实际延时事实，提前 flush 后不再有等待窗口。
- 保留飞书原消息、作者、引用和话题证据。本人准确引用的 Attention/当前版本批准先走已有决策路径，即使未 @。群成员意见不构成授权。无已登记引用回执时不推断决策，沿原发送回执恢复路径复核。

## 实现

1. 在 Provider 边界读取已绑定群的 `user_count`，不使用 `bot_count` 折算，不列举成员。每个采集轮次每群最多读一次群信息，新绑定复用校验响应。读取失败、字段缺失或无效都视为人数未知，不阻塞消息采集。
2. 从当前同一 CLI profile 的 bot 身份及机器人信息绑定 App ID、Bot Open ID，在轮次内复用。只从历史/补读响应的结构化 `mentions` 与 ID 类型验证目标，不从正文、名字和引用推断。使用 sender 类型、应用 ID、机器人 Open ID 及已记录发送 ID 排除系统行与回声。
3. 保留 Provider 原有窗口和排序，在 Server 持久化时标记讨论为立即或延时，复用 Web Queue 目标选择与已有窗口实现。引用的正式决定先于普通消息分类，沿原 Attention/批准目标 Task 放行。
4. 仅记录、尚未开工的 Issue 仍不会因群消息创建 Task。显式开工创建首个 Task 时，在同一事务内按原收件次序归入该 Task，并沿用原 Server 收件时间计算截止。此后 Web Queue 与新群输入都能 flush 此前的批次，不依赖 Runner 领取。领取时保留对旧版本未挂接收件的补接。

飞书字段依据为 [获取群信息](https://open.feishu.cn/document/server-docs/group/chat/get-2)、[消息字段](https://open.feishu.cn/document/server-docs/im-v1/message/intro)、[机器人信息](https://open.feishu.cn/document/client-docs/bot-v3/obtain-bot-info) 与 [官方 SDK 的 IM 响应模型](https://github.com/larksuite/oapi-sdk-go/blob/v3_main/service/im/v1/model.go)。

## 验证与交付

- `tests/e2e/issue_feishu_queue.py <server> <cli> <runner>` 使用固定 Feishu CLI 响应、真实 Server 和 Runner、各自的临时 SQLite 库及固定 App Server。验证单人群（另有机器人）、多人群和未知人数的切换，历史与仅从话题补读的消息，不同成员以及真假 @，并从 Server 的收件 ledger 与 Runner 的实际输入核对同轮顺序、重叠去重、五分钟固定窗口、提前 flush 以及忙碌或无 slot 时的串行处理。纯延时样例核对真实 `wake_at` 后只在 fixture 推进到期。
- 验证系统/回声不唤醒，核对本人和群成员引用的权限差异，以及普通 Web Queue 和已有外部事件规则。独立审阅固定候选，再按仓库约定直推 `origin/main` 并报告完整远端 SHA。不部署，不操作、试发或访问真实飞书群。
- 回归首个 Task 的创建与领取之间的窗口。对单人群和未 @ 的多人群分别先从飞书收件、再显式开工、再提交 Web Queue，最终才启动 Runner。验证收件不自行开工、原五分钟截止和 flush，以及 Server ledger 和实际 App Server 输入均按飞书在前、Web 在后的顺序。
