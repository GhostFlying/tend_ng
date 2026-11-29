# #175 派发统计独立标签页

## 目标与边界

在原 #175 Issue 上，把常驻的「实施档位选用」移到与 Agents、Categories 并列的「派发统计」。默认进入 Agents，可直接查看搜索和名单。沿用现有标签样式和 URL 查询参数导航，支持方向键循环切换及 Home / End。现有 Categories 链接及具名 Agent 的 Router、Runner 和来源分配深链保持不变。

只在选中派发统计时挂载统计内容。切走即卸载并取消在途读取。近 7 天仍是默认范围，也可切换到全部。范围切换、分列计数和占比、明细分页、Issue 链接及浏览器返回沿用原实现。不改 Server、CLI、派发事实、统计窗口或权限。

## 验证与交付

- 在仓库 devcontainer 环境运行 Web 类型、lint、格式、单测和构建。用现有隔离 Server fixture 与真实 Chromium 验证默认 Agents 显示搜索及名单、Categories 不触发统计请求、键盘可选择三个标签、切走可取消在途统计请求、统计两种时间范围及两列下钻正常。
- 回归具名 Agent 深链。使用 1440 px 桌面与 390 px 手机视口截图，另作 320 px 无横向溢出断言。截图使用固定 fixture，不展示生产 Issue 标题。
- 按仓库约定直接推送 origin/main，回读完整 SHA，观察该候选 Main CI 及常规自动部署，验证生产入口。
