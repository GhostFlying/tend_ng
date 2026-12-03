import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type { ReactNode } from "react";
import { NavIcon } from "./ResourceNavigation";
import {
  discussionLink,
  listDiscussions,
  notifyDiscussionChanged,
} from "./discussionApi";
import type { Discussion } from "./discussionApi";
import {
  feishuBoard,
  muteBoard,
  getNameRules,
  addNameRule,
  removeNameRule,
  removeTodo,
  setMemberThreshold,
  feishuItem,
  feishuDiscuss,
  feishuFeed,
  feishuHandoff,
  previewTodo,
  deliverTodo,
  feishuIgnore,
  feishuIgnoreChat,
  feishuSync,
} from "./feishuApi";
import type {
  FeishuAssessmentUsage,
  BoardSummary,
  TodoPreview,
  BoardItem,
  ItemDetail,
  FeishuFeed,
  NameRule,
  FeishuIgnoredChat,
  FeishuMessage,
} from "./feishuApi";
import {
  navigate,
  trackPageVisit,
  replacePageQuery,
  usePageURL,
} from "./navigation";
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
const detailLink = (chat: string, item?: string) =>
  `${base}?chat=${encodeURIComponent(chat)}${item ? "&item=" + encodeURIComponent(item) : ""}`;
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

const errorText = (error: unknown) =>
  error instanceof Error ? error.message : "操作暂时无法完成。";

const gaps: Record<string, string> = {
  catching_up: "正在分段追赶停扫期间的消息，列表可能尚不完整。",
  interrupted: "上次扫描中断，将从最近成功的位置继续。",
  identity: "本机飞书身份不可用或与配置不符，停扫期间的消息尚未补齐。",
  permission_denied: "当前飞书身份无权读取这部分内容。",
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

// Re-read the displayed pages along their current cursor chain. An update can
// move a group across a page boundary while the user has the list open.
function usePages<T extends { next_before: string | null }>(
  read: (signal: AbortSignal, before?: string) => Promise<T>,
  reload: number,
) {
  const [count, setCount] = useState(1);
  const [pages, setPages] = useState<T[]>([]);
  const [error, setError] = useState("");
  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function load() {
      try {
        const fresh: T[] = [];
        let cursor: string | undefined;
        for (let i = 0; i < count; i++) {
          const page = await read(controller.signal, cursor);
          fresh.push(page);
          if (!page.next_before) break;
          cursor = page.next_before;
        }
        if (!controller.signal.aborted) {
          setPages(fresh);
          setError("");
        }
      } catch (e) {
        if (!controller.signal.aborted) setError(errorText(e));
      }
      if (!controller.signal.aborted) timer = setTimeout(load, 10000);
    }
    void load();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [count, read, reload]);
  return {
    pages,
    error,
    more: () => setCount(count + 1),
    loadingMore: !error && pages.length < count && !!pages.at(-1)?.next_before,
  };
}

export function FeishuSuggestions({
  selected,
  selectedItem,
  selectedRevision,
  legacy,
  onReachable,
  ending,
  onDisconnect,
}: {
  selected: string | null;
  selectedItem: string | null;
  selectedRevision: string | null;
  legacy: boolean;
  onReachable: (online: boolean) => void;
  ending: boolean;
  onDisconnect: () => void;
}) {
  const narrow = useSyncExternalStore(subscribeScreen, isNarrow);
  const [reload, setReload] = useState(0);
  const [rules, setRules] = useState(false);
  const [nameSettings, setNameSettings] = useState(false);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const all = usePageURL().searchParams.get("view") === "all";
  const setAll = (value: boolean) =>
    replacePageQuery({ view: value ? "all" : "" });
  const [threshold, setThreshold] = useState<string | null>(null);
  const readFeed = useCallback(
    (signal: AbortSignal, before?: string) => feishuFeed(signal, before, all),
    [all],
  );
  const list = usePages(readFeed, reload);
  const data = list.pages[0];
  const scan = data?.scan;
  const boards = [
    ...new Map(
      list.pages.flatMap((page) => page.boards).map((b) => [b.chat_id, b]),
    ).values(),
  ];
  const active = selected ?? (narrow || legacy ? null : boards[0]?.chat_id);
  useEffect(() => {
    if (data || list.error) onReachable(!list.error);
  }, [data, list.error, onReachable]);
  useEffect(() => {
    if (!notice) return;
    const timer = setTimeout(() => setNotice(""), 3800);
    return () => clearTimeout(timer);
  }, [notice]);
  function refresh() {
    setReload((v) => v + 1);
  }
  async function action(fn: () => Promise<unknown>, message: string) {
    setBusy(true);
    try {
      await fn();
      refresh();
      setNotice(message);
    } catch (e) {
      setNotice(errorText(e));
    } finally {
      setBusy(false);
    }
  }
  function changeChat(chat: string, ignored: boolean) {
    return action(
      () => feishuIgnoreChat(chat, ignored),
      ignored ? "已忽略此会话。" : "已恢复此会话，将从现在开始扫描。",
    );
  }
  return (
    <main className="fs-page" data-detail={!!selected || legacy}>
      <header className="fs-intro">
        <h1>飞书建议</h1>
        <a
          className="fs-back"
          href={all ? base + "?view=all" : base}
          aria-label="返回群列表"
        >
          <NavIcon name="left" /> 群列表
        </a>
        <div className="fs-scan" id="scan-status" tabIndex={-1}>
          {scan?.last_success_at && (
            <span className="fs-scan-stamp">
              上次扫描 {stamp(scan.last_success_at)}
            </span>
          )}
          {scan && scan.phase !== "disabled" && (
            <button
              type="button"
              className="fs-button"
              disabled={busy}
              onClick={() => void action(feishuSync, "已请求扫描。")}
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
                <button
                  onClick={() => {
                    close();
                    setRules(true);
                  }}
                >
                  已忽略会话
                </button>
                {scan && scan.phase !== "disabled" && (
                  <button
                    onClick={() => {
                      close();
                      setNameSettings(true);
                    }}
                  >
                    群名排除规则
                  </button>
                )}
                {data?.member_threshold != null && (
                  <button
                    onClick={() => {
                      close();
                      setThreshold(String(data.member_threshold));
                    }}
                  >
                    大群人数阈值
                  </button>
                )}
                <button disabled={ending} onClick={onDisconnect}>
                  断开连接
                </button>
              </>
            )}
          </ActionsMenu>
        </div>
      </header>
      {scan?.gap && (
        <p className="fs-inline fs-gap" role="status">
          {gaps[scan.gap] || "有来源缺口，尚待补齐。"}
        </p>
      )}
      {list.error && (
        <p className="fs-inline fs-gap" role="alert">
          {list.error}
        </p>
      )}
      {notice && (
        <p role="status" className="fs-notice">
          {notice}
        </p>
      )}
      {nameSettings && (
        <NameExclusions
          close={() => setNameSettings(false)}
          refresh={refresh}
        />
      )}
      {threshold !== null && (
        <Dialog title="大群人数阈值" close={() => setThreshold(null)}>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void action(async () => {
                await setMemberThreshold(Number(threshold));
                setThreshold(null);
              }, "已保存人数阈值。");
            }}
          >
            <label>
              超过此人数时，仅在有人 @ 我时研判{" "}
              <input
                type="number"
                required
                min="1"
                max="2147483647"
                value={threshold}
                onChange={(e) => setThreshold(e.target.value)}
              />
            </label>
            <button className="fs-button" disabled={busy}>
              保存
            </button>
          </form>
        </Dialog>
      )}
      {rules && (
        <Dialog title="已忽略会话" close={() => setRules(false)}>
          <IgnoredChats
            chats={data?.ignored_chats ?? []}
            busy={busy}
            restore={(chat) => void changeChat(chat, false)}
          />
        </Dialog>
      )}
      <div className="fs-layout">
        <section className="fs-feed" aria-label="群列表">
          <div className="fs-list">
            <div className="fs-view-choice" aria-label="看板范围">
              {(
                [
                  [false, "个人跟踪"],
                  [true, "全部群"],
                ] as const
              ).map(([value, label]) => (
                <button
                  key={label}
                  type="button"
                  className="fs-button"
                  aria-pressed={all === value}
                  onClick={() => setAll(value)}
                >
                  {label}
                </button>
              ))}
            </div>
            <div className="fs-rows">
              {boards.map((board) => (
                <GroupRow
                  key={board.chat_id}
                  all={all}
                  board={board}
                  active={active === board.chat_id}
                />
              ))}
            </div>
            {!boards.length && (
              <p className="fs-empty">
                {data ? "目前没有符合条件的群会话。" : "正在读取群会话…"}
              </p>
            )}
            {list.pages.at(-1)?.next_before && (
              <button
                className="fs-more fs-button"
                disabled={list.loadingMore}
                onClick={list.more}
              >
                更多会话
              </button>
            )}
          </div>
        </section>
        <section className="fs-panel" aria-label="群看板">
          {legacy ? (
            <div className="fs-empty">
              <h2>旧版建议已清理</h2>
              <a href={base}>查看群看板</a>
            </div>
          ) : active ? (
            <GroupDetail
              key={active + String(all)}
              allGroups={all}
              chat={active}
              itemId={selectedItem}
              selectedRevision={selectedRevision}
              reload={reload}
              refresh={refresh}
              ignored={!!data?.ignored_chats.some((c) => c.chat_id === active)}
              busy={busy}
              changeChat={changeChat}
            />
          ) : (
            <p className="fs-empty">选择一个群查看事项和待办。</p>
          )}
        </section>
      </div>
    </main>
  );
}

function NameExclusions({
  close,
  refresh,
}: {
  close: () => void;
  refresh: () => void;
}) {
  const [rules, setRules] = useState<NameRule[] | null>(null);
  const [kind, setKind] = useState<NameRule["kind"]>("literal");
  const [pattern, setPattern] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    getNameRules(controller.signal)
      .then((data) => setRules(data.rules))
      .catch((err) => {
        if (!controller.signal.aborted) setError(errorText(err));
      });
    return () => controller.abort();
  }, []);
  async function change(rule?: NameRule) {
    setBusy(true);
    setError("");
    try {
      const data = await (rule
        ? removeNameRule(rule.id)
        : addNameRule(kind, pattern));
      setRules(data.rules);
      if (!rule) setPattern("");
      refresh();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }
  return (
    <Dialog title="群名排除规则" close={close}>
      <p>
        群名命中任一规则即暂停飞书建议，包括明确 @
        我的消息。已有事项可在「全部群」查看。
      </p>
      <form
        className="fs-rule-form"
        onSubmit={(e) => {
          e.preventDefault();
          void change();
        }}
      >
        <label>
          匹配方式
          <select
            value={kind}
            onChange={(e) =>
              setKind(e.target.value === "regex" ? "regex" : "literal")
            }
          >
            <option value="literal">包含关键词</option>
            <option value="regex">正则表达式</option>
          </select>
        </label>
        <label>
          {kind === "literal" ? "群名关键词" : "群名正则"}
          <input
            required
            value={pattern}
            onChange={(e) => setPattern(e.target.value)}
          />
        </label>
        <button
          className="fs-button"
          disabled={busy || !rules || !pattern.trim()}
        >
          添加
        </button>
      </form>
      {error && <p role="alert">{error}</p>}
      {rules?.length ? (
        <ul className="fs-rule-list">
          {rules.map((rule) => (
            <li key={rule.id}>
              <span>
                <small>{rule.kind === "regex" ? "正则" : "关键词"}</small>{" "}
                {rule.pattern}
              </span>
              <button
                className="fs-button"
                disabled={busy}
                aria-label={`删除 ${rule.pattern}`}
                onClick={() => void change(rule)}
              >
                删除
              </button>
            </li>
          ))}
        </ul>
      ) : rules ? (
        <p>尚未添加规则。</p>
      ) : (
        !error && <p>正在读取规则…</p>
      )}
    </Dialog>
  );
}

function GroupRow({
  board: b,
  active,
  all,
}: {
  board: BoardSummary;
  all: boolean;
  active: boolean;
}) {
  return (
    <a
      className="fs-row"
      href={detailLink(b.chat_id) + (all ? "&view=all" : "")}
      aria-current={active ? "page" : undefined}
    >
      <span className="fs-row-title">
        <strong>{b.chat_name || b.chat_id}</strong>
        <time dateTime={new Date(b.source_at * 1000).toISOString()}>
          {dayOf(b.source_at) === "今天"
            ? timeOf(b.source_at)
            : dayOf(b.source_at)}
        </time>
      </span>
      {b.name_excluded && (
        <span className="fs-row-meta">群名规则已暂停建议</span>
      )}
      {b.mute_until_ms && (
        <span className="fs-row-meta">{muteLabel(b.mute_until_ms)}</span>
      )}
      {b.headline && <span className="fs-row-meta">{b.headline}</span>}
      <span className={b.mine_count ? "fs-row-pending" : "fs-row-meta"}>
        {[
          b.mine_count && `待我处理 ${b.mine_count} 项`,
          b.waiting_count && `我在等 ${b.waiting_count} 项`,
        ]
          .filter(Boolean)
          .join(" · ") || "暂无个人跟踪"}
      </span>
    </a>
  );
}

const groups = [
  ["mine", "待我处理"],
  ["waiting", "我在等"],
  ["uncertain", "其他事项"],
  ["done", "已结束"],
  ["ignored", "已忽略"],
] as const;
const statusCopy = {
  idle: "",
  queued: "已排队研判",
  running: "正在研判",
  failed: "上次研判未完成",
  ignored: "会话已忽略",
};
const sourceGaps: Record<string, string> = {
  identity_unavailable: "当前飞书身份无法核实",
  page_incomplete: "飞书返回的消息页不完整",
  source_unavailable: "飞书来源暂不可读",
  storage_unavailable: "本轮读取结果尚未保存",
  read_budget_exhausted: "本轮未读完所需的群历史",
  pagination_gap: "消息分页中断",
};
function sourceGap(code: string) {
  if (code.startsWith("message_unavailable:"))
    return "无法读取原文 " + code.slice("message_unavailable:".length);
  return sourceGaps[code] ?? gaps[code] ?? code;
}
const who = { me: "我", other: "他人", unknown: "责任待确认" };
const todoStatus = { done: "已完成", withdrawn: "已撤回", open: "待处理" };

const muteOptions = [
  ["1h", "1 小时"],
  ["2h", "2 小时"],
  ["4h", "4 小时"],
  ["8h", "8 小时"],
  ["1d", "1 天"],
  ["3d", "3 天"],
  ["7d", "7 天"],
  ["forever", "永久"],
];
function muteLabel(until: number) {
  return until === -1 ? "已永久静音" : "静音至 " + stamp(until / 1000);
}
function GroupDetail({
  allGroups,
  chat,
  itemId,
  selectedRevision,
  reload,
  refresh,
  ignored,
  busy,
  changeChat,
}: {
  chat: string;
  itemId: string | null;
  selectedRevision: string | null;
  reload: number;
  refresh: () => void;
  ignored: boolean;
  busy: boolean;
  allGroups: boolean;
  changeChat: (chat: string, ignored: boolean) => Promise<void>;
}) {
  const read = useCallback(
    (signal: AbortSignal, before?: string) =>
      feishuBoard(chat, signal, before, allGroups || !!itemId),
    [chat, allGroups, itemId],
  );
  const { pages, error, more, loadingMore } = usePages(read, reload);
  const board = pages[0];
  const title = board?.chat_name || chat;
  const headRef = useRef<HTMLDivElement>(null);
  const controlsRef = useRef<HTMLDivElement>(null);
  const [stackActions, setStackActions] = useState(false);
  useLayoutEffect(() => {
    if (!board) return;
    const head = headRef.current;
    const controls = controlsRef.current;
    if (!head || !controls) return;
    const headEl = head;
    const controlsEl = controls;
    let live = true;
    function measure() {
      if (!live) return;
      const heading = headEl.querySelector("h2");
      const context = document.createElement("canvas").getContext("2d");
      if (!heading || !context) return;
      const style = getComputedStyle(heading);
      context.font = `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
      const spacing = Number.parseFloat(style.letterSpacing) || 0;
      const natural = context.measureText(title).width + spacing * title.length;
      const gap = Number.parseFloat(getComputedStyle(headEl).columnGap) || 0;
      setStackActions(
        natural > headEl.clientWidth - controlsEl.offsetWidth - gap,
      );
    }
    measure();
    const observer =
      typeof ResizeObserver === "undefined"
        ? null
        : new ResizeObserver(measure);
    observer?.observe(headEl);
    window.addEventListener("resize", measure);
    void document.fonts?.ready.then(measure);
    return () => {
      live = false;
      observer?.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, [board, title]);
  const [muteMenu, setMuteMenu] = useState(false);
  const [muteError, setMuteError] = useState("");
  const [saving, setSaving] = useState(false);
  async function mute(duration: string) {
    setSaving(true);
    setMuteError("");
    try {
      await muteBoard(chat, duration);
      setMuteMenu(false);
      refresh();
    } catch (e) {
      setMuteError(errorText(e));
    } finally {
      setSaving(false);
    }
  }
  const [confirm, setConfirm] = useState(false);
  const [linked, setLinked] = useState<{
    item: ItemDetail | null;
    id: string;
    requestedRevision: string | null;
    error?: string;
  }>();
  useEffect(() => {
    if (!itemId) return;
    const ctrl = new AbortController();
    feishuItem(
      chat,
      itemId,
      ctrl.signal,
      selectedRevision ? String(Number(selectedRevision) + 1) : undefined,
      1,
    )
      .then((item) => {
        if (!ctrl.signal.aborted)
          setLinked({ item, id: itemId, requestedRevision: selectedRevision });
      })
      .catch((e) => {
        if (!ctrl.signal.aborted)
          setLinked({
            id: itemId,
            requestedRevision: selectedRevision,
            item: null,
            error: errorText(e),
          });
      });
    return () => ctrl.abort();
  }, [chat, itemId, selectedRevision, reload]);
  const linkedItem =
    linked?.id === itemId && linked?.requestedRevision === selectedRevision
      ? linked?.item
      : null;
  const detailRef = useRef<HTMLElement>(null);
  useEffect(() => {
    if (linkedItem)
      detailRef.current
        ?.querySelector("[data-linked='true']")
        ?.scrollIntoView({ block: "nearest" });
  }, [linkedItem]);
  if (!board)
    return (
      <p className="fs-empty" role={error ? "alert" : "status"}>
        {error || "正在读取群看板…"}
      </p>
    );
  if (itemId && selectedRevision) {
    const version = linkedItem?.history.find(
      (v) => String(v.revision) === selectedRevision,
    );
    return (
      <article className="fs-detail fs-board">
        <a href={detailLink(chat, itemId)}>查看当前事项</a>
        {version ? (
          <>
            <p className="fs-byline">
              {board.chat_name} · 第 {version.revision} 版
            </p>
            <Snapshot body={version.body} />
          </>
        ) : (
          <p role="status">
            {linked?.id !== itemId ||
            linked.requestedRevision !== selectedRevision
              ? "正在读取事项版本…"
              : linked.error || "未找到这个事项版本。"}
          </p>
        )}
      </article>
    );
  }
  const map = new Map(
    pages.flatMap((p) => p.items).map((item) => [item.id, item]),
  );
  if (linkedItem && !map.has(linkedItem.id)) map.set(linkedItem.id, linkedItem);
  const all = [...map.values()];
  const paused = ignored || board.status === "ignored";
  return (
    <article className="fs-detail fs-board" ref={detailRef}>
      <div
        className={
          "fs-detail-head" + (stackActions ? " fs-board-head-stacked" : "")
        }
        ref={headRef}
      >
        <h2>{title}</h2>
        <div className="fs-board-controls" ref={controlsRef}>
          {board.mute_until_ms ? (
            <button
              className="fs-button"
              disabled={saving}
              onClick={() => void mute("off")}
            >
              解除静音
            </button>
          ) : (
            <button className="fs-button" onClick={() => setMuteMenu(true)}>
              静音
            </button>
          )}
          <button
            className="fs-button"
            disabled={busy}
            onClick={() => {
              if (paused) void changeChat(chat, false);
              else setConfirm(true);
            }}
          >
            {paused ? "恢复此会话" : "忽略此会话"}
          </button>
        </div>
      </div>
      {muteMenu && (
        <Dialog title="群静音时长" close={() => setMuteMenu(false)}>
          <div className="fs-mute-options">
            {muteOptions.map(([value, label]) => (
              <button
                className="fs-button"
                key={value}
                disabled={saving}
                onClick={() => void mute(value)}
              >
                {label}
              </button>
            ))}
          </div>
        </Dialog>
      )}
      {muteError && <p role="alert">{muteError}</p>}
      {board.mute_until_ms && (
        <p className="fs-byline">{muteLabel(board.mute_until_ms)}</p>
      )}
      <p className="fs-byline">
        {paused
          ? "会话已忽略"
          : board.last_assessed_at
            ? `最近研判 ${stamp(board.last_assessed_at)}`
            : "尚无完成的研判"}
        {!paused && board.status !== "idle"
          ? ` · ${statusCopy[board.status]}`
          : ""}
      </p>
      {board.error && (
        <p className="fs-gap" role="status">
          {board.error}
        </p>
      )}
      {!!board.gaps?.length && (
        <details className="fs-read-gaps">
          <summary>部分内容未读全</summary>
          <ul>
            {board.gaps.map((gap) => (
              <li key={gap}>{sourceGap(gap)}</li>
            ))}
          </ul>
        </details>
      )}
      {confirm && (
        <Dialog title="忽略此会话？" close={() => setConfirm(false)}>
          <p>已有事项保留。恢复后只扫描新的消息。</p>
          <div className="fs-dialog-actions">
            <button className="fs-button" onClick={() => setConfirm(false)}>
              取消
            </button>
            <button
              className="fs-button primary"
              disabled={busy}
              onClick={() => {
                setConfirm(false);
                void changeChat(chat, true);
              }}
            >
              确认忽略会话
            </button>
          </div>
        </Dialog>
      )}
      {error && <p role="alert">{error}</p>}
      {linked?.id === itemId && linked?.error && (
        <p className="fs-gap" role="alert">
          {linked.error}
        </p>
      )}
      {groups.map(([key, label]) => {
        const items = all.flatMap((item) => {
          const personal = item.todos.filter((t) => t.tracking === key);
          const full = allGroups || item.id === itemId;
          if (!full)
            return personal.length ? [{ ...item, todos: personal }] : [];
          const category = item.ignored
            ? "ignored"
            : item.todos.some((t) => t.tracking === "mine")
              ? "mine"
              : item.todos.some((t) => t.tracking === "waiting")
                ? "waiting"
                : item.state === "done"
                  ? "done"
                  : "uncertain";
          return category === key ? [item] : [];
        });
        if (!items.length) return null;
        return (
          <ItemGroup
            key={key}
            label={label}
            items={items}
            isMine={key === "mine"}
            chat={chat}
            itemId={itemId}
            refresh={refresh}
          />
        );
      })}
      {!all.length && <p className="fs-empty fs-board-empty">目前没有事项。</p>}
      {pages.at(-1)?.next_before && (
        <button
          className="fs-button fs-more"
          disabled={loadingMore}
          onClick={more}
        >
          更多事项
        </button>
      )}
      {!allGroups && (
        <button
          className="fs-button"
          onClick={() => replacePageQuery({ view: "all", chat })}
        >
          查看群内全部事项
        </button>
      )}
      <AssessmentUsage usage={board.assessment_usage} />
    </article>
  );
}

function ItemGroup({
  label,
  items,
  isMine,
  chat,
  itemId,
  refresh,
}: {
  label: string;
  items: BoardItem[];
  isMine: boolean;
  chat: string;
  itemId: string | null;
  refresh: () => void;
}) {
  const section = useRef<HTMLDetailsElement>(null);
  const selected = items.some((i) => i.id === itemId);
  useEffect(() => {
    if (selected && section.current) section.current.open = true;
  }, [selected, itemId]);
  return (
    <details className="fs-items" ref={section} open={isMine || selected}>
      <summary>
        {label}
        <span>{items.length}</span>
      </summary>
      {items.map((item) => (
        <ItemCard
          key={item.id}
          chat={chat}
          item={item}
          linked={item.id === itemId}
          refresh={refresh}
        />
      ))}
    </details>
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
                  {" · "}
                  {round.requests} 条请求
                  {!round.turn_confirmed ? " · 回合未确认" : ""}
                </span>
                <UsageFields counts={round} />
              </li>
            ))}
          </ol>
        </div>
      ) : (
        <p className="fs-rounds">尚无可归属到此群的用量记录。</p>
      )}
    </details>
  );
}

function ItemCard({
  chat,
  item,
  linked,
  refresh,
}: {
  chat: string;
  item: BoardItem;
  linked: boolean;
  refresh: () => void;
}) {
  const { id, revision } = item;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [choice, setChoice] = useState<{
    title: string;
    revision: number;
  } | null>(null);
  const [choices, setChoices] = useState<Discussion[] | null>(null);
  const [target, setTarget] = useState("");
  const [historyOpen, setHistoryOpen] = useState(false);
  const [preview, setPreview] = useState<TodoPreview | null>(null);
  function confirmTodo(mode: "work" | "sync") {
    if (!preview) return;
    return act(async () => {
      await deliverTodo(preview, mode);
      setPreview(null);
    });
  }
  const current = item.handoffs?.find((h) => h.revision === revision)?.handoff
    .request;
  async function act(fn: () => Promise<unknown>) {
    setBusy(true);
    setError("");
    try {
      await fn();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
      refresh();
    }
  }
  async function chooseDiscussion() {
    setChoice({ title: item.title, revision });
    setChoices(null);
    setError("");
    try {
      const signal = new AbortController().signal;
      const lists = await Promise.all([
        listDiscussions(false, signal),
        listDiscussions(true, signal),
      ]);
      setChoices(lists.flatMap((l) => l.discussions));
    } catch (e) {
      setError(errorText(e));
    }
  }
  function discuss(existing?: string) {
    if (!choice) return;
    return act(async () => {
      const stayed = trackPageVisit();
      try {
        const result = await feishuDiscuss(chat, id, choice.revision, existing);
        notifyDiscussionChanged(result.chat_id);
        if (stayed()) navigate(discussionLink(result.chat_id));
      } finally {
        stayed();
      }
    });
  }
  return (
    <section className="fs-item" aria-label={item.title} data-linked={linked}>
      <div className="fs-detail-head">
        <h3>{item.title}</h3>
        <ActionsMenu label={`${item.title}的操作`}>
          {(close) => (
            <>
              <button
                onClick={() => {
                  close();
                  void act(() =>
                    feishuIgnore(chat, id, revision, !item.ignored),
                  );
                }}
                disabled={busy}
              >
                {item.ignored ? "恢复此事项" : "忽略此事项"}
              </button>
              <button
                onClick={() => {
                  close();
                  setHistoryOpen(true);
                }}
              >
                查看版本
              </button>
            </>
          )}
        </ActionsMenu>
      </div>
      {item.background && (
        <p className="fs-item-background">{item.background}</p>
      )}
      {item.progress && <p className="fs-item-progress">{item.progress}</p>}
      {!!item.todos.length && (
        <ul className="fs-todos">
          {item.todos.map((todo) => (
            <li key={todo.id} data-status={todo.status}>
              <span className="fs-todo-text">{todo.text}</span>
              <div className="fs-todo-actions">
                <span className="fs-todo-who">
                  {todo.removed_at_ms
                    ? "已手动移出跟踪"
                    : todo.tracking === "waiting"
                      ? "我在等"
                      : who[todo.assignee] + " · " + todoStatus[todo.status]}
                </span>
                {todo.status === "open" && (
                  <button
                    type="button"
                    className="fs-button"
                    disabled={busy}
                    onClick={() =>
                      void act(async () =>
                        setPreview(
                          await previewTodo(chat, id, todo.id, revision),
                        ),
                      )
                    }
                  >
                    预览与转交
                  </button>
                )}
                {todo.tracking && (
                  <button
                    className="fs-button"
                    type="button"
                    disabled={busy}
                    aria-label={"移出跟踪 " + todo.text}
                    onClick={() =>
                      void act(() => removeTodo(chat, id, todo.id, revision))
                    }
                  >
                    移出跟踪
                  </button>
                )}
              </div>
              {todo.owner_next_step && (
                <span className="fs-next-step">
                  到时我会{todo.owner_next_step}
                </span>
              )}
            </li>
          ))}
        </ul>
      )}
      {item.evidence?.length > 0 && (
        <details className="fs-sources fs-item-sources">
          <summary>
            飞书原文 <span>{item.evidence.length}</span>
          </summary>
          <ul>
            {item.evidence.map((message) => (
              <EvidenceRow key={message.id} message={message} />
            ))}
          </ul>
        </details>
      )}
      <div className="fs-actions">
        <button
          className="fs-button"
          disabled={busy}
          onClick={() => void chooseDiscussion()}
        >
          带入讨论
        </button>
        {current?.message_id ? (
          <a className="fs-button" href={`/#message-${current.message_id}`}>
            查看转交 ↗
          </a>
        ) : (
          <button
            className="fs-button"
            disabled={busy || current?.status === "queued"}
            onClick={() =>
              void act(() =>
                feishuHandoff(
                  chat,
                  id,
                  revision,
                  current?.status === "failed" ? current.generation : undefined,
                ),
              )
            }
          >
            {current?.status === "queued"
              ? "正在转交…"
              : current?.status === "failed"
                ? "重试转交"
                : "仅同步整项到主对话"}
          </button>
        )}
      </div>
      {current?.status === "failed" && (
        <p className="fs-gap">转交未送达。{current.error}</p>
      )}
      <div className="fs-links">
        {item.todo_deliveries?.map((d) => (
          <a
            key={d.message_id}
            href={
              d.issue_id
                ? `/issues/${d.issue_id}`
                : `/#message-${d.reply_id || d.message_id}`
            }
          >
            {d.mode === "sync"
              ? "已同步"
              : d.issue_id
                ? `已受理 · Issue #${d.short_number}`
                : d.outcome === "failed"
                  ? "处理失败"
                  : d.reply_id
                    ? "查看答复"
                    : "已送达主对话"}
            {" · "}
            {d.text}（第 {d.revision} 版）
          </a>
        ))}
        {item.discussions?.map((d) => (
          <a
            key={d.chat_id + ":" + d.revision}
            href={discussionLink(d.chat_id)}
          >
            {d.title} · 第 {d.revision} 版{d.archived ? " · 已归档" : ""}
          </a>
        ))}
        {item.handoffs
          ?.filter((h) => h.revision !== revision && h.handoff.request)
          .map(({ revision: v, handoff: h }) =>
            h.request?.message_id ? (
              <a key={v} href={`/#message-${h.request.message_id}`}>
                查看第 {v} 版转交
              </a>
            ) : h.request?.status === "failed" ? (
              <button
                key={v}
                className="fs-button"
                disabled={busy}
                onClick={() =>
                  void act(() =>
                    feishuHandoff(chat, id, v, h.request!.generation),
                  )
                }
              >
                重试第 {v} 版转交
              </button>
            ) : (
              <span key={v}>第 {v} 版正在转交</span>
            ),
          )}
      </div>
      {preview && (
        <Dialog title="预览待办" close={() => setPreview(null)}>
          <div className="fs-picker">
            <p>
              {preview.reference.title} · 第 {preview.revision} 版
            </p>
            <strong>{preview.todo.text}</strong>
            {preview.todo.owner_next_step && (
              <p>到时我会{preview.todo.owner_next_step}</p>
            )}
            {preview.reference.progress && <p>{preview.reference.progress}</p>}
            <details className="fs-sources">
              <summary>参考原文（{preview.reference.evidence.length}）</summary>
              <ul>
                {preview.reference.evidence.map((e) => (
                  <EvidenceRow key={e.id} message={e} />
                ))}
              </ul>
            </details>
            <div className="fs-actions">
              <button
                className="fs-button primary"
                disabled={busy}
                onClick={() => void confirmTodo("work")}
              >
                转交主对话并开始工作
              </button>
              <button
                className="fs-button"
                disabled={busy}
                onClick={() => void confirmTodo("sync")}
              >
                仅同步这条待办
              </button>
            </div>
            {error && <p role="alert">{error}</p>}
          </div>
        </Dialog>
      )}
      {choice && (
        <Dialog title="带入讨论" close={() => setChoice(null)}>
          <div className="fs-picker">
            <p>
              {choice.title} · 第 {choice.revision} 版
            </p>
            <button
              className="fs-button"
              disabled={busy}
              onClick={() => void discuss()}
            >
              新建或继续讨论
            </button>
            <label>
              已有讨论
              <select
                value={target}
                disabled={!choices?.length || busy}
                onChange={(e) => setTarget(e.target.value)}
              >
                <option value="">
                  {choices
                    ? choices.length
                      ? "选择讨论"
                      : "暂无已有讨论"
                    : "正在读取…"}
                </option>
                {choices?.map((c) => (
                  <option key={c.chat_id} value={c.chat_id}>
                    {c.title}
                    {c.archived ? "（已归档）" : ""}
                  </option>
                ))}
              </select>
            </label>
            <button
              className="fs-button"
              disabled={!target || busy}
              onClick={() => void discuss(target)}
            >
              附到所选讨论
            </button>
            {error && (
              <p role="alert" className="fs-gap">
                {error}
              </p>
            )}
          </div>
        </Dialog>
      )}
      {historyOpen && (
        <Dialog title="事项版本" close={() => setHistoryOpen(false)}>
          <p>{item.title}</p>
          <ItemHistory chat={chat} id={id} revision={revision} />
        </Dialog>
      )}
      {error && !historyOpen && !choice && (
        <p className="fs-gap" role="alert">
          {error}
        </p>
      )}
    </section>
  );
}
function EvidenceRow({ message: m }: { message: FeishuMessage }) {
  return (
    <li className="fs-message">
      <div>
        <strong>{m.sender}</strong>
        <time dateTime={new Date(m.created_at * 1000).toISOString()}>
          {stamp(m.created_at)}
        </time>
      </div>
      <p>{m.source?.withdrawn ? "原消息已撤回" : m.text}</p>
      {m.source?.truncated && <small>摘录已截短 · </small>}
      {m.href && (
        <a href={m.href} rel="noreferrer" target="_blank">
          {m.source?.chat_link_only ? "查看飞书会话 ↗" : "查看飞书原文 ↗"}
        </a>
      )}
    </li>
  );
}

function Snapshot({ body }: { body: BoardItem }) {
  return (
    <div className="fs-snapshot">
      <h3>{body.title}</h3>
      <p>{body.background}</p>
      <p>{body.progress}</p>
      {body.todos?.map((t) => (
        <p key={t.id}>
          {t.text} · {who[t.assignee]} · {todoStatus[t.status]}
        </p>
      ))}
      {!!body.evidence?.length && (
        <details className="fs-sources">
          <summary>飞书原文 ({body.evidence.length})</summary>
          <ul>
            {body.evidence.map((m) => (
              <EvidenceRow key={m.id} message={m} />
            ))}
          </ul>
        </details>
      )}
    </div>
  );
}

function ItemHistory({
  chat,
  id,
  revision,
}: {
  chat: string;
  id: string;
  revision: number;
}) {
  const read = useCallback(
    async (signal: AbortSignal, before?: string) => {
      const detail = await feishuItem(chat, id, signal, before);
      return {
        history: detail.history,
        next_before:
          detail.history_next_before == null
            ? null
            : String(detail.history_next_before),
      };
    },
    [chat, id],
  );
  const { pages, error, more, loadingMore } = usePages(read, revision);
  return (
    <>
      {pages.length ? (
        <ol className="fs-history">
          {pages
            .flatMap((p) => p.history)
            .map((v) => (
              <li key={v.revision}>
                <a href={detailLink(chat, id) + "&revision=" + v.revision}>
                  第 {v.revision} 版
                </a>
                <Snapshot body={v.body} />
                {v.removed_todos?.map((id) => (
                  <p key={id}>
                    手动移出跟踪 ·{" "}
                    {v.body.todos.find((t) => t.id === id)?.text || id}
                  </p>
                ))}
              </li>
            ))}
        </ol>
      ) : (
        !error && <p>正在读取…</p>
      )}
      {pages.at(-1)?.next_before && (
        <button className="fs-button" disabled={loadingMore} onClick={more}>
          更早版本
        </button>
      )}
      {error && (
        <p className="fs-gap" role="alert">
          {error}
        </p>
      )}
    </>
  );
}
