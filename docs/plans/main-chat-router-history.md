# 主 Chat Router 跨会话读取历史

1. 在 Router 动态工具中增加受当前原生 attempt、thread、turn 和原输入消息序号约束的只读入口。按倒序翻页或按关键词定位消息，按消息 ID 取完整正文、来源、回复、附件及转交出处。查询从主 Chat 的持久消息取数。
2. 新主 Chat thread 只带当轮输入、引用、附件和既有业务/重试事实。静态指引要求先定位历史，再读原文解释当前意图。使用实际注册的工具和静态指引计算稳定兼容标识，沿用数据库的 model 比较。先查证在途 attempt，之后才为需要启动的回合选择 thread。
3. 用临时 Server、SQLite 和 App Server fixture 经真实收件及工具回调验证升级、跨渠道追问、长文、可见范围、去重和下一轮复用。运行受影响的 Discussion 和回执回归，独立复审候选，通过 PR 检查后 rebase 合入并核对远端主干。

## 已批准的配置接续方案

主 Router 从实际 App Server 读取已生效的模型、effort、provider 和会话配置。以即将发送的 thread 参数、会话存储及 harness 身份作为兼容清单。Tend 管理的工具和静态指引随 Server 编译，工具按名称稳定排序。进程加载时冻结配置，显式 reload 先验证候选再交换。每个已开始的回合持有自己的配置和进程，在下一次取输入时切换。验证额外覆盖失败 reload、仅 effort 或 provider 改变、等效重启及在途回执。

主 Router 实际注入的 Tend 工具、角色指引和处理函数编译在同一 Server 中；当前 Router 没有独立的 Tend 插件或 skill 文件注册表。工具的观察行为改变时，须同步修改它给 Agent 的描述或 schema。变更本轮分类目录和仓库说明继续沿用现有每轮输入和工具查询。原生模型及配置通过当前 App Server 解析，基于文件的固定指引在创建快照时读取正文。
