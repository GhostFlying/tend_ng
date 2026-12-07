# Runner 原生异步留言

## 目标与边界

让 Work 和 Coordinator 的 `send_message_to_user_async` 在原 Run 仍执行时成为持久的 Issue 留言。终态快照补齐漏收的留言，失败、中断、重启和重复通知不会丢失已知留言或重复投递。原生 `final_reply` 只保留回合终答，正常报告和答复仍按原路径投递。顶层 Owner 使用已有独立留言投递，子 Issue 沿已有显式留言路径唤醒父 Owner。旧 Server 不支持独立标记时沿原显式留言兼容路径。

Tend 按可信单用户部署。Runner 的正常 Work 和 Review 启动入口显式覆盖本机 Codex 配置，只禁用 Tend 没有交互处理器的原生输入和依赖它的 Goals。Work 与 Coordinator 保留异步留言，绑定 Review 仍通过 `tend_deliver_review` 回报作者。Work 角色 prompt 说明阻塞的用户操作走持久 Attention，二维码作为交付文件，登记后结束回合归还 slot。其余执行能力和 Router 启动不变。启动覆盖项不写入冻结的 launcher，也不进入执行签章。角色 prompt 的变化沿用既有的原生接续相容性判断。

## 实现与验证

- 按原 Run、turn 和 item 生成稳定操作 ID。在已核对的实时回调中用现有 `PostIssueMessage` 保存操作并唤醒同步。不增加库表、协议版本或端点。
- Runner 以 `run_outbox` 顺序同步执行事实及业务操作。若重启后首次发现原 turn，在停妥事务内先登记 Started，再补齐终态快照中遗漏的留言，最后登记 Stopped。验证首次发现、回放和角色边界。
- Stop 的同步中断调用可能在回执前收到完整留言及终态通知。结束回合前只排空已入队的通知，沿原身份保存异步留言，不增加 RPC 或等待原件。用本地 fixture 验证两种通知中的相同留言只保存一次，快照独有的留言也在 Stopped 前保存。
- 测试 App Server 异步项分类、顺序与终答隔离，使用隔离的临时 Codex home 核对安装版本的有效配置，不运行模型。用真实 Server、Runner 和模拟 App Server/飞书验证正在运行时的群与 Issue 收件、停妥终答不重复、失败时留言保留及子 Issue 通知父 Owner。
- 核对 CI 中模拟 App Server 的入口兼容追加的 `-c` 参数。保留文件交付 fixture 对 Runner 和 Router 各自参数的精确断言，Token fixture 只用原有位置参数识别 Stop 场景。使用 release 二进制验证附件投递、用量和具名 Agent 启动。
- 运行 Rust 格式、目标 crate、workspace 测试和 release 构建，执行原生终答和协议兼容窗口 E2E。
