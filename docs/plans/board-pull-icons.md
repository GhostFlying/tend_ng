# 看板关联 PR / MR 图标与 CI 等待

看板卡片用旧 Tend 的 Primer 状态图标和短编号链接展示每个关联。仓库、编号、状态和观测异常放入链接的提示与可访问名称。已取消卡片保留中性的关联入口。 [旧 Tend 看板组件](https://github.com/GhostFlying/tend/blob/83bc15ae3072430044a31af00110b7ce7f83eb0a/web/src/issues/BoardPullRequests.tsx)

Server 按看板页读取所属 Issue 树中正在等待外部条件的 Task，并取出其尚有效的 CI `waitfor` 对象。卡片仅在匹配的链接旁标记 CI 等待，结案、取消和停放时隐藏。普通订阅和已匹配的等待沿各自既有路径处理。Issue 详情继续展示已采集的完整状态。

在 devcontainer 中跑 Web 组件检查与构建，用真实 Server、Runner、CLI 和固定外部事实覆盖条件命中前后、同一卡片多个关联及已结案的草稿 MR。用浏览器核对桌面和手机卡片的链接、状态和可读性，保存最终渲染截图。

| 浏览器验收场景 | 桌面 1440 × 1000 | 手机 390 × 844 |
| --- | --- | --- |
| 已完成 Issue 同时关联 GitHub PR 与 Codebase MR，含 CI 进行中的草稿 !204 | [看板截图](images/board-pull-icons-done-1440.png) | [看板截图](images/board-pull-icons-done-390.png) |
| 子 Task 等待 #82 指定提交的 build-linux 检查，#73 同卡可见 | [看板截图](images/board-ci-wait-1440.png) | [看板截图](images/board-ci-wait-390.png) |
