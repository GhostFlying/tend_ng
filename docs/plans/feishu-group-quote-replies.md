# 飞书工作群保留主线引用回复

## 目标与边界

普通工作群（专用群、手动绑定群及外部 @Bot 群）用飞书原生引用回复，在群主线显示对主线消息的答复，不额外创建折叠话题。只在原消息已有飞书 `thread_id`，或绑定属于 Codebase MR 评审群时，以话题形式回复。沿用现有消息引用、路由和去重，不更改 CLI、配置、权限或部署步骤。

## 实现

- Owner、Web 和 CLI 显式引用当前普通工作群的 Issue 留言时，出站沿用其飞书原消息 ID。换绑后的普通留言仍同步到新群，但不携带旧群引用。用现有回复接口显式传 `reply_in_thread`。缺少话题定位时有界查原消息，不把出站排序用的根消息 ID 当成飞书话题 ID。
- 首次发送进展前持久保存请求位置，成功后另存飞书确认的位置。SQLite 向前迁移保留旧行未知的位置和原发送身份，不从可变化的父消息推算。当主线父消息后来被开启为话题时，现有 inbox 无法重建旧进展曾显示的位置。遗漏这项事实会导致终答覆盖错位置，或查不到原进展，使它一直显示正在处理。
- 回执不明时按原请求位置优先查找标记，并在主线与原消息所属的已知话题都对账后才判定不存在；旧版本缺位置的已确认进展可按原消息 ID 核实，未确认的不盲目补发。历史同步继续按应用身份和原消息 ID 去除回声。
- 对账直接查同一绑定已核实的原消息话题，只有 inbox 没有话题 ID 才读单条原消息。读取位置或找旧回执期间若绑定已停止，停止后不发起新的回复或进展编辑，未发出的队列项保持待投。
- 未记录尝试位置的旧版引用回复优先查 inbox 已核实的话题，因为旧版引用总是按话题发送。每个历史容器和必要的单条读取分用剩余时间，快速恢复的发送重试和身份读取也不占用历史查找的时间。读取超时仍算证据不完整，不算消息不存在。
- 主线终答未指定引用时可复用主线进展；指定引用时要求完全相同的飞书消息 ID，共享 `root_id` 不等价。话题内必须是同一个 `omt_`。比较使用进展实际位置，不使用父消息的最新位置。
- 正式报告仅在绑定、Run、正文和出站引用都相容时替代复述留言；保留引用原消息的独立留言和原有不带引用的正式报告。

飞书在普通聊天群里用 `reply_in_thread: true` 创建或加入话题，群历史列表会返回主线消息和话题根消息，但不会返回话题内的回复。[官方 SDK 的回复参数](https://pkg.go.dev/github.com/larksuite/oapi-sdk-go/v3/service/im/v1#ReplyMessageReqBodyBuilder.ReplyInThread) · [话题介绍](https://open.larksuite.com/document/uAjLw4CM/ukTMukTMukTM/reference/im-v1/message/thread-introduction) · [群历史接口](https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/reference/im-v1/message/list)

## 验证

- 单测覆盖主线的精确引用匹配、不同话题的进展结算、报告复述的引用检查，以及旧进展行幂等向前迁移。
- 用隔离的 Feishu fixture 验证专用群、手动群、外部 @Bot 群、已有话题和 Codebase MR 评审群。检查实际回复端点和话题标志、主线与话题的回执恢复、进展到终答复用同一消息，以及历史回读无回声。
- 验证旧版未确认的进展在单条消息不可读、主线历史超时的情况下，仍从 inbox 已知的话题恢复，并验证主线先读超时后仍可继续查找话题。模拟读消息位置时停止同步，确认读操作返回后没有再向原群发送，原出站仍待投。
- 运行 Rust 格式、workspace 测试和 release 构建，并用该构建执行 `issue_feishu_groups`、`codebase_review_groups`、`feishu_group_discussion`、`feishu_group_cutover`、`feishu_realtime_groups`、`telegram_issue_topics` 以及 Feishu Queue、正式报告、报告去重用例。

## 与默认长连接的合并顺序

保留长连接的私聊引用迁移 113，随后执行群进展位置迁移 114。长连接收件用扁平事件的 `reply_to` 和 `thread_id`，webhook 与历史对账继续使用各自的原生字段，三者共用同一出站位置规则。用 `feishu_long_connection` 验证主线进展的原位替换、普通引用与已有话题的发送标志，并复跑 realtime webhook 和普通群历史收件测试。
