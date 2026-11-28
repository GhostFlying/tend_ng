# Issue 页显示具名 Agent 的最终答复

用户在 Issue 页追问时应能读到本轮完整回答。各角色的最终正文留在对应 Issue，既有主动留言、交付与评审保留各自的投递语义。

Runner 以已确认正常完成的原生 turn 为单位选取最终正文，和停妥记录在同一事务持久化，通过已有增量和全量同步提交。旧版没有 phase 的输出使用最后一条正文。Server 按原 Run 投影显示内容及实际收件关联，展示本身不生成父级输入、报告、Attention 或状态操作。用户可在所属 Issue 和上级的合并时间线查看原答复。原始过程仍在 Runner 上按需加载。

验证覆盖显式和旧版 final、只有进度及未成功结束的回合、断线/恢复和相同事件重放、直接提问、同轮正式答复或报告/评审与父子时间线。用定向 fixture 和 Web 渲染检查三类角色、折叠、署名和正文。跨代 Runner 未携带 final 的已同步 Run 继续提供原执行记录。

最终页面渲染见[桌面时间线](images/issue-native-replies-desktop.png)与[移动端时间线](images/issue-native-replies-mobile.png)。
