# Issue 飞书关联群

一个私有群关联一个 Issue。Server 使用个人身份分页补读群消息，使用应用身份发布本 Issue 的公开内容。Issue 及其原有 Task、Attention 和时间线继续承载执行与决策。群成员提供建议，本人引用特定问题作答可结清该问题。

实现持久绑定、创建与显式停用、游标与发送回执。讨论的即时 Queue 与五分钟窗口见 [#206 路由计划](issue-feishu-group-queue.md)。群内置顶导航展示 Issue 与关联 PR/MR。CLI、API、Issue Owner 工具复用同一入口语义。

用固定飞书响应和临时数据库验证群创建、分页恢复、去重、回声抑制、唤醒时序、公开输出范围及定向答复。不在开发验证中向真实工作群发送测试消息。

## 验收入口

`tests/e2e/issue_feishu_groups.py` 运行临时 Server、CLI、Runner 和固定飞书 CLI / App Server 输出。桌面和手机的 Issue 时间线取自隔离样例，包含 Web 本人、飞书成员、飞书本人和负责 Agent 四种署名。

[桌面时间线](images/feishu-issue-group-timeline-1440.png) · [手机时间线](images/feishu-issue-group-timeline-390.png)
