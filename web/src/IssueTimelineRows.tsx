import type { ReactNode } from "react";
import type { ActivityGap } from "./activityRanges";
import type { IssueDeliveryEntry, Message } from "./api";
import { businessTimeLabel } from "./chatTime";
import {
  issueActivityHeading,
  issueActivityStateLabel,
} from "./IssueActivityRow";
import { issueDeliveryHeading } from "./IssueDelivery";

const record = (value: unknown): Record<string, unknown> =>
  value && typeof value === "object" ? (value as Record<string, unknown>) : {};
const text = (value: unknown) => (typeof value === "string" ? value : "");
const hasWords = (value: unknown) => Boolean(text(value).trim());

const milestones = new Set([
  "created",
  "state_request",
  "close_request",
  "user_closed",
  "admission",
  "pull_link",
  "external",
  "group_state",
  "schedule_operation",
  "workspace_preparation",
]);

export function issueDisplayUnit(
  message: Message,
): "dialogue" | "run" | "milestone" | "trace" {
  const delivery = message.delivery;
  if (delivery?.run_clock || message.issue?.kind === "run") return "run";
  if (
    message.approval ||
    message.title_change ||
    message.issue?.attention_withdrawal
  )
    return "milestone";
  if (delivery?.prompt || message.attention?.state === "awaiting_user")
    return "dialogue";
  if (message.issue) {
    if (
      message.issue.kind === "takeover" ||
      delivery?.message_in_scope === false
    )
      return "trace";
    return hasWords(message.text) || message.artifacts?.length
      ? "dialogue"
      : "trace";
  }
  const event = delivery?.event;
  if (event?.kind === "external_fact") return "milestone";
  if (event?.kind === "activity") {
    const f = event.fact;
    if (milestones.has(text(f.type)) || (f.type === "transition" && !f.task))
      return "milestone";
    if (
      (f.type === "report" && !f.reply_mirror && hasWords(f.summary)) ||
      (f.type === "review" && !f.reply_mirror && hasWords(f.conclusion)) ||
      (f.type === "answer" && hasWords(f.answer))
    )
      return "dialogue";
  }
  if (
    (event?.kind === "attention_answered" &&
      (hasWords(event.fact.user_text) || hasWords(event.fact.answer))) ||
    (event?.kind === "review_finished" &&
      hasWords(record(event.fact.result).conclusion)) ||
    (event?.kind === "artifact_available" && hasWords(event.fact.text))
  )
    return "dialogue";
  return "trace";
}

// Keep the report evidence and its anchor, but avoid displaying another full
// body when the existing native primary (including a child card) is loaded.
export function markTimelineMirrors(messages: Message[]): Message[] {
  const represented = new Map<string, string>();
  for (const message of messages) {
    const reply = message.issue?.native_reply;
    if (
      reply?.source_id &&
      (reply.primary === "report" || reply.primary === "review")
    ) {
      represented.set(reply.source_id, message.id);
    }
  }
  if (!represented.size) return messages;
  return messages.map((message) => {
    const entry = message.delivery;
    const event = entry?.event;
    if (!entry || event?.kind !== "activity") return message;
    const fact = event.fact;
    const original = represented.get(
      text(
        fact.type === "report"
          ? fact.report
          : fact.type === "review"
            ? fact.operation
            : null,
      ),
    );
    if (!original) return message;
    return {
      ...message,
      delivery: {
        ...entry,
        event: {
          ...event,
          fact: {
            ...fact,
            reply_mirror: true,
            original_anchor: original,
            original_message: true,
          },
        },
      },
    };
  });
}

const states: Record<string, string> = {
  approved: "已通过",
  review_required: "待补齐",
  changes_requested: "请求修改",
  success: "已通过",
  failure: "失败",
  failed: "失败",
  node_failure: "节点失败",
  pending: "待完成",
  open: "已打开",
  merged: "已合入",
  closed: "已关闭",
  conflict: "存在合入冲突",
  conflicting: "存在合入冲突",
  merge_conflict: "存在合入冲突",
  cancelled: "已取消",
  skipped: "已跳过",
};

export function externalSummary(entry: IssueDeliveryEntry) {
  const fact = entry.event!.fact;
  const external = record(fact.fact);
  const pull = /\/(pull|merge_requests)\/(\d+)/.exec(text(external.url));
  const ref = pull && `${pull[1] === "pull" ? "PR #" : "MR !"}${pull[2]}`;
  const check =
    external.event === "ci"
      ? "CI"
      : external.event === "cq"
        ? "CQ"
        : external.event === "review"
          ? "审批"
          : "";
  const state = text(external.state);
  return [
    ref || (!check ? "PR / MR" : ""),
    check,
    fact.error ? "观察失败" : states[state] || state,
  ]
    .filter(Boolean)
    .join(" ");
}

function eventSummary(message: Message) {
  if (message.issue?.kind === "takeover")
    return `${message.issue.author} 已接手`;
  if (message.issue?.kind === "dispatch") return "派发 Task";
  const { delivery } = message;
  const event = delivery?.event;
  if (event?.kind === "activity") return issueActivityHeading(event.fact);
  if (delivery && event?.kind === "external_fact")
    return externalSummary(delivery);
  return issueDeliveryHeading(event?.kind) ?? "Issue 更新";
}

function traceLabel(message: Message) {
  const event = message.delivery?.event;
  if (event?.kind === "activity") {
    const f = event.fact;
    if (f.type === "task_phase" || (f.type === "transition" && f.task)) {
      const state = issueActivityStateLabel(f.state);
      return state ? `Task ${state}` : issueActivityHeading(f);
    }
    switch (f.type) {
      case "message_enqueued":
        return "消息入队";
      case "received":
        return `${text(f.agent) || "Agent"} 已收到`;
      case "group_delivery":
        return "飞书群已同步";
      case "steer_received":
        return "已送达当前回合";
      case "handoff":
        return "Runner 交接";
    }
  }
  return eventSummary(message);
}

function tracePreview(events: Message[]) {
  const labels = [...new Set(events.map(traceLabel))];
  return labels.slice(0, 4).join("、") + (labels.length > 4 ? "等" : "");
}

const abnormal = new Set([
  "blocked",
  "conflict",
  "conflicting",
  "dirty",
  "merge_conflict",
  "node_failure",
  "failure",
  "failed",
  "error",
  "expired",
  "rejected",
  "timed_out",
  "unschedulable",
  "no_candidate",
  "unconfirmed",
  "undelivered",
  "requeued",
]);

export function approvalBlockedText(message: Message) {
  return message.approval?.decision.continuation_blocked
    ? "批准后未继续执行"
    : undefined;
}

export function eventAnomaly(message: Message) {
  const approvalBlock = approvalBlockedText(message);
  if (approvalBlock) return approvalBlock;
  const { delivery } = message;
  if (!delivery) return undefined;
  const { event, receipts } = delivery;
  const fact = event?.fact ?? {};
  const external = record(fact.fact);
  if (event?.kind === "external_fact") {
    const state = text(external.state);
    if (fact.error) return "外部状态读取失败";
    if (["conflict", "conflicting", "dirty", "merge_conflict"].includes(state))
      return "合入冲突";
    if (abnormal.has(state))
      return external.event === "cq"
        ? "CQ 失败"
        : external.event === "ci"
          ? "CI 失败"
          : eventSummary(message);
  }
  if (event?.kind === "no_candidate") return "派发无候选";
  if (event?.kind === "review_finished" && !fact.result)
    return "审阅未形成结论";
  // The state on a condition registration is the requested match, not an
  // observation that the check failed or that delivery was blocked.
  if (["watch", "waitfor", "subscribe"].includes(text(fact.type)))
    return undefined;
  if (
    abnormal.has(text(fact.state)) ||
    abnormal.has(text(fact.outcome)) ||
    (fact.type === "steer_result" && fact.state === "unknown") ||
    fact.error
  )
    return eventSummary(message);
  if (receipts.receipts.some((receipt) => abnormal.has(receipt.state)))
    return "投递未确认或未送达";
}

function eventTime(message: Message) {
  return (
    message.approval?.decision.decided_at ??
    message.title_change?.changed_at ??
    message.issue?.attention_withdrawal?.recorded_at ??
    message.created_at ??
    ((message.delivery?.recorded_ms ?? message.delivery?.sort_ms ?? 0) / 1000 ||
      null)
  );
}

export function messageAnchorId(hash: string) {
  if (!hash.startsWith("#message-")) return "";
  try {
    const id = decodeURIComponent(hash.slice("#message-".length));
    return /^[a-zA-Z0-9_:-]+$/.test(id) ? id : "";
  } catch {
    return "";
  }
}

export function revealTimelineAnchor(target: HTMLElement) {
  for (
    let parent = target.parentElement;
    parent;
    parent = parent.parentElement
  ) {
    if (parent instanceof HTMLDetailsElement) parent.open = true;
  }
  // Aliases are zero-height markers on the original row, not focus targets.
  const row = target.closest<HTMLElement>("li, article") ?? target;
  if (!row.hasAttribute("tabindex")) row.tabIndex = -1;
  row.focus({ preventScroll: true });
  row.scrollIntoView({ block: "center" });
}

export function TimelineAliases({ message }: { message: Message }) {
  return message.delivery?.aliases
    ?.filter((id) => id !== message.id)
    .map((id) => <span key={id} id={`message-${id}`} hidden />);
}

export function IssueTimelineRows({
  messages,
  rows,
  gaps,
  anchor = "",
  loading = false,
  onLoadGap,
}: {
  messages: Message[];
  rows: ReactNode[];
  gaps: ReadonlyMap<string, ActivityGap>;
  anchor?: string;
  loading?: boolean;
  onLoadGap: (gap: ActivityGap) => void;
}) {
  const units: ReactNode[] = [];
  for (let start = 0; start < messages.length;) {
    const message = messages[start];
    const gap = gaps.get(message.id);
    if (gap) {
      units.push(
        <li key={`gap-${message.id}`} className="issue-activity-gap">
          <button
            type="button"
            className="text-button"
            disabled={loading}
            onClick={() => onLoadGap(gap)}
          >
            读取中间动态
          </button>
        </li>,
      );
    }
    let end = start + 1;
    if (issueDisplayUnit(message) === "trace") {
      while (
        end < messages.length &&
        !gaps.has(messages[end].id) &&
        issueDisplayUnit(messages[end]) === "trace"
      )
        end++;
    }
    if (end - start === 1) units.push(rows[start]);
    else {
      const events = messages.slice(start, end);
      const at = events.map(eventTime).findLast((time) => time != null);
      const anomalies = events
        .map(eventAnomaly)
        .filter((anomaly): anomaly is string => Boolean(anomaly));
      const uniqueAnomalies = [...new Set(anomalies)];
      const containsAnchor =
        anchor !== "" &&
        events.some(
          (event) =>
            event.id === anchor || event.delivery?.aliases?.includes(anchor),
        );
      units.push(
        <li key={`activity-group-${message.id}`} className="activity-group">
          <details
            open={containsAnchor || undefined}
            data-anomaly={anomalies.length ? "" : undefined}
          >
            <summary>
              <span className="activity-group-title">
                {events.length} 条流转记录
              </span>
              <span className="activity-group-preview">
                · {tracePreview(events)}
              </span>
              {anomalies.length > 0 && (
                <span className="activity-group-warning">
                  含 {anomalies.length} 项异常
                  {uniqueAnomalies.length === 1
                    ? ` · ${uniqueAnomalies[0]}`
                    : ""}
                </span>
              )}
              {at != null ? (
                <time dateTime={new Date(at * 1000).toISOString()}>
                  {businessTimeLabel(at)}
                </time>
              ) : (
                <span className="activity-group-time">时间未记录</span>
              )}
            </summary>
            <ol>{rows.slice(start, end)}</ol>
          </details>
        </li>,
      );
    }
    start = end;
  }
  return <>{units}</>;
}
