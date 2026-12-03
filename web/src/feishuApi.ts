import type { SuggestionIssue } from "./api";
import { sessionFetch } from "./webSession";

export type FeishuMessage = {
  id: string;
  sender: string;
  text: string;
  created_at: number;
  href: string;
  updated_at?: number;
  source?: {
    author_id?: string | null;
    position?: number | null;
    thread_id?: string | null;
    withdrawn?: boolean;
    non_text?: boolean;
    truncated?: boolean;
    links_unread?: boolean;
    chat_link_only?: boolean;
  };
};

type FeishuUsageCounts = {
  input: string | null;
  cached: string | null;
  output: string | null;
};

export type FeishuAssessmentUsage = FeishuUsageCounts & {
  rounds: (FeishuUsageCounts & {
    attempt: string;
    revision: number;
    started_at: number | null;
    turn_confirmed: boolean;
    requests: number;
  })[];
};

export type BoardSummary = {
  name_excluded: boolean;
  chat_id: string;
  chat_name: string;
  headline: string | null;
  mine_count: number;
  waiting_count: number;
  mute_until_ms: number | null;
  open_count: number;
  source_at: number;
  last_assessed_at: number | null;
};

export type ItemState = "mine" | "waiting" | "uncertain" | "done";
export type BoardItem = {
  id: string;
  revision: number;
  title: string;
  background: string;
  progress: string;
  state: ItemState;
  todos: {
    id: string;
    text: string;
    assignee: "me" | "other" | "unknown";
    tracking: "mine" | "waiting" | null;
    owner_next_step?: string;
    removed_at_ms?: number;
    status: "open" | "done" | "withdrawn";
  }[];
  evidence_ids: string[];
  evidence: FeishuMessage[];
  ignored: boolean;
  issues?: (Omit<SuggestionIssue, "href"> & {
    revision: number;
    title: string;
  })[];
  todo_deliveries?: {
    todo_id: string;
    revision: number;
    text: string;
    mode: "work" | "sync";
    outcome: "completed" | "failed" | null;
    message_id: string;
    issue_id: string | null;
    short_number: number | null;
    reply_id: string | null;
  }[];
  handoffs?: { revision: number; message_id: string }[];
};

export type BoardDetail = BoardSummary & {
  items: BoardItem[];
  assessment_usage?: FeishuAssessmentUsage;
  status: "idle" | "queued" | "running" | "failed" | "ignored";
  error?: string | null;
  gaps: string[];
  next_before: string | null;
};
export type ItemDetail = BoardItem & {
  history_next_before: number | null;
  history: {
    revision: number;
    run_id: string;
    removed_todos?: string[];
    body: BoardItem;
  }[];
};

export type FeishuIgnoredChat = {
  chat_id: string;
  chat_name: string | null;
  ignored_at_ms: number;
};

export type FeishuFeed = {
  member_threshold: number | null;
  scan: {
    phase:
      "disabled" | "starting" | "idle" | "running" | "interrupted" | "failed";
    last_success_at?: number | null;
    checkpoint_at?: number | null;
    gap?: string | null;
  };
  assessor: { id: string; category: "feishu-router" } | null;
  boards: BoardSummary[];
  ignored_chats: FeishuIgnoredChat[];
  next_before: string | null;
};

const root = "/api/v1/feishu-suggestions";

export class CancelledSuggestionIssue extends Error {
  constructor(readonly shortNumber: number) {
    super(`Issue #${shortNumber} 已取消。请重开后再带入新版。`);
  }
}

async function request<T>(
  path = "",
  { signal, body }: { signal?: AbortSignal; body?: unknown } = {},
): Promise<T> {
  const response = await sessionFetch(root + path, {
    signal,
    method: body === undefined ? "GET" : "POST",
    headers:
      body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) {
    const result = (await response.json().catch(() => ({}))) as {
      error?: string;
      code?: string;
      short_number?: number;
    };
    if (
      response.status === 409 &&
      result.code === "issue_cancelled" &&
      typeof result.short_number === "number"
    )
      throw new CancelledSuggestionIssue(result.short_number);
    if (response.status === 409)
      throw new Error("事项或扫描状态已变化，请刷新后再试。");
    if (response.status === 404)
      throw new Error("未找到对应的群、事项或 Issue。");
    throw new Error(result.error || "暂时无法读取飞书建议。");
  }
  return (await response.json()) as T;
}

const detailPath = (chat: string) => `/boards/${encodeURIComponent(chat)}`;
const itemPath = (chat: string, id: string) =>
  `${detailPath(chat)}/items/${encodeURIComponent(id)}`;

const viewQuery = (all: boolean, before?: string) =>
  "?" +
  new URLSearchParams({
    view: all ? "all" : "personal",
    ...(before ? { before } : {}),
  });
export const feishuFeed = (
  signal: AbortSignal,
  before: string | undefined,
  all: boolean,
) => request<FeishuFeed>("/boards" + viewQuery(all, before), { signal });
export const feishuBoard = (
  chat: string,
  signal: AbortSignal,
  before: string | undefined,
  all: boolean,
) =>
  request<BoardDetail>(detailPath(chat) + viewQuery(all, before), { signal });
export const feishuItem = (
  chat: string,
  id: string,
  signal?: AbortSignal,
  beforeRevision?: string,
  limit?: number,
) => {
  const query = new URLSearchParams();
  if (beforeRevision) query.set("before_revision", beforeRevision);
  if (limit) query.set("limit", String(limit));
  return request<ItemDetail>(
    itemPath(chat, id) + (query.size ? "?" + query : ""),
    { signal },
  );
};
export const feishuSync = () =>
  request<{ requested: true }>("/sync", { body: {} });
export const feishuIgnore = (
  chat: string,
  id: string,
  revision: number,
  ignored: boolean,
) => request(itemPath(chat, id) + "/ignore", { body: { revision, ignored } });
export const feishuIgnoreChat = (chat_id: string, ignored: boolean) =>
  request<{ chat_id: string; ignored: boolean }>("/ignored-chats", {
    body: { chat_id, ignored },
  });
export const feishuOpenIssue = (chat: string, id: string, revision: number) =>
  request<SuggestionIssue>(itemPath(chat, id) + "/issues", {
    body: { revision },
  });
export const feishuHandoff = (chat: string, id: string, revision: number) =>
  request<{ message_id: string }>(itemPath(chat, id) + "/handoff", {
    body: { revision },
  });

const todoHandoffPath = (chat: string, item: string, todo: string) =>
  itemPath(chat, item) + "/todos/" + encodeURIComponent(todo) + "/handoff";
export type TodoPreview = {
  chat_id: string;
  item_id: string;
  revision: number;
  todo: { id: string; text: string; owner_next_step: string | null };
  reference: {
    title: string;
    background: string;
    progress: string;
    evidence: FeishuMessage[];
  };
};
export const previewTodo = (
  chat: string,
  item: string,
  todo: string,
  revision: number,
) =>
  request<TodoPreview>(
    todoHandoffPath(chat, item, todo) + "?revision=" + revision,
  );
export const deliverTodo = (selection: TodoPreview, mode: "work" | "sync") =>
  request<{ message_id: string }>(
    todoHandoffPath(selection.chat_id, selection.item_id, selection.todo.id),
    { body: { revision: selection.revision, mode } },
  );

export const removeTodo = (
  chat: string,
  item: string,
  todo: string,
  revision: number,
) =>
  request(
    itemPath(chat, item) + "/todos/" + encodeURIComponent(todo) + "/remove",
    { body: { revision } },
  );
export const muteBoard = (chat: string, duration: string) =>
  request(detailPath(chat) + "/mute", { body: { duration } });
export const setMemberThreshold = (member_threshold: number) =>
  request("/settings", { body: { member_threshold } });

export type NameRule = {
  id: number;
  kind: "literal" | "regex";
  pattern: string;
};
type NameRules = { rules: NameRule[] };
export const getNameRules = (signal: AbortSignal) =>
  request<NameRules>("/name-rules", { signal });
export const addNameRule = (kind: NameRule["kind"], pattern: string) =>
  request<NameRules>("/name-rules", { body: { kind, pattern } });
export const removeNameRule = (id: number) =>
  request<NameRules>(`/name-rules/${id}/remove`, { body: {} });
