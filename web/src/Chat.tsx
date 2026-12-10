import { AgentPreviewName } from "./AgentPreviewName";
import {
  activityGapRows,
  addActivityGapPage,
  addActivityRange,
  limitActivityGap,
  seekHistoryAnchor,
  type ActivityGap,
} from "./activityRanges";
import { IssueActivityRow } from "./IssueActivityRow";
import {
  IssueTimelineRows,
  approvalBlockedText,
  eventAnomaly,
  issueDisplayUnit,
  markTimelineMirrors,
  messageAnchorId,
  revealTimelineAnchor,
  TimelineAliases,
} from "./IssueTimelineRows";
import { RunProgress } from "./RunProgress";
import { markdownPreview } from "./markdownPreview";
import type { ActivityRunClock, RunTurn } from "./api";
import {
  memo,
  useCallback,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type { FormEvent, ReactNode, RefObject } from "react";
import {
  ApiRequestError,
  chatLink,
  download,
  issueLink,
  issueUploadReceipt,
  issueTitle,
  mergeMessages,
  mergeMainChatMessages,
  mainReceipt,
  operationId,
  readAttentionStatus,
  readIssueTitleHistory,
  readMessages,
  readMainChatPage,
  readIssueDeliveryAnchor,
  readRollout,
  sendMessage,
  uploadChatFile,
} from "./api";
import type {
  Artifact,
  AttentionStatus,
  IssueMessage,
  IssueTitleChange,
  IssueTitleHistory,
  Message,
  Page,
  PendingMessage,
} from "./api";
import { AgentName } from "./AgentName";
import { ArtifactGallery } from "./ArtifactGallery";
import { ArtifactImage, isImageArtifactName } from "./ArtifactImage";
import { ComposerFileThumbnail } from "./ComposerFileThumbnail";
import { fileSize, issueFileAccept, issueFileError } from "./discussionFiles";
import {
  businessTimeLabel,
  ChatLineTime,
  ChatTimeScope,
  useTimeRow,
} from "./chatTime";
import { ChatProposal, DecisionTime } from "./ProposalApproval";
import { groupImageMessages } from "./imageMessageGroups";
import type { ImageMessageGroup } from "./imageMessageGroups";
import {
  DispatchAuthor,
  IssueTakeoverEvent,
  IssueTitleChangeEvent,
} from "./IssueTimelineEvent";
import {
  applyTitleHistoryPage,
  messageTimelineTime,
  titleTimelineMessages,
} from "./titleTimeline";
import type { TitleHistoryGap, TitleHistoryPageKind } from "./titleTimeline";
import { Markdown } from "./Markdown";
import { IssueAgentReply } from "./IssueAgentReply";
import { ReceiptLines, reconcileReceipts } from "./IssueInputReceipt";
import type { ReceiptSnapshot, TimedReceipt } from "./IssueInputReceipt";
import { DeliveryReceipts, IssueDeliveryRow } from "./IssueDelivery";
import { IssueReviewReceipts } from "./IssueReviewReceipts";
import { pollChat } from "./chatPolling";
import { useMainChatComposer } from "./mainChatComposer";
import {
  armRefreshDraft,
  discardRefreshDraft,
  loadRefreshDraft,
  refreshDraftId,
  saveRefreshDraft,
} from "./mainChatRefreshDraft";
import type { MainChatFile, RefreshDraft } from "./mainChatRefreshDraft";
import { useWebUpdate } from "./webUpdate";

function OrdinaryChatAttention({
  chat,
  initial,
  historical,
  onReply,
}: {
  chat: string;
  initial: AttentionStatus;
  historical: boolean;
  onReply?: () => void;
}) {
  const [fresh, setFresh] = useState<AttentionStatus>();
  const [visible, setVisible] = useState(false);
  const row = useRef<HTMLDivElement>(null);
  const status = historical ? (fresh ?? initial) : initial;
  const { id, state, issue_reply: issueReply, withdrawal } = status;
  const watch =
    historical && (state === "awaiting_user" || state === "answered");
  useEffect(() => {
    if (!watch || !row.current) return;
    const observer = new IntersectionObserver(([entry]) =>
      setVisible(entry.isIntersecting),
    );
    observer.observe(row.current);
    return () => observer.disconnect();
  }, [watch]);

  useEffect(() => {
    if (!watch || !visible) return;
    return pollChat(
      async (signal) => {
        try {
          const current = await readAttentionStatus(chat, id, signal);
          if (signal.aborted) return;
          setFresh(current);
          if (current.state === "delivered" || current.state === "withdrawn")
            return false;
        } catch {
          // Keep the last known status while the read is unavailable.
        }
      },
      5000,
      chat === "main",
    );
  }, [chat, id, watch, visible]);

  return (
    <div ref={row}>
      <div className="attention-actions">
        <span role="status">
          {state === "withdrawn"
            ? "问题已撤回"
            : state === "delivered"
              ? "Agent 已继续处理"
              : state === "answered"
                ? issueReply === undefined
                  ? "决定已转交"
                  : "答复已记录"
                : onReply
                  ? "待你决定"
                  : "未记录答复"}
        </span>
        {state === "awaiting_user" && onReply && (
          <button className="text-button" type="button" onClick={onReply}>
            回复
          </button>
        )}
      </div>
      {withdrawal?.reason && <WithdrawalReason reason={withdrawal.reason} />}
      {issueReply !== undefined && (
        <div className="attention-recorded">
          <span>你的答复</span>
          <p>{issueReply}</p>
        </div>
      )}
    </div>
  );
}

function WithdrawalReason({ reason }: { reason: string }) {
  return (
    <div className="attention-recorded">
      <span>撤回原因</span>
      <p>{reason}</p>
    </div>
  );
}

function pendingKey(chat: string, issue?: string) {
  if (issue) return `tend.pending-issue-message.v1:${issue}`;
  return chat === "main"
    ? "tend.pending-message.v1"
    : `tend.pending-message.v1:${chat}`;
}

type SendOutcome = "received" | "retry" | "retry-unsaved" | "retry-attachment";
type ActiveSend = { message: PendingMessage; receipt: Promise<SendOutcome> };
type FailedSend = {
  message: PendingMessage;
  failure: Exclude<SendOutcome, "received">;
};

// Preserve the original operation even if the composer is replaced and
// browser storage is unavailable. A new explicit send replaces this record.
const unconfirmedSends = new Map<string, ActiveSend | FailedSend>();

type IssueUpload = {
  text: string;
  reply: string | null;
  files: MainChatFile[];
  pending: boolean;
  receipt: Promise<{ delivery: ActiveSend } | { error: string }>;
};
// A Composer can unmount during the file request. Keep the draft and its
// already staged IDs available in that Issue until its message starts.
const issueUploads = new Map<string, IssueUpload>();

// Upload begins before startMessageSend and can outlive its Composer during
// SPA navigation. Hold the same document-wide slot through receipt settlement.
let mainSendBusy = false;
const mainSendListeners = new Set<() => void>();
const isMainSendBusy = () => mainSendBusy;
function subscribeMainSend(listener: () => void) {
  mainSendListeners.add(listener);
  return () => mainSendListeners.delete(listener);
}
function setMainSendBusy(busy: boolean) {
  mainSendBusy = busy;
  for (const listener of mainSendListeners) listener();
}

function retryMessage(outcome: FailedSend["failure"]) {
  if (outcome === "retry-attachment")
    return "附件未送达。若暂存已过期，请移除过期附件后重新选择原件。";
  return outcome === "retry"
    ? "暂未确认送达，可重试。再次发送会沿原消息重试。"
    : "暂未确认送达，可重试。浏览器未保存草稿，请在刷新或关闭标签前重试。";
}

function savedMessage(chat: string, issue?: string): PendingMessage | null {
  const key = pendingKey(chat, issue);
  const unconfirmed = unconfirmedSends.get(key);
  if (unconfirmed) return unconfirmed.message;
  try {
    const value = sessionStorage.getItem(key);
    return value ? (JSON.parse(value) as PendingMessage) : null;
  } catch {
    return null;
  }
}

function persistPending(key: string, message: PendingMessage) {
  try {
    sessionStorage.setItem(key, JSON.stringify(message));
    return true;
  } catch {
    return false;
  }
}

function pendingFiles(message: PendingMessage | null): MainChatFile[] {
  return (message?.attachment_ids ?? []).map((id, i) => ({
    key: id,
    id,
    name: message?.attachment_names?.[i] ?? id,
    bytes: message?.attachment_sizes?.[i],
  }));
}

function pendingReply(chat: string, issue?: string) {
  const upload = issueUploads.get(pendingKey(chat, issue));
  return upload ? upload.reply : (savedMessage(chat, issue)?.reply_to ?? null);
}

function attachmentMessage(
  text: string,
  reply: string | null,
  files: MainChatFile[],
  previous: PendingMessage | null,
): PendingMessage {
  const ids = files.map((file) => file.id!);
  const reply_to = reply ?? undefined;
  if (
    previous?.text === text &&
    previous.reply_to === reply_to &&
    JSON.stringify(previous.attachment_ids ?? []) === JSON.stringify(ids)
  )
    return previous;
  return {
    operation_id: operationId(),
    text,
    reply_to,
    ...(ids.length
      ? {
          attachment_ids: ids,
          attachment_names: files.map((file) => file.name),
          attachment_sizes: files.map((file) => file.bytes ?? 0),
        }
      : {}),
  };
}

async function stageFiles(
  files: MainChatFile[],
  update: (index: number, file: MainChatFile) => void,
  issue?: string,
) {
  const staged = [...files];
  for (const [index, item] of staged.entries()) {
    if (item.id) continue;
    const original = item.file!;
    const receipt =
      issue && item.tried
        ? await issueUploadReceipt(item.key, original.name, issue)
        : null;
    if (!receipt && issue) update(index, { ...item, tried: true });
    const uploaded =
      receipt ?? (await uploadChatFile(item.key, original, issue));
    staged[index] = {
      ...item,
      id: uploaded.id,
      name: uploaded.name,
      bytes: uploaded.bytes,
    };
    update(index, staged[index]);
  }
  return staged;
}

function startIssueUpload(
  key: string,
  issue: string,
  chat: string,
  text: string,
  reply: string | null,
  files: MainChatFile[],
  previous: PendingMessage | null,
) {
  const draft = [...files];
  const receipt = stageFiles(
    draft,
    (index, file) => {
      draft[index] = file;
    },
    issue,
  )
    .then(
      (staged) => {
        const delivery = startMessageSend(
          key,
          attachmentMessage(text, reply, staged, previous),
          issue,
          chat,
        );
        issueUploads.delete(key);
        return { delivery };
      },
      (reason: unknown) => ({ error: `附件尚未发送：${errorText(reason)}` }),
    )
    .finally(() => {
      upload.pending = false;
    });
  const upload: IssueUpload = {
    text,
    reply,
    files: draft,
    pending: true,
    receipt,
  };
  issueUploads.set(key, upload);
  return upload;
}

function startMessageSend(
  key: string,
  message: PendingMessage,
  issue: string | undefined,
  chat: string,
): ActiveSend {
  const saved = persistPending(key, message);
  const receipt = sendMessage(message, issue, chat).then<
    SendOutcome,
    SendOutcome
  >(
    () => {
      unconfirmedSends.delete(key);
      try {
        sessionStorage.removeItem(key);
      } catch {
        // The Server already accepted the message.
      }
      return "received";
    },
    (reason: unknown) => {
      const failure =
        issue &&
        message.attachment_ids?.length &&
        reason instanceof ApiRequestError &&
        reason.status === 400
          ? "retry-attachment"
          : saved
            ? "retry"
            : "retry-unsaved";
      unconfirmedSends.set(key, { message, failure });
      return failure;
    },
  );
  const delivery = { message, receipt };
  unconfirmedSends.set(key, delivery);
  return delivery;
}

function errorText(error: unknown) {
  return error instanceof Error ? error.message : "暂时无法连接 Tend";
}

function messageAnchor() {
  return messageAnchorId(window.location.hash);
}

function LiveCommentary({ text }: { text: string }) {
  return (
    <p className="run-live-commentary" aria-live="polite">
      <span className="run-live-dot" aria-hidden="true" />
      <span>{text}</span>
    </p>
  );
}

function RunRow({
  id,
  run,
  author,
  agentLink,
  agentPreview,
  issue,
  createdAt,
  clock,
  evidence,
  hasTrace = true,
  summary,
  commentary,
  liveText,
  children,
}: {
  id: string;
  run: string;
  author: string;
  agentLink?: IssueMessage["agent_link"];
  agentPreview?: IssueMessage["agent_preview"];
  issue?: string;
  createdAt?: number | null;
  clock?: ActivityRunClock;
  evidence?: ReactNode;
  hasTrace?: boolean;
  summary?: string;
  commentary?: Message["commentary"];
  liveText?: string;
  children?: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const [turn, setTurn] = useState<RunTurn | null>(null);
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  const timeRow = useTimeRow(`run:${id}`);
  useEffect(() => {
    if (!open || !hasTrace) return;
    return pollChat(
      async (signal) => {
        try {
          const value = await readRollout(run, signal);
          if (signal.aborted) return false;
          setTurn(value);
          setError("");
          if (value.status !== "inProgress") return false;
        } catch (reason) {
          if (!signal.aborted) setError(errorText(reason));
          return false;
        }
      },
      15000,
      true,
    );
  }, [open, run, retry, clock?.outcome, hasTrace]);
  const latest = turn?.items.findLast(
    (item) =>
      item.type === "agentMessage" &&
      typeof item.text === "string" &&
      item.text.trim() !== "<silent/>",
  )?.text;
  const preview = typeof latest === "string" ? latest : summary;
  const running = clock != null && clock.outcome == null;
  return (
    <li className="run-row" id={`message-${id}`} {...timeRow}>
      {children}
      <div className="run-heading">
        <button
          type="button"
          className="text-button run-toggle"
          aria-expanded={open}
          aria-controls={`run-${run}`}
          onClick={() => {
            setError("");
            setOpen(!open);
          }}
        >
          <span aria-hidden="true">{open ? "▾" : "▸"}</span>
          <span>{open ? "收起执行过程" : "查看执行过程"}</span>
        </button>
        <span className="run-author">
          <AgentName name={author} link={agentLink} preview={agentPreview} />
          {issue ? ` · ${issue}` : ""}
        </span>
        {!open && !running && preview && (
          <span className="trace-preview"> · {markdownPreview(preview)}</span>
        )}
        {clock ? (
          <span className="run-interval">
            {clock.start_ms == null
              ? "启动时刻未记录"
              : businessTimeLabel(clock.start_ms / 1000)}
            {" — "}
            {clock.outcome == null ? (
              "执行中"
            ) : (
              <>
                {clock.stop_ms == null
                  ? "结束时刻未记录"
                  : businessTimeLabel(clock.stop_ms / 1000)}
                {" · "}
                {(
                  {
                    completed: "已完成",
                    cancelled: "已停妥",
                    failed: "失败",
                  } as Record<string, string>
                )[clock.outcome] ?? clock.outcome}
                {clock.stop_server_clock === 1 &&
                  clock.stop_ms != null &&
                  "（Server 记录）"}
              </>
            )}
          </span>
        ) : (
          <ChatLineTime timestamp={createdAt} row={`run:${id}`} />
        )}
      </div>
      {running ? (
        <LiveCommentary
          text={liveText ?? commentary?.at(-1)?.text ?? "负责人正在处理…"}
        />
      ) : commentary?.length ? (
        <details className="run-commentary-history">
          <summary>回合进展 · {commentary.length} 条</summary>
          <ol>
            {commentary.map((item) => (
              <li key={`${item.turn_id}/${item.item_id}`}>{item.text}</li>
            ))}
          </ol>
        </details>
      ) : null}
      {open && (
        <div id={`run-${run}`} className="run-detail">
          {error && (
            <div role="alert" className="error">
              {error}{" "}
              <button
                type="button"
                className="text-button"
                onClick={() => {
                  setError("");
                  setRetry((n) => n + 1);
                }}
              >
                重试
              </button>
            </div>
          )}
          {evidence}
          {turn ? (
            <RunProgress turn={turn} />
          ) : (
            hasTrace && !error && <span role="status">正在读取…</span>
          )}
        </div>
      )}
    </li>
  );
}

function MessageHeading({
  message,
  descendant,
  timeRowId,
  timestamp,
}: {
  message: Message;
  descendant: boolean;
  timeRowId?: string;
  timestamp?: number | null;
}) {
  const user = message.author === "user";
  const detail = message.issue;
  return (
    <div className="message-heading">
      {detail?.kind === "dispatch" ? (
        <DispatchAuthor
          provenance={detail.dispatch_provenance}
          link={detail.agent_link}
          preview={detail.agent_preview}
        />
      ) : (
        <span className="author">
          {user ? (
            message.channel_origin === "telegram" ? (
              "你 · 来自 Telegram"
            ) : message.channel_origin === "feishu" ? (
              "你 · 来自飞书"
            ) : (
              "你"
            )
          ) : detail ? (
            <AgentName
              name={detail.author}
              link={detail.agent_link}
              preview={detail.agent_preview}
            />
          ) : message.router_signature ? (
            <AgentPreviewName
              name={message.router_signature.name}
              href="/agents?selected=router"
              preview={{
                kind: "router_turn",
                source: message.router_signature.config,
              }}
            />
          ) : message.author === "maintenance" ? (
            "维护建议"
          ) : (
            "Tend"
          )}
        </span>
      )}
      {descendant && detail && (
        <a
          className="issue-link"
          href={issueLink(detail.issue_id, detail.short_number)}
        >
          {issueTitle(detail.issue_title, detail.short_number)}
        </a>
      )}
      {detail?.kind === "dispatch" && (
        <span className="message-state">派发</span>
      )}
      {detail?.attention_withdrawal && (
        <span className="message-state">撤回了问题</span>
      )}
      {detail?.kind === "relay" && (
        <span className="message-state">
          {detail.forwarded_from
            ? "Issue 转交"
            : detail.owner_source?.origin === "discussion_material"
              ? "讨论转交"
              : "Chat 转交"}
          {detail.owner_source?.message_id &&
            ["chat_user", "discussion_material"].includes(
              detail.owner_source.origin,
            ) && (
              <>
                {" "}
                ·{" "}
                <a
                  href={chatLink(
                    detail.owner_source.conversation_id,
                    detail.owner_source.message_id,
                  )}
                >
                  原对话
                </a>
              </>
            )}
        </span>
      )}
      <ChatLineTime timestamp={timestamp} row={timeRowId} />
    </div>
  );
}

const MessageRow = memo(function MessageRow({
  message,
  source,
  linkedReplyIssues,
  receiptLabel,
  showReference,
  sourceChat,
  directOrigin,
  descendant,
  onReply,
  onRefresh,
  historical,
  receipts,
}: {
  message: Message;
  source?: Message;
  receiptLabel?: string | null;
  linkedReplyIssues?: ReadonlySet<string>;
  showReference: boolean;
  sourceChat: string;
  directOrigin: boolean;
  descendant: boolean;
  onReply?: (message: Message) => void;
  onRefresh: () => void;
  historical: boolean;
  receipts?: ReactNode;
}) {
  const [error, setError] = useState("");
  const [downloading, setDownloading] = useState<string | null>(null);
  const user = message.author === "user";
  const detail = message.issue;
  // A scoped Issue reply retains the exact ID even when its original or alias
  // is outside the page preview. The hash handler resolves it on navigation.
  const referenceId = source?.id ?? message.reply_to;
  const timestamp = message.created_at ?? detail?.created_at;
  const timeRowId = `message:${message.id}`;
  const timeRow = useTimeRow(timeRowId);
  const pending =
    message.router_state === "queued" ||
    message.router_state === "awaiting_turn";
  const imageFiles =
    message.artifacts?.filter((file) => isImageArtifactName(file.name)) ?? [];
  const otherFiles =
    message.artifacts?.filter((file) => !isImageArtifactName(file.name)) ?? [];

  async function saveFile(file: Artifact) {
    setError("");
    setDownloading(file.id);
    try {
      await download(file);
    } catch (error) {
      setError(errorText(error));
    } finally {
      setDownloading(null);
    }
  }

  return (
    <li
      className={user ? "message message-user" : "message"}
      data-withdrawal={detail?.attention_withdrawal ? "" : undefined}
      id={`message-${message.id}`}
      {...timeRow}
    >
      <MessageHeading
        message={message}
        descendant={descendant}
        timeRowId={timeRowId}
        timestamp={timestamp}
      />
      {referenceId && showReference && (
        <a className="reference" href={`#message-${referenceId}`}>
          {source?.text || source?.artifacts?.[0]?.name || "查看原消息"}
        </a>
      )}
      {!message.attention?.proposal ? (
        <Markdown
          text={message.text}
          variant="chat"
          maintenanceLinks={message.author === "maintenance"}
          artifacts={message.artifacts}
        />
      ) : (
        (message.text !== message.attention.proposal.question ||
          message.attention.proposal.decision) && (
          <details className="proposal-original-question">
            <summary>原提问</summary>
            <Markdown
              text={message.text}
              variant="chat"
              artifacts={message.artifacts}
            />
          </details>
        )
      )}
      {message.issue_ids?.map((id, index, ids) => {
        if (linkedReplyIssues?.has(id)) return null;
        const number = message.issue_numbers?.[index];
        return (
          <a className="issue-link" key={id} href={issueLink(id, number)}>
            查看 Issue
            {number !== undefined
              ? ` #${number}`
              : ids.length > 1
                ? ` ${index + 1}`
                : ""}
          </a>
        );
      })}
      {detail?.attention_withdrawal?.reason && (
        <WithdrawalReason reason={detail.attention_withdrawal.reason} />
      )}
      {!directOrigin && detail?.source_message_id && (
        <a
          className="issue-link"
          href={chatLink(sourceChat, detail.source_message_id)}
        >
          原对话
        </a>
      )}
      {message.attention?.proposal ? (
        <ChatProposal
          historical={historical}
          chat={sourceChat}
          attention={message.attention.id}
          initial={message.attention.proposal}
          readOnly={!onReply}
          onRefresh={onRefresh}
        />
      ) : (
        message.attention && (
          <OrdinaryChatAttention
            historical={historical}
            chat={sourceChat}
            initial={message.attention}
            onReply={onReply && (() => onReply(message))}
          />
        )
      )}
      {pending && receiptLabel && (
        <span className="message-state">{receiptLabel}</span>
      )}
      {message.router_error && (
        <span className="message-state error">{message.router_error}</span>
      )}
      {imageFiles.length === 1 && imageFiles[0] && (
        <div className="message-single-image">
          <ArtifactImage file={imageFiles[0]} />
        </div>
      )}
      {imageFiles.length > 1 && (
        <ArtifactGallery
          items={imageFiles.map((file) => ({
            file,
            messageId: message.id,
          }))}
          anchors={false}
        />
      )}
      {otherFiles.map((file) => (
        <button
          className={detail && user ? "download discussion-file" : "download"}
          key={file.id}
          type="button"
          disabled={!file.available || downloading !== null}
          onClick={() => void saveFile(file)}
        >
          {!file.available
            ? `${file.name} · 文件暂不可下载`
            : downloading === file.id
              ? `正在下载 ${file.name}…`
              : `下载 ${file.name}`}
        </button>
      ))}
      {error && (
        <span role="alert" className="error">
          {error}
        </span>
      )}
      {onReply &&
      !message.attention &&
      (detail ||
        sourceChat === "main" ||
        message.author === "maintenance" ||
        message.issue_ids?.length ||
        source?.issue_ids?.length) ? (
        <button
          className="text-button"
          type="button"
          onClick={() => onReply(message)}
        >
          回复
        </button>
      ) : null}
      {receipts}
    </li>
  );
});

function ImageGalleryRow({
  group,
  descendant,
  onReply,
  receipts,
}: {
  group: ImageMessageGroup;
  descendant: boolean;
  onReply?: () => void;
  receipts?: ReactNode;
}) {
  const first = group.messages[0];
  const timestamp = first?.created_at ?? first?.issue?.created_at;
  const timeRowId = first ? `gallery:${first.id}` : undefined;
  const timeRow = useTimeRow(timeRowId);
  if (!first) return null;
  const references: { key: string; href: string; text: string }[] = [];
  const seen = new Set<string>();
  for (const [index, reference] of group.references.entries()) {
    if (!reference.showReference) continue;
    const message = group.messages[index];
    const target = reference.source?.id ?? message?.reply_to;
    if (!target || seen.has(target)) continue;
    seen.add(target);
    references.push({
      key: target,
      href: `#message-${target}`,
      text: reference.source?.text || "查看原消息",
    });
  }
  return (
    <li
      className="message message-image-gallery"
      data-message={first.id}
      {...timeRow}
    >
      <MessageHeading
        message={first}
        descendant={descendant}
        timeRowId={timeRowId}
        timestamp={timestamp}
      />
      {references.map((reference) => (
        <a className="reference" href={reference.href} key={reference.key}>
          {reference.text}
        </a>
      ))}
      <ArtifactGallery
        items={group.images}
        label={`连续 ${group.messages.length} 次图片交付`}
      />
      {onReply && (
        <button className="text-button" type="button" onClick={onReply}>
          回复
        </button>
      )}
      {receipts}
    </li>
  );
}

function Composer({
  issue,
  chatId,
  replyId,
  replyText,
  textarea,
  onCancelReply,
  onSent,
  dock,
  onExpand,
  editingLocked,
  draftEdited,
  initialRefreshDraft,
  onRestoreReply,
}: {
  issue?: string;
  chatId: string;
  replyId: string | null;
  replyText?: string;
  textarea: RefObject<HTMLTextAreaElement | null>;
  onCancelReply: () => void;
  onSent: (reply: string | null) => void;
  dock?: RefObject<HTMLElement | null>;
  onExpand?: () => void;
  editingLocked?: RefObject<boolean>;
  draftEdited?: RefObject<boolean>;
  initialRefreshDraft?: string | null;
  onRestoreReply?: (reply: string | null) => void;
}) {
  const key = pendingKey(chatId, issue);
  const [pending] = useState(() => savedMessage(chatId, issue));
  const [initialUpload] = useState(() => issueUploads.get(key));
  const [issueUpload, setIssueUpload] = useState(initialUpload);
  const attempt = useRef(pending);
  const [text, setText] = useState(initialUpload?.text ?? pending?.text ?? "");
  const [delivery, setDelivery] = useState<ActiveSend | undefined>(() => {
    const record = unconfirmedSends.get(key);
    return record && "receipt" in record ? record : undefined;
  });
  const mainComposer = !issue && chatId === "main";
  const acceptsFiles = !!issue || mainComposer;
  const mainBusy =
    useSyncExternalStore(subscribeMainSend, isMainSendBusy) && mainComposer;
  const update = useWebUpdate(mainComposer);
  const filePicker = useRef<HTMLInputElement>(null);
  const uploadingNow = useRef(false);
  const [mainUploading, setUploading] = useState(false);
  const uploading = mainUploading || issueUpload?.pending === true;
  const [files, setFiles] = useState(() =>
    initialUpload ? [...initialUpload.files] : pendingFiles(pending),
  );
  const [dragging, setDragging] = useState(false);
  const sending = delivery !== undefined || uploading;
  const preparing = useRef<AbortController | null>(null);
  const composing = useRef(false);
  const [refreshing, setRefreshing] = useState(false);
  const [recovering, setRecovering] = useState<"loading" | "failed" | null>(
    initialRefreshDraft ? "loading" : null,
  );
  const [restored, setRestored] = useState<string>();
  const draftBusy = refreshing || recovering !== null;

  function markEdited() {
    if (draftEdited) draftEdited.current = true;
    if (issue && issueUploads.get(key)?.pending === false)
      issueUploads.delete(key);
  }

  function selectFiles(selected: File[]) {
    if (
      !selected.length ||
      sending ||
      draftBusy ||
      editingLocked?.current ||
      issueUploads.get(key)?.pending
    )
      return;
    if (issue) {
      const invalid = issueFileError(files, selected);
      if (invalid) {
        setError(invalid);
        return;
      }
      setError("");
    }
    markEdited();
    setFiles((old) => [
      ...old,
      ...selected.map((file) => ({
        key: operationId(),
        name: file.name,
        bytes: file.size,
        file,
      })),
    ]);
  }
  const [error, setError] = useState(() => {
    const record = unconfirmedSends.get(key);
    return record && "failure" in record ? retryMessage(record.failure) : "";
  });

  useLayoutEffect(() => () => preparing.current?.abort(), []);

  const applyDraft = useEffectEvent((draft: RefreshDraft, id: string) => {
    attempt.current = draft.attempt;
    if (draft.attempt) {
      const failure = persistPending(key, draft.attempt)
        ? "retry"
        : "retry-unsaved";
      // Keep the original operation alive on a SPA remount even if there was
      // only enough session storage for the short refresh handoff pointer.
      unconfirmedSends.set(key, { message: draft.attempt, failure });
      setError(retryMessage(failure));
    }
    setText(draft.text);
    setFiles(draft.files);
    onRestoreReply?.(draft.replyId);
    setRestored(id);
    setRecovering(null);
  });

  useEffect(() => {
    if (recovering !== "loading" || !initialRefreshDraft) return;
    let cancelled = false;
    void loadRefreshDraft(initialRefreshDraft).then(
      (draft) => {
        if (!cancelled) applyDraft(draft, initialRefreshDraft);
      },
      () => {
        if (!cancelled) setRecovering("failed");
      },
    );
    return () => {
      cancelled = true;
    };
  }, [initialRefreshDraft, recovering]);

  useLayoutEffect(() => {
    if (restored && editingLocked) editingLocked.current = false;
  }, [restored, editingLocked]);

  useEffect(() => {
    if (restored) void discardRefreshDraft(restored).catch(() => {});
  }, [restored]);

  function abandonRestore() {
    if (initialRefreshDraft)
      void discardRefreshDraft(initialRefreshDraft).catch(() => {});
    if (editingLocked) editingLocked.current = false;
    setRecovering(null);
  }

  function cancelRefresh() {
    preparing.current?.abort();
    if (editingLocked) editingLocked.current = false;
    setRefreshing(false);
  }

  async function refreshWeb() {
    if (!editingLocked || editingLocked.current || sending || isMainSendBusy())
      return;
    if (composing.current) {
      setError("请先完成当前文字输入，再刷新。");
      return;
    }
    const controller = new AbortController();
    preparing.current = controller;
    editingLocked.current = true;
    setRefreshing(true);
    setError("");
    const href = window.location.href;
    let id: string | undefined;
    const saveFailed =
      "为避免丢失草稿，暂未刷新。暂时无法保存草稿，请稍后重试。";
    let failure = saveFailed;
    try {
      const record = unconfirmedSends.get(key);
      // A send started before a route change can fail after this Composer
      // mounted. Hand off its full draft only if the replacement editor is
      // still untouched. A different local draft takes precedence.
      const lateFailure =
        !draftEdited?.current &&
        !text &&
        !replyId &&
        !files.length &&
        !attempt.current &&
        record &&
        "failure" in record
          ? record.message
          : undefined;
      const draft = lateFailure
        ? {
            text: lateFailure.text,
            replyId: lateFailure.reply_to ?? null,
            files: pendingFiles(lateFailure),
            attempt: lateFailure,
          }
        : { text, replyId, files, attempt: record?.message ?? attempt.current };
      if (draft.text || draft.replyId || draft.files.length || draft.attempt)
        id = await saveRefreshDraft(draft);
      controller.signal.throwIfAborted();
      failure =
        "为避免丢失草稿，暂未刷新。当前无法确认新版能恢复草稿，请稍后再试。";
      if (!(await update.confirm(controller.signal)))
        throw new Error("Incompatible Web version");
      if (isMainSendBusy()) {
        failure = "没有刷新。请等当前消息发送完成，再刷新。";
        throw new Error("Send in progress");
      }
      if (window.location.href !== href) throw new Error("Page changed");
      failure = saveFailed;
      if (id) armRefreshDraft(id);
      window.location.reload();
    } catch {
      if (id) void discardRefreshDraft(id).catch(() => {});
      if (!controller.signal.aborted) {
        editingLocked.current = false;
        setRefreshing(false);
        setError(failure);
      }
    } finally {
      if (preparing.current === controller) preparing.current = null;
    }
  }

  const finishSend = useEffectEvent(
    (outcome: SendOutcome, sent: PendingMessage) => {
      if (outcome === "received") {
        attempt.current = null;
        setFiles([]);
        setText("");
        onSent(sent.reply_to ?? null);
      } else {
        setError(retryMessage(outcome));
      }
      setDelivery(undefined);
    },
  );

  useEffect(() => {
    if (!delivery) return;
    let mounted = true;
    void delivery.receipt.then((outcome) => {
      if (mounted) finishSend(outcome, delivery.message);
    });
    return () => {
      mounted = false;
    };
  }, [delivery]);

  const finishUpload = useEffectEvent(
    (upload: IssueUpload, result: Awaited<IssueUpload["receipt"]>) => {
      setFiles([...upload.files]);
      if ("delivery" in result) {
        attempt.current = result.delivery.message;
        setDelivery(result.delivery);
      } else {
        setError(result.error);
      }
      setIssueUpload(undefined);
    },
  );

  useEffect(() => {
    if (!issueUpload) return;
    let mounted = true;
    void issueUpload.receipt.then((result) => {
      if (mounted) finishUpload(issueUpload, result);
    });
    return () => {
      mounted = false;
    };
  }, [issueUpload]);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const value = text.trim();
    const record = unconfirmedSends.get(key);
    if (
      (!value && !files.length) ||
      uploadingNow.current ||
      sending ||
      editingLocked?.current ||
      (mainComposer && isMainSendBusy()) ||
      issueUploads.get(key)?.pending ||
      (record && "receipt" in record)
    )
      return;
    const previous = record?.message ?? attempt.current;
    if (issue && files.length) {
      setError("");
      setIssueUpload(
        startIssueUpload(key, issue, chatId, value, replyId, files, previous),
      );
      return;
    }
    uploadingNow.current = true;
    if (mainComposer) setMainSendBusy(true);
    setUploading(true);
    setError("");
    let active: ActiveSend | undefined;
    try {
      const staged = await stageFiles(files, (index, file) => {
        setFiles((current) =>
          current.map((entry, i) => (i === index ? file : entry)),
        );
      });
      const message = attachmentMessage(value, replyId, staged, previous);
      attempt.current = message;
      active = startMessageSend(key, message, issue, chatId);
      setDelivery(active);
    } catch (reason) {
      setError(`附件尚未发送：${errorText(reason)}`);
    } finally {
      if (mainComposer) {
        if (active) void active.receipt.then(() => setMainSendBusy(false));
        else setMainSendBusy(false);
      }
      uploadingNow.current = false;
      setUploading(false);
    }
  }

  const editor = (
    <textarea
      ref={textarea}
      aria-label={issue ? "发消息给负责人" : "发消息给 Tend"}
      placeholder={issue ? "发消息给负责人…" : "发消息给 Tend…"}
      value={text}
      rows={2}
      readOnly={sending || draftBusy}
      onChange={(event) => {
        markEdited();
        setText(event.target.value);
      }}
      onCompositionStart={() => {
        composing.current = true;
      }}
      onCompositionEnd={() => {
        composing.current = false;
      }}
      onPaste={
        acceptsFiles
          ? (event) => {
              const pasted = Array.from(event.clipboardData.files);
              if (pasted.length) {
                event.preventDefault();
                selectFiles(pasted);
              }
            }
          : undefined
      }
      onKeyDown={(event) => {
        if (
          event.key === "Enter" &&
          !event.shiftKey &&
          !event.nativeEvent.isComposing
        ) {
          event.preventDefault();
          event.currentTarget.form?.requestSubmit();
        }
      }}
    />
  );

  return (
    <footer ref={dock} className="dock">
      <div className="lane">
        {(refreshing || (update.available && !recovering)) && (
          <div className="web-update">
            <span role="status">
              {refreshing ? "正在保存草稿…" : "发现 Web 新版本"}
            </span>
            <button
              type="button"
              className="text-button"
              disabled={sending || mainBusy || refreshing}
              onClick={() => void refreshWeb()}
            >
              保留草稿并刷新
            </button>
            <button
              type="button"
              className="text-button"
              onClick={refreshing ? cancelRefresh : update.dismiss}
            >
              {refreshing ? "取消刷新" : "稍后"}
            </button>
          </div>
        )}
        {recovering && (
          <div className="web-update">
            {recovering === "loading" ? (
              <span role="status">正在恢复刷新前的草稿…</span>
            ) : (
              <>
                <span role="alert">暂时无法恢复草稿。</span>
                <button
                  type="button"
                  className="text-button"
                  onClick={() => setRecovering("loading")}
                >
                  重试恢复
                </button>
                <button
                  type="button"
                  className="text-button"
                  onClick={abandonRestore}
                >
                  放弃恢复
                </button>
              </>
            )}
          </div>
        )}
        {error && (
          <p className="error composer-error" role="alert">
            {error}
          </p>
        )}
        {onExpand && (
          <button
            className="main-composer-expand"
            type="button"
            onClick={onExpand}
          >
            发消息…
          </button>
        )}
        <form
          className={dragging ? "composer composer-dragging" : "composer"}
          onSubmit={submit}
          onDragOver={
            issue
              ? (event) => {
                  if (!event.dataTransfer.types.includes("Files")) return;
                  event.preventDefault();
                  const available = !sending && !draftBusy;
                  event.dataTransfer.dropEffect = available ? "copy" : "none";
                  setDragging(available);
                }
              : undefined
          }
          onDragLeave={
            issue
              ? (event) => {
                  if (
                    !(event.relatedTarget instanceof Node) ||
                    !event.currentTarget.contains(event.relatedTarget)
                  )
                    setDragging(false);
                }
              : undefined
          }
          onDrop={
            issue
              ? (event) => {
                  if (!event.dataTransfer.types.includes("Files")) return;
                  event.preventDefault();
                  setDragging(false);
                  selectFiles(Array.from(event.dataTransfer.files));
                }
              : undefined
          }
        >
          {replyId && (
            <div className="composer-reply">
              <span>回复：{replyText ?? "原问题"}</span>
              <button
                className="text-button"
                type="button"
                onClick={onCancelReply}
                disabled={sending || draftBusy}
              >
                取消引用
              </button>
            </div>
          )}
          {files.length > 0 && (
            <ul className="composer-files" aria-label="待发送附件">
              {files.map((item) => (
                <li key={item.key}>
                  {issue && <ComposerFileThumbnail file={item} />}
                  <span>{item.name}</span>
                  {issue && item.bytes !== undefined && (
                    <small className="composer-file-size">
                      {fileSize(item.bytes)}
                    </small>
                  )}
                  <button
                    type="button"
                    aria-label={`移除 ${item.name}`}
                    disabled={sending || draftBusy}
                    onClick={() => {
                      markEdited();
                      setFiles((items) =>
                        items.filter((file) => file.key !== item.key),
                      );
                    }}
                  >
                    ×
                  </button>
                </li>
              ))}
            </ul>
          )}
          {editor}
          <div
            className={
              acceptsFiles
                ? "compose-actions compose-actions-main"
                : "compose-actions"
            }
          >
            {acceptsFiles && (
              <>
                <input
                  ref={filePicker}
                  type="file"
                  accept={issue ? issueFileAccept : undefined}
                  multiple
                  hidden
                  aria-label="选择附件"
                  onChange={(event) => {
                    selectFiles(Array.from(event.target.files ?? []));
                    event.target.value = "";
                  }}
                />
                <button
                  type="button"
                  className="attach-file"
                  disabled={sending || draftBusy}
                  onClick={() => filePicker.current?.click()}
                >
                  <svg
                    aria-hidden="true"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.7"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  >
                    <path d="m8 13 7.8-7.8a3.5 3.5 0 0 1 5 5l-10 10a5.5 5.5 0 0 1-7.8-7.8l10-10" />
                    <path d="m8 13 7-7a1.6 1.6 0 0 1 2.3 2.3l-7 7a1.6 1.6 0 0 1-2.3-2.3Z" />
                  </svg>
                  添加图片或文件
                </button>
              </>
            )}
            {uploading ? (
              <span role="status">正在上传附件…</span>
            ) : (
              <span className="composer-shortcut">
                Enter 发送 · Shift+Enter 换行
              </span>
            )}
            <button
              type="submit"
              className="send"
              aria-label="发送"
              disabled={
                sending ||
                mainBusy ||
                draftBusy ||
                (!text.trim() && !files.length)
              }
            >
              <svg
                aria-hidden="true"
                viewBox="0 0 20 20"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.65"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <path d="M10 15.5v-11m-4.5 4.5L10 4.5 14.5 9" />
              </svg>
            </button>
          </div>
        </form>
      </div>
    </footer>
  );
}

export function Chat({
  issue,
  chatId,
  onReachable,
  detail,
}: {
  issue?: string;
  chatId: string;
  onReachable: (online: boolean) => void;
  detail?: {
    overviewLoaded: boolean;
    header: ReactNode;
    work: ReactNode;
    properties: ReactNode;
    toolbar?: ReactNode;
    refresh?: number;
    structured?: boolean;
  };
}) {
  const [messages, setMessages] = useState<Message[]>([]);
  const [activeCommentary, setActiveCommentary] =
    useState<Page["active_commentary"]>();
  const [titleChanges, setTitleChanges] = useState<IssueTitleChange[]>([]);
  const [titleError, setTitleError] = useState("");
  const titleChangesRef = useRef<IssueTitleChange[]>([]);
  const titleOlderCursor = useRef<number | null | undefined>(undefined);
  const titleGaps = useRef<TitleHistoryGap[]>([]);
  const titleFetch = useRef<AbortController | null>(null);
  const [receiptSnapshot, setReceiptSnapshot] = useState<ReceiptSnapshot>();
  const [mainQueue, setMainQueue] = useState<Page["main_queue"]>();
  const [latestIds, setLatestIds] = useState(() => new Set<string>());
  const [sourceChat, setSourceChat] = useState(chatId);
  const [directOrigin, setDirectOrigin] = useState(false);
  const [chatKind, setChatKind] = useState<Page["chat_kind"] | "missing">();
  const ordinaryLink = !issue && chatId !== "main";
  const canCompose = !ordinaryLink;
  const showLineTimes = issue !== undefined || chatKind === "main";
  const [canonicalIssue, setCanonicalIssue] = useState<string>();
  const issueLoaded = useRef(false);
  const activitySnapshot = useRef<number | undefined>(undefined);
  const changeVersion = useRef<number | undefined>(undefined);
  const removedActivity = useRef(new Set<number>());
  const visibleHistory = (rows: Message[]) =>
    rows.filter(
      ({ delivery }) =>
        !delivery ||
        !removedActivity.current.has(delivery.activity_seq ?? delivery.seq),
    );
  const numericRoute = issue !== undefined && /^#?[1-9][0-9]*$/.test(issue);
  const [awaitingStart, setAwaitingStart] = useState(false);
  const [legacyBefore, setBefore] = useState<number | null | undefined>(
    undefined,
  );
  const [activityRanges, setActivityRanges] = useState<
    ReturnType<typeof addActivityRange>
  >([]);
  const before = activityRanges.length
    ? activityRanges[0].cursor
    : legacyBefore;
  const [historyMode, setHistoryMode] = useState<"manual" | "anchor" | null>(
    null,
  );
  const [refresh, setRefresh] = useState(0);
  const [error, setError] = useState("");
  const [historyError, setHistoryError] = useState("");
  const [anchorError, setAnchorError] = useState("");
  const [replyId, setReplyId] = useState(() => pendingReply(chatId, issue));
  const mainChat = !issue && chatId === "main";
  const [initialRefreshDraft] = useState(() =>
    mainChat ? refreshDraftId() : null,
  );
  const editingLocked = useRef(!!initialRefreshDraft);
  const draftEdited = useRef(false);
  const textarea = useRef<HTMLTextAreaElement>(null);
  const timeline = useRef<HTMLElement>(null);
  const dock = useRef<HTMLElement>(null);
  const { beforePosition, focusEditor } = useMainChatComposer(
    mainChat,
    timeline,
    dock,
    textarea,
  );
  const mainChatEtag = useRef<string | undefined>(undefined);
  const requestRefresh = useCallback(
    () => setRefresh((value) => value + 1),
    [],
  );
  const replyToMessage = useCallback(
    (question: Message) => {
      if (editingLocked.current) return;
      if (mainChat) draftEdited.current = true;
      setReplyId(question.id);
      focusEditor();
    },
    [focusEditor, mainChat],
  );
  const follow = useRef(!detail);
  const [anchor, setAnchor] = useState(messageAnchor);
  const handledAnchor = useRef("");
  const seekingAnchor = historyMode === "anchor";
  const readyForAnchor = detail?.overviewLoaded ?? true;
  const detailRefresh = detail?.refresh;
  const historyRequest = useRef<AbortController | null>(null);
  const preserve = useRef<{ top: number; height: number } | null>(null);

  useEffect(() => {
    function cancelHistory() {
      historyRequest.current?.abort();
      historyRequest.current = null;
    }
    function followHash() {
      handledAnchor.current = "";
      cancelHistory();
      setHistoryMode(null);
      setHistoryError("");
      setAnchorError("");
      setAnchor(messageAnchor());
    }
    window.addEventListener("hashchange", followHash);
    return () => {
      window.removeEventListener("hashchange", followHash);
      cancelHistory();
    };
  }, []);

  const applyTitlePage = useEffectEvent(
    (
      page: IssueTitleHistory,
      kind: TitleHistoryPageKind,
      gapTarget?: number,
    ) => {
      const result = applyTitleHistoryPage(
        titleChangesRef.current,
        { older: titleOlderCursor.current, gaps: titleGaps.current },
        page,
        kind,
        gapTarget,
      );
      titleChangesRef.current = result.changes;
      titleOlderCursor.current = result.state.older;
      titleGaps.current = result.state.gaps;
      setTitleChanges(result.changes);
    },
  );

  useEffect(() => {
    titleFetch.current?.abort();
    titleFetch.current = null;
    titleChangesRef.current = [];
    titleOlderCursor.current = undefined;
    titleGaps.current = [];
    setTitleChanges([]);
    setTitleError("");
    return () => {
      titleFetch.current?.abort();
      titleFetch.current = null;
    };
  }, [issue]);

  useEffect(() => {
    return pollChat(
      async (signal) => {
        try {
          let page: Page;
          if (mainChat) {
            const result = await readMainChatPage(signal, mainChatEtag.current);
            if (signal.aborted) return;
            if (!result) {
              setError("");
              onReachable(true);
              return;
            }
            page = result.page;
            setMainQueue(page.main_queue);
            mainChatEtag.current = result.etag;
          } else {
            page = await readMessages(undefined, signal, issue, chatId, {
              dialogue: !!issue && !issueLoaded.current,
            });
          }
          if (signal.aborted) return;
          if (issue && page.title_history)
            applyTitlePage(page.title_history, "latest");
          let incoming = page.messages;
          const removed = new Set<number>();
          if (
            issue &&
            changeVersion.current != null &&
            page.activity_version != null
          ) {
            if (changeVersion.current !== page.activity_version) {
              // Apply a whole refresh together: an intermediate delta page can
              // still describe a Run that stopped before the most recent page.
              let since = changeVersion.current;
              const changed = new Map<number, Message>();
              for (;;) {
                const delta = await readMessages(
                  undefined,
                  signal,
                  issue,
                  chatId,
                  { since },
                );
                if (signal.aborted) return;
                for (const id of delta.removed_entries ?? []) {
                  changed.delete(id);
                  removed.add(id);
                }
                for (const row of delta.messages) {
                  const entry = row.delivery!;
                  const id = entry.activity_seq ?? entry.seq;
                  changed.set(id, row);
                  removed.delete(id);
                }
                since = delta.activity_version!;
                if (!delta.more_changes) break;
              }
              for (const id of changed.keys())
                removedActivity.current.delete(id);
              for (const id of removed) removedActivity.current.add(id);
              incoming = [...page.messages, ...changed.values()];
              changeVersion.current = since;
            }
          } else if (issue) {
            setActivityRanges((prior) => addActivityRange(prior, page));
            activitySnapshot.current = page.activity_version;
            changeVersion.current = page.activity_version;
          }
          const visible = (rows: Message[]) =>
            removed.size
              ? rows.filter(
                  ({ delivery }) =>
                    !delivery ||
                    !removed.has(delivery.activity_seq ?? delivery.seq),
                )
              : rows;
          if (issue) setActiveCommentary(page.active_commentary);
          setMessages((current) =>
            mainChat
              ? mergeMainChatMessages(current, page.messages)
              : mergeMessages(visible(current), visible(incoming)),
          );
          const observedMs = performance.now();
          setReceiptSnapshot((previous) =>
            reconcileReceipts(previous, page.receipts, observedMs),
          );
          if (!issue)
            setLatestIds((current) => {
              const ids = page.messages.map(({ id }) => id);
              return mainChat &&
                ids.length === current.size &&
                ids.every((id) => current.has(id))
                ? current
                : new Set(ids);
            });
          setBefore((cursor) =>
            cursor === undefined ? page.next_before : cursor,
          );
          setError("");
          if (issue && !issueLoaded.current) {
            issueLoaded.current = true;
            const id = page.issue_id ?? issue;
            setCanonicalIssue(id);
            if (id !== issue) {
              const savedReply = pendingReply(chatId, id);
              setReplyId((current) => current ?? savedReply);
            }
          }
          setSourceChat(page.chat_id || chatId);
          setDirectOrigin(page.direct_origin === true);
          setChatKind(page.chat_kind);
          setAwaitingStart(page.awaiting_start === true);
          onReachable(true);
        } catch (error) {
          if (!signal.aborted) {
            if (
              ordinaryLink &&
              error instanceof ApiRequestError &&
              error.status === 404
            ) {
              setChatKind("missing");
              setError("");
              onReachable(true);
              return false;
            } else {
              setError(errorText(error));
              onReachable(false);
            }
          }
        }
      },
      1500,
      mainChat,
    );
  }, [
    issue,
    chatId,
    mainChat,
    ordinaryLink,
    refresh,
    detailRefresh,
    onReachable,
  ]);

  // Title history has its own bounded cursor. Fill a gap left by a latest page
  // that jumped past the known range first; otherwise extend older history
  // only when the loaded conversation reaches older than the oldest rename.
  // This keeps normal page polling at one request and never copies a rename
  // into the message ledger.
  useEffect(() => {
    if (!issue || titleFetch.current) return;
    let kind: TitleHistoryPageKind;
    let cursor: number | null | undefined;
    const gap = titleGaps.current[0];
    if (gap) {
      kind = "gap";
      cursor = gap.cursor;
    } else {
      const older = titleOlderCursor.current;
      if (older == null) return;
      let oldestMessage: number | null = null;
      for (const message of messages) {
        if (message.title_change) continue;
        const time = messageTimelineTime(message);
        if (time === null) continue;
        oldestMessage =
          oldestMessage === null ? time : Math.min(oldestMessage, time);
      }
      if (oldestMessage === null) return;
      const oldestChange = titleChanges.reduce(
        (oldest, change) => Math.min(oldest, change.changed_at),
        Number.POSITIVE_INFINITY,
      );
      if (oldestChange < oldestMessage) return;
      kind = "older";
      cursor = older;
    }
    if (cursor == null) return;
    const controller = new AbortController();
    titleFetch.current = controller;
    void readIssueTitleHistory(issue, cursor, controller.signal)
      .then((history) => {
        if (controller.signal.aborted) return;
        applyTitlePage(history, kind, gap?.target);
        setTitleError("");
      })
      .catch(() => {
        if (!controller.signal.aborted) setTitleError("暂时无法读取更早的改名");
      })
      .finally(() => {
        if (titleFetch.current === controller) titleFetch.current = null;
      });
  }, [issue, messages, titleChanges]);

  useLayoutEffect(() => {
    const element = timeline.current;
    if (!element) return;
    if (anchor && handledAnchor.current !== anchor && readyForAnchor) {
      const target = document.getElementById(`message-${anchor}`);
      if (target) {
        handledAnchor.current = anchor;
        setAnchorError("");
        follow.current = false;
        preserve.current = null;
        beforePosition(true);
        revealTimelineAnchor(target);
        return;
      }
    }
    if (preserve.current) {
      beforePosition();
      element.scrollTop =
        preserve.current.top + element.scrollHeight - preserve.current.height;
      preserve.current = null;
    } else if (
      follow.current &&
      (!anchor || handledAnchor.current === anchor)
    ) {
      if (
        mainChat ||
        element.scrollHeight - element.clientHeight - element.scrollTop > 1
      )
        beforePosition(true);
      element.scrollTop = element.scrollHeight;
    }
  }, [messages, readyForAnchor, anchor, timeline, beforePosition, mainChat]);

  const loadHistory = useCallback(
    async (before: number | null, target?: string, gap?: ActivityGap) => {
      // Manual loads and anchor searches exclusively own the same cursor.
      if (historyRequest.current) return;
      const controller = new AbortController();
      const { signal } = controller;
      const snapshot = activitySnapshot.current;
      historyRequest.current = controller;
      setHistoryMode(target ? "anchor" : "manual");
      if (!target) setHistoryError("");
      const history: Message[][] = [];
      let nextBefore = before;
      async function read(cursor: number) {
        const page = await readMessages(cursor, signal, issue, chatId, {
          snapshot,
          after: gap?.after,
        });
        if (signal.aborted) return undefined;
        return gap ? limitActivityGap(page, gap) : page;
      }
      function accept(page: Page, requested: number) {
        history.push(page.messages);
        nextBefore = page.next_before;
        if (issue)
          setActivityRanges((prior) =>
            gap
              ? addActivityGapPage(prior, page, gap)
              : addActivityRange(prior, page, requested),
          );
      }
      try {
        if (target) {
          let snapshotAnchor: number | null = null;
          if (issue) {
            const location = await readIssueDeliveryAnchor(
              issue,
              target,
              signal,
              snapshot,
            );
            if (signal.aborted) return;
            snapshotAnchor = location?.before ?? null;
            if (location?.message_id && location.message_id !== target) {
              // Keep the external permalink but focus the original representative.
              target = location.message_id;
              setAnchor(target);
            }
          }
          const wanted = target;
          const found = await seekHistoryAnchor(
            before,
            snapshotAnchor,
            wanted,
            read,
            () =>
              handledAnchor.current === wanted ||
              document.getElementById(`message-${wanted}`) !== null,
            accept,
          );
          if (!found && !signal.aborted)
            setAnchorError("没有找到链接指向的原消息。");
        } else if (before !== null) {
          const page = await read(before);
          if (page) accept(page, before);
        }
      } catch (error) {
        if (!signal.aborted) {
          if (target && handledAnchor.current !== target) {
            setAnchorError(errorText(error));
          } else if (!target) {
            setHistoryError(errorText(error));
          }
        }
      } finally {
        if (historyRequest.current === controller) {
          if (history.length > 0) {
            if (!target && !gap && timeline.current) {
              preserve.current = {
                top: timeline.current.scrollTop,
                height: timeline.current.scrollHeight,
              };
            }
            const earlier = history.reverse().flat();
            setMessages((current) =>
              mergeMessages(current, visibleHistory(earlier), true),
            );
            if (!gap) setBefore(nextBefore);
          }
          historyRequest.current = null;
          setHistoryMode(null);
        }
      }
    },
    [issue, chatId, timeline],
  );

  useEffect(() => {
    if (
      !anchor ||
      !readyForAnchor ||
      before === undefined ||
      handledAnchor.current === anchor ||
      historyMode ||
      anchorError
    )
      return;
    if (before === null && !issue) {
      setAnchorError("没有找到链接指向的原消息。");
    } else {
      void loadHistory(before, anchor);
    }
  }, [
    anchor,
    readyForAnchor,
    before,
    historyMode,
    anchorError,
    loadHistory,
    issue,
  ]);

  const runSummaries = new Map<string, string>();
  const byId = new Map<string, Message>();
  const linkedReplies = new Map<string, Set<string>>();
  for (const message of messages) {
    if (
      message.issue?.kind === "agent" &&
      message.issue.run_id &&
      message.text.trim()
    )
      runSummaries.set(message.issue.run_id, message.text);
    byId.set(message.id, message);
    for (const alias of message.delivery?.aliases ?? [])
      byId.set(alias, { ...message, id: alias });
    if (
      !issue &&
      chatId === "main" &&
      message.author === "router" &&
      message.reply_to &&
      message.issue_ids?.length
    ) {
      const linked = linkedReplies.get(message.reply_to) ?? new Set<string>();
      for (const id of message.issue_ids) linked.add(id);
      linkedReplies.set(message.reply_to, linked);
    }
  }
  const orderedMessages = titleTimelineMessages(messages, titleChanges);
  const timelineMessages = issue
    ? markTimelineMirrors(orderedMessages)
    : orderedMessages;
  const gapRows = activityGapRows(activityRanges, timelineMessages);
  const imageGrouping = groupImageMessages(timelineMessages, byId, gapRows);
  const groupsByFirst = new Map(
    imageGrouping.groups.map((group) => [group.messages[0]?.id, group]),
  );
  function receiptLines(receipts: readonly TimedReceipt[] | undefined) {
    if (!receiptSnapshot || !receipts?.length) return undefined;
    return (
      <ReceiptLines
        receipts={receipts}
        observedMs={receiptSnapshot.observedMs}
      />
    );
  }
  function allReceipts(message: Message) {
    if (!message.delivery && !receiptSnapshot?.byAnchor.has(message.id))
      return undefined;
    const openedIssue = canonicalIssue ?? issue;
    return (
      <>
        <TimelineAliases message={message} />
        {message.delivery?.event?.fact.type === "review_round" && (
          <details className="issue-delivery-original">
            <summary>审阅候选与范围</summary>
            <p>候选 · {String(message.delivery.event.fact.candidate)}</p>
            <p>范围 · {String(message.delivery.event.fact.scope)}</p>
          </details>
        )}
        {message.delivery && openedIssue && (
          <DeliveryReceipts delivery={message.delivery} issue={openedIssue} />
        )}
        {receiptLines(receiptSnapshot?.byAnchor.get(message.id))}
      </>
    );
  }
  let lastUser: string | null = null;
  const rows = timelineMessages.map((message) => {
    if (message.title_change) {
      return (
        <IssueTitleChangeEvent
          key={message.id}
          change={message.title_change}
          source={message.delivery?.event?.source_issue}
          current={canonicalIssue ?? issue}
        >
          {allReceipts(message)}
        </IssueTitleChangeEvent>
      );
    }
    const reply =
      canCompose && message.delivery?.message_in_scope !== false
        ? replyToMessage
        : undefined;
    const imageGroup = groupsByFirst.get(message.id);
    if (imageGroup) {
      const first = imageGroup.messages[0];
      const detail = first?.issue;
      const descendant =
        !!detail && detail.issue_id !== (canonicalIssue ?? issue);
      return (
        <ImageGalleryRow
          key={`gallery-${message.id}`}
          group={imageGroup}
          descendant={descendant}
          onReply={detail && first && reply ? () => reply(first) : undefined}
          receipts={imageGroup.messages.map((item) => (
            <div key={item.id}>{allReceipts(item)}</div>
          ))}
        />
      );
    }
    if (imageGrouping.groupedIds.has(message.id)) return null;
    if (message.approval) {
      const { decision, issue_id, report_title } = message.approval;
      const blocked = approvalBlockedText(message);
      return (
        <li
          className="approval-event"
          id={`message-${message.id}`}
          key={message.id}
        >
          <span className="approval-icon" aria-hidden="true">
            ✓
          </span>
          <strong>你批准了 v{decision.version}</strong>
          {blocked && <span className="approval-blocked">{blocked}</span>}
          <span className="detail-muted">{report_title}</span>
          <DecisionTime time={decision.decided_at} />
          {message.issue && (
            <span>
              {message.issue.author} · {message.text}
            </span>
          )}
          {issue_id !== (canonicalIssue ?? issue) && (
            <a href={issueLink(issue_id)}>来源 Issue</a>
          )}
          {allReceipts(message)}
        </li>
      );
    }
    const openedIssue = canonicalIssue ?? issue;
    const unit = issueDisplayUnit(message);
    if (
      message.issue?.kind !== "run" &&
      message.delivery?.run_clock &&
      openedIssue
    ) {
      const { run_clock: clock, event } = message.delivery;
      return (
        <RunRow
          key={message.id}
          id={message.id}
          run={clock.run}
          author={String(event?.fact.agent ?? "Runner")}
          clock={clock}
          hasTrace={!event?.fact.thread}
          evidence={
            <IssueActivityRow
              delivery={message.delivery}
              issue={openedIssue}
              id={`${message.id}-evidence`}
              embedded
            />
          }
        >
          <TimelineAliases message={message} />
        </RunRow>
      );
    }
    if (
      !message.issue &&
      message.delivery?.event?.kind === "activity" &&
      openedIssue
    ) {
      return (
        <IssueActivityRow
          key={message.id}
          delivery={message.delivery}
          issue={openedIssue}
          id={message.id}
          aliases={message.delivery.aliases}
          substantive={unit === "dialogue"}
          milestone={unit === "milestone"}
          anomaly={unit !== "dialogue" && Boolean(eventAnomaly(message))}
        />
      );
    }
    if (!message.issue && message.delivery && openedIssue) {
      return (
        <IssueDeliveryRow
          key={message.delivery.seq}
          delivery={message.delivery}
          issue={openedIssue}
          id={message.id}
          aliases={message.delivery.aliases}
          unit={unit}
          anomaly={unit !== "dialogue" && Boolean(eventAnomaly(message))}
        />
      );
    }
    const detail = message.issue;
    const descendant =
      !!detail && detail.issue_id !== (canonicalIssue ?? issue);
    if (detail?.kind === "takeover") {
      return (
        <IssueTakeoverEvent
          key={message.id}
          message={detail}
          descendant={descendant}
        >
          {allReceipts(message)}
        </IssueTakeoverEvent>
      );
    }
    if (detail?.kind === "run" && detail.run_id) {
      return (
        <RunRow
          key={message.id}
          id={message.id}
          run={detail.run_id}
          clock={message.delivery?.run_clock}
          summary={runSummaries.get(detail.run_id)}
          commentary={message.commentary}
          liveText={
            activeCommentary?.run_id === detail.run_id
              ? activeCommentary.text
              : undefined
          }
          author={detail.author}
          agentLink={detail.agent_link}
          agentPreview={detail.agent_preview}
          createdAt={message.created_at ?? detail.created_at}
          issue={
            descendant
              ? issueTitle(detail.issue_title, detail.short_number)
              : undefined
          }
        >
          <TimelineAliases message={message} />
          <IssueReviewReceipts run={detail} />
        </RunRow>
      );
    }
    const source = message.reply_to ? byId.get(message.reply_to) : undefined;
    const showReference = Boolean(issue) || message.reply_to !== lastUser;
    if (message.author === "user") lastUser = message.id;
    if (detail?.native_reply) {
      return (
        <IssueAgentReply
          key={message.id}
          message={detail}
          nativeReply={detail.native_reply}
          artifacts={message.artifacts}
          descendant={descendant}
          messagesById={byId}
          onReply={reply && (() => reply(message))}
          receipts={allReceipts(message)}
        />
      );
    }
    return (
      <MessageRow
        key={message.id}
        message={message}
        source={source}
        linkedReplyIssues={linkedReplies.get(message.id)}
        receiptLabel={mainReceipt(message, mainChat ? mainQueue : undefined)}
        showReference={showReference}
        sourceChat={sourceChat}
        directOrigin={directOrigin}
        descendant={descendant}
        onRefresh={requestRefresh}
        historical={!latestIds.has(message.id)}
        onReply={reply}
        receipts={allReceipts(message)}
      />
    );
  });

  const discussion = (
    <>
      {detail && (
        <div className="detail-section-heading">
          <h2 id="issue-discussion">Issue 动态</h2>
        </div>
      )}
      {detail?.work}
      {(before != null || seekingAnchor) && (
        <button
          className="text-button older-messages"
          type="button"
          disabled={historyMode !== null}
          onClick={() => {
            if (before != null && !historyMode) void loadHistory(before);
          }}
        >
          {seekingAnchor
            ? "正在定位原消息…"
            : historyMode === "manual"
              ? "正在读取…"
              : "读取更早的消息"}
        </button>
      )}
      {(error || historyError || anchorError) && (
        <p className="error" role="alert">
          {error || historyError || anchorError}
        </p>
      )}
      {titleError && (
        <p className="detail-muted" role="status">
          {titleError}
        </p>
      )}
      <ol aria-label="对话记录" className="messages">
        {issue ? (
          <IssueTimelineRows
            messages={timelineMessages}
            rows={rows}
            gaps={gapRows}
            anchor={anchor}
            loading={historyMode !== null}
            onLoadGap={(gap) => void loadHistory(gap.before, undefined, gap)}
          />
        ) : (
          rows
        )}
        {activeCommentary &&
          !timelineMessages.some(
            (message) =>
              message.delivery?.run_clock?.run === activeCommentary.run_id ||
              (message.issue?.kind === "run" &&
                message.issue.run_id === activeCommentary.run_id),
          ) && (
            <li className="run-row">
              <LiveCommentary text={activeCommentary.text} />
            </li>
          )}
      </ol>
    </>
  );

  const archived = chatKind === "archived";
  const accessNotice = (
    <div className="chat-access" role="status">
      <div>
        <strong>
          {archived
            ? "此对话已归档"
            : chatKind === "missing"
              ? "找不到此对话"
              : "此链接不能发起新的普通对话"}
        </strong>
        <p>
          {archived
            ? "此处仅供查看历史。原有回报仍会送达这里。"
            : "新的普通消息请在默认主对话发送。"}
        </p>
      </div>
      <a href={chatLink("main")}>返回默认主对话</a>
    </div>
  );

  return (
    <ChatTimeScope enabled={showLineTimes}>
      {detail?.toolbar}
      <main
        ref={timeline}
        className="timeline"
        data-issue-detail={detail ? "" : undefined}
        data-main-chat={mainChat ? "" : undefined}
        data-line-times={showLineTimes ? "" : undefined}
        onScroll={(event) => {
          const view = event.currentTarget;
          follow.current =
            view.scrollHeight - view.scrollTop - view.clientHeight < 36;
        }}
      >
        {detail ? (
          <div className="issue-detail" data-proposal={detail.structured}>
            <div className="issue-detail-summary">{detail.header}</div>
            <section
              className="issue-discussion"
              aria-labelledby="issue-discussion"
            >
              {discussion}
            </section>
            {detail.properties && (
              <aside
                id="issue-properties"
                aria-label="工作属性"
                className="issue-properties"
              >
                {detail.properties}
              </aside>
            )}
          </div>
        ) : (
          <div className="lane chat">
            {!canCompose && !archived && accessNotice}
            {discussion}
          </div>
        )}
      </main>
      {!canCompose ? (
        archived && (
          <footer className="dock">
            <div className="lane">{accessNotice}</div>
          </footer>
        )
      ) : awaitingStart ? (
        <footer className="dock">
          <p className="lane board-empty">
            {directOrigin ? (
              "尚未开工。可用 Tend CLI 开始此 Issue。"
            ) : (
              <>
                暂无负责人。可在<a href={chatLink(sourceChat)}>原对话</a>
                中安排工作。
              </>
            )}
          </p>
        </footer>
      ) : !numericRoute || canonicalIssue ? (
        <Composer
          issue={canonicalIssue ?? issue}
          chatId={chatId}
          replyId={replyId}
          replyText={
            replyId
              ? byId.get(replyId)?.text ||
                byId.get(replyId)?.artifacts?.[0]?.name
              : undefined
          }
          textarea={textarea}
          dock={mainChat ? dock : undefined}
          onExpand={mainChat ? focusEditor : undefined}
          editingLocked={mainChat ? editingLocked : undefined}
          draftEdited={mainChat ? draftEdited : undefined}
          initialRefreshDraft={initialRefreshDraft}
          onRestoreReply={setReplyId}
          onCancelReply={() => {
            if (mainChat) draftEdited.current = true;
            setReplyId(null);
          }}
          onSent={(sentReply) => {
            follow.current = true;
            if (mainChat && timeline.current) {
              // The poll may already contain the sent message. A conditional
              // refresh in that case need not produce another layout commit.
              beforePosition(true);
              timeline.current.scrollTop = timeline.current.scrollHeight;
            }
            setReplyId((current) => (current === sentReply ? null : current));
            requestRefresh();
          }}
        />
      ) : null}
    </ChatTimeScope>
  );
}
