import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { ReactNode } from "react";
import { NavIcon } from "./ResourceNavigation";
import {
  discussionLink,
  listDiscussions,
  notifyDiscussionChanged,
} from "./discussionApi";
import type { Discussion } from "./discussionApi";
import {
  feishuCard,
  feishuDiscuss,
  feishuFeed,
  feishuHandoff,
  feishuIgnore,
  feishuIgnoreChat,
  feishuSync,
} from "./feishuApi";
import type {
  FeishuAssessmentUsage,
  FeishuCard,
  FeishuFeed,
  FeishuIgnoredChat,
  FeishuMessage,
  FeishuRelationship,
} from "./feishuApi";
import { navigate, trackPageVisit } from "./navigation";
import { compactTokens, format } from "./tokenDisplay";
import "./feishu-suggestions.css";

const base = "/feishu-suggestions";
const narrowScreen = "(max-width: 760px)";
const isNarrow = () => window.matchMedia(narrowScreen).matches;
function subscribeScreen(update: () => void) {
  const media = window.matchMedia(narrowScreen);
  media.addEventListener("change", update);
  return () => media.removeEventListener("change", update);
}
const detailLink = (id: string) => `${base}?id=${encodeURIComponent(id)}`;
const date = new Intl.DateTimeFormat("zh-CN", {
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});
const stamp = (time: number) => date.format(time * 1000);
const clock = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});
const timeOf = (time: number) => clock.format(time * 1000);
const calendar = new Intl.DateTimeFormat("zh-CN", {
  month: "long",
  day: "numeric",
});

function dayOf(time: number) {
  const value = new Date(time * 1000);
  const now = new Date();
  if (now.toDateString() === value.toDateString()) return "今天";
  now.setDate(now.getDate() - 1);
  if (now.toDateString() === value.toDateString()) return "昨天";
  return value.getFullYear() === now.getFullYear()
    ? calendar.format(value)
    : value.toLocaleDateString("zh-CN");
}

function compareCards(a: FeishuCard, b: FeishuCard) {
  return (
    b.source_at - a.source_at ||
    (a.evidence.id < b.evidence.id
      ? 1
      : a.evidence.id === b.evidence.id
        ? 0
        : -1)
  );
}

function groupByDay(cards: FeishuCard[]) {
  const grouped = new Map<string, FeishuCard[]>();
  for (const card of cards) {
    const day = dayOf(card.source_at);
    const rows = grouped.get(day);
    if (rows) rows.push(card);
    else grouped.set(day, [card]);
  }
  return Array.from(grouped);
}
const errorText = (error: unknown) =>
  error instanceof Error ? error.message : "操作暂时无法完成。";

const tabs = [
  ["open", "待查看"],
  ["resolved", "已解决"],
  ["information", "仅知会"],
  ["ignored", "已忽略"],
] as const;
type Tab = (typeof tabs)[number][0];
function tabOf(item: FeishuCard): Tab {
  if (item.ignored) return "ignored";
  if (item.evidence.assessment?.card?.relationship === "for_information")
    return "information";
  return item.evidence.assessment?.disposition === "resolved"
    ? "resolved"
    : "open";
}

function titleOf(item: FeishuCard) {
  return item.evidence.assessment?.headline || item.evidence.anchor.text.trim();
}

const relationships: Record<FeishuRelationship, string> = {
  requested_of_you: "需要你行动",
  you_committed: "你已承诺",
  someone_else: "他人接手",
  for_information: "仅知会",
  answered: "已答复",
  completed: "已完成",
  withdrawn: "已撤回",
  unclear: "证据不足",
};

const evidenceGaps: Record<string, string> = {
  thread_parent_unreported: "来源未提供可核对的直接回复对象。",
  direct_reference_unavailable:
    "直接回复或引用的原文暂不可读，可能不可访问或不在本会话。",
  direct_reference_outside_observation: "直接引用没有可核实的截止时版本。",
  external_link_not_read: "链接目标未展开，可在主动讨论中补充。",
  message_order_unknown: "部分材料的先后顺序无法核实。",
  pending_pages: "仍有后续分页待查。",
  source_unavailable: "来源暂不可读。",
  identity_unavailable: "当前飞书身份无法核实。",
  version_not_proven_at_cutoff: "部分消息没有可核实的截止时版本。",
  outside_nearby_window: "尚未核实临近窗口以外的群聊。",
  chat_resume_boundary: "会话已恢复，只补读恢复后发出的消息。",
};

function evidenceGap(code: string) {
  return evidenceGaps[code] || "部分来源尚未核实。";
}

const gaps: Record<string, string> = {
  catching_up: "正在分段追赶停扫期间的消息，列表可能尚不完整。",
  interrupted: "上次扫描中断，将从最近成功的位置继续。",
  identity: "本机飞书身份不可用或与配置不符，停扫期间的消息尚未补齐。",
  provider_unavailable: "飞书来源暂时不可读，停扫期间的消息尚未补齐。",
  incomplete_search: "飞书未返回完整搜索结果，存在未补齐的来源缺口。",
  storage: "扫描结果尚未保存，将从原检查点重试。",
};

function ScanStatus({ scan }: { scan: FeishuFeed["scan"] }) {
  if (scan.phase === "disabled") return <span>此 Server 尚未配置飞书采集</span>;
  return (
    <>
      <span>
        {scan.last_success_at
          ? `上次成功扫描 ${stamp(scan.last_success_at)}`
          : "尚无成功扫描"}
      </span>
      {scan.checkpoint_at && (
        <span>已提交检查点 {stamp(scan.checkpoint_at)}</span>
      )}
      {scan.phase === "running" && <span>正在扫描</span>}
      {scan.gap && (
        <span className="fs-gap" role="status">
          {gaps[scan.gap] || "来源仍有未确认的缺口。"}
        </span>
      )}
    </>
  );
}

function matchesId(card: FeishuCard, id: string | null) {
  return id !== null && (card.evidence.id === id || card.aliases.includes(id));
}

function ActionsMenu({
  label,
  children,
}: {
  label: string;
  children: (close: () => void) => ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const shell = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open) return;
    function outside(event: PointerEvent) {
      if (
        event.target instanceof Node &&
        !shell.current?.contains(event.target)
      )
        setOpen(false);
    }
    function escape(event: KeyboardEvent) {
      if (event.key === "Escape") {
        setOpen(false);
        button.current?.focus();
      }
    }
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  return (
    <div className="fs-menu-wrap" ref={shell}>
      <button
        type="button"
        className="fs-icon-button"
        aria-label={label}
        aria-expanded={open}
        ref={button}
        onClick={() => setOpen((value) => !value)}
      >
        <NavIcon name="more" />
      </button>
      {open && <div className="fs-menu">{children(() => setOpen(false))}</div>}
    </div>
  );
}

function Dialog({
  title,
  close,
  children,
}: {
  title: string;
  close: () => void;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => ref.current?.showModal(), []);
  return (
    <dialog
      ref={ref}
      aria-label={title}
      className="fs-dialog"
      onClose={close}
      onClick={(event) => {
        if (event.target === event.currentTarget) {
          const box = event.currentTarget.getBoundingClientRect();
          if (
            event.clientX < box.left ||
            event.clientX > box.right ||
            event.clientY < box.top ||
            event.clientY > box.bottom
          )
            close();
        }
      }}
    >
      <header>
        <h2>{title}</h2>
        <button
          type="button"
          className="fs-icon-button"
          aria-label="关闭"
          onClick={close}
        >
          ×
        </button>
      </header>
      {children}
    </dialog>
  );
}

function IgnoredChats({
  chats,
  busy,
  restore,
}: {
  chats: FeishuIgnoredChat[];
  busy: boolean;
  restore: (id: string) => void;
}) {
  return (
    <section
      id="ignored-feishu-chats"
      className="fs-chat-rules"
      aria-labelledby="ignored-feishu-title"
    >
      <header>
        <span className="fs-visually-hidden" id="ignored-feishu-title">
          已忽略的会话
        </span>
        <p>仅影响 Tend 飞书建议。恢复后只接收新消息，不补扫忽略期间的消息。</p>
      </header>
      {chats.length > 0 ? (
        <ul>
          {chats.map((chat) => (
            <li key={chat.chat_id}>
              <div>
                <strong>{chat.chat_name || "飞书会话"}</strong>
                <code>{chat.chat_id}</code>
              </div>
              <button
                className="fs-button"
                type="button"
                aria-label={`恢复会话 ${chat.chat_name || ""} ${chat.chat_id}`}
                onClick={() => restore(chat.chat_id)}
                disabled={busy}
              >
                恢复会话
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <p>没有已忽略的会话。</p>
      )}
    </section>
  );
}

export function FeishuSuggestions({
  selected,
  onReachable,
  ending,
  onDisconnect,
}: {
  selected: string | null;
  onReachable: (online: boolean) => void;
  ending: boolean;
  onDisconnect: () => void;
}) {
  const narrow = useSyncExternalStore(subscribeScreen, isNarrow);
  const [data, setData] = useState<FeishuFeed | null>(null);
  const [extra, setExtra] = useState<{
    cards: FeishuCard[];
    next: string | null;
  } | null>(null);
  const [outside, setOutside] = useState<{
    requested: string;
    card: FeishuCard;
  } | null>(null);
  const [tab, setTab] = useState<Tab>("open");
  const [error, setError] = useState("");
  const [selectedError, setSelectedError] = useState("");
  const [refreshing, setRefreshing] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [notice, setNotice] = useState("");
  const [reload, setReload] = useState(0);
  const [showRules, setShowRules] = useState(false);
  const [rulesError, setRulesError] = useState("");
  const [changingChat, setChangingChat] = useState(false);
  const ignoredChats = data?.ignored_chats ?? [];
  const ignoredIds = new Set(ignoredChats.map((chat) => chat.chat_id));
  const cards = [...(data?.suggestions ?? [])];
  for (const card of extra?.cards ?? []) {
    if (!cards.some((item) => item.evidence.id === card.evidence.id))
      cards.push(card);
  }
  const panel = useRef<HTMLElement>(null);
  // Fresh detail can resolve a cached/deep-linked card to a newer canonical
  // ID. Retire stale rows without dropping the feed's pagination cursor.
  const selectedDetail = outside?.requested === selected ? outside?.card : null;
  const superseded = new Set([
    ...cards.flatMap((card) => card.aliases),
    ...(outside?.card.aliases ?? []),
  ]);
  const visible = cards.filter((card) => !superseded.has(card.evidence.id));
  const selectedCard =
    selectedDetail ?? visible.find((card) => matchesId(card, selected)) ?? null;
  const shownTab =
    selectedCard && !selectedCard.chat_ignored ? tabOf(selectedCard) : tab;
  const filtered = visible
    .filter((card) => !ignoredIds.has(card.chat_id) && tabOf(card) === shownTab)
    .sort(compareCards);
  const fallback = selected ? selectedCard : (filtered[0] ?? null);
  const detailId =
    selected ?? (narrow ? null : (fallback?.evidence.id ?? null));
  const active =
    outside?.requested === detailId ? (outside?.card ?? fallback) : fallback;
  const activeId = active?.evidence.id;
  const next = extra ? extra.next : data?.next_before;

  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function load() {
      try {
        const feed = await feishuFeed(controller.signal);
        if (controller.signal.aborted) return;
        setData(feed);
        setError("");
        onReachable(true);
      } catch (error) {
        if (controller.signal.aborted) return;
        setError(errorText(error));
        onReachable(false);
      }
      if (!controller.signal.aborted)
        timer = setTimeout(() => void load(), 4500);
    }
    void load();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [reload, onReachable]);

  useEffect(() => {
    if (!detailId) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function load(id: string) {
      try {
        const card = await feishuCard(id, controller.signal);
        if (controller.signal.aborted) return;
        setOutside({ requested: id, card });
        setExtra((page) => {
          if (
            !page?.cards.some((item) => card.aliases.includes(item.evidence.id))
          )
            return page;
          return {
            ...page,
            cards: [
              ...page.cards.filter(
                (item) =>
                  item.evidence.id !== card.evidence.id &&
                  !card.aliases.includes(item.evidence.id),
              ),
              card,
            ],
          };
        });
        setSelectedError("");
      } catch (error) {
        if (controller.signal.aborted) return;
        setOutside((saved) => (saved?.requested === id ? null : saved));
        setSelectedError(errorText(error));
      }
      if (!controller.signal.aborted)
        timer = setTimeout(() => void load(id), 4500);
    }
    void load(detailId);
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [detailId, reload]);

  useEffect(() => {
    panel.current?.scrollTo(0, 0);
  }, [activeId]);

  useEffect(() => {
    if (!notice) return;
    const timer = setTimeout(() => setNotice(""), 3500);
    return () => clearTimeout(timer);
  }, [notice]);

  async function more() {
    if (!next || loadingMore) return;
    setLoadingMore(true);
    try {
      const page = await feishuFeed(undefined, next);
      setExtra((old) => ({
        cards: [...(old?.cards ?? []), ...page.suggestions],
        next: page.next_before,
      }));
    } catch (error) {
      setNotice(errorText(error));
    } finally {
      setLoadingMore(false);
    }
  }

  async function refresh() {
    setRefreshing(true);
    setNotice("");
    try {
      await feishuSync();
      setNotice("已请求 Server 扫描。");
      setReload((value) => value + 1);
    } catch (error) {
      setNotice(errorText(error));
    } finally {
      setRefreshing(false);
    }
  }

  async function changeChat(chat: string, ignored: boolean) {
    setChangingChat(true);
    setNotice("");
    try {
      await feishuIgnoreChat(chat, ignored);
      // Even when the source was opened from a cached page, reload its
      // authoritative state and discard older pagination after a rule change.
      setExtra(null);
      setReload((value) => value + 1);
      setNotice(
        ignored
          ? "已忽略此会话。已有建议和转交仍保留。"
          : "已恢复会话，只接收恢复后的新消息。",
      );
    } finally {
      setChangingChat(false);
    }
  }

  const scan = data?.scan;
  return (
    <main className="fs-page" data-detail={!!selected}>
      <header className="fs-intro">
        <h1>飞书建议</h1>
        <a className="fs-back" href={base} aria-label="返回建议列表">
          <NavIcon name="left" /> 飞书建议
        </a>
        <div className="fs-scan" id="scan-status" tabIndex={-1}>
          {scan && (
            <span className="fs-scan-stamp">
              {scan.phase === "disabled"
                ? "尚未配置飞书采集"
                : scan.phase === "running"
                  ? "正在扫描"
                  : scan.last_success_at
                    ? `上次扫描 ${
                        dayOf(scan.last_success_at) === "今天"
                          ? timeOf(scan.last_success_at)
                          : stamp(scan.last_success_at)
                      }`
                    : "尚无成功扫描"}
            </span>
          )}
          {scan && scan.phase !== "disabled" && (
            <button
              type="button"
              className="fs-button"
              onClick={() => void refresh()}
              disabled={refreshing}
            >
              <NavIcon name="scan" /> 扫描新消息
            </button>
          )}
          <ActionsMenu label="更多扫描设置">
            {(close) => (
              <>
                {scan && (
                  <div className="fs-scan-copy">
                    <ScanStatus scan={scan} />
                  </div>
                )}
                {scan && scan.phase !== "disabled" && (
                  <button
                    type="button"
                    onClick={() => {
                      close();
                      setRulesError("");
                      setShowRules(true);
                    }}
                  >
                    已忽略会话
                    {ignoredChats.length ? ` (${ignoredChats.length})` : ""}
                  </button>
                )}
                <button type="button" disabled={ending} onClick={onDisconnect}>
                  断开连接
                </button>
              </>
            )}
          </ActionsMenu>
        </div>
      </header>
      {scan?.gap && (
        <p className="fs-inline fs-gap" role="status">
          {gaps[scan.gap] || "来源仍有未确认的缺口。"}
        </p>
      )}
      {notice && (
        <p role="status" className="fs-notice">
          {notice}
        </p>
      )}
      {error && (
        <p role="alert" className="fs-inline fs-gap">
          {error}
        </p>
      )}
      {showRules && (
        <Dialog title="已忽略会话" close={() => setShowRules(false)}>
          <IgnoredChats
            chats={ignoredChats}
            busy={changingChat}
            restore={(id) => {
              setRulesError("");
              void changeChat(id, false).catch((error) =>
                setRulesError(errorText(error)),
              );
            }}
          />
          {rulesError && (
            <p className="fs-gap" role="alert">
              {rulesError}
            </p>
          )}
        </Dialog>
      )}
      <div className="fs-layout">
        <section className="fs-feed" aria-label="建议列表">
          <div className="fs-tabs" aria-label="建议状态">
            {tabs.map(([key, label]) => (
              <button
                type="button"
                key={key}
                aria-pressed={shownTab === key}
                onClick={() => {
                  setTab(key);
                  if (selected) navigate(base);
                }}
              >
                {label}
                {shownTab === key && (
                  <span aria-hidden="true">
                    {filtered.length}
                    {next ? "+" : ""}
                  </span>
                )}
              </button>
            ))}
          </div>
          <div className="fs-list">
            {groupByDay(filtered).map(([day, group]) => (
              <div key={day}>
                <h2 className="fs-group">{day}</h2>
                <div className="fs-rows">
                  {group.map((card) => {
                    const ev = card.evidence;
                    const at = card.source_at;
                    return (
                      <a
                        className="fs-row"
                        key={ev.id}
                        href={detailLink(ev.id)}
                        aria-current={ev.id === activeId ? "true" : undefined}
                      >
                        <span className="fs-row-title">
                          <strong>{titleOf(card)}</strong>
                          <time dateTime={new Date(at * 1000).toISOString()}>
                            {timeOf(at)}
                          </time>
                        </span>
                        <span className="fs-row-meta">
                          {ev.chat_name || "飞书会话"} · {ev.anchor.sender}
                        </span>
                      </a>
                    );
                  })}
                </div>
              </div>
            ))}
            {filtered.length === 0 && (
              <p className="fs-empty">
                {data
                  ? scan?.phase === "disabled"
                    ? "启用本机飞书采集后，建议会出现在这里。"
                    : "当前没有此状态的建议。"
                  : "正在读取飞书建议…"}
              </p>
            )}
            {next && (
              <button
                className="fs-button fs-more"
                type="button"
                disabled={loadingMore}
                onClick={() => void more()}
              >
                更多建议
              </button>
            )}
          </div>
        </section>
        <section className="fs-panel" ref={panel} aria-label="建议详情">
          {active ? (
            <SuggestionDetail
              key={active.evidence.id}
              card={active}
              assessor={!!data?.assessor}
              chatIgnored={
                data ? ignoredIds.has(active.chat_id) : active.chat_ignored
              }
              changingChat={changingChat}
              onChangeChat={(ignored) => changeChat(active.chat_id, ignored)}
              onChange={() => {
                setExtra(null);
                setReload((value) => value + 1);
              }}
            />
          ) : (
            <p className="fs-empty">
              {selected
                ? selectedError || "正在读取这条建议…"
                : "选择一条建议，查看来源和后续回复。"}
            </p>
          )}
        </section>
      </div>
    </main>
  );
}

function compareSources(a: FeishuMessage, b: FeishuMessage) {
  const minute = Math.floor(a.created_at / 60) - Math.floor(b.created_at / 60);
  if (minute) return minute;
  if (
    a.source?.position != null &&
    b.source?.position != null &&
    a.source.thread_id === b.source.thread_id
  ) {
    return a.source.position - b.source.position || a.created_at - b.created_at;
  }
  return a.created_at - b.created_at;
}

function SourceRow({
  message,
  owner,
  changed,
  label,
  register,
}: {
  message: FeishuMessage;
  owner?: string;
  changed: boolean;
  label?: string;
  register: (node: HTMLLIElement | null) => void;
}) {
  const flags = [
    message.source?.withdrawn && "已撤回",
    message.source?.truncated && "摘录已截短",
    message.source?.non_text && !message.source.withdrawn && "非文本",
    message.source?.links_unread && "链接目标未读",
  ].filter(Boolean);
  return (
    <li className="fs-message" ref={register} tabIndex={-1}>
      <div>
        <strong>
          {label ? `${label} · ` : ""}
          {message.sender}
          {owner && message.source?.author_id === owner ? "（你）" : ""}
        </strong>
        <time dateTime={new Date(message.created_at * 1000).toISOString()}>
          {stamp(message.created_at)}
        </time>
        {changed && <span className="fs-pill">本次变化</span>}
      </div>
      {!message.source?.withdrawn &&
      message.updated_at &&
      message.updated_at > message.created_at ? (
        <small>编辑于 {stamp(message.updated_at)}</small>
      ) : null}
      <p>{message.text}</p>
      {flags.length > 0 && <small>{flags.join(" · ")} · </small>}
      <a href={message.href} target="_blank" rel="noreferrer">
        {message.source?.chat_link_only ? "飞书原文所在会话 ↗" : "飞书原文 ↗"}
      </a>
    </li>
  );
}

function UsageNumber({
  value,
  short,
}: {
  value: string | null;
  short?: boolean;
}) {
  if (value == null) return <>未知</>;
  const exact = format.format(BigInt(value));
  if (!short || BigInt(value) < 1000n) return <>{exact}</>;
  const tenths = (BigInt(value) + 50n) / 100n;
  const shown =
    BigInt(value) < 999950n
      ? `${tenths / 10n}${tenths % 10n ? `.${tenths % 10n}` : ""}k`
      : compactTokens({ tokens: value, reported_requests: 1 });
  return <span title={exact}>{shown}</span>;
}

function UsageFields({
  counts: { input, cached, output },
  short,
}: {
  counts: Pick<FeishuAssessmentUsage, "input" | "cached" | "output">;
  short?: boolean;
}) {
  return (
    <span className="fs-usage-fields">
      输入{" "}
      <strong>
        <UsageNumber value={input} short={short} />
      </strong>
      （缓存 <UsageNumber value={cached} short={short} />）{" · "}输出{" "}
      <strong>
        <UsageNumber value={output} short={short} />
      </strong>
    </span>
  );
}

function AssessmentUsage({ usage }: { usage?: FeishuAssessmentUsage }) {
  const rounds = usage?.rounds ?? [];
  return (
    <details className="fs-usage">
      <summary>
        <span className="fs-summary-label">
          <NavIcon name="usage" /> 研判用量
        </span>
        {usage && rounds.length > 0 ? (
          <UsageFields counts={usage} short />
        ) : (
          <span>未记录</span>
        )}
      </summary>
      {rounds.length > 0 ? (
        <div className="fs-rounds">
          <p>已关联 {rounds.length} 次研判尝试。缓存读取已计入输入。</p>
          <ol>
            {rounds.map((round) => (
              <li key={round.attempt}>
                <span>
                  {round.started_at == null
                    ? "时间未知"
                    : stamp(round.started_at)}
                  {" · "}材料第 {round.revision} 版
                  {!round.turn_confirmed ? " · 回合未确认" : ""}
                </span>
                <UsageFields counts={round} />
              </li>
            ))}
          </ol>
        </div>
      ) : (
        <p className="fs-rounds">尚无可归属到这条建议的用量记录。</p>
      )}
    </details>
  );
}

function SuggestionDetail({
  card,
  assessor,
  chatIgnored,
  changingChat,
  onChangeChat,
  onChange,
}: {
  card: FeishuCard;
  assessor: boolean;
  chatIgnored: boolean;
  changingChat: boolean;
  onChangeChat: (ignored: boolean) => Promise<void>;
  onChange: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [choosing, setChoosing] = useState(false);
  const [choices, setChoices] = useState<Discussion[] | null>(null);
  const [target, setTarget] = useState("");
  const [confirmChatIgnore, setConfirmChatIgnore] = useState(false);
  const ev = card.evidence;
  const { id, revision, anchor, assessment } = ev;
  const at = card.source_at;
  const copy = assessment?.card;
  const observation = ev.assessed_observation ?? ev.observation;
  const references = ev.assessed_references ?? ev.references ?? [];
  const unavailableReferences = new Set(
    references.filter((ref) => ref.status !== "available").map((ref) => ref.id),
  ).size;
  const sources = Array.from(
    new Map(
      [
        anchor,
        ...ev.mentions,
        ...(ev.direct || []),
        ...(ev.before || []),
        ...ev.replies,
        ...(ev.cited || []).filter((message) =>
          assessment?.evidence_ids.includes(message.id),
        ),
      ].map((message) => [message.id, message]),
    ).values(),
  ).sort(compareSources);
  const sourceDisclosure = useRef<HTMLDetailsElement>(null);
  const sourceNodes = useRef(new Map<string, HTMLLIElement>());
  function showSource(sourceId: string) {
    if (sourceDisclosure.current) sourceDisclosure.current.open = true;
    const node = sourceNodes.current.get(sourceId);
    node?.focus({ preventScroll: true });
    node?.scrollIntoView({ block: "nearest" });
  }
  function citations(ids: string[], label: string) {
    return ids
      .filter((sourceId) => sources.some((m) => m.id === sourceId))
      .map((sourceId, index) => (
        <button
          className="fs-source-ref"
          key={sourceId}
          type="button"
          aria-label={`${label} ${index + 1}`}
          onClick={() => showSource(sourceId)}
        >
          {index + 1}
        </button>
      ));
  }
  const handoff = card.handoffs.find(
    (item) => item.suggestion_id === id && item.revision === revision,
  )?.handoff.request;
  const remaining = card.handoffs.filter(
    (item) =>
      (item.suggestion_id !== id || item.revision !== revision) &&
      item.handoff.request,
  );

  async function act(action: () => Promise<unknown>) {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      await action();
    } catch (error) {
      setError(errorText(error));
    } finally {
      setBusy(false);
      onChange();
    }
  }

  async function showChoices() {
    if (choosing) {
      setChoosing(false);
      return;
    }
    setChoosing(true);
    try {
      const signal = new AbortController().signal;
      const lists = await Promise.all([
        listDiscussions(false, signal),
        listDiscussions(true, signal),
      ]);
      setChoices(lists.flatMap(({ discussions }) => discussions));
    } catch (error) {
      setError(errorText(error));
    }
  }

  async function discuss(chat?: string) {
    await act(async () => {
      const stayed = trackPageVisit();
      try {
        const result = await feishuDiscuss(id, revision, chat);
        notifyDiscussionChanged(result.chat_id);
        if (stayed()) navigate(discussionLink(result.chat_id));
      } finally {
        stayed();
      }
    });
  }

  return (
    <article className="fs-detail">
      <div className="fs-detail-head">
        <div className="fs-detail-meta">
          <span
            className={
              tabOf(card) === "open" && !chatIgnored
                ? "fs-kind"
                : "fs-kind neutral"
            }
          >
            {chatIgnored
              ? "会话已忽略"
              : card.ignored
                ? "已忽略"
                : copy
                  ? relationships[copy.relationship]
                  : assessment?.disposition === "resolved"
                    ? "已解决"
                    : "明确 @ 我"}
          </span>
        </div>
        <ActionsMenu label="更多建议操作">
          {(close) => (
            <>
              <button
                type="button"
                disabled={busy}
                onClick={() => {
                  close();
                  void act(() => feishuIgnore(id, revision, !card.ignored));
                }}
              >
                {card.ignored ? "恢复这条建议" : "忽略这条建议"}
              </button>
              <button
                type="button"
                disabled={changingChat}
                onClick={() => {
                  close();
                  if (chatIgnored) {
                    setError("");
                    void onChangeChat(false).catch((error) =>
                      setError(errorText(error)),
                    );
                  } else {
                    setConfirmChatIgnore(true);
                  }
                }}
              >
                {chatIgnored ? "恢复此会话" : "忽略此会话"}
              </button>
            </>
          )}
        </ActionsMenu>
      </div>
      <h2>{titleOf(card)}</h2>
      <p className="fs-byline">
        {ev.chat_name || "飞书会话"} · {anchor.sender} ·{" "}
        <time dateTime={new Date(at * 1000).toISOString()}>
          {dayOf(at)} {timeOf(at)}
        </time>
      </p>
      <div className="fs-body">
        {copy ? (
          <>
            <p className="fs-overview">
              {copy.request} {citations(copy.request_ids, "请求依据")}
            </p>
            <p className="fs-overview">
              {copy.current} {citations(copy.current_ids, "进展依据")}
            </p>
            {copy.question && (
              <div className="fs-questions">
                <h4>待确认</h4>
                <p>
                  {copy.question.text}{" "}
                  {citations([copy.question.basis], "待确认依据")}
                </p>
                {!sources.some((m) => m.id === copy.question?.basis) && (
                  <small>{evidenceGap(copy.question.basis)}</small>
                )}
              </div>
            )}
          </>
        ) : assessment ? (
          <>
            <p className="fs-overview">{assessment.overview}</p>
            {!!assessment.open_questions.length && (
              <div className="fs-questions">
                <h4>尚待确认</h4>
                <ul>
                  {assessment.open_questions.map((question, index) => (
                    <li key={index}>{question}</li>
                  ))}
                </ul>
              </div>
            )}
          </>
        ) : (
          <p className="fs-overview">
            {!assessor
              ? "未配置分析 Agent，可查看飞书原文。"
              : card.assessment_status === "failed"
                ? "分析未成功，仍可查看飞书原文。"
                : chatIgnored
                  ? "此会话已忽略，尚未开始的研判已暂停。"
                  : "已收录，等待 Agent 分析。现在可以查看飞书原文。"}
          </p>
        )}
      </div>
      <div className="fs-actions">
        {handoff?.message_id ? (
          <a
            className="fs-button primary"
            href={`/#message-${handoff.message_id}`}
          >
            <NavIcon name="feishu" /> 查看主 Chat 转交 ↗
          </a>
        ) : (
          <button
            type="button"
            className="fs-button primary"
            disabled={busy || handoff?.status === "queued"}
            onClick={() =>
              void act(() =>
                feishuHandoff(
                  id,
                  revision,
                  handoff?.status === "failed" ? handoff.generation : undefined,
                ),
              )
            }
          >
            <NavIcon name="feishu" />
            {handoff?.status === "queued"
              ? "正在生成转交…"
              : handoff?.status === "failed"
                ? "重试转交"
                : "转交主 Chat"}
          </button>
        )}
        <button
          type="button"
          className="fs-button"
          disabled={busy}
          aria-expanded={choosing}
          onClick={() => void showChoices()}
        >
          <NavIcon name="discussion" /> 带入讨论
        </button>
      </div>
      {confirmChatIgnore && !chatIgnored && (
        <Dialog
          title={`忽略「${ev.chat_name || "飞书会话"}」？`}
          close={() => setConfirmChatIgnore(false)}
        >
          <p>
            将隐藏此会话的建议并停止收录新消息，即使有人 @
            你。已有建议和转交保留，飞书本身不受影响。
          </p>
          <div className="fs-dialog-actions">
            <button
              type="button"
              className="fs-button"
              disabled={changingChat}
              onClick={() => setConfirmChatIgnore(false)}
            >
              取消
            </button>
            <button
              type="button"
              className="fs-button primary"
              disabled={changingChat}
              onClick={() => {
                setError("");
                void onChangeChat(true)
                  .then(() => setConfirmChatIgnore(false))
                  .catch((error) => {
                    setConfirmChatIgnore(false);
                    setError(errorText(error));
                  });
              }}
            >
              确认忽略会话
            </button>
          </div>
        </Dialog>
      )}
      {choosing && (
        <Dialog title="带入讨论" close={() => setChoosing(false)}>
          <div className="fs-picker">
            <p>
              只附上飞书参考，不发送消息。补充想法后，可以从讨论转交最终事项。
            </p>
            <button
              type="button"
              className="fs-button"
              disabled={busy}
              onClick={() => void discuss()}
            >
              {card.discussions.some((item) => item.attached)
                ? "新建或继续此建议的讨论"
                : "新建讨论"}
            </button>
            <label>
              选择已有讨论
              <select
                value={target}
                onChange={(event) => setTarget(event.target.value)}
                disabled={!choices?.length || busy}
              >
                <option value="">
                  {choices
                    ? choices.length
                      ? "请选择"
                      : "暂无已有讨论"
                    : "正在读取…"}
                </option>
                {choices?.map((choice) => (
                  <option value={choice.chat_id} key={choice.chat_id}>
                    {choice.title}
                    {choice.archived ? "（已归档）" : ""}
                  </option>
                ))}
              </select>
            </label>
            <button
              type="button"
              className="fs-button"
              disabled={!target || busy}
              onClick={() => void discuss(target)}
            >
              附到所选讨论
            </button>
            {error && (
              <p className="fs-gap" role="alert">
                {error}
              </p>
            )}
          </div>
        </Dialog>
      )}
      {error && (
        <p role="alert" className="fs-gap">
          {error}
        </p>
      )}
      {handoff?.status === "failed" && (
        <p className="fs-gap">转交未送达。{handoff.error}</p>
      )}
      {(card.discussions.length > 0 || remaining.length > 0) && (
        <div className="fs-links">
          {card.discussions.map((discussion) => (
            <a
              key={`${discussion.suggestion_id}:${discussion.chat_id}`}
              href={discussionLink(discussion.chat_id)}
            >
              {discussion.attached ? "继续讨论" : "历史讨论"} ·{" "}
              {discussion.title}
              {discussion.suggestion_id !== id
                ? "（合并前材料）"
                : discussion.revision < revision
                  ? "（旧版材料）"
                  : ""}
            </a>
          ))}
          {remaining.map(
            ({
              suggestion_id: oldId,
              revision: oldRevision,
              handoff: oldHandoff,
            }) => {
              const result = oldHandoff.request;
              const key = `${oldId}:${oldRevision}`;
              const label =
                oldId === id ? `第 ${oldRevision} 版` : "合并前材料";
              if (result?.message_id) {
                return (
                  <a key={key} href={`/#message-${result.message_id}`}>
                    查看{label}的主 Chat 转交 ↗
                  </a>
                );
              }
              return (
                <div key={key} className="fs-old-handoff">
                  {result?.status === "failed" ? (
                    <>
                      <span>{label}转交未送达</span>
                      <button
                        className="fs-button"
                        type="button"
                        disabled={busy}
                        onClick={() =>
                          void act(() =>
                            feishuHandoff(
                              oldId,
                              oldRevision,
                              result.generation,
                            ),
                          )
                        }
                      >
                        重试旧版转交
                      </button>
                    </>
                  ) : (
                    <span>正在生成{label}的转交</span>
                  )}
                </div>
              );
            },
          )}
        </div>
      )}
      <details className="fs-sources" ref={sourceDisclosure}>
        <summary>
          <span className="fs-summary-label">
            <NavIcon name="link" /> 来源消息 <small>{sources.length} 条</small>
          </span>
          <span className="fs-chevron">
            <NavIcon name="right" />
          </span>
        </summary>
        {!!ev.changed?.length && <p className="fs-coverage">材料有更新。</p>}
        {ev.coverage_changed && <p className="fs-coverage">已补齐读取范围。</p>}
        {!!observation?.through && (
          <p className="fs-coverage">
            {copy ? "研判观察截至" : "观察截至"} {stamp(observation.through)}
            {observation.read_from && observation.read_to
              ? ` · 已读到 ${stamp(observation.read_from)} 至 ${stamp(observation.read_to)}`
              : ""}
          </p>
        )}
        {ev.context_status === "pending" && !copy && (
          <p className="fs-coverage">尚未读取后续回复。</p>
        )}
        {(observation?.after_status === "partial" ||
          (!observation?.through && ev.context_status === "partial")) && (
          <p className="fs-coverage">回复仅部分可读，不能据此认定没有后续。</p>
        )}
        {(observation?.after_status === "unavailable" ||
          (!observation?.through && ev.context_status === "unavailable")) && (
          <p className="fs-coverage">暂时无法核实后续回复。</p>
        )}
        {observation?.after_status === "checked_empty" && (
          <p className="fs-coverage">在已查范围内未看到相关回复。</p>
        )}
        {unavailableReferences > 0 && (
          <p className="fs-coverage">
            未能核实 {unavailableReferences} 条直接回复对象或引用的原文。
          </p>
        )}
        {[
          "thread_parent_unreported",
          "version_not_proven_at_cutoff",
          "external_link_not_read",
        ]
          .filter((gap) => observation?.gaps.includes(gap))
          .map((gap) => (
            <p className="fs-coverage" key={gap}>
              {evidenceGap(gap)}
            </p>
          ))}
        <ul>
          {sources.map((message) => (
            <SourceRow
              key={message.id}
              message={message}
              owner={ev.owner?.id}
              changed={!!ev.changed?.includes(message.id)}
              label={
                message.id === anchor.id
                  ? "原 @"
                  : references.find((ref) => ref.id === message.id)
                        ?.relation === "reply_to"
                    ? "回复对象"
                    : references.some((ref) => ref.id === message.id)
                      ? "直接引用"
                      : undefined
              }
              register={(node) => {
                if (node) sourceNodes.current.set(message.id, node);
                else sourceNodes.current.delete(message.id);
              }}
            />
          ))}
        </ul>
      </details>
      <AssessmentUsage usage={card.assessment_usage} />
    </article>
  );
}
