# Issue Owner 当前步骤审批门槛

## 目标与边界

#188 的最新用户原话把「推进到 Dry Run pass，不合入」指定为交付终点，平台后续可能还需要审批。Issue Owner 应先在现有授权内推进到该终点，不把含糊的 approval 字样、后续阶段审批或旧派单里的评审要求当成现在必须由用户回答的问题。

本轮只改通用 Issue Owner 指引、对应契约和隔离验证。用户最新原话和明确终点定义当前授权与停点；遇到 approval 或类似提示，先核实当前步骤实际生效的门槛、责任方和是否可等待。只有当前步骤确需用户本人决定、执行或扩大授权时才开人工 Attention，并写明具体动作、处理人和证据。GitHub PR/CI 条件用 `waitfor` / `subscribe` 等待；其他平台使用其已授权等待或只读观察，无法等待时保持真实未决状态。核实门槛不以先尝试危险或越权操作为前提。

最新用户原话已在当前 Issue 范围内授权普通提交时，Owner 应直接完成该提交，并用 `tend_withdraw_attention` 收掉已经过时的普通 Attention。不能要求用户重复具体命令，也不能把普通 Attention 当成必须按结构化方式批准的提案。被排除的环节及另有证据表明必须由本人执行或批准的门槛继续保留。

不加入 Lynx CQ 或具体平台特例，不改状态机、协议、存储、调度、工具集合或投递逻辑。不操作实际 #188、MR 或 CQ，不部署。

## 实施

1. 在 Work Agent 通用指引中写明：最新用户原话和命名阶段终点优先于旧派单要求；平台 approval、后续阶段门槛和已被更新的旧评审要求不自动产生当前用户问题；只有当前步骤真正需要用户时才开 Attention，并写明动作、处理人和证据。
2. 在直接 Owner 和 Issue Agent 指引中区分「命名阶段终点」与「交付后原地等待确认」：前者在现有授权内推进，后者才按阶段交付登记问题；到达真实人工门槛时才提问。
3. 更新 Chat 路由与 Agent 工具契约中的 Attention 门槛，并链接本计划。验证只覆盖指引注入与既有工具路径，不新增协议或业务状态。

## 定向验证

- 在 `coordination_app_server.py` 断言 Work Agent 收到的通用指引包含最新用户原话、阶段终点、当前门槛、future-stage approval、wait 和具体动作/处理人/证据等要求。
- 在 `direct_owner_app_server.py` 给两个隔离场景使用同一套真实 Server、Runner、CLI 和临时仓库：
  - `dry-run`：先模拟 Owner 已登记普通 Attention；已验证用户随后只给一次「除 review 和 sizecheck 外自动推进」的澄清。Owner 直接完成普通提交，撤回该过时 Attention，不等待重复命令，也不走结构化批准；随后用独立的 PR、SHA 和 check 身份，通过受支持的 CI wait 等待 pending→pass。放行前断言已观测到 pending 且没有匹配投递或批次，放行后只有新观测的 success 才唤醒原 Task 结案，不新增其他用户 Attention。旧派单中的评审要求只作已被最新原话更新的背景。
  - `approval`：使用另一组独立的 PR、SHA 和 gate check。放行前只等待该 gate，不应有 Attention；gate 真实观测到 success 后才登记 Attention，公开问题本身包含具体动作、处理人和证据；答复后同一 Task 续跑并结案。
- 在 coordinator fixture 中同时断言 Issue Agent 与 Work Agent 收到等价的当前门槛指引，覆盖含糊 approval、后续阶段、旧评审要求、等待能力边界和过时普通 Attention 的撤回。
- 运行 `cargo fmt --all --check`、锁定构建和 `direct_owner.py` 定向端到端；不操作真实 #188、MR 或 CQ。独立复审候选后按仓库约定合入并核对远端 main 完整 SHA。
