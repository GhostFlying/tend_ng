# 主 Router 选择具名 App Server（#321）

Server 增加本机 JSON 配置入口。主 Router 的 `router.app_server` 在本机 `app_servers` 中解析，与 Runner 共用定义、默认 stdio 参数及相对路径规则。Server 只接受具名入口。同步迁移调用方和发布模板，Runner 保留原命令。

候选沿 #284 的原生配置读取、thread 准备、SIGHUP 和持久会话兼容检查生效。运行中的回合保留启动时的命令和 home。公开目录只取已接受的身份，主 Chat 原生回复保存当轮公开署名。这个来源事实无法从后来可编辑的目录或模型重算。#285 的 Issue 目录预览和 #320 的派发筛选沿用各自契约。

隔离启动真实 Server 与两个具名 fixture。固定模型和 effort，核对执行日志、home、回复、目录与签名。覆盖候选缺失、未 reload、成功与失败 reload、旧回复、旧 Server 参数被拒绝、配套升级与回退以及实际浏览器页面。补充现有 Ark wrapper 的等价迁移说明，变更经独立复审与 PR 检查合入。
