# 调查中按需挂载仓库

## 目标与边界

从飞书建议或群线索派发的调查可以不带 repo 开工。材料不足而确需源码时，当前 Issue Owner 或 investigation Work Agent 用现有 Runner 在原 workspace 加挂一个本机已登记的仓库，读取源码验证原因。材料够用时跳过挂载，不为读源码新建子 Issue，也不改既有飞书和 Issue 记录。

挂载只补目录，不改变派发 repo 要求、Task、Run、原生 session 或 PR / CI 归属，不扩大调查的修改或发布授权。不新增 Server API、同步操作或配置。已绑定 Reviewer 不参与挂载。

## 实施

1. 加一个 Runner 本地工具 `tend_mount_repo`。不给 repo ID 时返回本机稳定 ID 供选择，不产生挂载。指定 ID 时只按本机登记解析，不接受 URL、主机路径、分支或另一个 workspace。
2. 复用实际运行的 workspace、Git worktree 布局、已登记默认主干和挂载清单。已有同源 worktree 原位复用，不 fetch、reset 或 checkout。新建后记录真正的起点，更新外层仓库指引；用户文件和已有挂载不覆盖。出错时区分未登记和仓库或 Git 准备不可用，留在原回合继续调查。
3. 在 Owner 和 Work Agent 指引说明何时读源码、如何选仓与如何报告无仓证据。保持 Router 和飞书转交链路不变。

## 验证

用真实 Server、Runner、本地 Git 仓库与固定 App Server，输入脱敏飞书线索，派发不带 repo 的调查。确认工具返回后同一原生回合可读对应源码和 repo 指引。写入 tracked 与 untracked 测试改动后重复请求，核对路径、起始提交、清单和改动保留。验证未登记、登记路径不可用及 fetch 失败。通过原 Attention 的回答唤醒同一 Task，核对原生 thread 复用、目录保留及回报仍回到原 Chat。核对没有为读源码创建子项，材料足够的回合不发起挂载，现有回收拒绝有改动的 worktree 并能回收干净挂载。跑相关 Runner 回归，提交并核对远端 main SHA。

本地入口为 `python3 -B tests/e2e/investigation_repo_mount.py target/debug/tend-server target/debug/tend target/debug/tend-runner`。主干 CI 使用同一 fixture 检查 release 构建。

## 独立审阅后的补强

- 不认领未登记的现有路径，即使它指向同一个 Git 缓存。创建新 worktree 前先占位并记录目录身份和准备状态。只有成功 checkout 并核实身份才可作为已完成挂载交付。半成品保留明确的回收依据。回收同时检查 ignored 文件。
- 调查回合内的 Git 调用走有限时长的独立进程组。等待 Git 期间继续送达原 Run 的 Steer，收到 Stop 时发出原生中断并结算 Git，不在停妥后继续写目录。
- 保留 Coordinator 已有的 `tasks/<task_id>` 工作目录。显式回收沿 Server 已有的 Issue/Task 绑定识别有挂载记录的 Task 目录，同时使用原目录占用检查。不改任务分配或增加同步操作。
- 为人工 worktree、失败 checkout、阻塞 Git 时的 Stop/Steer 和 Coordinator 回收补入定向回归。

## 崩溃恢复与用户文件

- 挂载 Git 由短生命周期的 Runner 子进程监管。监管进程在对应 workspace 的目录锁内运行 Git 进程组，通过仅由原 Runner 持有写端的管道感知退出或取消。启动前核对存活和目录身份，退出前终止并确认进程组停妥。Runner 恢复和回收先检查同一目录锁，不把 App Server 退出当成 Git 也已退出。
- 回收只删除与挂载清单生成内容完全一致的外层 `AGENTS.md`。自有或手工编辑的文件保留，并返回明确失败，不继续删除 worktree。
- 用 SIGKILL 停掉正在 checkout 的 Runner 再用原库重启，检查原 Run 的 Stop、进程组和回收结果。另测 Coordinator 预先写入的指南不会被回收。
