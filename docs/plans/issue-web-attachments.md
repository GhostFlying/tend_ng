# Issue Web 讨论附件

## 目标与边界

主 Chat 已由共享 Composer 调用 `PUT /api/v1/chats/main/uploads/{key}` 上传，按稳定 key 和 SHA-256 保存 Server 原件。消息提交沿原 operation ID 重试，时间线用 Artifact 元信息读取同源原件。这不是资源引用或客户端注入。本次扩展该契约到 Issue Web，保留主 Chat API、外部渠道、Router、原件交付与报告语义。

- Issue 的选择、粘贴、拖放共享一个待发列表，显示文件名、大小及栅格图缩略图。回复子 Issue 时上传归当前浏览 Issue，留言按原引用归属发给子 Issue 的 Owner。附件引用保留在原 Issue 消息和 Runner 输入中，Owner 可按收到的原留言读原件。不扩展原生图片传参或飞书、Telegram 附件出站。
- 复用同一上传 worker、不可变原件、消息操作 ID、浏览器会话鉴权及预览组件。Issue 原件有独立的命名空间、浏览 Issue 归属、类型与暂存寿命，不能作为主 Chat 文件或跨讨论挪用。新关联和原消息/Owner 收件同事务；既有普通留言、Steer/Queue、Attention 与投递来源不变。
- 信任边界是已鉴权的单用户，文件内容仍可能来自外部。限制覆盖三个 Web 入口和共享 API，防止误投大文件耗尽空间、响应丢失重复上传与收件、活动文档同源执行。扩展名白名单、常见图片和 PDF 签名校验、安全文件名和固定路径；下载始终 attachment 且 nosniff。Markdown 保持跳过原始 HTML。
- 每条最多 8 件、每件 16 MiB、合计 32 MiB；部署 Issue 附件独立 2 GiB / 4096 件硬上限，包含已发和草稿。未发原件 24 小时过期，定期清理，启动恢复中断留下的孤立文件。保留所有已发引用，主 Chat 和报告不参与回收。

## 验证

- Server 测试覆盖稳定上传重试、部分请求、类型/大小/路径、总量与数量、原件回收、父子回复、重复收件及实际输入与各时间线页的引用。
- Playwright 在隔离 Server 上走选择、图片粘贴、拖放、逐件移除、下载/预览和丢上传/消息响应；断言重试沿原身份。用无副作用的 HTML 标记验证 Markdown 不渲染活动 HTML。另跑既有主 Chat 浏览器回归和 Web 检查。
- 记录本地复跑、部署/存储约定、页面截图、实际候选的独立审阅、PR CI 和远端主干 SHA。不部署生产。

## 本地验收

以仓库 devcontainer 构建 Server 和 Web。Playwright 用回环地址、独立数据库及临时浏览器会话，浏览器验收需预先安装 Chromium 和系统依赖。

```sh
cargo build --locked
cargo test --locked -p tend-server chat_uploads
pnpm --dir web install --frozen-lockfile
pnpm --dir web test
pnpm --dir web build
python3 -B tests/e2e/issue_web_attachments.py target/debug/tend-server
python3 -B tests/e2e/issue_chat.py target/debug/tend-server target/debug/tend target/debug/tend-runner --attachments
python3 -B tests/e2e/issue_web_attachments.py target/debug/tend-server --web
python3 -B tests/e2e/main_chat_uploads.py target/debug/tend-server
```

手动验证使用本地已开工的测试 Issue。点「添加图片或文件」一次选择两件；粘贴一张系统截图；把另一个文件拖入输入框。确认图片缩略图、文件名和大小都可见，移除一件后发送。确认时间线显示原来的附件顺序，图片可点开，文档下载的内容和文件名与原件相同。再试仅发附件、引用子 Issue 留言，核对原附件随该留言归属保存。尝试选 HTML、SVG 或超过 16 MiB 的文件，输入内容应保留。

验证失败重试时可在本地浏览器的网络面板暂时拦截 `/api/v1/issues/*/messages` 的 POST。等上传成功、消息显示待重试后解除拦截并再按发送，核对没有新 PUT，POST 使用同一个 `operation_id`，时间线只有一条。上述 Chromium fixture 另在服务端真实提交后分别丢弃 PUT 和 POST 的响应，确认再次发送只查询已保存的上传回执，且重载后复用原留言回执。

## 独立复审后的增量

- 保留原收件和附件引用。给 Owner 的工具目录补 `tend_read_issue_attachment`。Runner 凭当前 assignment 中已投递的原留言及其中准确的文件 ID 向既有鉴权端点取原件。Queue 和活跃回合 Steer 共用此检查，既不是通用文件下载器，也不改变报告或其他会话的读取权限。原字节放入当前 Run 私有只读目录，停妥后清理。不可达或不完整时返回可重试失败，不把路径、半文件或部署 token 当成功交付。不自动注入模型图片。
- 常见办公、表格、演示和 OpenDocument 文件纳入类型白名单，只下载，不预览。保留已有不支持 SVG/HTML 的行为、图片/归档签名校验及容量限制。
- 以真实 Server、Runner 配合 App Server fixture，从父 Issue 引用子 Issue 留言。登录同源 Cookie 上传，验证子 Owner 用工具读取同一字节且没有 token，无关留言或文件 ID 不放行；核对 Run 停妥后副本消失。用真实小型 DOCX 验证上传及下载头，再跑原浏览器和 API 回归。

## 跨机原件下载时限

第二轮复审用持续推进的 1 MiB/s 链路复现 12 MiB 文件在 8 秒失败。ureq 的全请求时限会覆盖套接字的空闲时限。本轮将连接与读写空闲时限交给套接字，另在有界字节复制过程检查传输总预算。已鉴权接收、原消息与附件匹配、原字节长度和清理不变。真实回环传输验证持续 >8 秒仍能完成、停止推进触发空闲超时、持续低速可触发总预算，失败不发布部分文件。
