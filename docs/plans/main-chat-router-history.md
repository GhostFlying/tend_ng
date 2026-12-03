# 主 Chat Router 跨会话读取历史

1. 在 Router 动态工具中增加受当前原生 attempt、thread、turn 和原输入消息序号约束的只读入口。按倒序翻页或按关键词定位消息，按消息 ID 取完整正文、来源、回复、附件及转交出处。查询从主 Chat 的持久消息取数。
2. 新主 Chat thread 只带当轮输入、引用、附件和既有业务/重试事实。静态指引要求先定位历史，再读原文解释当前意图。使用实际注册的工具和静态指引计算稳定兼容标识，沿用数据库的 model 比较。先查证在途 attempt，之后才为需要启动的回合选择 thread。
3. 用临时 Server、SQLite 和 App Server fixture 经真实收件及工具回调验证升级、跨渠道追问、长文、可见范围、去重和下一轮复用。运行受影响的 Discussion 和回执回归，独立复审候选，通过 PR 检查后 rebase 合入并核对远端主干。

## 已批准的配置接续方案

主 Router 从实际 App Server 读取已生效的模型、effort、provider 和会话配置。以即将发送的 thread 参数、会话存储及 harness 身份作为兼容清单。Tend 管理的工具和静态指引随 Server 编译，工具按名称稳定排序。进程加载时冻结配置，显式 reload 先验证候选再交换。每个已开始的回合持有自己的配置和进程，在下一次取输入时切换。验证额外覆盖失败 reload、仅 effort 或 provider 改变、等效重启及在途回执。

主 Router 实际注入的 Tend 工具、角色指引和处理函数编译在同一 Server 中；当前 Router 没有独立的 Tend 插件或 skill 文件注册表。工具的观察行为改变时，须同步修改它给 Agent 的描述或 schema。变更本轮分类目录和仓库说明继续沿用现有每轮输入和工具查询。原生模型及配置通过当前 App Server 解析，基于文件的固定指引在创建快照时读取正文。

原生进程退出时，Server 保留独立于进程句柄的有效快照。恢复优先关联原生存储，后端身份不同且无法找到原终态时，原输入保持待查。普通主 Chat 重试相同派单可查回原操作；有旧派单的输入若还有明确独立的剩余工作，Router 须在 `remaining_after` 引用已对账的操作 ID。测试还以相同工具名更换描述，在同一 home 切换存储，检查原 attempt、输入和派单数。

真实 Codex 验证在加载成功后、第一次启动 thread 前替换 provider 地址和原生 Agent 权限。隔离 provider 检查请求目的地与模型收到的工具，原生 rollout 检查传输查询字符串没有写入会话历史。配置回归另验证只轮换凭据时复用、变更 provider API 版本时换会话。

复审补充验证原生 thread 本身的加载时点。在接受配置时完成普通 Router 的原生 thread 准备，保持已解析的 native session；查询/对账沿用原存储身份。候选失败时继续用上一次已加载的 thread。回归从原生默认权限出发，分别验证未 reload 的合法文件替换、失败 reload 后第一次请求、provider 路由头及凭据轮换。普通与受限后台回合独立保存原生 thread 指针并覆盖 A → B → A。

凭据轮换的原生 writer 交接先在新进程中准备可执行的空 thread，再在输入边界停妥旧进程并续接持久 thread。失败的后续 reload 不得破坏已准备的候选。验证空闲及在途轮换后的实际路由、thread 身份与回执；自定义请求头显式区分凭据，其他请求头按有效值参与兼容判断。

Linux 上续接需等待旧 writer 的配置时，通过 Bubblewrap 的私有挂载视图把原生 config/read 报告的文件层固定在原路径，保留原 CODEX_HOME、cwd 与持久存储。只在支持该机制的环境使用它。无此能力的 harness 若明确不能按原 ID 续接，可使用已加载的替代 thread；两条路径均在任何新回合及派单前完成选择。
