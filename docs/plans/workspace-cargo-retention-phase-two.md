# Cargo target 整树回收

在已登记的托管 worktree 和 Cargo 离线 metadata 确认的输出范围内，以 target 根的缓存标签识别整棵构建缓存。现有目录可直接识别。标准标签签名后的可选注释、缺少 rustc 信息、构建脚本产物和手工放入的唯一一份未跟踪笔记均属于本次验收范围。已改用其他输出目录时，原默认 target 仍需 Cargo 自身写入的证据。

1. 调整 Runner 的缓存识别和 Git 范围检查。Git index 或 HEAD 涉及目标即跳过。保留仓库、路径、symlink、挂载、遍历预算和树指纹检查，沿用原操作日志、隔离及重试路径。
2. 沿用 Server 的全体关联 Issue 终态、空闲、无占用及最终授权判断。更新专题契约与 CLI 使用说明，说明 target 内未跟踪文件的处理。
3. 用临时数据库、登记 worktree 和真实 Server/Runner/CLI 验证终态、共享、占用、挂载、重开、换代及重试。在临时 worktree 构建 Tend，记录 build/ 和 notes.md，等待回收回执及隔离区结算，原命令重建并验证三个二进制。所有删除实验只操作合成 fixture。
4. 对固定候选独立审阅，经 PR 必需 CI、GitHub rebase merge 后核实远端 main。
