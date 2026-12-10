import { useEffect, useState } from "react";
import { issueLink, type IssueDeliveryEntry } from "./api";
import { DeliveryReceipts, TimelinePrompt } from "./IssueDelivery";
import { Markdown } from "./Markdown";
import {
  preparationDuration,
  preparationPhase,
  preparingWorkspace,
} from "./workspacePreparation";
import "./issue-delivery.css";

const names: Record<string, string> = {
  created: "创建 Issue",
  task: "创建 Task",
  assignment: "派发 Task",
  assignment_result: "分配结果",
  transition: "状态变更",
  state_request: "Issue 操作",
  user_closed: "你已将 Issue 结案",
  schedule_operation: "定时操作",
  cq_progress: "CQ 节点进展",
  stop_request: "请求停止任务",
  control_result: "停止控制回执",
  run_start: "Run 已启动",
  workspace_preparation: "工作区准备",
  run_stop: "Run 已结束",
  received: "Agent 已收到",
  steer_result: "送入当前回合的结果",
  message_enqueued: "消息已投递到 Task 队列",
  steer_received: "已送达当前回合",
  watch: "登记外部条件",
  withdraw: "撤回等待",
  match: "外部条件命中",
  timer: "登记定时等待",
  timer_state: "定时等待更新",
  pull_link: "关联 PR / MR",
  external: "外部状态更新",
  mr_baseline: "MR 初始状态",
  report: "提交报告",
  artifact: "登记交付文件",
  file_ready: "交付原件可用",
  attention: "发起 Attention",
  answer: "Attention 已答复",
  proposal: "提交待批版本",
  review: "记录独立审阅",
  review_round: "发起独立审阅",
  admission: "工作安排",
  group: "群关联操作",
  group_state: "群关联状态",
  published: "报告送达原对话",
  revision: "修订报告",
  decision_route: "Attention 转交原对话",
  close_request: "负责人请求结案",
  observation: "独立 Agent 执行记录",
  lookup: "分支关联查询",
  task_phase: "Task 状态变更",
  handoff: "Runner 交接",
  branch: "登记工作分支",
  reclaim: "请求回收工作区",
  reclaimed: "工作区回收结果",
  router_handoff: "外部事实转交 Router",
  router_queue: "已进入 Router 队列",
  group_delivery: "飞书群投递已确认",
  pull_detail: "PR / MR 信息更新",
  pull_snapshot: "外部对象快照",
};
const fields: Record<string, string> = {
  issue: "Issue",
  parent: "上级 Issue",
  task: "Task",
  category: "任务类型",
  previous_task: "前一次 Task",
  assignment: "分配",
  attempt: "准备尝试",
  runner: "Runner",
  agent: "Agent",
  state: "状态",
  previous: "原状态",
  record: "记录",
  operation: "操作",
  schedule: "定时名称",
  reason: "原因",
  actor: "发起者",
  control: "控制",
  run: "Run",
  outcome: "结果",
  thread: "原生执行",
  input: "输入",
  watch: "条件",
  fact: "事实",
  sha: "Head SHA",
  url: "外部对象",
  mode: "投递方式",
  event: "事件",
  check: "检查项",
  build: "构建",
  deadline: "截止时间",
  report: "报告",
  summary: "说明",
  artifact: "原件",
  name: "文件名",
  bytes: "字节数",
  attention: "Attention",
  question: "问题",
  answer: "答复",
  version: "版本",
  action: "动作",
  candidate: "候选",
  scope: "审阅范围",
  conclusion: "结论",
  target: "目标 Issue",
  binding: "群绑定",
  chat: "会话",
  batch: "批次",
  route: "来源路由",
  message: "消息",
  prior_report: "前版报告",
  merge_sha: "合入提交",
  from_runner: "前驱 Runner",
  to_runner: "后继 Runner",
  branch: "分支",
  repository: "仓库",
  title: "标题",
  draft: "草稿",
  source: "事实来源",
};
const states: Record<string, string> = {
  open: "开放",
  closed: "已结案",
  cancelled: "已取消",
  accepted: "已接手",
  running: "执行中",
  waiting: "等待中",
  completed: "已完成",
  failed: "失败",
  pending: "待处理",
  stopped: "已停妥",
  active: "生效",
  fired: "到期",
  withdrawn: "已撤回",
  revoked: "已撤销",
  rejected: "已拒绝",
  delivered: "已送达当前回合",
  undelivered: "未送达",
  unknown: "未确认",
  queued: "已改排队",
  wait: "等待",
  required: "必送",
  optional: "订阅",
};
export function issueActivityStateLabel(value: unknown) {
  return typeof value === "string" ? (states[value] ?? value) : "";
}

export function issueActivityHeading(f: Record<string, unknown>) {
  const type = String(f.type);
  const label = issueActivityStateLabel;
  let heading = names[type] ?? "Issue 更新";
  if (type === "task" && f.previous_task) heading = "重试 Task";
  if (type === "external") {
    const object =
      f.event === "ci" ? "CI" : f.event === "cq" ? "CQ" : "PR / MR";
    heading = `${object} · ${f.error ? "观察失败" : f.state === "failure" ? "失败" : f.state === "success" ? "已通过" : label(f.state) || "状态更新"}`;
  }
  if (type === "schedule_operation")
    heading = f.state === "rejected" ? "定时操作被拒绝" : "定时操作已生效";
  if (type === "state_request")
    heading = `${f.actor === "Owner" ? "负责人" : label(f.actor)}请求${label(f.state)}`;
  if (type === "transition" || type === "task_phase")
    heading = `${f.task ? "Task" : "Issue"} · ${label(f.previous)} → ${label(f.state)}`;
  if (type === "control_result" && f.state === "stopped")
    heading = "任务已停止";
  if (type === "run_stop") {
    if (f.thread && f.outcome === "failed") heading = "Run 启动失败";
    else heading = `Run 已结束 · ${label(f.outcome)}`;
  }
  if (type === "workspace_preparation") {
    if (f.state === "preparing")
      return preparingWorkspace(f.phase, f.repository);
    if (f.state === "complete") return "工作区准备完成";
    if (f.state === "failed") return "工作区准备失败";
    if (f.state === "interrupted") return "工作区准备已中断";
  }
  if (type === "steer_result")
    heading = `送入当前回合 · ${f.state === "unknown" ? "送达未确认" : label(f.state)}`;
  if (type === "watch") {
    const registration = f.mode === "wait" ? "登记等待" : "登记订阅";
    heading = `${registration}${f.event === "ci" ? " · CI" : f.event === "cq" ? " · CQ" : ""}`;
  }
  if (type === "group_state") {
    heading = `群关联 · ${f.state === "active" ? "已绑定" : label(f.state)}`;
  }
  if (type === "assignment_result") {
    heading = `分配结果 · ${label(f.state)}`;
  }
  if (type === "admission") {
    if (f.action === "park" || f.action === "backlog") heading = "Issue 已停放";
    if (f.action === "start" || f.action === "resume") heading = "Issue 已开工";
  }
  if (type === "handoff" && typeof f.to_runner === "string")
    heading = `Runner 交接至 ${f.to_runner}`;
  return heading;
}

function PreparationElapsed({ start }: { start: number }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, []);
  const label = preparationDuration(now - start);
  return label ? (
    <span className="activity-context">已耗时 {label}</span>
  ) : null;
}

export function IssueActivityRow({
  delivery,
  issue,
  id,
  embedded,
  aliases,
  substantive = false,
  milestone = false,
  anomaly = false,
}: {
  delivery: IssueDeliveryEntry;
  issue: string;
  id: string;
  embedded?: boolean;
  aliases?: string[];
  substantive?: boolean;
  milestone?: boolean;
  anomaly?: boolean;
}) {
  const event = delivery.event!;
  const f = event.fact;
  const type = String(f.type);
  const heading = issueActivityHeading(f);
  const url =
    typeof f.url === "string" && /^https?:\/\//.test(f.url) ? f.url : undefined;
  const obj = url ? /\/(pull|merge_requests)\/(\d+)/.exec(url) : null;
  const sha = typeof f.sha === "string" ? f.sha : "";
  const source = event.source_issue;
  const at =
    delivery.recorded_ms == null ? null : new Date(delivery.recorded_ms);
  const endedPreparation =
    type === "workspace_preparation" && f.state !== "preparing";
  const elapsed = endedPreparation
    ? preparationDuration(f.elapsed_ms)
    : undefined;
  const context = [
    obj && `${obj[1] === "pull" ? "PR #" : "MR !"}${obj[2]}`,
    f.event === "ci" ? "CI" : null,
    sha.slice(0, 8),
    type === "run_stop" || type === "schedule_operation" ? f.reason : null,
    type === "assignment" || type === "received" ? f.agent : null,
    type === "artifact" ? f.name : null,
    type === "workspace_preparation" ? f.agent : null,
    endedPreparation
      ? [preparationPhase(f.phase), f.repository].filter(Boolean).join(" ")
      : null,
    elapsed ? `耗时 ${elapsed}` : null,
  ]
    .filter(Boolean)
    .join(" · ");
  const base = issueLink(source.id, source.number);
  const body =
    type === "report" ? f.summary : type === "review" ? f.conclusion : f.answer;
  const ownership = source.id === issue ? "本 Issue" : "子 Issue";
  const Container = embedded ? "div" : "li";
  return (
    <Container
      id={`message-${id}`}
      className="activity-row"
      data-activity={type}
      data-substantive={substantive ? "" : undefined}
      data-milestone={milestone ? "" : undefined}
      data-anomaly={anomaly ? "" : undefined}
    >
      {aliases
        ?.filter((alias) => alias !== id)
        .map((alias) => (
          <span key={alias} id={`message-${alias}`} hidden />
        ))}
      {delivery.prompt ? (
        <TimelinePrompt
          prompt={delivery.prompt}
          source={source}
          issue={issue}
        />
      ) : substantive ? (
        <div className="issue-activity-substantive">
          <strong>{heading}</strong>
          <Markdown text={typeof body === "string" ? body : ""} />
        </div>
      ) : null}
      <details>
        <summary>
          <span className="activity-heading">
            {substantive ? "原始记录" : heading}
          </span>
          {context && <span className="activity-context">{context}</span>}
          {type === "workspace_preparation" &&
            f.state === "preparing" &&
            typeof delivery.recorded_ms === "number" &&
            delivery.recorded_ms > 0 && (
              <PreparationElapsed start={delivery.recorded_ms} />
            )}
          <span className="activity-meta">
            {source.id !== issue && `子 Issue #${source.number} · `}
            {at ? (
              <time dateTime={at.toISOString()} title={at.toLocaleString()}>
                {at.toLocaleString(undefined, {
                  month: "numeric",
                  day: "numeric",
                  hour: "2-digit",
                  minute: "2-digit",
                  second: "2-digit",
                })}
              </time>
            ) : (
              "时间未记录"
            )}
          </span>
        </summary>
        <div className="activity-evidence">
          <a href={base}>
            {ownership} #{source.number}
          </a>
          {at && (
            <span>
              {f.server_clock ? "Server 记录" : "发生时间"} ·{" "}
              {at.toLocaleString()}
            </span>
          )}
          <dl>
            {Object.entries(fields).flatMap(([key, name]) => {
              const value = f[key];
              if (value == null || value === "" || typeof value === "object")
                return [];
              return [
                <div key={key}>
                  <dt>{name}</dt>
                  <dd>
                    {key === "url" && url ? (
                      <a href={url}>{url}</a>
                    ) : (
                      String(value)
                    )}
                  </dd>
                </div>,
              ];
            })}
          </dl>
          {typeof f.watch_anchor === "string" && (
            <a href={`${base}#message-${encodeURIComponent(f.watch_anchor)}`}>
              查看登记条件
            </a>
          )}
          {typeof f.original_anchor === "string" && (
            <a
              href={`${typeof f.original_issue === "string" && f.original_issue !== source.id ? issueLink(f.original_issue) : base}#message-${encodeURIComponent(f.original_anchor)}`}
            >
              {f.original_message ? "查看原消息" : "查看原事实与投递凭证"}
            </a>
          )}
          <a href={`#message-${id}`}>此条动态</a>
        </div>
      </details>
      <DeliveryReceipts delivery={delivery} issue={issue} />
    </Container>
  );
}
