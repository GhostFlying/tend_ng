# GitHub CI 重跑与 PR 合并冲突等待

#335、#332 仅作只读复现。变更在本 Issue 验证，交付到独立复审、PR 和检查结果。

1. 更新等待契约及 Owner 工具。普通 CI 暂停默认等待 terminal，显式订阅继续匹配原条件。重跑使用 PR、完整 head、Actions workflow run ID 与正整数 attempt 登记；旧的有名 check-run ID 仍指原检查。
2. 用既有 PR 采集器按登记的 attempt 读取 GitHub 原始结果。对照 run、attempt 和候选身份，分别保存终态。可重跑的 SHA / 检查名等待使用新观测，精确 attempt 可复用已确认的同一轮事实。
3. 读取开放 PR 的 mergeable，将 GitHub 确认的冲突作为 pull 事实；只结束对应 PR、候选的 CI 暂停。复用原 Task 的事务投递、批次、停妥和接替，不增加巡检、主 Chat 广播或执行操作。
4. 在隔离 fixture 中覆盖重跑前后相同 SHA、旧终态、当前轮快速结束、失败/成功/取消、冲突首次出现和等待中出现、未知与检查缺席、重复读取和重启/同 Host 接替。运行定向检查，提交独立复审并核对当前 PR 的 CI。
