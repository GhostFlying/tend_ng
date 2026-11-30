# Issue 详情待决卡片的轮询渲染稳定性

## 目标

修复 Issue 详情页每 5 秒轮询后重复显示「待你决定」卡片的问题，保证同一决定在轮询中保持同一组件身份，真实存在的多个独立决定仍分别显示，已答复的决定随下一次读取移除。

生产 Issue #188 只作为只读复现样例。本次不回答其中的 Attention，也不修改该 Issue 的业务数据或配置。

## 根因边界

`IssueSummary` 的两个兄弟节点 `IssueAttention` 与 `IssueTokenUsage` 都以 `data.id` 作为 React key。每次轮询都会用新的 overview 对象重渲染同一棵兄弟列表，重复 key 使 React 无法稳定区分两个组件身份，旧节点可能在协调后残留，表现为重复的 `#issue-decisions` 和重复答复表单。该写法由新增 Token 用量区块时引入，和 Attention 数据本身无关；API 只返回一个 Attention 时也会发生。

## 实施

1. 为两个兄弟区块使用稳定且互不相同的 key，例如保留 Issue 身份并加上区块语义前缀。
2. 复查 `IssueAttention` 内部列表的 key：决定行使用原消息 ID，答复表单使用 issue 与 attention ID，确保多个独立决定各自稳定。
3. 在真实 Server、Runner 和固定 App Server fixture 上增加浏览器回归：连续经历多次 5 秒轮询后，同一决定仍只有一张卡片和一份表单。
4. 同一次回归覆盖：两个独立决定均显示、回答其中一个后对应卡片变为已记录或移除且另一个仍在、已输入的未提交答复在轮询后保留。

## 非目标

- 不改变 Attention 的 API、持久化、答复语义或轮询周期。
- 不重建页面布局，也不调整 Token 用量自身的加载逻辑。
- 不修复与本问题无关的现有测试或历史数据。

## 验证

- `pnpm --dir web typecheck`、`pnpm --dir web lint`、`pnpm --dir web test`。
- `pnpm --dir web build` 后运行 `python3 -B tests/e2e/issue_attention.py <server> <cli> <runner> --web`，用隔离的真实 Web 与 fixture 验证轮询稳定性和两个独立决定。
- 从最终实际页面保存[桌面渲染图](images/issue-attention-polled.png)，作为交付附件。
