# 防御与限制变更的评审边界

## 目标与边界

- 为新增防御、校验、拒绝或其他限制补充仓库无关的共用评审指引，要求说明所评仓库声明的信任边界、实际支持并运行的入口、边界内可达故障和用户可见后果。
- 验收须覆盖至少一条代表性正常支持流程，不能只验证拒绝、异常或对抗输入；也不能把仓库未声明的威胁模型或更强契约强加给候选。
- 共用角色指引保持仓库无关措辞。Tend NG 自身的可信单用户部署、Runner 退役 FD 检查、Codebase MR 首轮评论基线和未绑定 Issue 飞书群行为写入项目契约。
- 只更新评审指引、项目契约、提示注入和必要测试，不改变 Runner、MR 评论、飞书群或任何运行时行为。
- 交付终点为合入远端 `main`；合入后核对 GitHub 记录的完整主干 SHA，不部署。

## 变更

- 新增共用 [防御与限制评审规则](../roles/defense-review.md)，并注入 Router 提示、所有 Owner 角色提示及 `tend_record_review`、`tend_request_review`、`tend_deliver_review` 工具说明。
- 在 [工程约定](../../AGENTS.md) 和 [独立审阅](../task-lifecycle.md#独立审阅) 中记录 Tend NG 的项目边界及既有行为基线。
- 在 Runner 工具测试中锁定共用规则的关键要求、仓库无关措辞和项目契约中的 Tend 约束；在真实 App Server fixture 中核对规则进入作者与 reviewer 的原生 `developerInstructions` 和审阅工具说明，并保留原有正常审阅流程。

## 验证

- 运行 `cargo test -p tend-runner tools::tests --locked --offline` 和 `cargo test -p tend-server router::tests --locked --offline`，核对 Router、角色提示和三个审阅工具都包含共用规则，共用规则不含 Tend 专属术语，项目契约保留既定边界。
- 构建 Server、CLI 和 Runner 后运行 `python3 -B tests/e2e/review_transition.py target/debug/tend-server target/debug/tend target/debug/tend-runner --scenario artifact-replacement`，确认真实作者到 reviewer 的请求、交付和停妥流程仍通过，且新增指引出现在原生启动边界。
- 检查 Markdown 相对链接，按仓库约定对实际候选做独立审阅，运行 PR 必需 CI，按 `main` 门禁合入并回读远端完整 SHA。
