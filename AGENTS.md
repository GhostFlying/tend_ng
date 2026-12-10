# Tend NG 工程约定

## 开工前

- 先读 [总体设计](docs/design.md) 和 [工程结构](docs/engineering.md)，再按改动范围查阅对应契约。
- 编码前在 `docs/plans/` 记录本次目标、边界和验证方式。首段实现及一期验收见 [首个产品切片](docs/plans/first-product-slice.md)。
- 用户确认新的设计决定后，更新对应的专题契约。影响所有工作 Agent 的约束也更新到本文件。讨论中的设计作为本地草稿。 [设计决策与调研记录](docs/design-questions.md)

| 改动范围 | 对应契约 |
| --- | --- |
| 主 Chat、Issue Chat、Attention、通知、Queue 与 Steer | [Chat 路由与结果回到原对话](docs/chat-routing.md) |
| Issue、Task、Run、审阅、取消、等待与续跑 | [任务生命周期](docs/task-lifecycle.md) |
| 具名 Agent、category、capability、候选匹配 | [具名 Agent 与任务分配](docs/agent-selection.md) |
| 派发、Runner 生命周期、workspace、同步与升级 | [Server 与 Runner 的契约](docs/server-runner.md) |
| 启动参数、配置文件、环境变量、外部平台权限与回调、升级步骤 | [部署与配置指南](docs/deployment.md) |
| 工具调用、操作回执、session 恢复 | [Agent 工具与本地受理](docs/agent-tools.md) · [Codex 原生会话](docs/codex-rollouts.md) |
| PR / CI 关联、采集与投递 | [外部事实与等待](docs/design.md#4-消息投递外部事件与等待) |
| SQLite、消息与交付原件、查询代价 | [数据库存储与访问边界](docs/storage.md) |
| Token 用量面板、原始记录、汇总与相关持久状态 | [Token 用量参考面板](docs/token-usage.md) |

## 设计约束

- 为责任 Agent 提供所需的工具、事实和权限。角色 Skill 和预置 prompt 指引计划、拆分、验证、审阅、重试和收尾，Agent 根据任务及仓库要求作决定。程序保障身份、授权、独占、执行事实、持久投递和副作用对账，按实际问题增补必要的限制。 [Empower Agent](docs/design.md#empower-agent)
- 按可信单用户部署。故障处理和测试覆盖正常运维中可发生的断线、进程重启、响应丢失等场景。Issue 及其持久关联是工作事实来源，session 可从原输入、Issue 事实和原操作回执恢复。 [工作记录](docs/design.md#工作记录) · [Session 接续](docs/agent-tools.md#session-接续)
- 新增防御、校验、拒绝或其他限制时，变更与评审须按 [共用评审边界](docs/roles/defense-review.md) 说明本仓声明的信任边界、实际支持并运行的入口、边界内可达故障和用户可见后果，验收至少覆盖一条代表性正常流程。Tend NG 按可信单用户部署，不把未声明的多租户、恶意宿主机或任意外部攻击者当成现有边界。Runner 退役清理仍检查实际打开数据库的进程 FD，Codebase MR 评论仍以关联时首轮完整观测为基线，未绑定 Issue 的飞书群不因该约定新增行为。 [独立审阅](docs/task-lifecycle.md#独立审阅)
- 主 Chat 由 Server 本机的 Router 代理。新 Issue 从部署启用的 Work 分类选择 Owner，由 Work Agent 直接执行，各级 Owner 可按需委派独立子项，Work 深度上限为 3（根为 0），最深作者仍可申请绑定审阅。子项报告和待决问题逐级上报，决定直达原 Task。绑定的 Review Agent 只读审阅候选并交付结论。Owner 在 Runner 持久领取后生效，显式决定自己的 Issue 何时结案。主 Chat 派发的交付与需用户决策的事项沿责任链回到 Router，再回到原 Chat。普通对话使用回合原生终答，关联实际消费的输入；空白或 `<silent/>` 终答不写公开留言。进展用原生 commentary，正式交付和决策沿专用工具。CLI 覆盖全部公开能力，与 Web 共用 API。 [产品与交互](docs/design.md#1-产品与交互) · [Agent 角色](docs/design.md#agent-角色)
- 用户也可直接创建顶层 Issue，不经主 Chat 或预选仓库。其报告和需用户处理的事项留在 Issue。探索和对齐先在 Issue 对话，结束回合等用户回复，不自动升格为正式调查评阅。明确授权实施后在同一工作区和原生线程继续。 [直接创建与会话](docs/plans/direct-interactive-issues.md)
- 飞书外部协作群（含 Codebase MR 评审群）在部署者结构化 @Tend 或显式绑定前保持静默，激活后持续收件。协作者可以讨论，不代替部署者授权改动。飞书建议与维护建议按冻结版本打开 Issue，整项同步主 Chat 只写参考回执。独立 Discussion 已退役，历史 Chat 消息、原生 rollout 与 Token attempt 保持原样。 [迁移契约](docs/plans/retire-standalone-discussions.md)
- 已激活的普通飞书工作群默认走长连接即时收件与独立出站唤醒，仍以历史扫描和原平台 ID 对账。普通待安排 Issue 不因群消息开工。只有部署者从飞书一键创建的空会话，才以该群第一条本人消息确定目标并启动首个 Task。不要求预选仓库。飞书新出站走主线，保留来信的引用；外部协作群不发进展气泡，内部 Attention 不出群。 [群收发与入口](docs/chat-routing.md#issue-的飞书关联群)
- 首次待安排 Issue 保存意图，尚未准入执行 Task。已开始的开放 Issue 可显式停放，保留历史且仅显式开工恢复停放的调度。看板以顶层 Issue 树的事实分列。没有实际 Run 的开放 Issue 仅在树内未准入执行 Task、根 Issue 已显式停放，或树内有未结束排期或未准入的排期任务且无可推进工作、可处理输入、等待中的 Task 或未答 Attention 时显示待安排。其余开放 Issue 有实际 Run 时显示进行中，有可推进工作或输入时显示待推进，否则显示等待中，没有具体等待原因时显示「等待接续」。分列不改变业务状态或停放标记。已完成与已取消沿业务终态展示。已结案 Issue 自身的新 Run 确认开始时持久重开，Owner 明确结案且对应 Run 正常停妥、输出在 Tend 可读后才回到已完成。部署者也可在明示等待本人评阅且无运行或待执行工作时手动结案，不唤醒 Agent。仅后代运行不重开父 Issue。人工检查通过原 Chat 的 Attention 处理，卡片显示待你决定。 [看板阶段](docs/plans/issue-board-phases.md)
- 用户直接委托的顶层独立调查默认在原讨论发表完整结论、依据链接和未证实的边界，以已保存消息的原 ID 登记正式结论并等用户评阅。普通追问在原讨论作答；有新证据推翻结论时引用旧消息更正，按需修订独立材料。Router 将等待写进持久目标，Owner 交付后登记关联该版报告的普通 Attention，停妥归还 slot。明确要求交付即关或无需等待时照办。子调查由父 Owner 验收。
- 部署者向 Issue 发送经验证的普通留言时，自动撤回该 Issue 已发布、未答且原 Run 已不在运行的普通 Attention，记录原留言而不代答或授权。群协作者的消息不会清除问题，版本化方案与绑定报告版本的调查评阅也不会清除。Owner 在回合输入的 `cleared_attentions` 查看原问题，仍需决定时按最新上下文重新提问；通过其他输入确认本 Issue 不再需要的问题，仍可用 `tend_withdraw_attention` 撤回。 [Owner 工具](docs/agent-tools.md#调用接口)
- Server 和 Runner 各自运行和持久化。已领取任务可以离线推进，按原 Task、Run 和操作身份全量对账或增量同步。工具写操作先在执行实例持久受理。业务状态、操作结果与待投递记录在所属实例的同一短事务提交，响应丢失时沿原身份查证。 [同步 API](docs/server-runner.md#一期同步-api) · [写入与故障边界](docs/storage.md#写入与故障边界)
- 部署可热更新 Runner 的分类、能力目录与具名 Agent。派发方从决策输入选择登记能力，技术和验收要求保留在目标中。新 Task 按当前登记配置精确匹配显式模型和本次 effort；已绑定的 Task 在排队、复审和同 Host 接替时保留原绑定。已停妥的 Issue 可显式同 Host 改派，在原工作区新建后继 Task，更换 Agent、分类、模型或 effort。 [同 Host 改派](docs/agent-selection.md#同-host-改派)
- 只有成功完成的最新 Run 能提供原生续接候选。失败或取消的回合保留原件和停妥证据，下次从原 Issue 事实续作。已开始回合的顶层 Task 失败后，如无既有待答问题，沿原来源提出阻塞 Attention；工作子项故障立即带诊断回给父 Owner，审阅保持原裁决路径。 [执行失败后的接手](docs/task-lifecycle.md#执行失败后的接手)
- 按实际停妥证据归还 slot。原 Task 在 `waitfor` 期间保留 workspace，只有已停妥作者自己的绑定只读审阅可以使用原目录。作者被唤醒时先让已排队的绑定审阅执行，审阅 Run 实际停妥后作者才续跑。同 Issue、同 workspace 的后继作者 Task 可用原 Review Task 显式提交新候选，结果回到本轮作者。每一层的 `waitfor` 命中后，经负责原 Task 接续的 Runner 直接送给登记等待的 Agent。同 Host 接替时，前驱负责旧 Run 停妥，后继取得接续权后可在原 workspace 启动下一次 Run。同 Host 保留原件和原 Codex home，可凭停妥、已同步且相容的执行绑定续用原 native thread，新 Run 开启新 turn。未知状态按原身份查证。前驱私有数据的清理以 Server 最终同步确认、实际退出和已验证的共享原件与历史读取绑定为前提。 [等待与续跑](docs/task-lifecycle.md#命中事件与续跑) · [同机 Run 交接](docs/server-runner.md#同机接替时的-run-交接)
- Runner 常规升级默认使用 main-build 的 `bin/tend-runner-upgrade` 同机接替。两代共用 Server 持久记录的前驱原 slot 预算，前驱自然停妥并实际退出后再退役。用同一 Runner ID 和库重启只用于本机恢复。 [常规升级](README.md#runner-常规升级默认同机新旧代交接)

- Token 用量是个人参考面板，不是账单、结算、配额或预算依据。保留原始用量记录；unknown、字段缺失和覆盖不全保持真实，不补零、不伪装成完整；汇总必须能从原始记录重算，允许短时滞后。新增持久汇总或其他持久状态时，变更和评审须说明它解决的用户可见错误，以及为什么仅靠现有原始数据重算不够。 [Token 用量契约](docs/token-usage.md)
- GitHub PR / CI 由 Server 使用自己的只读权限采集。Runner 管理本机仓库与 Git 访问。采集范围来自已关联或明确登记的对象。 [外部事实](docs/design.md#pr-和-ci-事实的采集与投递)
- GitHub PR CI 完成等待默认接受任一终态。同 head 重跑须提供 Actions workflow run ID、目标 attempt 和完整 head；原 Task 收到本轮结果或同一候选的已确认 PR 冲突后，Owner 按原授权决定后续。
- Lynx Codebase CQ 节点仅按 Owner 明确登记的 MR 和 build 只读采集。节点失败不结束整轮等待。能登记时结束回合，不循环读终端；查因、重试、修复和请用户处理由 Owner 按交付终点与授权决定。
- 外部平台没有适配事件时，Owner 优先登记一次定时 `waitfor`，结束回合释放 slot。到期只做一次有界检查，再按实际情况及已有授权决定重试、再次预约或收尾；不以常驻 shell 或 systemd 占位。

## 开发与验证

- 新增、修改或退役部署步骤、CLI 参数、配置字段、环境变量、辅助二进制、外部平台权限、事件或回调，以及升级或迁移流程，都须在同一变更中更新 [部署与配置指南](docs/deployment.md)。明确区分部署 Agent 在本机执行的步骤与部署者须在外部控制台完成的操作，并给出只读验收命令。
- Server、Runner 和 CLI 用独立 Rust 构建入口，tsnet 用独立 Go 进程。Server 和每个 Runner 各用自己的 SQLite WAL 库。开发和验证在 devcontainer 中完成，Web 工具链沿用旧 Tend 的基线。 [基础选型](docs/engineering.md#基础技术栈)
- 测试用固定输入和 App Server 输出 fixture。局部修改跑定向模块测试，共享接口变化验证受影响的边界。少量端到端测试用真实 Server、Runner 和临时 workspace，核对用户可读的结果、原身份、实际副作用和资源释放。Tend NG 的主干 PR 还须通过 Rust、Go 和 Web 三组 CI 验证。 [实现顺序与验证范围](docs/engineering.md#实现顺序与验证范围)
- 所有 Tend 管理的 Codex 会话，包括隔离研判与转交，都在各自显式配置的独立 `CODEX_HOME` 保留原生 rollout，不启用 ephemeral，不回退个人 `~/.codex`。原件保留在所属实例和 home，不复制进仓库、业务库或 UI。 [原件及排障契约](docs/codex-rollouts.md)
- 真实 Codex 验收须显式指定独立、已认证的 Codex home，验收会话与个人会话分别存放。使用 `tests/e2e/live_codex.py --codex-home` 运行真实验收，日常 fixture 使用模拟 App Server。凭据保存在独立 home 的本机配置中。

## 提交与交付

- 保留用户约定的交付终点。要求合入时，满足仓库现有合入门禁、做定向验证并核对 GitHub 记录的合入提交已在远端主干历史中即可交付。仅当用户明确要求合入后的 Main CI、出包或部署时延伸到该终点。观察由一位责任人负责，沿责任链共享精确 SHA 与结果，等待已有子项输入时结束回合。
- Tend NG 在工作分支提交，向 `main` 创建 PR。已获合入授权的 Owner 完成约定复审后，按本仓 GitHub `main` 门禁合入；该门禁不要求分支更新到最新 `main`。`main` 前移且 PR 仍可合时，保留原 PR head，待该候选的必需 CI 通过后使用 GitHub Rebase and merge，并确认合入的是预期 head。仅在真实冲突、该改动确实依赖新基线或目标仓库硬性要求时手工 rebase。回执记录 PR 链接、已验证的 PR head 和合入后的主干 SHA。
- 上述 GitHub 门禁与合入步骤仅适用于 Tend NG。其他仓库使用各自的交付约定，不套用本仓的门禁或分支更新要求。
- 提交使用仓库现有的用户 Git 身份，未设置仓库身份时沿用用户的全局配置。
- 提交标题和正文均使用英文。标题以 `feat: `、`fix: ` 或 `opt: ` 开头，整行小写。正文仅详细说明变更范围、背景、原因及影响。测试执行情况单独记录在交付说明。
- UI 变更交付时附上实际页面的最终渲染图，有设计图时一并提供。用户要求先出设计图再改动时，完成设计图后再实施，并将该设计图纳入提交。
- 版本管理包含设计、源代码、脱敏 fixture、依赖清单和锁文件。凭据、私有会话、本机路径、原始运行数据和构建缓存保存在本机配置或数据目录。
