# Server 具名 Router 配置与 Ark 切换

发布包在 `examples/router.json` 提供默认配置模板。此次产品交付之后由部署者安排生产切换。该部署当前的 `tend-ng-server.service` 调用 `ops/router-ark-20261203/launch`，其第一个参数是已安装的原生 Codex 二进制，随后是 `app-server`、`--listen`、`stdio://`。wrapper 在本机补充 Ark provider 配置，然后执行原生二进制。保留 wrapper、服务账户、它读取的配置、专用 Codex home 及 Router cwd。

## 准备匹配的发布和配置

1. 保存现有发布包、实际生效的 unit 和 drop-in、服务环境文件及其权限。记录当前 Server DB、附件目录、Router cwd、专用 home 的位置。在停写窗口做一致 SQLite 备份并保留附件和原生 rollout。Runner 的本地库、任务和工作区继续保留。
2. 在新发布的暂存目录准备 Server、Web、`tend-router-view` 和新 unit。下面的离线转换从仍在运行的旧 unit 读取实际 argv 和 **一个** home 变量，生成独立的候选 JSON。只在服务账户私有的暂存目录运行；输出名须尚不存在。此步不会改动运行中的 unit。示例中的脚本保留 argv 边界及原生 Codex 的具体版本路径。

   ```sh
   umask 077
   python3 - "$(systemctl --user show -p MainPID --value tend-ng-server.service)" ./router.candidate.json <<'PY'
   import json, os, sys
   from pathlib import Path
   proc = Path("/proc") / str(int(sys.argv[1]))
   argv = [os.fsdecode(v) for v in (proc / "cmdline").read_bytes().rstrip(b"\0").split(b"\0")]
   program, *args = argv[argv.index("--app-server") + 1:]
   home = next(os.fsdecode(v[len(b"CODEX_HOME="):]) for v in (proc / "environ").read_bytes().split(b"\0")
               if v.startswith(b"CODEX_HOME="))
   assert Path(program).parts[-3:] == ("ops", "router-ark-20261203", "launch")
   assert os.access(program, os.X_OK) and os.access(args[0], os.X_OK)
   assert args[1:] == ["app-server", "--listen", "stdio://"] and Path(home).is_absolute() and Path(home).is_dir()
   with open(sys.argv[2], "x") as out:
       json.dump({"router": {"app_server": "ark"}, "app_servers": {"ark": {
           "program": program, "args": args, "codex_home": home}}}, out, indent=2)
       out.write("\n")
   PY
   ```

3. 在新 unit 中保留原有 Server 选项，仅将旧 `--app-server` 及后续整个 argv 换成 `--router-config /absolute/path/to/router.json`，同时删除旧 `--router-app-server-id` 及其值。保留独立的 `--router-name`、模型、effort 和服务环境。复制候选文件至预定私有路径。新版拒绝缺失的定义和两个已退役选项。
4. 在隔离目录用配套的旧包/旧 unit 和新包/新 unit 演练双向切换，使用独立 DB、home、回环端口与测试输入。核对已有 Issue、Task、Chat 消息 ID，兼容 native thread 的接续，以及回退后再次升级能读到新版本期间写入的消息。本改动自身仅添加可被旧版本忽略的署名表。如果发布跨越了其他不兼容的数据库迁移，先用**仍支持旧启动命令、且支持目标数据库版本**的最近发布建立经演练的回退基线，保留该包和旧 unit。演练包括旧包对升级后有新写入的库执行读写。

## 切换、核对与回退

在计划窗口等当前原生回合完成，暂停外部流量，停止旧 Server。把版本化的新发布、Web、unit 和具名配置作为一组启用，刷新 systemd user unit 后启动。持续使用原 DB、附件、Router cwd 和专用 Codex home。启动日志应出现 `Main Router configuration reloaded`。用已有授权的 CLI 运行 `tend agent list`，核对 `router.app_server` 为 `ark`，打开主 Chat 验证新回复、悬停详情与历史消息，再恢复流量。原对象和输入回执沿原 ID 接续，实际配置相容时复用原 thread。

后续编辑文件后向 Server 主 PID 发送 SIGHUP。当前回合继续使用原启动配置。保留有关未结算 attempt 的 launcher 定义和 home，供读取原 thread 的历史。若原 ID 需要改写，可以用另一个 ID 保留原命令、完整参数和原 home。Server 通过已保存的摘要核对，原定义暂时无法确认时保留待恢复输入。独立 Discussion 已退役，不再由 Router 或 Server 配置启动。其历史用量只按原已保存的 rollout 位置回填。 [退役与迁移](plans/retire-standalone-discussions.md)

若核对失败，停下新版 Server，恢复演练通过的旧发布（含 Web）与旧 unit、环境文件，再启动旧 Server。用同一数据库核对已有 Issue、Task、会话和切换期间的消息，保留新配置供再次升级使用。备份用于灾难恢复；有新写入后以原库配套回退，避免用升级前快照覆盖期间的工作。
