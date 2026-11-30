# Issue 顶部导航显示当前标题与编号

## 目标和边界

- Issue 详情页顶部当前位置由「返回看板 / Issue #N」改为「返回看板 / #N 当前标题」。
- 标题和编号来自 `IssueDetail` 已读取的 Issue 概览。父级只接收这次读取的结果用于导航，不为标题另发请求。
- 桌面和手机始终显示编号。标题保持单行，空间不足时省略，同时保留可读取的完整标题。
- 保留返回看板、当前 Issue 的规范直达链接，以及 `/issues/<编号或 ID>`、`/overview` 和消息锚点等既有深链。
- 切换 Issue 后立即以新路由编号作为回退，再随新 Issue 概览更新标题；概览轮询读到改名后，导航同步更新。
- 不改 Issue 数据、查询、业务状态或具名 Agent 悬停卡；#188 只作为文案示例，不操作其业务任务。

## 实现

1. `IssueDetail` 在概览读取成功后，把本次已加载的 `id`、`short_number` 和 `title` 交给父级。父级状态带当前路由键，路由切换时拒绝显示旧 Issue 的标题。
2. 顶部导航保留「返回看板」，当前 Issue 显示为指向规范 Issue 路径的链接。编号不参与省略，标题文字使用单行省略；链接保留完整标题文本和 `title` 提示。
3. 调整顶栏和面包屑的收缩规则，使桌面、390px 手机及更窄视口不会挤出操作区或造成横向滚动。

## 验证

- Web lint、typecheck、unit test 和 build。
- 用真实 Server、CLI 和 Chromium 在 1440×1000、390×844 及 320×800 视口验证：
  - 首次进入时导航使用同一个概览响应显示当前编号和标题，不增加概览请求；
  - 长标题在导航中省略、编号完整，完整标题仍可读取；
  - 在 Issue 间切换后标题与编号属于新 Issue；
  - 页面打开期间通过真实 CLI 改名，轮询更新后导航与正文标题一致；
  - 返回看板、当前 Issue 规范链接、`/overview` 和消息锚点深链保持可用；
  - 原通知、断开连接操作和既有 Issue 页面行为不回归。
- 保存桌面、手机和长标题的实际渲染截图，随交付提交。

```sh
python3 tests/e2e/issue_navigation.py \
  target/debug/tend-server target/debug/tend --web \
  --screenshots docs/plans/images
```

## 实际渲染

- [桌面：当前标题与编号](images/issue-navigation-1440.png)
- [手机：当前标题与编号](images/issue-navigation-390.png)
- [桌面：长标题省略，编号保留](images/issue-navigation-long-1440.png)
- [手机：长标题省略，编号保留](images/issue-navigation-long-390.png)
