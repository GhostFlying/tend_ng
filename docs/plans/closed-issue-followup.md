# 已结案 Issue 的追问续接与重开

## 目标和边界

已结案的 Issue 给同一 Owner 的追问可以建立新 Task。保留 Task、Run、输入和原生 turn 各自的身份，不扩展 Task 模型。生产 #92 只读核对：同一 Owner 的三个 Task 分别使用了不同的原生 thread，目前都已停妥。#162 已交付的同 Task、同 Host 交接可作为原生续接契约对照。不修改生产 Issue、业务 MR、对话或部署。

采用最终选定的持久重开语义：本 Issue 的真实新 Run 首次确认开始时，从 closed 原子迁移到 open，记录触发 Run，并进入进行中。收消息、排队、领取或读取看板均不重开。停妥后按开放 Issue 的普通待推进/等待规则流转，直到 Owner 显式结案。已结案父 Issue 仅有后代在运行时保持结案，开放父树继续聚合。取消及显式重开沿用原行为。

## 实施

1. Runner 只把已核实原生终态的执行签章随原 Stop 回执同步。Server 沿同一 Issue、同 Owner、同 Host 的已领取 Run 选择最近候选，优先使用 Stop 中持久签章；既有版本可沿已校验换代证明或本机精确 Run 证据恢复。Runner 按 #162 的 workspace、Codex home、具名配置和终态前沿准入规则检查；新 turn 不更改原 Task/Run 的证据。状态未知、暂时错误或原 thread 仍活跃时不另开 thread。没有相容候选或原件证实不存在时，把最新已接受报告的摘要和稳定报告/附件引用交给新 session。
2. 在 Server 接受首次 Started 的事务内重开本 Issue，沿原事件身份去重，利用已有 Issue 活动记录和看板排序投影。关联触发 Run，不因晚到的旧事件把已重新结案的 Issue 再打开。更新专题契约与模型侧指引，追问指引随 turn 传递，不改历史执行签章中的原指令。
3. 用隔离的 Server、真实 Runner 和受控原生 Codex 验证同 Runner 及同 Host 接替后的 RPC、thread/turn 身份、原生历史和兜底报告。通过 API 和真实桌面/移动 Web 核对已结案、尚未开始、新 Run、停妥未结案、显式再结案、显式重开和取消。验证关闭父树仅后代运行与开放父树聚合、重复增量/全量重放与入列时间。复跑相邻定向回归、审阅实际候选，合入并核对远端 main SHA。

## 审阅补验

一次同 Host 换代后，隔离 fixture 暂时移走已配置的 launcher 符号链接，复现有停妥候选但启动预检尚不能判断兼容性。先查可核验的候选绑定，再决定工作区或 launcher 预检失败是否保留原准备 Run。验证失败窗口内没有 Started 或 Stopped，原输入仍待读且 Issue 未重开。恢复原链接后，用同一准备 Run、原 thread 和原输入继续，无需补发消息。
