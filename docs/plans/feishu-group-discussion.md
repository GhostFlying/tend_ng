# 飞书群 Discussion 与交办

专属群 Bot 接收开放平台 HTTPS 回调。部署者配置同一应用的 app_id、Bot open_id、本人 open_id 和 Verification Token，订阅明文 v2 事件。在真实群只由用户手动邀请 Bot。通过 bytedcli lark event schema 核实 im.chat.member.bot.added_v1、im.message.receive_v1 及事件的发送者、提及和引用字段。通过两种 im 历史命令的帮助核实分页能力。本功能只需订阅消息事件，接收群 @ 需 im:message.group_at_msg:readonly。飞书另有 im:chat.members:bot_access 入群通知权限。获取群历史需额外开通 im:message.group_msg。历史查询以 Bot 凭据执行，chat 页读取话题根，thread 页读取回复，入群前可见性由飞书决定。[历史接口](https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/reference/im-v1/message/list) · [消息事件](https://open.feishu.cn/document/server-docs/im-v1/message/events/receive)

1. 在独立回调入口验证应用和 Token，按群保存 Discussion 和已接收的本人结构化提及。只在原消息所在话题答复。已有 Issue 群继续走现有群管道。
2. 为群 Discussion 配置独立的受限工具集合。仅当前本人输入可触发交办，历史只供参考。分页请求固定 Bot、群和可核验归属的话题。
3. 在普通 Issue 派发事务中绑定来源群，记录原消息、排队告知，并将交接期间已到达的待处理输入交给 Owner。持久去重和串行回复覆盖响应丢失及重启。
4. 在隔离环境以合成 Bot、群、事件和接收端验证普通回复、交办、重放、并发、第三方及权限边界。提交候选后独立审阅，按仓库 PR 门禁 rebase merge 至 main。

飞书回调在事件已落库后应答。Discussion 回复按原消息引用发送，每个分段使用持久 UUID。发送结果未知时，Server 只在提供方的一小时去重窗口内重试。超窗保留未确认记录，后续提及可继续处理。工作群继续沿用专属 profile 的既有导航、Owner 留言、报告和 Attention 投递规则。[事件验证](https://open.feishu.cn/document/server-docs/event-subscription-guide/event-subscription-configure-/encrypt-key-encryption-configuration-case) · [回复接口](https://open.feishu.cn/document/server-docs/im-v1/message/reply)

入群及普通聊天直接确认回调，首次本人结构化提及才建立内部请求状态。Web Discussion 列表保持独立。交办建议由隔离、无工具的新轮次核对当前已验证原话及拟交办范围，原文不明确时在原话题追问。给接手的 Owner 提供按其当前 assignment 限定的分页工具，读取原讨论及 Bot 应请求已查阅的原件。旧回复逐条退避。交接公告从首次尝试前开始计时，3500 秒后停止重发，群状态的 handoff_notice 记录原目标、首次尝试及 unknown，可用原话题核对投递结果。隔离测试覆盖入群零业务写入、歧义提及误调工具、单条不可投递、Owner 读取第二页原件及超窗重启。

Owner 读取原件时，对 history 和 discussion 共用条数与字节分页。单条超出页预算时返回可按游标续读、无损拼接的 UTF-8 JSON 片段。交办核验只补充当前本人请求确实按需读到的相关原件，通过飞书引用关系或提案引用的消息 ID 选择，并保留发件人、群和容器来源。验证宽页、超大单条、末页、引用范围吻合和扩大范围两条分支。

合入新增的 Runner 启动失败投递后，按群交办的原始消息识别其来源，保留 Issue 的 Run 失败记录，避免将原群委托送入个人主 Chat。验证直接失败及旧回执重放补齐失败证据时的投递范围，并复核主 Chat 发起的 Issue 仍能收到原有通知。

独立交办核验仍使用无工具的新 thread。按 Discussion 来源在发起核验 turn 前登记原生尝试，确认 turn 后绑定，复用现有请求级计量和显式回填。核对正常交办、被拒提案、响应缺用量及无请求证据，重复回调沿用原决定。群原话和提案不写入用量表。

绑定核验回合时，先以 IMMEDIATE 事务取得写锁，再读取尝试并登记实际 turn。沿用现有 SQLite 等待时限。在隔离群交办中让独立连接持有短写锁，再释放同一核验的原生启动回执；核对锁释放后原 turn、响应、决定及唯一 Issue。
