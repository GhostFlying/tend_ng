# 飞书扫描 fixture 等待竞态

Main CI `45996194739` 在 wrong-user 重启场景中先看到上一轮的
`failed/incomplete_search`，只等 `failed` 会提前返回。

- 让 fixture 在同一份 API 结果上匹配预期阶段和缺口，超时打印最后观察到的扫描状态。
- 两种相同缺口的相邻用例之间在 fixture 库中标记中断，保留原检查点和缺口，避免把前次失败当成新失败。wrong-user 启动前保留上一轮的失败结果，并继续检查本轮只调用 `whoami`。
- 用隔离的 Server、CLI 和本地 provider fixture 跑完整用例，另延迟 wrong-user 扫描线程启动以验证旧结果窗口。所有延迟注入只用于本地验证，不改生产扫描、存储或 API 行为。
