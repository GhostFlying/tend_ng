# Codex 原生会话与排障

Tend 托管的每个新会话都向 Codex App Server 请求持久化的原生 thread。受限 App Server 也走同样的持久化入口，权限、工具、cwd 和业务归属保持各自的规则。

| 执行入口 | 原件归属 | 恢复规则 |
| --- | --- | --- |
| 主 Chat Router | Server 已接受的 `app_servers.<id>.codex_home` 或服务 `CODEX_HOME` | 按原输入和 attempt 查原 thread、turn。仅同步建议不启模型回合。原来已记录的转交背景沿既有受限 Router 路径。 |
| 历史 Discussion、总结和隔离接收 | 已登记的原 rollout 所属 home | 不再生成新回合。历史用量按原 attempt 和 rollout 读取，缺失证据保持未知。 |
| 飞书研判 | 研判配置的 `home/.codex-ark` | 按实际建议 ID 保存兼容的隔离 thread。启动或恢复只在原绑定和只读研判 profile 下进行。本轮前沿不明时先核对原 attempt，本轮仅引用当前证据。 |
| Runner 的 Issue、Work、Review Agent 和其原生子 Agent | 该 Run 的 launcher 使用的 `app_servers.<name>.codex_home` 或 Runner 的绝对 `CODEX_HOME` | 原 Run 恢复及按需读取使用原 launch 绑定。同 Task 的兼容且已停妥 thread 按原规则复用。同机替换继续保留原 home 与查找索引，有经验证的交接 binding 时按原 thread 续接。 |

## 同机换代续接

只有成功完成的原生回合能提供 `thread/resume` 绑定。最新 Run 失败或取消时，该 thread 的早期完成记录也不再作为候选。停妥、原生 rollout 和实际诊断仍按原 Run 保存及查阅；下一次执行在原工作区用 Issue 事实创建干净 thread。没有已确认失败证据的通信未知仍沿原恢复策略处理。

交接 binding 是可选执行证据，不是目录选择或新派发授权。前驱在已证明原 turn 终止、App Server 退出并完成同步后移交。后继分别核对 workspace 与服务 home 的规范路径、device/inode、具名 Agent 及执行上下文兼容键，并在 native 历史核对原停妥 turn，再用新 Run ID 开始新 turn。绝对路径相同、thread ID 相同或已收到了 terminal 通知都不足以证明可安全写入。未开始执行的中间代只能转交 Server 已验证的原 binding。

缺少证据的旧合同正常走原业务接续。已证实的配置不兼容或原 thread 不存在允许回退，并记录原因。启动、传输、resume 应答或 native 状态暂时未知时不放弃原业务 thread。已验证 idle 但无法读取前沿时，保留原 Run 重试且允许 Stop 停妥尚未提交的后继 Run。仅在已允许 fallback 后，若只发出 thread/start 而不知是否分配了空 thread，确认原分配进程退出且从未提交 turn 后可用同一准备 Run 再分配。若新 turn 有可能已提交，按该 Run client ID 或已确认 turn ID 查证，不重发 turn/start，不把原 turn 或已落盘工具操作当作新执行。无法证明时保留原 Run 与独占权供继续查证。跨代的显式复审沿已有新轮次契约，从原审阅历史和新候选开工。

当前工作工具目录参与同一 Runner 的原生接续指纹以及同机接替签章。Codex 的 `thread/resume` 不重新注入 `dynamicTools`。当更新使本地目录出现 `tend_withdraw_attention` 后，已有等待 Task 收到正常输入、实际开启下一轮时，工具目录不匹配会沿既有接续机制在同一 workspace 和专用 home 启动一个兼容的新 thread。旧 Run 和原件保留，不重新派发 Task，也不自动唤醒等待。新 thread 恢复当前输入、原回执及仍未结算的问题 ID（旧交接证据可标记类型未知），包括早于近期回执窗口的原问题。正在执行的旧回合不原地换工具。若升级前已持久化原 thread 的 active resume guard，先按原 Run 保存的 workspace、Codex home 和冻结 launcher 核对来源；旧默认 launcher 未单独记录时，只允许用当前入口打开严格匹配原 stamp 的 home。再用该 home 启动 App Server 检查精确 thread：仍 active、RPC 状态未知、原 home 缺失或身份改变时保留 guard；明确 idle 后才清除 guard，并在原 Task、workspace 和 home 中开启兼容的新 thread。原 App Server 报告缺失时，还须由原 home 的 rollout 索引佐证 thread 确实不存在；索引不可读或仍能看到 thread 时继续保留。读取结果和缺失扫描完成后都在释放前复核原 workspace/home 身份，探测窗口内目录被移走或替换时同样保留 guard。

## 配置与保留

- 使用服务专用、权限受限且可写的持久目录。Router 在具名定义和服务环境均缺少专用 home 时拒绝启动。Runner 没有专用启动器 home 或服务 `CODEX_HOME` 时不会启动 App Server。没有默认回退到个人 `~/.codex`。启动器必须遵守传入的 `CODEX_HOME`。支持回报 `codexHome` 的 App Server 若回报其他目录，Tend 不会提交 turn。
- Runner 的执行连接追加 Codex `-c` 覆盖项，关闭 `features.goals`、`features.default_mode_request_user_input` 和 `tools.experimental_request_user_input.enabled`，将 `features.send_message_to_user_async` 对 Work / Coordinator 设为 `true`、对绑定 Review 设为 `false`。覆盖项不写回专用 home 或原 launcher，也不进入执行签章。异步留言原件保留在原 turn，持久 Issue 投递与终答独立。 [消息与决策契约](agent-tools.md#调用接口)
- 专用 home 不能与个人 `~/.codex` 或其符号链接目标重叠。其下的 `sessions` 和 `archived_sessions` 必须是实际目录，不能是符号链接或其他文件。缺少时由 Codex 按需创建，启动与历史扫描使用同一布局。
- 飞书研判须与 Router 的私有目录分开，使用独立 `HOME`、空 cwd 和无原生副作用能力的研判 profile。只给相应服务账号和经授权的本机操作者访问私有 home。原件可能包含提示、飞书片段、模型输出和工具记录。
- 保留原 home 路径给后续查证，不把新的空目录当作原 home。配置换代、归档和清理前核对旧绑定与所需保留期限。飞书建议的七天业务保留不自动清除 Codex 原生会话。原生会话保留由所属 home 的本机运维负责。
- 不把 rollout 文件或其中的飞书研判上下文复制到业务库、仓库或 UI。既有飞书建议的短期证据、结构化研判结果、用户显式选定的引用和转交快照继续使用原业务契约。计量只存身份、路径绑定、模型和请求级计数。Runner 的既有按需查看接口仍从实际执行实例读原 turn，不归档 rollout 副本。 [存储边界](storage.md) · [飞书建议](plans/feishu-suggestions.md)

## 按原身份排障与计量

Server 首次从 Stop 回执取得原生终态签章时，在同一事务内为这个已开始的 Run 登记定向 Token 对账。这包括重传时给旧回执补齐签章。读取发生在 App Server 实际退出之后，所以压缩后的累计游标即使无法与实时通知匹配，也可按原 thread、turn、response ID 补证。原生子请求只从其自身 rollout 的归属和模型证据结算。断线或重启继续原作业；相同回执重放不新建作业。缺失、歧义或冲突沿既有回填状态和审计解释，不改成预测值。[收尾验证与边界](plans/runner-terminal-usage.md)

Server 运维从对应 attempt 定位 `thread` 和 `turn`。主 Router 和已退役 Discussion 的历史用量可用已登记的原路径。历史扫描先验证其原 home 布局，文件移动或归档后仍在同一个 home 查找，不改绑当前配置。飞书研判从 attempt 的 `codex_home` 在 `sessions` 或 `archived_sessions` 定位原 thread。Runner 按 Run 绑定查询。操作者可在原 home 启动**仅用于读取**的同配置 Codex App Server，初始化后调用 `thread/turns/list` 按原 thread 分页，核对原 turn 和终态。不需开新 turn、重新投递飞书或重跑模型。直接核对文件时比对 `session_meta.id` 和 `turn_context.turn_id`，不要只按时间或文件名判断。

本机只读查证可按已知 attempt ID 查询这些字段，无需读取正文。

```sql
SELECT a.source, a.thread, a.turn, a.rollout, f.codex_home, f.selected_model,
       s.suggestion_id, s.revision, s.material_revision, s.chat_rule_version
FROM token_agent_attempts a
LEFT JOIN token_feishu_attempt_launch f ON f.attempt = a.id
LEFT JOIN feishu_assessment_attempts s ON s.attempt = a.id
WHERE a.id = :attempt_id;
```

飞书登记 `thread/start` 或 `thread/resume` 回报的此次选定模型。新研判以 `feishu_assessment_attempts.attempt` 关联同一个用量 attempt，保留当时的原建议 ID、所有者、材料版本与会话规则版本。临时卡归并和业务保留到期不重写历史绑定。当前建议的接续记录保留短期材料指纹和范围元数据。重启后确认原进程停妥、原 thread 可接续，再按已登记的 native turn 或客户端 attempt ID 查找原生用户输入，并核对整个文本流的摘要，兼容实时分项与历史合并。空的失败 turn 或仅有 turn ID 不推进前沿。没有收到启动回执时，用查证的原 turn 回填该 attempt 的计量绑定。原端报告缺失、原 home 的规范路径/设备/inode 均可核对、目录可读且无对应原件时才认定丢失。同路径重建的目录不替代原 home，配置路径未改变的别名重定向也不换 thread。经有效配置显式切换到另一条实际 home 路径且原进程已停妥时，新材料从当前完整包开始。已登记的旧 attempt 保留原 home，不迁移原件或改写用量归属。发送前记录的原目录身份和完整输入摘要也跟随 attempt 保留。显式 Token 回填可在原进程停妥后从原件核对客户端 ID 和完整输入，再补绑原 turn，不启动旧模型。用量只在取得原生 response ID 后沿同一个 attempt、thread 和 turn 归集。仅当原生模型未知时，用量汇总以启动选择作回退，不将其写成逐请求的原生证据。原生回合、请求或实际响应模型优先，明确冲突保持未知，不从当前配置补猜旧记录。显式全量 `tend token-usage backfill --all` 会扫描新飞书 attempt 的原 home。旧无原件尝试报告 `ephemeral_no_history`，已登记持久 home 却找不到文件报告 `source_missing`。实时已保存的计数不因文件缺失而移除。 [系统来源用量](plans/system-agent-token-usage.md)

飞书卡的历史关联对账与请求回填是不同操作。`tend-server reconcile-feishu-usage` 检查已有计量 attempt 的原 home 和原始输入，只补 suggestion ID / revision，不修改请求证据。普通页面和启动迁移不读取原件。 [离线对账](feishu-suggestions.md#建议列表与研判用量)

## 飞书群看板的恢复

群看板开始下一轮研判前按该群上一次有 turn 发送能力的 App Server 的 PID 与启动时间核实退出。同绑定的只读研判优先恢复原 thread。原生报告缺失，或明确指出具体空原件时，再在原 home 的 sessions 与 archived_sessions 核对。确认缺失或唯一空原件后，同群 Task 继续处理已受理的触发版本，并从看板及可读原文恢复背景。暂时断连、原件冲突、非空原件与恢复错误不一致时保留绑定。首轮发帧、等待回执、绑定 turn 和执行分别留存故障阶段。能识别的 RPC、流、I/O 和数据库失败记录对应类别或错误码。

首次失败仍按群退避重试原批次。连续两次在已取得研判 session 后失败的批次立即按原序逐条重试。单独尝试仍失败的输入延后五分钟。同群其他已到期的输入可以继续。原序号、消息版本、Run 错误和看板提交回执保留。群级会话恢复失败继续核对原绑定，重启由持久队列接续。

## 已结案后的跨 Task 续接

同一 Issue 的 Owner 追问使用已有 Task 分配契约。Server 在新分配上附最近的原生终态候选，限定同 Issue、同具名 Owner 和同 Host，同一 thread 只考虑最新前沿。Runner 优先选择最近相容的候选，沿同机交接规则核对本次实际 workspace、专用 Codex home、具名配置签章，以及 App Server 的空闲状态和精确终态 turn。原 Run、turn、回执与原件保持归属。后继生成新 Run 和 turn，不复制 rollout、不回到个人默认 home。

原生终态签章随 Stop 回执同步。旧回执可使用已核验的同机交接证明或同 Runner 的原 Run 签章。兼容签章或原件缺失时新开 session，携带最新已接受 Issue 报告的摘要、报告 ID 及选定附件 ID。暂时错误或活跃状态不证明可以另起会话。 [跨 Task 追问](task-lifecycle.md#已结案-issue-的追问)
