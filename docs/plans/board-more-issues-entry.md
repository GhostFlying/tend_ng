# 看板列分页入口

## 目标和边界

- 只调整看板每列底部的分页入口，复用现有独立分页、加载态和失败重试逻辑。
- 入口整行可点，默认显示居中的「显示更多 Issue」和小向下箭头；桌面悬停显示淡灰底，键盘焦点沿用清晰的焦点环。
- 手机点击区至少 44 CSS px，按下时显示淡灰底，松开恢复；加载中在同一行显示「正在加载…」，行高不变并继续防止重复请求。
- 没有下一页时收起入口。搜索结果的既有分页入口、卡片、列结构和业务状态不改。

## 实施

- 列内分页使用独立的列入口样式，搜索分页保留原来的文字入口。
- 加载中保持按钮高度和位置，禁用点击；已有 `useFeed` 的 pending 判断和 request 取消逻辑不变。
- 悬停样式仅在支持悬停的设备生效，避免触屏点击后残留高亮；按下状态由 `:active` 控制。

## 验证

- 用现有真实 Server 和看板 fixture 跑桌面 1440×1000、移动 390×844 的入口状态、分页、加载防重复、耗尽收起、失败重试和搜索分页回归。
- 截取桌面默认、悬停、键盘焦点、加载中，以及移动默认、按下状态的实际渲染图。
- 定向检查后按仓库约定直推 `origin/main`，复核完整的远端 main SHA。

| 浏览器验收场景 | 桌面 1440 × 1000 | 手机 390 × 844 |
| --- | --- | --- |
| 默认状态 | [渲染图](images/board-more-desktop-1440.png) | [渲染图](images/board-more-mobile-390.png) |
| 悬停 / 触摸按下 | [渲染图](images/board-more-desktop-hover-1440.png) | [渲染图](images/board-more-mobile-pressed-390.png) |
| 键盘焦点 | [渲染图](images/board-more-desktop-focus-1440.png) | — |
| 加载中 | [渲染图](images/board-more-desktop-loading-1440.png) | [渲染图](images/board-more-mobile-loading-390.png) |
