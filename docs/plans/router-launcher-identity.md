# 主 Chat Router 的启动配置标识

Server 在 Router 启动参数中接受公开的 App Server 配置 ID，校验规则与 Runner 的启动器 ID 相同。将 ID 与同一次启动的模型和推理强度一起投影到 Agent 目录和现行署名预览。Web 共用运行方式的格式化逻辑。未指定 ID 的部署沿用默认 App Server 显示。

已核对当前部署使用 Tend 专用启动器读取 Ark 配置，然后执行原生 Codex，并沿用 Server 专用 home。当时的 PR #15 部署在现有 `--app-server` 前加入 `--router-app-server-id ark`，保留原启动器、可执行文件及其全部参数。展示数据仅包含公开 ID、模型和推理强度。

用同一模型验证具名和默认启动配置的目录、署名预览与页面；在隔离实例上用已核实的实际启动参数验收，并保留浏览器截图。经独立复审与 PR 检查后 rebase 合入。本次范围仅涉及主 Router 配置展示。

#321 起使用 [Server 具名配置及切换步骤](../router-ark-cutover.md)。
