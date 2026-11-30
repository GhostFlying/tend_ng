# 普通 Issue 的原生最终答复

## 目标与边界

修复普通 Issue Chat 和绑定飞书群把过程消息误当最终答复的回归。#92
仅作诊断，不重放、不改写原消息或出站记录。保持报告、显式答复、评审和
结案的现有语义，不修改同步协议或飞书发送策略，不部署。

## 路径与实现计划

1. 在原 Run 只读核对 rollout 与停妥回执，核查 Codex App Server 的
   `item/completed` 和 `turn/completed` 生成方式。Tend 当前先取终态
   `items` 再尾追加独立通知遗漏项。若终态只含末条，较早的无 phase
   消息就会落在末尾，被现有的 legacy 选择误选。
2. 在共享 App Server 客户端的正常回合结算处按原生 item ID 合并两个
   来源，优先保留独立完成通知提供的顺序，在已有锚点处补齐终态独有项，
   且保留终态的同 ID 内容。终态只有摘要、为空或是完整列表均保留能
   证实的原生顺序。保持显式 final 优先和多 final block 顺序；只选
   agentMessage，不从工具输出、推理或 rollout 猜测。不增加 RPC 或历史扫描。
3. 用脱敏 fixture 先复现错误，再验证 Rust 定向测试与真实 Server /
   Runner 进程。对普通 Issue 和模拟群输入，核对原生最终正文、消费关联、
   无报告、无过程消息，以及绑定群 outbox 和模拟服务端的一次投递。
   复用现有的丢发送回执场景检查稳定去重键。
4. 独立审阅精确候选，完成定向验证和审阅后按仓库约定推送至
   `origin/main`，核对远端完整 SHA 后回报。不重发历史，不向真实群发送。

独立审阅复现了相邻边界。独立通知在有效答复后可能还有空白助手消息，
此时终态摘要仍指向有效答复。选择前排除空白正文，保留非空显式 final
优先和多块顺序。模拟群输入覆盖此形状，普通 Issue Chat 仍覆盖原回归。

## 回归证据与复跑

Codex 在成功结束通知中用 `itemsView: "summary"` 携带最后一条符合条件的
助手消息，独立的 `item/completed` 通知仍按原生顺序提供。旧合并对
`[过程, 最终]` 与终态摘要 `[最终]` 产生 `[最终, 过程]`，随后 legacy 选择
取到过程消息。#92 提供的 rollout 与下游收据符合该故障形状，但 rollout
不是原始 JSON-RPC 抓包。脱敏 fixture 在原基线经真实 Server Issue API
复现了错误正文。 [Codex 上游实现](https://github.com/openai/codex/pull/34777)

在 devcontainer 中复跑 `cargo test --locked -p codex-app`、
`cargo test --locked -p tend-server store::native_replies` 和 `cargo build --locked`，
再执行 `python3 -B tests/e2e/issue_native_final_reply.py target/debug/tend-server
target/debug/tend target/debug/tend-runner`。测试只写入临时库和本地模拟飞书，
覆盖 Issue Chat、绑定群、结案后保留最终答复以及丢回执后按原键重试。
