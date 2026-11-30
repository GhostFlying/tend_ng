# 调查挂载进程的停妥验收

核对 Main CI 46389824775 在 Runner 重启后报告停妥时的 Git 进程组、workspace 锁与 fixture 记录的 PID。使用相同主干版本的真实 Runner、Server、CLI 和原挂载用例，在开发容器中验证。仅修正证据指向的退出检测、生命周期或 fixture 身份问题，保留停止前后的进程断言以及回收验证。

修复前，在以 `tail` 为 PID 1 的容器中通过 `docker exec` 运行原用例，可复现第 231 行失败。Runner 被杀后，已暂停的监管进程所在的进程组成为孤儿组，内核发送 SIGHUP 和 SIGCONT。监管进程因 SIGHUP 退出，workspace 锁已释放，Git 主进程和辅助进程仍在运行。

监管进程在 exec 前建立自己的 Unix session。原 Runner 退出后监管进程继续持锁，恢复执行时从原管道观察到写端关闭，终止并检查整个 Git 进程组，再释放锁。回归用例让 Runner 使用独立 session，并在崩溃前核实监管进程已经暂停，使该场景可在不同测试宿主上重现。
