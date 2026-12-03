# 全量 Rust 测试与确定性 fixture

- 在仓库 devcontainer 内固定 4 CPU、4 个 Cargo 构建任务和 4 个测试线程，分别预编译原版和候选。计时运行 `cargo test --workspace --locked`，从 libtest 汇总通过、失败、忽略与过滤数。
- 用测试连接上的可控 SQLite 时钟覆盖飞书手动恢复、到期和旧消息边界，以及 Runner 的心跳、v34 升级、重开、等负载轮转和显式 pin。单独重复运行这两项。
- 普通 Server 存储测试从一次真实生产初始化取得空库，通过 SQLite backup 复制到每个测试自己的连接。文件测试继续使用自己的文件、WAL 与 FULL。重开、持久化、反向构造旧版和升级步骤沿用真实入口。验证两个副本和重开读回。
- 新增与 release/E2E、Go、Web 同时启动的 workspace 测试 job，将其成功状态接入总门禁，main 的打包在门禁之后。既有专门 fixture 和 CI 步骤继续运行。历史基线任务负责生产初始化、旧版 fixture 及对应 E2E 的后续收拢。
- 独立审阅候选，核对 PR 全部门禁，rebase 合入并读取远端 main。
