# Tend NG 主干 PR 门禁

## 目标与范围

Tend NG 的所有主干修改经 PR 以 Rebase and merge 合入。GitHub 对管理员、Agent 和普通写权限执行同一规则。人工批准数为零，Owner 遵循任务已有的独立复审和合入授权。门禁不要求分支更新到最新 main；分支落后于 main 时仍允许无冲突且通过检查的 PR 合入。

## 实施

1. 复用 Main CI 的 Rust、Go 和 Web 作业验证面向 main 的 PR，汇总作业要求三项均为成功。发布用的中间产物、打包和预发布继续仅在 main 运行。
2. 通过首个 PR 验证检查后，对 main 启用分支规则，绑定 GitHub Actions 的汇总检查，限制合入方式，阻止强推与删除。
3. 首个 PR 按同样规则合入。仓库的合入回执记录实际 PR 和主干提交。
4. main 前移且 PR 仍可合时保留原 PR head。必需 CI 在该候选通过后，用 GitHub Rebase and merge 并核对合入的是预期 head。只有真实冲突、改动确实依赖新基线或目标仓库硬性要求时才手工 rebase。

## 验证

读取 PR 的检查结论，核对各项测试和汇总检查，确认打包和发布作业跳过。读取生效的 main 规则、合入方式及 Git 父提交。核对合入后主干 SHA 的 Main CI 和 main-build 归档身份，保持生产发布控制器按主干 SHA 选包。
