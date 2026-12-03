# 共享 Git 仓库的工作区准备与启动失败

Runner 按 git rev-parse 返回的 common dir 在 fetch 期间持有操作系统文件锁。启动准备与回合内挂载使用同一互斥边界，独立仓库、起点解析和 checkout 可以并行。首次模型启动前只对 Git 明确报告的本地引用旧值不符使用一次重试，沿原 Run 持久保存首次诊断和重试凭证。

执行进程结束后沿原 Run 停妥事务释放 slot、记录实际结果。Server 接收失败停妥时，对子 Issue 复用现有上级通知，对顶层启动失败在同一事务向主 Router 登记按 Run 去重的系统输入，指向原 Issue。沿既有 Issue 留言和续跑入口恢复。

在临时 Git 仓库、隔离 Server、Runner、数据库和模拟 App Server 下验证共享与独立仓库并发、瞬时和持续错误、取消、停妥回执重传、Router 消费和原 Issue 续跑。独立复审实际候选，经 PR 必需检查后 rebase merge 到 main。
