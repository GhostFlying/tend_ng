# 运行时类别选档提示

## 目标与边界

- 主 Chat Router 首派和上方 Issue Owner 的新子委派，都结合原始委托与该次输入或 Run 固化的可选类别 ID 和 description 选择 category。
- 公共选档指引只说明使用本次决策上下文，不假定部署存在任何固定档位或三档组合。内置默认类别把各自适用范围写在自己的默认 description 中，部署自定义、停用和替换以运行时目录为准。
- 保留顶层与委派 Work 角色范围、独立审阅入口、目录格式、调度、模型、slots、已有 Task 类别和派发统计。不新增配置格式或规则引擎。
- 每个 Router 输入与 Owner Run 继续保存当时的可选类别快照。后续目录热更新只影响新的决策，旧输入与旧 Run 的重读和复现保持原内容。

## 实施

1. 将公共选档常量改为通用指引，明确从原始委托和本次提供的 ID/description 选择，不提示 economy、regular 或 complex 一定存在。
2. 把默认实施类别的适用范围移入默认 description；Router 和 Owner 分别注入当前范围的 choices 快照和同一通用指引。派发、委派与候选工具 schema 都只把选择来源指向本次快照，候选查询只用于实时可用性。
3. 更新选档契约说明，并用固定 App Server 输入核对实际构造出的 Router 首派与 Owner 委派内容及 `dynamicTools`，而不只检查目录展示。

## 验证

- 使用自定义类别和停用类别的隔离目录，检查 Router 首次派发输入和 Owner 子委派输入中的实际 choices、description、`dynamicTools` 与开发者指引，确认停用项不在列表、角色范围不变、指引和工具契约都不再指向实时目录或部署专属三档假设。
- 用停用内置 `investigation` 的自定义调查类别运行报告评阅 fixture，确认首份结论发布前对原 Chat relay 的显式答复仍按持久回复事实回到原 Chat。
- 在后继目录变化后重读原 Router 输入及原 Owner Run 的快照，核对 description 与顺序保持原值；新的决策读取新目录。
- 模拟旧 Owner 已持久化 active resume guard、但工具契约已随升级变化：仍 active 时继续保留 guard；按原 Run 保存的 workspace、Codex home 与 launcher 核对来源后，只有原 App Server 明确为 idle，或原 home 的 rollout 索引可靠佐证缺失时才清除 guard，并在原 Task、workspace 与 home 中开启兼容新 thread。原 home 缺失或被替换、RPC 缺失但 rollout 仍可见或索引不可读时继续保留；探测或缺失扫描期间原 home 被移走时，也在释放前复核目录身份并继续保留。CI 覆盖来源不可证/可见 rollout 与探测窗口换目录两种关键回归，active 复用和 idle 换 thread 作为本地定向验证。
- 验证默认类别与自定义类别路径均可用，运行受影响 Rust 定向测试和仓库格式检查，再按现有 PR、CI 与 rebase merge 门禁合入。
