# 主 Chat 跨来源管理 Issue

部署者可在主 Chat 按编号或 UUID 查找、读取和管理全局 Issue，包括从看板、CLI 和飞书直接创建的 Issue。保留各 Issue 的来源、Owner 和交付目的地，以及归档 Chat 的来源范围。候选查询同时给出稳定的 Host ID 和本代 Runner ID，方便按用户指定的机器派发。

主 Chat 沿既有用户操作办理开工、停放、取消、重开、改名、飞书群和 Telegram Topic 管理及工作区回收。跨 Issue 写入核对当前部署者原消息与原生回合。飞书待办转交、参考材料和后台事件沿用各自的操作范围。同一原消息、动作、Issue UUID 和规范化参数复用同一操作身份，重试从领域操作回执对账，无需向 Router 提供用户令牌。

验证用固定输入分别办理主 Chat 和直接创建的 Issue，核对原消息转达、渠道状态、操作回执和重试副作用，并覆盖归档与后台输入。通过 Server HTTP、Router 和 Runner 查询核对候选归属，再运行 Rust 格式、工作区测试、release 构建和相关端到端 fixture。

升级时核对同一输入较早尝试保存的开工和停放回执，确保重试保留期间发生的用户操作。对仅关联 Codebase MR 评审群的 Issue，核对 Router 能读到群 ID 并按群停止同步。
