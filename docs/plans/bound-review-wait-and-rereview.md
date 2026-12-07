# 绑定审阅与外部等待、后继 Task

## 目标与边界

- 作者可在同一回合登记绑定审阅和 `waitfor`。实际停妥后，只有本轮绑定的只读 Reviewer 可进入原目录；到期或其他输入可排队，作者让已排队的绑定审阅先执行，直到该审阅实际停妥。其他共用目录的工作继续受原占用约束。
- 后继作者 Task 可在同一 Issue、同一实际 workspace 用原 `review_task_id` 提交不同候选。已有审阅须实际停妥并有结果。原作者尚未消费时，只有原 Task 已终止且无未完成轮次才允许后继请求。保留原 Review Issue、Task、具名 Reviewer 和历史，新结论仅直达本轮作者 Task。
- 可信单用户部署下，通过已领取 Run 的本机工具及已有 Runner 同步入口改变状态。保留实际执行互斥、停止和同机接替证据；避免误复用另一 Issue 或隔离目录的审阅，也避免在旧轮未完成时混淆结果。不新增 Server 表字段或线协议，Runner 升级只重建本地目录视图。
- 评审修正：后继分配的历史只是一份快照。有同 Issue、同目录的更新本地停妥轮次时，用该轮判定候选变化。同步时，合法但已失效的复审意图保留原操作及未运行回执，不改写实际审阅轮次。接替方等交接请求对应的审阅分配或结算回执，才允许本地队列判断作者能否续跑，即使先收到定时、CI 或 CQ 输入。保留实际停妥边界与审阅优先权，不阻塞 Reviewer 派发。

## 验证

- 用 Runner / Server 定向测试覆盖本地队列、轮次归属、前轮消费和 Workspace 校验，以及旧 Runner 数据库视图升级。
- 用真实 Server、Runner、CLI 和 mock App Server 覆盖长定时等待中的绑定只读审阅、等待命中后仍先审后续、普通目录竞争者不进入，以及同 Issue 后继 Task 复审。同 Runner 验证原 Reviewer 线程接续和首轮未消费结果，接替后验证仅凭同步历史保留同一 Review Task。
- 运行 `cargo fmt --all --check`、Runner / Server 及全 workspace 的 locked 测试、locked release 构建，并回归 `native_review.py`、`review_transition.py` 四组场景、`external_wait.py --backlog` 和 `protocol_window.py`。
- 回归过时历史下的重复候选及反向候选、已受理但竞争失败的复审和排队审阅在接替中先于外部命中；取消审阅时验证未运行回执释放作者，不留下永久等待。

## 主干对齐

- 保留失败回合隔离、同 Host 改派及后继尚未领取时的 Task 级工作区占用。Runner 在同一持久视图解析显式继承的 `tasks/<id>` 路径与当前绑定审阅轮次，避免旧临时视图遮蔽审阅准入字段。
- 复跑 Runner、Server 测试，release 构建，三种绑定审阅端到端场景及失败恢复与改派 fixture。
