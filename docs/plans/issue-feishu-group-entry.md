# Issue 详情的飞书群入口

标题下的导航行在桌面和手机共用一个入口。Web 直接提交 CLI 使用的 Server 建群命令，不通过 Issue 留言或 Owner。区分请求发送中、Server 已受理但无链接、已有链接，以及有链接且 Server 已记录停止同步。刷新和轮询以 Server 的绑定记录为准。工作属性只在对应 MR 下展示有实际群身份的评审群，不把空的发现记录或其他 Issue 的群当作入口。

复用 Server 的短写事务、工作群唯一索引、操作回执和飞书创建键，不另开建群流程。建群不应为已有延时输入创建接续 Task 或释放其等待窗口；绑定和停止操作保留既有语义。不增加 Web 绑定、停止、恢复同步或评审群创建能力。

使用临时 SQLite、隔离的 Server、CLI、固定飞书响应和浏览器验证：两个尺寸下的创建、持久受理、刷新、打开和停止标注，多入口并发与重试只产生一个群，Owner 没有新增收件或被提前唤醒，评审群只列在本 Issue 对应 MR 下。保留实际渲染图，独立复审核实后直推 `origin/main`；不访问生产飞书群，不部署。

## 复现与页面

旧标签页在 CLI 或 Owner 已停止同步之后才到达的建群请求，只取回已停止的绑定，不会重启同步；停止时尚无链接则显示「建群已停止」。CLI 和 Owner 仍可显式重新接回工作群。

构建 Web 与 Rust 二进制后运行 `python3 -B tests/e2e/issue_group_entry.py target/debug/tend-server target/debug/tend target/debug/tend-runner`。可加 `--screenshots <目录>` 输出实际页面。两个浏览器会话同时点击创建，并与 CLI、已在执行的 Owner 竞争；同一 Web 操作随后由 CLI 重放。临时飞书台账记录实际群数，Server 台账核对四个操作、同一绑定以及 Owner 的 Run 和输入数。端到端用例还校验无群的 MR 和另一 Issue 在同一 MR 的群都不会误显示。`cargo test -p tend-server create_does_not_release_delayed_owner_work` 单独核对已有延时输入的原截止及 Task 不变。

| 页面 | 未建群 | 已停止同步、链接仍可打开 |
| --- | --- | --- |
| 桌面 1440 px | [创建入口](images/issue-work-group/work-group-1440-create.png) | [工作群及关联 MR 评审群](images/issue-work-group/work-group-1440-stopped.png) |
| 手机 390 px | [创建入口](images/issue-work-group/work-group-390-create.png) | [打开入口与停止标注](images/issue-work-group/work-group-390-stopped.png) |
