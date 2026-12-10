import { sessionFetch } from "./webSession";

export type Artifact = {
  id: string;
  name: string;
  bytes: number;
  available: boolean;
};

export type AgentProfile = {
  id: string;
  category: string;
  revision: string;
  model: string | null;
  reasoning_effort: string | null;
  app_server?: string;
  description?: string;
  capabilities: string[];
};

export function runtimeName(config: Pick<AgentProfile, "app_server">) {
  return `Codex · ${config.app_server || "app-server"}`;
}

export type AgentDefinitionLink =
  | {
      kind: "runner";
      runner_id: string;
      agent_id: string;
      assignment_id: string;
    }
  | { kind: "router"; name: string };

export type AgentPreviewConfig = {
  category: string;
  app_server?: string;
  model?: string;
  reasoning_effort?: string;
};

export type AgentNamePreview =
  | {
      kind: "runner";
      agent_id: string;
      runner_id: string;
      host_id: string;
      source: AgentPreviewConfig;
      current?: AgentPreviewConfig;
    }
  | { kind: "router"; name: string; current: AgentPreviewConfig };

export type AgentPreviewRoster = {
  runners: {
    runner_id: string;
    host_id: string;
    agents: Record<string, AgentPreviewConfig>;
  }[];
  router: Extract<AgentNamePreview, { kind: "router" }> | null;
};

export type AgentAssignmentSnapshot = {
  assignment_id: string;
  runner_id: string;
  host_id: string;
  agent: AgentProfile;
};

export type RunnerInstance = {
  profile: {
    host_id: string;
    runner_id: string;
    agents: AgentProfile[];
    repos: string[];
    running_slots: number;
    slot_limit: number;
    available_for_assignment: number;
    standby?: boolean;
  };
  protocol: number;
  online: boolean;
  last_seen: number;
  successor: string | null;
  drained_at: number | null;
  retired_at: number | null;
};

export type AgentCategory = {
  id: string;
  display_name: string;
  description: string;
  role: "coordinator" | "work" | "review" | "router" | "feishu";
  top_level: boolean;
  delegated: boolean;
  enabled: boolean;
};

export type AgentDirectory = {
  categories?: AgentCategory[];
  router:
    | null
    | (Pick<
        AgentProfile,
        "id" | "app_server" | "model" | "reasoning_effort"
      > & {
        name?: string;
      });
  source_assignment?: AgentAssignmentSnapshot;
  runners: RunnerInstance[];
  activity: {
    runner_id: string;
    agent_id: string;
    revision: string;
    running: number;
  }[];
};

export type PullLink = {
  url: string;
  provider: "github" | "codebase";
  repository: string;
  number: number;
  facts: { state: string; draft: boolean; ci: string | null } | null;
  observed_at: number | null;
  observation_error: string | null;
};

export type BoardStage =
  "backlog" | "todo" | "in_progress" | "waiting" | "done" | "cancelled";

export const issueStageLabels: Record<BoardStage, string> = {
  backlog: "待安排",
  todo: "待推进",
  in_progress: "进行中",
  waiting: "等待中",
  done: "已完成",
  cancelled: "已取消",
};

export type ScheduleSummary = { next_ms: number | null; paused: number };
export type Schedule = {
  id: string;
  issue_id: string;
  title: string;
  number: number;
  objective: string;
  timezone: string;
  rule: string;
  notify: string;
  creator: string;
  creator_ref: string;
  state: string;
  next_ms: number | null;
  latest_seq: number | null;
  last_ms: number | null;
  latest: string | null;
};
export type ScheduleHistoryItem = {
  seq: number;
  planned_ms: number;
  manual: boolean;
  task_id: string | null;
  result: string;
  reason: string | null;
  objective: string;
};
export async function readSchedules(signal: AbortSignal): Promise<Schedule[]> {
  return (await request("/api/v1/schedules", { signal })).json();
}
export async function readScheduleHistory(
  issue: string,
  name: string,
  before: number | null,
  signal: AbortSignal,
): Promise<{ items: ScheduleHistoryItem[]; next_before: number | null }> {
  return (
    await request(
      `/api/v1/issues/${encodeURIComponent(issue)}/schedules/${encodeURIComponent(name)}/history` +
        (before === null ? "" : `?before=${before}`),
      { signal },
    )
  ).json();
}
export type BoardIssue = {
  schedule?: ScheduleSummary;
  id: string;
  short_number?: number;
  parent_issue_id: string | null;
  title: string;
  issue_state: string;
  task_state: string;
  stage: BoardStage;
  running: number;
  preparation?: {
    agent?: string;
    repo_id?: string;
    phase?: "fetch" | "resolve" | "checkout";
  };
  repo_ids?: string[];
  waiting_for?: "external" | "reply" | "children" | "continuation";
  attention?: {
    chat_id: string;
    question_message_id: string;
    direct_origin?: boolean;
  };
  pulls: PullLink[];
  waiting_ci_urls?: string[];
};

export type BoardPage<T> = { issues: T[]; next_before: string | null };
export type BoardPageSize = "50" | "100" | "200" | "all";
export type BoardFilters = {
  repo: string;
  stage: BoardStage | "";
  decision: boolean;
};
export type BoardCounts = Record<BoardStage, number>;
export type BoardSearchIssue = IssueReference & {
  schedule?: ScheduleSummary;
  stage: BoardStage;
  repo_ids: string[];
  parent: IssueReference | null;
};

export type IssueReference = {
  id: string;
  short_number?: number;
  title: string;
};
export type IssueDelivery = Artifact & {
  issue_title?: string;
  source?: { issue: IssueReference; task_id: string };
};
type IssueReportContent = {
  message_id: string;
  created_at?: number | null;
  text: string;
  artifacts: IssueDelivery[];
};
export type IssueDeliveryReport = IssueReportContent & {
  report_id?: string;
  history?: (IssueReportContent & { report_id: string })[];
};

export type ApprovalDecision = {
  id: string;
  version: number;
  decided_at: number;
  continuation_run_id?: string;
  continuation_blocked?: boolean;
};

export type ProposalStatus = {
  issue_id: string;
  version: number;
  question: string;
  action: string;
  can_approve: boolean;
  decision?: ApprovalDecision;
};

export type ProposalVersion = {
  version: number;
  report_id: string;
  title: string;
  highlights: string[];
  updated_at: number;
  artifact: Artifact;
  other_artifacts: Artifact[];
  message_id: string | null;
};

export type IssueProposal = {
  attention_id: string;
  question_message_id: string | null;
  status: ProposalStatus;
  versions: ProposalVersion[];
};

export type IssueDecision = {
  message_id: string;
  text: string;
  context?: string;
  options?: string[];
  answered_at?: number | null;
  reply?: { attention_id: string; answer: string | null };
};

type IssueAttentionReplyPage = {
  decisions: IssueDecision[];
  next_before: number | null;
};

type IssueApprovalEvent = {
  report_title: string;
  decision: ApprovalDecision;
  issue_id: string;
  before_message_id: string | null;
};

export type IssueTitleChange = {
  sequence?: number;
  operation_id: string;
  old_title: string;
  new_title: string;
  actor: { kind: "user" } | { kind: "owner"; agent_id: string };
  agent_link?: AgentDefinitionLink;
  agent_preview?: AgentNamePreview;
  changed_at: number;
};

export type IssueTitleHistory = {
  changes: IssueTitleChange[];
  next_before?: number | null;
};

export type IssueCloseAvailability =
  | { status: "available"; attention_id: string }
  | { status: "closed" | "cancelled" | "running" | "queued" | "not_reviewing" };

export type IssueOverviewData = {
  user_close?: IssueCloseAvailability;
  schedules?: Schedule[];
  id: string;
  short_number?: number;
  title: string;
  stage: BoardStage;
  owner_agent_id?: string;
  owner_agent_link?: AgentDefinitionLink;
  owner_agent_preview?: AgentNamePreview;
  agent_roster?: AgentPreviewRoster;
  title_history?: IssueTitleHistory;
  objective: string;
  repo_ids: string[];
  chat_id: string;
  source_chat_archived?: boolean;
  direct_origin?: boolean;
  source_message_id: string;
  children: IssueReference[];
  pulls: PullLink[];
  feishu_group?: IssueGroupView;
  artifacts: IssueDelivery[];
  reports?: IssueDeliveryReport[];
  decisions?: IssueDecision[];
  decision_history_before?: number;
  proposals?: IssueProposal[];
  proposal_requires_chat?: boolean;
};

export type Activity = {
  seq: number;
  issue_id: string;
  short_number?: number;
  issue_title: string;
  previous: string;
  current: string;
  changed_at: number;
};

export type NotificationPage = {
  activities: Activity[];
  next_before: number | null;
};

export type Message = {
  router_signature?: { name: string; config: AgentPreviewConfig };
  channel_origin?: string | null;
  id: string;
  text: string;
  author: "user" | "router" | "maintenance";
  created_at?: number | null;
  reply_to: string | null;
  router_state: "queued" | "awaiting_turn" | "completed" | "failed" | null;
  main_queue_seq?: number;
  router_error: string | null;
  artifacts?: Artifact[];
  issue_ids?: string[];
  issue_numbers?: number[];
  issue?: IssueMessage;
  approval?: IssueApprovalEvent;
  delivery?: IssueDeliveryEntry;
  commentary?: RunCommentary[];
  title_change?: IssueTitleChange;
  attention?: AttentionStatus;
};

export type RunCommentary = {
  run_id: string;
  turn_id: string;
  item_id: string;
  seq: number;
  text: string;
  created_at_ms: number;
};

export type AttentionWithdrawal = {
  attention_id: string;
  operation_id: string;
  agent_id: string;
  recorded_at: number;
  reason?: string;
  feedback_message_id?: string;
};

export type AttentionStatus = {
  id: string;
  state: "pending" | "awaiting_user" | "answered" | "delivered" | "withdrawn";
  proposal?: ProposalStatus;
  issue_reply?: string;
  withdrawal?: AttentionWithdrawal;
};

export type IssueMessage = {
  id: string;
  issue_id: string;
  short_number?: number;
  issue_title: string;
  kind: "user" | "agent" | "dispatch" | "relay" | "run" | "takeover";
  author: string;
  owner_source?: {
    origin:
      | "issue_user"
      | "chat_user"
      | "feishu_owner"
      | "feishu_participant"
      | "discussion_material";
    conversation_id: string;
    message_id?: string;
    author: string;
    created_at: number | null;
  };
  agent_link?: AgentDefinitionLink;
  agent_preview?: AgentNamePreview;
  artifacts?: Artifact[];
  text: string;
  reply_to: string | null;
  run_id: string | null;
  source_message_id: string | null;
  forwarded_from?: string;
  attention_withdrawal?: AttentionWithdrawal;
  created_at?: number | null;
  review_comment_receipts?: IssueReviewCommentReceipt[];
  native_reply?: {
    primary: "native" | "message" | "report" | "review";
    original_text?: string;
    source_id?: string;
    user_message_ids: string[];
  };
  dispatch_provenance?:
    | { origin: "main_chat" | "issue_delegation"; agent_name?: string }
    | { origin: "other_chat" };
};

export type IssueReviewCommentReceipt = {
  mr_number: number;
  mr_url: string;
  comments: {
    input_id: string;
    body: string;
    username?: string;
    display_name?: string;
    created_at?: string;
    comment_url?: string;
  }[];
};

export type IssueDeliveryIssue = { id: string; number: number; title: string };

export type IssueDeliveryReceipt = {
  id: string;
  entry_seq: number;
  kind: string;
  message_id: string | null;
  mode: string | null;
  watch_id: string | null;
  source_issue: IssueDeliveryIssue;
  source_verified: boolean;
  source_task: string | null;
  source_run: string | null;
  target_issue: IssueDeliveryIssue;
  task_id: string;
  enqueued_task: string | null;
  assignment_id: string | null;
  agent_name: string | null;
  run_id: string | null;
  enqueued_ms: number | null;
  received_ms: number | null;
  due_ms: number | null;
  batch: boolean;
  flush: boolean;
  original_issue_id: string;
  state:
    | "delayed"
    | "queued"
    | "received"
    | "unconfirmed"
    | "undelivered"
    | "requeued";
};

export type IssueDeliveryEvidencePage = {
  receipts: IssueDeliveryReceipt[];
  next_after: number | null;
};

export type IssueDeliveryFact = {
  kind: string;
  source_issue: IssueDeliveryIssue;
  source_task: string | null;
  source_run: string | null;
  fact: Record<string, unknown>;
};

export type ActivityRunClock = {
  run: string;
  start_ms: number | null;
  stop_ms: number | null;
  outcome: string | null;
  stop_server_clock: number;
};

export type IssueDeliveryEntry = {
  position_cursor?: number;
  prompt?: {
    attention_id: string;
    question_id: string;
    question: string;
    proposal_version?: number;
  };
  run_clock?: ActivityRunClock;
  sort_ms?: number;
  activity_seq?: number;
  seq: number;
  recorded_ms: number | null;
  message_id: string | null;
  message_in_scope?: boolean;
  aliases?: string[];
  event: IssueDeliveryFact | null;
  approval: IssueApprovalEvent | null;
  receipts: IssueDeliveryEvidencePage;
};

export async function readIssueDeliveryAnchor(
  issue: string,
  message: string,
  signal: AbortSignal,
  snapshot?: number,
) {
  const prefix = `/api/v1/issues/${encodeURIComponent(issue)}/deliveries/message/${encodeURIComponent(message)}`;
  async function lookup(path: string) {
    const response = await request(path, { signal });
    return (await response.json()) as {
      message_id: string | null;
      before?: number | null;
    };
  }
  try {
    if (snapshot == null) return await lookup(prefix);
    try {
      return await lookup(`${prefix}?snapshot=${snapshot}`);
    } catch (error) {
      if (!(error instanceof ApiRequestError) || error.status !== 400)
        throw error;
    }
    const anchor = await lookup(prefix);
    // v115 can resolve an alias, but its current position may differ from
    // the frozen snapshot. Only use the resolved identity in that case.
    return { message_id: anchor.message_id, before: null };
  } catch (error) {
    // Compatibility with a Server which has only the original messages API.
    if (error instanceof ApiRequestError && error.status === 404) return null;
    throw error;
  }
}

export async function readIssueDeliveryEvidence(
  issue: string,
  entry: number | string,
  after: number | null,
  signal: AbortSignal,
  flush = false,
): Promise<IssueDeliveryEvidencePage> {
  const key =
    typeof entry === "string"
      ? `${flush ? "flush" : "batch"}/${encodeURIComponent(entry)}`
      : entry;
  const prefix = `/api/v1/issues/${encodeURIComponent(issue)}/deliveries/${key}`;
  const response = await request(after ? `${prefix}?after=${after}` : prefix, {
    signal,
  });
  return response.json() as Promise<IssueDeliveryEvidencePage>;
}

export type IssueInputReceipt = {
  task_id: string;
  batch_id: string;
  after_message_id: string;
  message_count: number;
  recipient_name?: string;
  due_at_ms: number;
  state: "delayed" | "queued";
};

export type IssueInputReceipts = {
  observed_at_ms: number;
  batches: IssueInputReceipt[];
};

export type MainQueue = {
  first_pending: number | null;
  activity: "processing" | "accepted" | null;
};

export type Page = {
  active_commentary?: RunCommentary;
  activity_version?: number;
  activity_gap?: { older_count: number; before: number };
  removed_entries?: number[];
  more_changes?: boolean;
  main_queue?: MainQueue;
  messages: Message[];
  next_before: number | null;
  title?: string;
  issue_id?: string;
  short_number?: number;
  chat_id?: string;
  direct_origin?: boolean;
  awaiting_start?: boolean;
  chat_kind?: "main" | "archived";
  receipts?: IssueInputReceipts;
  title_history?: IssueTitleHistory;
};

export function chatLink(chat: string, message?: string) {
  const path = chat === "main" ? "/" : `/?chat=${encodeURIComponent(chat)}`;
  return message ? `${path}#message-${encodeURIComponent(message)}` : path;
}

export function issueLink(id: string, number?: number) {
  return `/issues/${encodeURIComponent(number ?? id)}`;
}

export function issueTitle(title: string, number?: number) {
  return number === undefined ? title : `#${number} ${title}`;
}

function messagePath(issue?: string, chat = "main") {
  return issue
    ? `/api/v1/issues/${encodeURIComponent(issue)}/messages`
    : `/api/v1/chats/${encodeURIComponent(chat)}/messages`;
}
export type PendingMessage = {
  attachment_ids?: string[];
  attachment_names?: string[];
  attachment_sizes?: number[];
  operation_id: string;
  text: string;
  reply_to?: string;
};

export function operationId() {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join(
    "",
  );
}

export class ApiRequestError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
  }
}

export const artifactUnavailableText = "文件暂不可下载";

async function request(path: string, options?: RequestInit) {
  return checkResponse(await sessionFetch(path, options), path);
}

async function checkResponse(response: Response, path: string) {
  if (!response.ok) {
    const body: { error?: string } = await response.json().catch(() => ({}));
    if (response.status === 409 && path.startsWith("/api/v1/artifacts/")) {
      throw new Error(artifactUnavailableText);
    }
    throw new ApiRequestError(
      response.status,
      body.error ?? "Tend 无法完成请求",
    );
  }
  return response;
}

export async function readMainChatPage(signal: AbortSignal, etag?: string) {
  const path = messagePath(undefined, "main");
  const response = await sessionFetch(path, {
    signal,
    headers: etag ? { "If-None-Match": etag } : undefined,
  });
  if (response.status === 304 && etag) return null;
  await checkResponse(response, path);
  return {
    page: (await response.json()) as Page,
    etag: response.headers.get("ETag") ?? undefined,
  };
}

export async function readAttentionStatus(
  chat: string,
  attention: string,
  signal: AbortSignal,
) {
  const path = `/api/v1/chats/${encodeURIComponent(chat)}/attentions/${encodeURIComponent(attention)}`;
  const response = await request(path, { signal });
  return response.json() as Promise<AttentionStatus>;
}

export async function readProposalStatus(
  chat: string,
  attention: string,
  signal: AbortSignal,
) {
  return (await readAttentionStatus(chat, attention, signal)).proposal;
}

export async function approveProposal(
  chat: string,
  attention: string,
  version: number,
  fromIssue = false,
) {
  const path = `/api/v1/chats/${encodeURIComponent(chat)}/attentions/${encodeURIComponent(attention)}/approve`;
  const response = await request(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ version, from_issue: fromIssue }),
  });
  return response.json() as Promise<ApprovalDecision>;
}

export type PendingAttentionReply = { operation_id: string; text: string };

export async function answerIssueAttention(
  issue: string,
  attention: string,
  reply: PendingAttentionReply,
) {
  const path = `/api/v1/issues/${encodeURIComponent(issue)}/attentions/${encodeURIComponent(attention)}/answer`;
  const response = await request(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(reply),
  });
  return response.json() as Promise<{
    operation_id: string;
    attention_id: string;
    answer: string;
    answered_at?: number | null;
  }>;
}

export async function createIssue(body: {
  operation_id: string;
  prompt: string;
  title?: string;
}) {
  const response = await request("/api/v1/issues", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  return response.json() as Promise<{
    issue_id: string;
    short_number: number;
  }>;
}

export async function readMessages(
  before?: number,
  signal?: AbortSignal,
  issue?: string,
  chat?: string,
  activity?: {
    snapshot?: number;
    since?: number;
    dialogue?: boolean;
    after?: number;
  },
): Promise<Page> {
  const messages = messagePath(issue, chat);
  const params = new URLSearchParams();
  if (issue) params.set("timeline", "activity");
  if (activity?.snapshot != null)
    params.set("snapshot", String(activity.snapshot));
  if (activity?.since != null) params.set("since", String(activity.since));
  if (activity?.after != null) params.set("after", String(activity.after));
  if (before !== undefined) params.set("before", String(before));
  let response: Response;
  if (issue && activity?.dialogue) {
    params.set("dialogue", "1");
    try {
      response = await request(`${messages}?${params}`, { signal });
    } catch (error) {
      // Older activity Servers reject query options they do not recognize.
      if (!(error instanceof ApiRequestError) || error.status !== 400)
        throw error;
      params.delete("dialogue");
      response = await request(`${messages}?${params}`, { signal });
    }
  } else {
    response = await request(params.size ? `${messages}?${params}` : messages, {
      signal,
    });
  }
  if (!issue) return response.json() as Promise<Page>;
  const page: {
    title: string;
    issue_id?: string;
    short_number?: number;
    chat_id?: string;
    direct_origin?: boolean;
    awaiting_start?: boolean;
    next_before: number | null;
    messages: IssueMessage[];
    commentary?: RunCommentary[];
    active_commentary?: RunCommentary;
    activity_gap?: Page["activity_gap"];
    approvals?: IssueApprovalEvent[];
    delivery_entries?: IssueDeliveryEntry[];
    receipts?: IssueInputReceipts;
    title_history?: IssueTitleHistory;
  } = await response.json();
  const commentary = new Map<string, RunCommentary[]>();
  for (const item of page.commentary ?? []) {
    const group = commentary.get(item.run_id) ?? [];
    group.push(item);
    commentary.set(item.run_id, group);
  }
  if (page.delivery_entries) {
    const originals = new Map(
      page.messages.map((message) => [message.id, message]),
    );
    return {
      ...page,
      messages: page.delivery_entries.map((delivery) => {
        const issueMessage = delivery.message_id
          ? originals.get(delivery.message_id)
          : undefined;
        const change =
          delivery.event?.fact.type === "rename"
            ? (delivery.event.fact.change as IssueTitleChange)
            : undefined;
        if (delivery.activity_seq != null)
          delivery.aliases = [
            ...(delivery.aliases ?? []),
            `delivery-${delivery.seq}`,
          ];
        return {
          title_change: change,
          id: change
            ? `title-change-${change.actor.kind}:${change.operation_id}`
            : delivery.approval
              ? `approval-${delivery.approval.decision.id}`
              : (issueMessage?.id ??
                `delivery-${delivery.activity_seq ?? delivery.seq}`),
          text: issueMessage?.text ?? "",
          author:
            issueMessage?.kind === "user" && issueMessage.author === "user"
              ? "user"
              : "router",
          created_at: issueMessage?.created_at,
          reply_to: issueMessage?.reply_to ?? null,
          router_state: null,
          router_error: null,
          artifacts: issueMessage?.artifacts,
          issue: issueMessage,
          commentary:
            issueMessage?.kind === "run" && issueMessage.run_id
              ? commentary.get(issueMessage.run_id)
              : undefined,
          approval: delivery.approval ?? undefined,
          delivery:
            delivery.approval && issueMessage
              ? {
                  ...delivery,
                  aliases: [issueMessage.id, ...(delivery.aliases ?? [])],
                }
              : delivery,
        };
      }),
    };
  }
  const eventsBefore = new Map<string | null, Message[]>();
  for (const approval of page.approvals ?? []) {
    const key = approval.before_message_id;
    const rows = eventsBefore.get(key) ?? [];
    rows.push({
      id: `approval-${approval.decision.id}`,
      approval,
      text: "",
      author: "router",
      reply_to: null,
      router_state: null,
      router_error: null,
    });
    eventsBefore.set(key, rows);
  }
  return {
    title: page.title,
    issue_id: page.issue_id,
    short_number: page.short_number,
    chat_id: page.chat_id,
    direct_origin: page.direct_origin,
    active_commentary: page.active_commentary,
    awaiting_start: page.awaiting_start,
    receipts: page.receipts,
    next_before: page.next_before,
    title_history: page.title_history,
    messages: [
      ...page.messages.flatMap((message): Message[] => [
        ...(eventsBefore.get(message.id) ?? []),
        {
          id: message.id,
          text: message.text,
          author:
            message.kind === "user" && message.author === "user"
              ? "user"
              : "router",
          created_at: message.created_at,
          reply_to: message.reply_to,
          router_state: null,
          router_error: null,
          artifacts: message.artifacts,
          issue: message,
          commentary:
            message.kind === "run" && message.run_id
              ? commentary.get(message.run_id)
              : undefined,
        },
      ]),
      ...(eventsBefore.get(null) ?? []),
    ],
  };
}

async function readBoardView<T>(
  view: string,
  signal: AbortSignal,
  filters?: BoardFilters,
  parameters?: Record<string, string>,
): Promise<T> {
  const query = new URLSearchParams({ view, ...parameters });
  if (filters?.repo) query.set("repo", filters.repo);
  if (filters?.stage) query.set("stage", filters.stage);
  if (filters?.decision) query.set("decision", "1");
  return (
    await request(`/api/v1/issue-board/view?${query}`, { signal })
  ).json() as Promise<T>;
}

export function readBoardRepositories(signal: AbortSignal) {
  return readBoardView<{ repositories: string[] }>("repositories", signal);
}

export function readBoardCounts(filters: BoardFilters, signal: AbortSignal) {
  return readBoardView<{ counts: BoardCounts }>("counts", signal, filters);
}

export function readBoardColumn(
  filters: BoardFilters,
  stage: BoardStage,
  limit: BoardPageSize,
  before: string | null,
  signal: AbortSignal,
) {
  return readBoardView<BoardPage<BoardIssue>>(
    "column",
    signal,
    { ...filters, stage },
    {
      limit,
      ...(before ? { before } : {}),
    },
  );
}

export function searchBoardIssues(
  filters: BoardFilters,
  q: string,
  limit: BoardPageSize,
  before: string | null,
  signal: AbortSignal,
) {
  return readBoardView<BoardPage<BoardSearchIssue>>("search", signal, filters, {
    q,
    limit,
    ...(before ? { before } : {}),
  });
}

export async function readIssueTitleHistory(
  issue: string,
  before: number,
  signal: AbortSignal,
) {
  const path = `/api/v1/issues/${encodeURIComponent(issue)}/title-history?before=${before}`;
  return (await request(path, { signal })).json() as Promise<IssueTitleHistory>;
}

export async function readIssueOverview(issue: string, signal: AbortSignal) {
  const path = `/api/v1/issues/${encodeURIComponent(issue)}/overview?agent_roster=1`;
  return (await request(path, { signal })).json() as Promise<IssueOverviewData>;
}

export async function closeIssue(issue: string, attention: string) {
  await request(`/api/v1/issues/${encodeURIComponent(issue)}/close`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ attention_id: attention }),
  });
}

export type IssueGroupStatus = {
  state: "unbound" | "pending" | "active" | "stopped";
  group_url?: string | null;
  last_error?: string | null;
};

export type IssueGroupView = IssueGroupStatus & {
  creation_enabled: boolean;
  review_groups: { mr_url: string; group_url: string | null }[];
};

export async function createIssueGroup(issue: string, operation: string) {
  const path = `/api/v1/issues/${encodeURIComponent(issue)}/feishu-group`;
  return (
    await request(path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ action: "create", operation_id: operation }),
    })
  ).json() as Promise<IssueGroupStatus>;
}

export type TokenField = {
  tokens: string | null;
  reported_requests: number;
};

export type TokenEstimate = {
  usd: string | null;
  partial: boolean;
  unpriced_requests?: number;
};

export type TokenPriceComponent = TokenField & {
  usd_per_million: string | null;
  priced_requests?: number;
  estimate: TokenEstimate;
};

export type TokenModelRow = {
  model: string | null;
  cache_hit_sample?: {
    requests: number;
    input_tokens: string;
    cached_input_tokens: string;
  } | null;
  response_model_requests: number;
  selected_model_requests?: number;
  request_level_selected_model_requests?: number;
  estimate_gap?:
    | "unknown_model"
    | "no_exact_price"
    | "unsupported_price"
    | "incomplete_components"
    | null;
  reported_requests: number;
  total_tokens: TokenField;
  input_tokens: TokenField;
  uncached_input_tokens: TokenField;
  cached_input_tokens: TokenField;
  cache_write_input_tokens: TokenField;
  output_tokens: TokenField;
  reasoning_output_tokens: TokenField;
  estimate: TokenEstimate;
  price: {
    openrouter_id: string;
    canonical_slug: string;
    snapshot_date: string;
    long_input_above: number | null;
    unsupported: "utc_schedule" | "other_conditions" | null;
    input_billing?: "hit_miss" | "included_write" | "separate_write";
    tiers: {
      tier: "standard" | "long" | "unknown" | "unsupported";
      requests: number;
      components: TokenPriceComponent[];
      baseline_input?: TokenPriceComponent | null;
      notes?: Partial<
        Record<
          | "read_discount_unobserved"
          | "write_adjustment_unobserved"
          | "conflicting_input"
          | "unexpected_write",
          number
        >
      >;
    }[];
  } | null;
};

export type TokenBreakdown = {
  models?: TokenModelRow[];
  estimate?: TokenEstimate;
  started_runs: number;
  observed_runs: number;
  unobserved_before_collection: number;
  unobserved_no_usage: number;
  reported_requests: number;
  total_tokens: TokenField;
  input_tokens: TokenField;
  cached_input_tokens: TokenField;
  cache_write_input_tokens: TokenField;
  output_tokens: TokenField;
  reasoning_output_tokens: TokenField;
};

export type IssueTokenUsageData = {
  direct: TokenBreakdown;
  subtree: TokenBreakdown;
  nodes: {
    issue_id: string;
    number: number;
    title: string;
    direct: TokenBreakdown;
  }[];
};

export async function readIssueTokenUsage(issue: string, signal: AbortSignal) {
  const path = `/api/v1/issues/${encodeURIComponent(issue)}/token-usage`;
  return (
    await request(path, { signal })
  ).json() as Promise<IssueTokenUsageData>;
}

export type TokenOverviewIssue = IssueTokenUsageData["nodes"][number] & {
  subtree: TokenBreakdown;
  has_children: boolean;
};

export type TokenUsageSource = {
  source: string;
  usage: TokenBreakdown;
  attempts_without_turn: number;
  shared_turn_attempts: number;
  shared_issue_responses: number;
  responses_without_usage: number | null;
  conflicts: number;
};

export type TokenRange =
  "all" | "24h" | "today" | "7d" | "this_week" | "30d" | "this_month";

export type TokenWindow = {
  range: TokenRange;
  time_zone: string;
  as_of?: number;
};

export type TokenOverviewPage = {
  window?: TokenWindow & { as_of: number; starts_at: number | null };
  total?: TokenBreakdown;
  sources?: TokenUsageSource[];
  issues: TokenOverviewIssue[];
  next_before: string | null;
};

export async function readTokenOverview(
  parent: string | undefined,
  before: string | null,
  window: TokenWindow,
  signal: AbortSignal,
) {
  const query = new URLSearchParams();
  query.set("range", window.range);
  query.set("time_zone", window.time_zone);
  if (window.as_of !== undefined) query.set("as_of", String(window.as_of));
  if (parent) query.set("parent", parent);
  if (before) query.set("before", before);
  const url = `/api/v1/token-usage${query.size ? `?${query}` : ""}`;
  return (await request(url, { signal })).json() as Promise<TokenOverviewPage>;
}

export async function readIssueAttentionHistory(
  issue: string,
  before: number,
  signal: AbortSignal,
) {
  const path = `/api/v1/issues/${encodeURIComponent(issue)}/attention-replies?before=${before}`;
  return (
    await request(path, { signal })
  ).json() as Promise<IssueAttentionReplyPage>;
}

export async function readNotifications(before?: number, signal?: AbortSignal) {
  const path = "/api/v1/chats/main/notifications";
  const url = before === undefined ? path : `${path}?before=${before}`;
  return (await request(url, { signal })).json() as Promise<NotificationPage>;
}

type ActivityIssue = {
  id: string;
  title: string;
  short_number: number | null;
};

export type RunningTask = {
  run_id: string;
  task_id: string;
  category: string;
  agent_id: string;
  agent_link?: AgentDefinitionLink;
  agent_preview?: AgentNamePreview;
  started_at: number | null;
  issue: ActivityIssue;
  root_issue: ActivityIssue;
};

export type ExecutionRunner = {
  runner_id: string;
  mode: "serving" | "draining" | "standby" | "drained";
  online: boolean;
  running_slots: number | null;
  slot_limit: number;
  runs: RunningTask[];
};

export type ExecutionHost = {
  host_id: string;
  running_slots: number;
  slot_limit: number;
  runners: ExecutionRunner[];
};

export type ExecutionHostSnapshot = {
  observed_at: number;
  hosts: ExecutionHost[];
};

export async function readExecutionHosts(signal: AbortSignal) {
  return (
    await request("/api/v1/execution-hosts", { signal })
  ).json() as Promise<ExecutionHostSnapshot>;
}

export async function readAgents(signal: AbortSignal, assignment: string) {
  const query = assignment ? `?${new URLSearchParams({ assignment })}` : "";
  return (
    await request(`/api/v1/agents${query}`, { signal })
  ).json() as Promise<AgentDirectory>;
}

export type ImplementationRange = "last_7_days" | "all";
export type ImplementationSource = "router" | "owner";
export type ImplementationWindow = {
  range: ImplementationRange;
  time_zone: string;
  as_of: number;
  starts_at: number | null;
  through: number;
};
export type ImplementationCell = { count: number; share: number | null };
type ImplementationCounts = Record<ImplementationSource, ImplementationCell>;
export type ImplementationOverview = {
  window: ImplementationWindow;
  tiers: (ImplementationCounts & {
    category: string;
    display_name: string;
    enabled: boolean;
  })[];
  totals: ImplementationCounts;
  additional_delegations?: { count: number; through: number };
};
type DispatchIssueLink = {
  issue_id: string;
  short_number: number;
  title: string;
};
export type ImplementationIssues = {
  window: ImplementationWindow;
  issues: (DispatchIssueLink & { dispatched_at: number })[];
  next_before: string | null;
};
export type AdditionalWorkIssues = {
  window: ImplementationWindow;
  delegations: {
    original: DispatchIssueLink;
    child: DispatchIssueLink;
    previous_category: string;
    new_category: string;
    raised: boolean | null;
    claimed_at: number;
  }[];
  next_before: string | null;
};

const implementationUsagePath = "/api/v1/agents/implementation-usage";

export async function readImplementationOverview(
  range: ImplementationRange,
  signal: AbortSignal,
) {
  return (
    await request(`${implementationUsagePath}?range=${range}`, { signal })
  ).json() as Promise<ImplementationOverview>;
}

export async function readImplementationIssues(
  window: ImplementationWindow,
  source: ImplementationSource,
  category: string,
  before: string | undefined,
  signal: AbortSignal,
) {
  const query = new URLSearchParams({
    range: window.range,
    as_of: String(window.as_of),
    through: String(window.through),
    source,
    category,
  });
  if (before) query.set("before", before);
  return (
    await request(`${implementationUsagePath}?${query}`, { signal })
  ).json() as Promise<ImplementationIssues>;
}

export async function readAdditionalWorkIssues(
  window: ImplementationWindow,
  through: number,
  before: string | undefined,
  signal: AbortSignal,
) {
  const query = new URLSearchParams({
    range: window.range,
    as_of: String(window.as_of),
    through: String(through),
    source: "additional",
  });
  if (before) query.set("before", before);
  return (
    await request(`${implementationUsagePath}?${query}`, { signal })
  ).json() as Promise<AdditionalWorkIssues>;
}

function chatUploadPath(key: string, name: string, issue?: string) {
  const query = new URLSearchParams({ name });
  const scope = issue ? `issues/${encodeURIComponent(issue)}` : "chats/main";
  return `/api/v1/${scope}/uploads/${encodeURIComponent(key)}?${query}`;
}

export async function issueUploadReceipt(
  key: string,
  name: string,
  issue: string,
) {
  try {
    return (
      await request(chatUploadPath(key, name, issue))
    ).json() as Promise<Artifact>;
  } catch (error) {
    if (error instanceof ApiRequestError && error.status === 404) return null;
    throw error;
  }
}

export async function uploadChatFile(
  key: string,
  file: File,
  issue?: string,
): Promise<Artifact> {
  const response = await request(chatUploadPath(key, file.name, issue), {
    method: "PUT",
    body: file,
  });
  return response.json() as Promise<Artifact>;
}

export async function sendMessage(
  message: PendingMessage,
  issue?: string,
  chat?: string,
) {
  const response = await request(messagePath(issue, chat), {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Tend-Chat-Client": "web",
    },
    body: JSON.stringify({
      operation_id: message.operation_id,
      text: message.text,
      reply_to: message.reply_to,
      attachment_ids: message.attachment_ids,
    }),
  });
  // Finish reading the receipt before clearing the saved retry.
  await response.json();
}

export type RolloutItem = { type: string; [field: string]: unknown };
export type RunTurn = { status?: string; items: RolloutItem[] };

export async function readRollout(
  run: string,
  signal: AbortSignal,
): Promise<RunTurn> {
  const response = await request(
    `/api/v1/runs/${encodeURIComponent(run)}/rollout`,
    { signal, headers: { Accept: "application/vnd.tend.run-trace+json" } },
  );
  const data = await response.json();
  return data.turn;
}

function readArtifact(id: string, signal?: AbortSignal) {
  return request(`/api/v1/artifacts/${encodeURIComponent(id)}`, {
    signal,
  });
}

const imageMimeTypes = [
  [".png", "image/png"],
  [".jpg", "image/jpeg"],
  [".jpeg", "image/jpeg"],
  [".gif", "image/gif"],
  [".webp", "image/webp"],
  [".avif", "image/avif"],
] as const;

export function artifactImageMime(name: string) {
  const lower = name.toLowerCase();
  return imageMimeTypes.find(([extension]) => lower.endsWith(extension))?.[1];
}

function startsWith(bytes: Uint8Array, signature: readonly number[]) {
  return (
    bytes.length >= signature.length &&
    signature.every((value, index) => bytes[index] === value)
  );
}

function ascii(bytes: Uint8Array, start: number, length: number) {
  return String.fromCharCode(...bytes.subarray(start, start + length));
}

function matchesImageSignature(bytes: Uint8Array, mime: string) {
  switch (mime) {
    case "image/png":
      return startsWith(
        bytes,
        [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a],
      );
    case "image/jpeg":
      return startsWith(bytes, [0xff, 0xd8, 0xff]);
    case "image/gif":
      return ascii(bytes, 0, 6) === "GIF87a" || ascii(bytes, 0, 6) === "GIF89a";
    case "image/webp":
      return ascii(bytes, 0, 4) === "RIFF" && ascii(bytes, 8, 4) === "WEBP";
    case "image/avif":
      return (
        ascii(bytes, 4, 4) === "ftyp" &&
        ["avif", "avis"].includes(ascii(bytes, 8, 4))
      );
    default:
      return false;
  }
}

export async function readArtifactImage(file: Artifact, signal: AbortSignal) {
  const response = await readArtifact(file.id, signal);
  const bytes = new Uint8Array(await response.arrayBuffer());
  if (bytes.byteLength !== file.bytes)
    throw new Error("原件长度与登记不符，暂时无法预览");
  const mime = artifactImageMime(file.name);
  if (!mime || !matchesImageSignature(bytes, mime))
    throw new Error("原件不是可识别的图片，暂时无法预览");
  return URL.createObjectURL(new Blob([bytes], { type: mime }));
}

export const markdownPreviewLimit = 1024 * 1024;

export async function readArtifactMarkdown(id: string, signal: AbortSignal) {
  const response = await readArtifact(id, signal);
  const reader = response.body?.getReader();
  if (!reader) throw new Error("无法读取 Markdown 原件");
  const decoder = new TextDecoder("utf-8", { fatal: true });
  let read = 0;
  let markdown = "";
  try {
    while (true) {
      const chunk = await reader.read();
      if (chunk.done) return markdown + decoder.decode();
      read += chunk.value.byteLength;
      if (read > markdownPreviewLimit)
        throw new Error("文件太大，请下载原件阅读");
      markdown += decoder.decode(chunk.value, { stream: true });
    }
  } finally {
    await reader.cancel();
  }
}

export async function download(file: Artifact) {
  const response = await readArtifact(file.id);
  const url = URL.createObjectURL(await response.blob());
  const link = document.createElement("a");
  link.href = url;
  link.download = file.name;
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function mainReceipt(message: Message, queue?: MainQueue) {
  const seq = message.main_queue_seq;
  if (seq === undefined || !queue) return "已收到";
  if (queue.first_pending === null || seq < queue.first_pending) return null;
  if (seq === queue.first_pending) {
    if (queue.activity === "accepted") return null;
    if (queue.activity === "processing") return "处理中";
  }
  return "已收到";
}

export function mergeMainChatMessages(saved: Message[], page: Message[]) {
  const byId = new Map(saved.map((message) => [message.id, message]));
  let changed = false;
  for (const message of page) {
    const previous = byId.get(message.id);
    if (previous && JSON.stringify(previous) === JSON.stringify(message))
      continue;
    byId.set(message.id, message);
    changed = true;
  }
  return changed ? Array.from(byId.values()) : saved;
}

export function activityPosition(
  message: Message,
): readonly [number, number, number, number] {
  const entry = message.delivery!;
  return [
    Number(entry.run_clock?.outcome === null),
    entry.sort_ms ?? 0,
    Number(entry.event?.fact.type === "received"),
    entry.activity_seq ?? entry.seq,
  ];
}

export function comparePosition(a: readonly number[], b: readonly number[]) {
  return a[0] - b[0] || a[1] - b[1] || a[2] - b[2] || a[3] - b[3];
}

function compareActivity(a: Message, b: Message) {
  return comparePosition(activityPosition(a), activityPosition(b));
}

export function mergeMessages(
  saved: Message[],
  page: Message[],
  earlier = false,
) {
  const messagesById = new Map<string, Message>();
  const attachedRuns = new Set<string>();
  for (const message of earlier ? [...page, ...saved] : [...saved, ...page]) {
    const issue = message.issue;
    const key = message.delivery
      ? `delivery:${message.delivery.activity_seq ?? message.delivery.seq}`
      : message.id;
    if (issue?.native_reply?.primary === "message" && issue.run_id) {
      attachedRuns.add(issue.run_id);
    } else if (
      issue &&
      messagesById.get(key)?.issue?.native_reply?.primary === "message"
    ) {
      // An overlapping page can still carry the original, unadorned comment.
      continue;
    }
    messagesById.set(key, message);
  }
  const rows = Array.from(messagesById.values());
  if (rows.every((row) => row.delivery))
    rows.sort((left, right) => compareActivity(left, right));
  // A delayed tool receipt can attach a previously standalone final to the
  // original message, even when we merged the two pages at different times.
  return attachedRuns.size
    ? rows.filter(
        ({ issue }) =>
          !issue?.native_reply ||
          issue.native_reply.primary === "message" ||
          !issue.run_id ||
          !attachedRuns.has(issue.run_id),
      )
    : rows;
}

export type SuggestionIssue = {
  issue_id: string;
  short_number: number;
  href: string;
};
