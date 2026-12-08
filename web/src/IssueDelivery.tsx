import { useEffect, useRef, useState } from "react";
import {
  chatLink,
  download,
  issueLink,
  readIssueDeliveryEvidence,
  type IssueDeliveryEntry,
  type IssueDeliveryEvidencePage,
  type IssueDeliveryIssue,
  type IssueDeliveryReceipt,
} from "./api";
import { Markdown, markdownLink } from "./Markdown";
import "./issue-delivery.css";

const stateLabels = {
  delayed: "等待合并发送",
  queued: "已入队，送达未确认",
  received: "Agent 已收到",
  unconfirmed: "送达未确认",
  undelivered: "未送达原回合",
  requeued: "原回合未送达，已改排队",
};

const modeLabels: Record<string, string> = {
  optional: "订阅",
  required: "必送",
  wait: "等待条件",
  steer: "Steer",
  review_assignment: "首次审阅派发",
};

const reviewState: Record<string, string> = {
  approved: "审批已通过",
  review_required: "新增审批（待补齐门禁）",
  changes_requested: "请求修改",
};

function receiptLabel(receipt: IssueDeliveryReceipt) {
  return receipt.mode === "steer" && receipt.state === "received"
    ? "已送达当前回合"
    : stateLabels[receipt.state];
}

function IssueRef({ issue }: { issue: IssueDeliveryIssue }) {
  return (
    <a title={issue.title} href={issueLink(issue.id, issue.number)}>
      #{issue.number}
    </a>
  );
}

function EventTime({ ms }: { ms: number }) {
  const time = new Date(ms);
  return (
    <time dateTime={time.toISOString()} title={time.toLocaleString()}>
      {time.toLocaleString(undefined, {
        dateStyle: "short",
        timeStyle: "short",
      })}
    </time>
  );
}

function RunRef({ run, issue }: { run: string; issue: IssueDeliveryIssue }) {
  return (
    <a
      href={`${issueLink(issue.id, issue.number)}#message-${encodeURIComponent(run)}`}
    >
      原 Run
    </a>
  );
}

function EvidenceList({
  receipts,
  issue,
  inBatch,
}: {
  receipts: IssueDeliveryReceipt[];
  issue: string;
  inBatch?: boolean;
}) {
  return (
    <ul className="issue-delivery-evidence">
      {receipts.map((receipt) => (
        <li key={receipt.id}>
          <div className="issue-delivery-meta">
            <IssueRef issue={receipt.target_issue} />
            <strong>{receipt.agent_name || "收件人未确认"}</strong>
            <span data-state={receipt.state}>{receiptLabel(receipt)}</span>
            {receipt.mode && (
              <span>{modeLabels[receipt.mode] ?? receipt.mode}</span>
            )}
          </div>
          <div className="issue-delivery-meta">
            <span>
              {receipt.source_verified === false ? "记录归属" : "查看来源"}{" "}
              <IssueRef issue={receipt.source_issue} />
              {receipt.source_verified === false && " · 发件 Issue 未核实"}
            </span>
            {receipt.source_run && (
              <RunRef run={receipt.source_run} issue={receipt.source_issue} />
            )}
            {inBatch && (
              <a
                href={
                  receipt.message_id
                    ? `${issueLink(receipt.original_issue_id)}#message-${encodeURIComponent(receipt.message_id)}`
                    : `#message-delivery-${receipt.entry_seq}`
                }
              >
                原消息 / 事实
              </a>
            )}
            {!receipt.mode && receipt.kind === "attention_answered" && (
              <span>Attention 答复</span>
            )}
            {!receipt.mode &&
              receipt.kind === "issue_message" &&
              receipt.message_id && (
                <a
                  href={`${issueLink(receipt.original_issue_id)}#message-${encodeURIComponent(receipt.message_id)}`}
                >
                  原留言 / 转交
                </a>
              )}
            {receipt.run_id &&
              (receipt.state === "received" || receipt.mode === "steer") && (
                <span>
                  {receipt.mode === "steer" ? "目标" : "接收"}{" "}
                  <RunRef run={receipt.run_id} issue={receipt.target_issue} />
                </span>
              )}
            {receipt.enqueued_ms !== null && (
              <span>
                入队 <EventTime ms={receipt.enqueued_ms} />
              </span>
            )}
            {receipt.due_ms !== null && (
              <span>
                窗口截止 <EventTime ms={receipt.due_ms} />
              </span>
            )}
            {receipt.received_ms !== null && (
              <span>
                确认 <EventTime ms={receipt.received_ms} />
              </span>
            )}
          </div>
          <details className="issue-delivery-ids">
            <summary>原投递凭证</summary>
            <dl>
              <dt>输入 / 操作</dt>
              <dd>{receipt.id}</dd>
              <dt>接收 Task</dt>
              <dd>{receipt.task_id}</dd>
              {receipt.source_task && (
                <>
                  <dt>原 Task</dt>
                  <dd>{receipt.source_task}</dd>
                </>
              )}
              {receipt.enqueued_task &&
                receipt.enqueued_task !== receipt.task_id && (
                  <>
                    <dt>入队 Task</dt>
                    <dd>{receipt.enqueued_task}</dd>
                  </>
                )}
              {receipt.assignment_id && (
                <>
                  <dt>分配</dt>
                  <dd>{receipt.assignment_id}</dd>
                </>
              )}
              {receipt.source_run && (
                <>
                  <dt>来源 Run</dt>
                  <dd>{receipt.source_run}</dd>
                </>
              )}
              {receipt.run_id && (
                <>
                  <dt>接收 Run</dt>
                  <dd>{receipt.run_id}</dd>
                </>
              )}
              {receipt.watch_id && (
                <>
                  <dt>订阅 / 等待 / 必送</dt>
                  <dd>{receipt.watch_id}</dd>
                </>
              )}
            </dl>
          </details>
          {!inBatch && receipt.batch && (
            <EvidenceDisclosure
              issue={issue}
              entry={receipt.id}
              label="查看同批次"
            />
          )}
          {!inBatch && receipt.flush && (
            <EvidenceDisclosure
              issue={issue}
              entry={receipt.id}
              label="查看一并提前发送的记录"
              flush
            />
          )}
        </li>
      ))}
    </ul>
  );
}

function EvidenceDisclosure({
  issue,
  entry,
  preview,
  label,
  flush = false,
}: {
  issue: string;
  entry: number | string;
  preview?: IssueDeliveryEvidencePage;
  label: string | ((page: IssueDeliveryEvidencePage) => string);
  flush?: boolean;
}) {
  const [page, setPage] = useState<IssueDeliveryEvidencePage>();
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  const request = useRef<AbortController | null>(null);
  useEffect(() => () => request.current?.abort(), []);
  function load(after: number | null) {
    request.current?.abort();
    request.current = new AbortController();
    const { signal } = request.current;
    setError("");
    setLoading(true);
    void readIssueDeliveryEvidence(issue, entry, after, signal, flush).then(
      (next) => {
        if (signal.aborted) return;
        setLoading(false);
        setPage((previous) =>
          after && previous
            ? { ...next, receipts: [...previous.receipts, ...next.receipts] }
            : next,
        );
      },
      (reason: unknown) => {
        if (signal.aborted) return;
        setLoading(false);
        setError(
          reason instanceof Error ? reason.message : "暂时无法读取投递凭证",
        );
      },
    );
  }

  const visible = page ?? preview;
  return (
    <details
      className="issue-delivery-details"
      onToggle={(event) => {
        if (event.currentTarget.open) load(null);
      }}
    >
      <summary>
        {typeof label === "function" && visible
          ? label(visible)
          : typeof label === "string"
            ? label
            : "查看收件"}
      </summary>
      {visible && (
        <EvidenceList
          receipts={visible.receipts}
          issue={issue}
          inBatch={typeof entry === "string"}
        />
      )}
      {loading && <span className="detail-muted">正在核对收件证据…</span>}
      {error && (
        <div role="status">
          {error}{" "}
          <button
            type="button"
            className="text-button"
            onClick={() => load(null)}
          >
            重试
          </button>
        </div>
      )}
      {visible && !loading && (
        <button
          type="button"
          className="text-button issue-delivery-refresh"
          onClick={() => load(null)}
        >
          刷新凭证
        </button>
      )}
      {visible?.next_after != null && !loading && (
        <button
          type="button"
          className="text-button"
          onClick={() => load(visible.next_after)}
        >
          更多收件记录
        </button>
      )}
    </details>
  );
}

export function DeliveryReceipts({
  delivery,
  issue,
}: {
  delivery: IssueDeliveryEntry;
  issue: string;
}) {
  if (!delivery.receipts.receipts.length) return null;
  function label({ receipts, next_after }: IssueDeliveryEvidencePage) {
    if (!receipts.length) return "收件人未确认";
    const receipt = receipts[0];
    const many = receipts.length > 1 || next_after !== null;
    const who = many
      ? next_after
        ? "多个收件关系"
        : `${receipts.length} 个收件关系`
      : `#${receipt.target_issue.number}${receipt.agent_name ? ` · ${receipt.agent_name}` : ""}`;
    const state =
      next_after ||
      (many && !receipts.every((item) => item.state === receipt.state))
        ? "查看各自收件状态"
        : receiptLabel(receipt);
    return `${who} · ${state}`;
  }
  return (
    <EvidenceDisclosure
      issue={issue}
      entry={delivery.seq}
      preview={delivery.receipts}
      label={label}
    />
  );
}

const record = (value: unknown): Record<string, unknown> =>
  value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
const text = (value: unknown) => (typeof value === "string" ? value : "");

const titles: Record<string, string> = {
  issue_closed: "子 Issue 结算回传",
  task_stopped: "任务已停止",
  task_cancelled: "Task 取消回传",
  no_candidate: "派发无候选",
  artifact_available: "交付文件",
  attention_requested: "Attention 请求转交",
  attention_answered: "Attention 答复",
  review_requested: "审阅申请",
  review_finished: "审阅回传",
  steer: "送入当前回合",
};

export function issueDeliveryHeading(kind?: string) {
  if (kind === "codebase_review_comment") return "Codebase MR 评审评论";
  return kind ? (titles[kind] ?? "业务投递") : undefined;
}

export function TimelinePrompt({
  prompt,
  source,
  issue,
}: {
  prompt: NonNullable<IssueDeliveryEntry["prompt"]>;
  source: IssueDeliveryIssue;
  issue: string;
}) {
  const base = source.id === issue ? "" : issueLink(source.id, source.number);
  const decision = prompt.proposal_version
    ? `issue-proposal-${encodeURIComponent(prompt.attention_id)}`
    : `issue-attention-${encodeURIComponent(prompt.question_id)}`;
  return (
    <div className="issue-activity-substantive">
      <strong>待你决定</strong>
      <Markdown text={prompt.question} />
      <a href={`${base}#${decision}`}>
        {prompt.proposal_version
          ? `查看 v${prompt.proposal_version} 方案并决定`
          : "查看原问题并答复"}
      </a>
    </div>
  );
}

export function IssueDeliveryRow({
  delivery,
  issue,
  id,
  aliases,
  unit = "dialogue",
  anomaly = false,
}: {
  delivery: IssueDeliveryEntry;
  issue: string;
  id: string;
  aliases?: string[];
  unit?: "dialogue" | "run" | "milestone" | "trace";
  anomaly?: boolean;
}) {
  const [downloadError, setDownloadError] = useState("");
  const event = delivery.event;
  const anchors = aliases
    ?.filter((alias) => alias !== id)
    .map((alias) => <span key={alias} id={`message-${alias}`} hidden />);
  const appearance = {
    className: "issue-delivery-row",
    "data-milestone": unit === "milestone" ? "" : undefined,
    "data-trace": unit === "trace" ? "" : undefined,
    "data-anomaly": anomaly ? "" : undefined,
  };
  if (!event)
    return (
      <li id={`message-${id}`} {...appearance}>
        {anchors}
        <strong>业务投递</strong>
        <DeliveryReceipts delivery={delivery} issue={issue} />
      </li>
    );
  const { fact, source_issue, kind } = event;
  const observation = record(fact.fact);
  const comment = record(fact.comment);
  const artifact = record(fact.artifact);
  const answerSource = record(fact.user_source);
  const review = record(fact.review);
  const url =
    text(comment.comment_url) || text(comment.url) || text(observation.url);
  const href =
    url.startsWith("https://") || url.startsWith("http://")
      ? markdownLink(url)
      : undefined;
  const mr = kind === "codebase_review_comment";
  const external = kind === "external_fact";
  const cq = external && observation.event === "cq";
  const externalReview = external && observation.event === "review";
  const linkedMr =
    external && (observation.event === "pull" || externalReview)
      ? /^https:\/\/code\.byted\.org\/.+\/merge_requests\/(\d+)$/.exec(url)
      : null;
  const githubReview = externalReview
    ? /^https:\/\/github\.com\/.+\/pull\/(\d+)$/.exec(url)
    : null;
  const approvers =
    externalReview && Array.isArray(observation.approved_by)
      ? observation.approved_by.map(text).filter(Boolean).join("、")
      : "";
  const state = text(observation.state);
  const mrState: Record<string, string> = {
    open: "重新打开",
    closed: "关闭未合入",
    merged: "已合入",
  };
  const cqState: Record<string, string> = {
    node_failure: "节点失败",
    failure: "构建失败",
    success: "构建成功",
    cancelled: "构建取消",
  };
  const title = mr
    ? `Codebase !${String(comment.number ?? "")} · 评审评论`
    : externalReview
      ? `${linkedMr ? `Codebase !${linkedMr[1]}` : githubReview ? `GitHub PR #${githubReview[1]}` : "PR / MR"} · ${reviewState[state] ?? state}`
      : linkedMr
        ? `Codebase !${linkedMr[1]} · ${mrState[state] ?? state}`
        : cq
          ? `Codebase CQ #${text(observation.run_id)} · ${cqState[state] ?? state}`
          : external
            ? `GitHub ${observation.event === "ci" ? "CI" : "PR"} · ${fact.error ? "观察失败" : state}`
            : issueDeliveryHeading(kind);
  const body =
    kind === "review_finished" && text(record(fact.result).conclusion)
      ? text(record(fact.result).conclusion)
      : mr
        ? text(comment.body)
        : externalReview
          ? approvers && `批准者 · ${approvers}`
          : cq
            ? [
                text(record(observation.cq_node).workflow),
                text(observation.check),
              ]
                .filter(Boolean)
                .join(" · ")
            : external
              ? text(fact.error) ||
                [text(observation.check), state].filter(Boolean).join(" · ")
              : text(fact.user_text) ||
                text(fact.answer) ||
                text(fact.text) ||
                text(fact.summary);
  return (
    <li id={`message-${id}`} {...appearance}>
      {anchors}
      <div className="issue-delivery-heading">
        <strong>{title}</strong>
        {(external || mr || source_issue.id !== issue) && (
          <span>
            {external || mr ? "外部对象 · " : ""}
            {source_issue.id === issue ? "本 Issue" : "来源 Issue"}{" "}
            <IssueRef issue={source_issue} />
          </span>
        )}
        {delivery.recorded_ms !== null ? (
          <span>
            {fact.source ? (fact.server_clock ? "记录 " : "发生 ") : ""}
            <EventTime ms={delivery.recorded_ms} />
          </span>
        ) : (
          <span>{fact.source ? "时间未记录" : "原入队时间无记录"}</span>
        )}
      </div>
      {mr ? (
        <details className="issue-delivery-original">
          <summary>
            {text(comment.display_name) ||
              text(comment.username) ||
              "评审者未记录"}{" "}
            · 原评论
          </summary>
          <div className="issue-delivery-meta">
            {text(comment.created_at) && (
              <span>{text(comment.created_at)}</span>
            )}
            {href && (
              <a href={href} rel="noreferrer">
                {comment.comment_url ? "原评论链接" : "打开原 MR"}
              </a>
            )}
          </div>
          <div className="issue-delivery-body">{body}</div>
          <details className="issue-delivery-ids">
            <summary>评论及定位证据</summary>
            <pre>
              {JSON.stringify(
                {
                  id: comment.id,
                  source: comment.source,
                  thread_id: comment.thread_id,
                  positions: comment.positions,
                  diff: comment.diff,
                  outdating_diff: comment.outdating_diff,
                },
                null,
                2,
              )}
            </pre>
          </details>
        </details>
      ) : (
        <>
          {href && (
            <a href={href} rel="noreferrer">
              {cq || linkedMr ? "打开原 MR" : "打开原 PR"}
            </a>
          )}
          {delivery.prompt ? (
            <TimelinePrompt
              prompt={delivery.prompt}
              source={source_issue}
              issue={issue}
            />
          ) : body && (kind !== "artifact_available" || text(fact.text)) ? (
            <div className="issue-delivery-body">{body}</div>
          ) : null}
          {kind === "artifact_available" &&
            (artifact.available ? (
              <button
                className="text-button"
                type="button"
                onClick={() => {
                  setDownloadError("");
                  void download({
                    id: text(artifact.id),
                    name: text(artifact.name),
                    bytes: Number(artifact.bytes),
                    available: true,
                  }).catch((reason: unknown) =>
                    setDownloadError(
                      reason instanceof Error
                        ? reason.message
                        : "文件暂不可下载",
                    ),
                  );
                }}
              >
                {text(artifact.name)}
              </button>
            ) : (
              <span>{text(artifact.name)} · 文件暂不可下载</span>
            ))}
          {downloadError && <span role="alert">{downloadError}</span>}
          {text(answerSource.conversation_id) &&
            text(answerSource.message_id) &&
            answerSource.origin === "chat_user" && (
              <a
                href={chatLink(
                  text(answerSource.conversation_id),
                  text(answerSource.message_id),
                )}
              >
                原对话答复
              </a>
            )}
          {(external || text(review.request_id)) && (
            <details className="issue-delivery-ids">
              <summary>原事实证据</summary>
              <pre>
                {JSON.stringify(
                  external
                    ? { id: fact.fact_id, ...observation, error: fact.error }
                    : {
                        review,
                        result: fact.result,
                        source_id: fact.source_id,
                      },
                  null,
                  2,
                )}
              </pre>
            </details>
          )}
        </>
      )}
      <DeliveryReceipts delivery={delivery} issue={issue} />
    </li>
  );
}
