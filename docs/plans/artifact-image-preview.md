# Chat 与 Issue 的图片原件预览

## 目标与参考

主 Chat、独立讨论和 Issue 页在已有附件位置直接显示 Tend 图片原件的缩略图，覆盖 Chat 消息、回传报告、Issue 报告附件、其他工作交付和 Issue 对话中的报告消息。点击缩略图或通过键盘打开页内预览；关闭后回到原消息与原阅读位置。下载仍读取同一份原图。

本次沿用 #183 的同一张设计 PNG 作为视觉参考和隔离 fixture，不重新出图。设计仅参考布局，不视为对每个视觉细节的逐项批准。

![设计参考](designs/artifact-image-preview/chat-png-preview-design.png)

## 边界

- 只读取现有已鉴权 `/api/v1/artifacts/{id}` 原件，不增加上传、远程图片抓取、缩略图服务或新的业务数据。
- 进入视口附近后才读取原件 Blob；长历史中已挂载但离屏的图片不随页面打开或深链定位一起全量下载。
- 仅对白名单栅格格式（PNG、JPEG、GIF、WebP、AVIF）且文件头和登记长度一致的原件生成预览对象 URL。SVG、HTML、Markdown 和其他附件保持原有下载行为。
- Markdown 图片仍不加载外部 URL。只有可映射到当前消息或报告已登记附件、并精确指向正式 Tend 原件地址的引用，才使用同一缩略图与页内预览。
- 不可用原件、损坏图片和下载失败时保留清楚的同步或错误提示，不阻断同一条消息的其他内容。

## 实现

- 增加共享图片组件，负责按正式鉴权读取原件、校验图片格式、维护可撤销对象 URL、显示默认缩略图和页内放大对话框。
- 同一图片原件在正文引用和附件卡之间共享一次读取。图片解码失败时收起坏图按钮，显示错误并保留下载入口。
- Issue 原生报告消息按准确的 `native_reply.source_id` 从 `report_artifacts` 投影附件；不借用整个 Issue 树的附件集合。
- Markdown 图片外层还有普通链接时，把预览与外层跳转拆成独立控件，点击缩略图只打开页内预览，不改写原消息或导航。
- 对话框使用原生模态语义，支持点击关闭、Escape 关闭、键盘打开和焦点返回。桌面与手机都在当前页面内展示，不改变原消息锚点或滚动位置。
- Chat 将图片附件收进缩略图卡片并保留下载；非图片附件沿用现有按钮。Issue 报告、工作交付和建议附件复用同一图片组件，Markdown 正文通过已登记附件映射接入同一规则。
- 独立讨论继续复用 Chat 组件，因此只要消息已有图片附件或可核实引用，就得到同一预览。

## 验证

- 用独立 SQLite、真实 Server 和生产 Web 构建打开同一 fixture。分别验证主 Chat、独立讨论和 Issue 页默认缩略图已加载，点击和键盘打开页内预览，Escape 或关闭按钮回到同一消息和滚动位置，下载字节与原图一致。
- 在目标报告前挂载 30 个历史图片附件。直接打开报告深链，核对目标图片自动显示，首屏只读取可视或临近图片；桌面和手机均未读取任何历史图片原件，远端 20 个离屏历史图片均未请求。折叠的工作交付也未读取原有图片。
- 打开 Markdown 内联预览后跨过 Chat 轮询和 Issue 概览轮询，核对预览保持打开、不重复读取且手动关闭后仍回到原缩略图。Issue 原生报告消息显示其准确绑定的报告附件。
- 验证规范地址边界：同源绝对或根相对原件地址必须使用同一条区分大小写的固定路径，查询参数、点段和路径段大小写变体不提升为图片；独立工作 Markdown 不能借用另一报告的附件。
- 给内联缩略图套普通 Issue 链接，核对点击或点按后仍停留原 Chat、页内预览正常打开，外层链接另列为独立入口。
- 用只有 PNG 文件头且长度一致的损坏原件验证解码失败分支：不显示可点击坏图，显示可下载原件的错误提示，下载字节保持原样。
- 在同一 Issue 验证报告附件、其他工作交付、正文中的正式原件引用，以及非图片附件和外部 Markdown 图片的原有拒绝行为。
- 在 1440×1000 与 390×844 实际渲染并保存截图，检查页面无横向溢出、控制台无异常，来源和下载入口保持可用。
- 运行 Web 的定向单元测试、类型检查、lint、格式检查和生产构建；运行受影响的隔离端到端 fixture。完成后按仓库约定推送 `origin/main`，回读完整远端 SHA，不部署。

## 实际渲染

![桌面主 Chat 的图片缩略图与正文原件引用](images/artifact-preview-chat-1440.png)

![桌面页内放大](images/artifact-preview-lightbox-1440.png)

![桌面 Issue 报告与交付原图](images/artifact-preview-issue-1440.png)

![手机主 Chat 的图片缩略图与正文原件引用](images/artifact-preview-chat-390.png)

![手机页内放大](images/artifact-preview-lightbox-390.png)

![手机 Issue 报告与交付原图](images/artifact-preview-issue-390.png)

## 本地验证

```sh
pnpm --dir web typecheck
pnpm --dir web lint
pnpm --dir web test
pnpm --dir web format:check
pnpm --dir web build
TEND_SCREENSHOTS="$PWD/docs/plans/images" \
  python3 -B tests/e2e/artifact_preview.py target/release/tend-server --web "$PWD/web/dist"
```

隔离 fixture 使用同一张设计 PNG，分别打开主 Chat、Issue 和独立讨论。桌面与手机均核对默认缩略图加载、点击和键盘打开、Escape 与关闭按钮、焦点及滚动位置恢复、原图与普通文本下载、正式原件引用，以及外部和未登记引用不加载。Web 单测 47 项通过，类型检查、lint、格式检查和生产构建通过。Rust 定向 `native_replies` 测试 4 项通过；完整 workspace 测试除一个既有 runner 轮转断言在并行运行时失败、单独复跑通过外，其余通过。
