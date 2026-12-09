# Router 回合失败后的源 Chat 兜底

## 目标与边界

Router 因模型拒绝、App Server 启动失败或恢复耗尽进入失败终态时，已经持久受理的普通 Attention 和 Run 启动失败事实不能随转述失败而消失。可信单用户部署下，使用 Server 已记录的原问题、报告发布记录和 Runner 停妥观测，不重新调用模型，也不新增平台专用回执、SQLite 迁移或历史补扫。

## 实现

- 在 Router 失败结算事务内发布仍未发布、未答、未撤回且未被留言清除的普通 Attention。复用原问题、引用与 Attention ID。严格等到 `after_report_id` 对应的确切报告发布；若失败结算先到，在报告挂接事务补发。
- 保留正常完成的普通 Router 回合、结构化方案及飞书看板评阅的既有规则。已通过 Router 工具发布的问句不重发。保留原失败结算，使用现成看板投影和出站队列，不调整撤回出群行为。
- `failed_start_run` 失败且无答复时，引用原交办，在源 Chat 写入 Issue 链接、Run、原停妥原因、拉取重试状态和接续入口。
- 不操作现场 Issue #302，不修改生产配置或部署生产。

## 验证

- SQLite 单元测试覆盖报告与失败结算的两种到达顺序、精确报告引用、已发布／已处理边界、正常完成与重复结算。检查启动失败仅在失败且无答复时兜底。
- 隔离 Server、Runner、App Server 和飞书提供方 fixture 验证自动 Run 失败问题、Owner 主动问题与阶段问题经过 Router 失败仍出现在主 Chat、专属工作群和看板。验证主 Chat 答复和飞书来信均能继续原 Issue，首次尝试已经发布时不重发。用真实 Runner 拉取失败路径验证主 Chat 启动失败说明。
- 执行格式检查、锁定依赖的 workspace 测试、release 构建和受影响 E2E。对精确 PR head 独立复审并等待必需 CI；Rebase and merge 后核实远端 `main`，到合入为止。
