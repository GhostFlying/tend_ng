# Owner 从 Issue 对话处理普通 Attention

目标是在 Web Issue 留言和已绑定飞书群的普通留言到达时，让 Owner 根据原话、作者、最近的问题与分工判断是否还需要部署者决定。沿用现有输入、撤回工具及原 Chat 的状态同步。#188 仅提供脱敏场景，验收使用隔离实例与本地模拟的重试动作。

1. 核对 Coordinator、直接和子项 Work Owner、Review Owner 的角色装载，以及续跑和恢复输入。消除把“未产生正式答复”理解为“不能按部署者原话推进”的指引。保留明确版本批准、本人身份与权限边界。
2. 通过已有工具撤回本 Issue 的原未答普通问题，关联触发判断的 Issue 留言 ID。按原来源判断部署者与其他群成员，仅在会改变操作的歧义无法消解时澄清。普通群留言沿 Issue 收件。
3. 固定 Android sizecheck 待决定、Owner 跟进 macOS Codesign 的相同前情。分别输入部署者“重试”、部署者“先重试 macOS”、同事“重试”。核对续跑 prompt、工具回执和同步后的原 Attention，使用独立 Codex home 观测真实模型动作，区分模拟输入与模型选择。
4. 定向回归既有撤回和续跑路径，按仓库约定推送 main 并读回远端 SHA。

## 复验入口

三个位置参数依次为同一候选的 Server、CLI 和 Runner 二进制路径。

- `tests/e2e/conversational_attention.py` 使用真实 Server 和 Runner、固定 App Server 输出和本地飞书服务替身。核对 Web Issue 消息接口或群收件产生的原文、两个来源 ID、恢复输入中的原问题、撤回回执、原 Chat 状态及 Issue 待决列表。
- `tests/e2e/live_codex.py` 在相同位置参数后加 `--conversational-attention --codex-home <独立已认证目录>`，可用 `--owner-model` 指定模型。首轮固定相同的问题和分工。后续 Runner 在原 Task 上开启真实模型的新原生会话。验收读取该会话的实际输入、Runner 持久操作、Server 原问题及工作目录里的重试标记。Web 与飞书均测试两种部署者留言，飞书另测群成员。飞书收件和发送均经本地服务替身，只有模型调用使用实际服务。
