# Lynx Codebase CQ 的原 Task 等待

Owner 在已有 `waitfor` / `subscribe` 中明确登记 Codebase MR 和本轮 CQ build。Server 只读核对 MR 与构建归属，再观察该构建的节点尝试和整轮结果。仅有关联链接不登记 CQ 采集。默认每 600 秒查询一次；程序不诊断、不重试、不改动 MR、不代替人工决定。

节点失败是独立于终态的进度输入。第一次发现即排入原 Task 的外部投递；同一构建、workflow、节点尝试的同一失败在重启后也不重复。等待在失败和普通留言的回合后仍存在，直到终态或 Owner 撤回。采集失败不作为构建失败。后续提交或重试构建使用其真实新身份，不消费另一轮的等待。

验证以固定只读 CQ 命令输出、隔离 SQLite 和模拟 App Server 为主：运行中的兄弟节点、相同/新增失败、重试、新提交、完整终态、Server/Runner 重启、留言先行和未登记对象。回归已有 GitHub 等待与迁移；独立复审候选并核实远端 main。

`job build-changes --json` 核对 build ID 和 MR 身份；只从该 build 的 `workflow_run_ids` 下钻，核对 detail 的运行 ID、workflow、轮次以及返回的构建标签。提交证据来自 workflow 的 `commit` 标签，不用 MR 此刻的 HEAD 补造。`node_run_id` 标识失败的节点尝试，检查名不是去重键。采集和等待分开：不因有 CQ 事实自行重试或申请权限。新 Runner 只在 Server 支持时暴露 CQ 条件，同机接替不可降到无法读取 CQ 事实的 Runner。

同一 MR/build 共用一个采集时钟；每个 workflow 读到的新失败先提交给所有有效登记者，整轮采集有总时限，下次从上次的运行位置轮转。单个 workflow 不可读不阻断已核实的 build 终态。节点携带实际测试提交 `tested_sha`，不将合并列车 checkout 当作 MR 的 `head_sha`。通知订阅不保留 Task，需要停妥后原地续跑时使用 `waitfor`。

CQ 可以在原 build ID 下重试，重新进入 RUNNING。因此新登记不会用上次终态解除新等待；历史终态及读取时间可在 `tend pr watches` 查证。已登记等待只恢复原持久投递。最后一个观察撤回或完成后，再登记产生新的采集代次；正在执行的旧只读调用可以结束，但不能向新代次投递或继续查询兄弟节点。

复跑：`cargo test --workspace --locked --offline`；构建后执行 `python3 -B tests/e2e/cq_wait.py target/debug/tend-server target/debug/tend target/debug/tend-runner`。可附截图目录，在已构建 Web 资源和安装 Playwright Chromium 后验证实际 Issue 时间线。渲染见 `images/cq-wait.png`。
