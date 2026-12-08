import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import {
  chatLink,
  issueLink,
  issueStageLabels,
  issueTitle,
  readBoardColumn,
  readBoardCounts,
  readBoardRepositories,
  searchBoardIssues,
} from "./api";
import type {
  BoardFilters,
  BoardIssue,
  BoardPageSize,
  BoardSearchIssue,
  BoardStage,
} from "./api";
import { BoardPullLink } from "./BoardPullLink";
import { origin, useFeed } from "./boardBrowse";
import type { BrowseSettings, Feed, Memory, Reachable } from "./boardBrowse";
import { preparingWorkspace } from "./workspacePreparation";

const columns = Object.entries(issueStageLabels) as [BoardStage, string][];

const cancelledPreferenceKey = "tend.ng.board.cancelled-expanded";

const queuedLabels: Record<string, string> = {
  schedule_queued: "定时任务排队中",
  awaiting_assignment: "待分配",
  awaiting_receipt: "待领取",
  accepted: "待开始执行",
  completed: "待负责人收尾",
  failed: "待负责人处理执行失败",
};

const waitLabels = {
  external: "等待外部条件",
  reply: "等待回复",
  children: "等待子项",
  continuation: "等待接续",
};

const mobileOrder: BoardStage[] = [
  "in_progress",
  "todo",
  "waiting",
  "backlog",
  "done",
  "cancelled",
];

function progress(issue: BoardIssue) {
  if (issue.preparation) {
    const { agent, phase, repo_id } = issue.preparation;
    const preparing = preparingWorkspace(phase, repo_id);
    return [
      issue.running > 0 ? `${issue.running} 项运行中` : undefined,
      agent ? `${agent} 已接手` : undefined,
      preparing,
    ]
      .filter(Boolean)
      .join(" · ");
  }
  if (issue.running > 0) return `${issue.running} 项运行中`;
  if (issue.waiting_for) return waitLabels[issue.waiting_for];
  if (issue.stage === "todo") return queuedLabels[issue.task_state];
}

import { ScheduleHint } from "./Schedules";
export function Card({ issue }: { issue: BoardIssue }) {
  const showStatus = issue.stage !== "cancelled";
  const detail = showStatus ? progress(issue) : undefined;
  const repositories = issue.repo_ids?.join(" · ");
  return (
    <li className="board-card">
      {repositories && <div className="board-card-repos">{repositories}</div>}
      <a
        className="board-card-title"
        href={issueLink(issue.id, issue.short_number)}
      >
        {issueTitle(issue.title, issue.short_number)}
      </a>
      <ScheduleHint schedule={issue.schedule} />
      {showStatus && (detail || issue.attention) && (
        <div className="board-card-state">
          {detail && <span>{detail}</span>}
          {issue.attention && (
            <a
              className="board-attention"
              href={
                issue.attention.direct_origin
                  ? issueLink(issue.id, issue.short_number)
                  : chatLink(
                      issue.attention.chat_id,
                      issue.attention.question_message_id,
                    )
              }
            >
              待你决定
            </a>
          )}
        </div>
      )}
      {issue.pulls.length > 0 && (
        <ul className="board-pulls">
          {issue.pulls.map((pull) => (
            <li className="board-pull" key={pull.url}>
              <BoardPullLink
                pull={pull}
                cancelled={!showStatus}
                waitingCi={
                  issue.issue_state === "open" &&
                  (issue.waiting_ci_urls?.includes(pull.url) ?? false)
                }
              />
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}

const mobileMedia = "(max-width: 760px)";
function readMobile() {
  return window.matchMedia(mobileMedia).matches;
}
function subscribeMobile(update: () => void) {
  const media = window.matchMedia(mobileMedia);
  media.addEventListener("change", update);
  return () => media.removeEventListener("change", update);
}

const countsPollMs = 5_000;

function FeedControls({
  more,
  pending,
  error,
  loadMore,
  retry,
  column = false,
}: {
  more: boolean;
  pending: boolean;
  error: boolean;
  loadMore: () => void;
  retry: () => void;
  column?: boolean;
}) {
  if (!more && !error) return null;
  if (column) {
    return (
      <div className="board-column-pages">
        {error ? (
          <div className="board-column-page-error">
            <span role="alert">暂时无法读取这一页。</span>
            <button className="text-button" type="button" onClick={retry}>
              重试
            </button>
          </div>
        ) : (
          <button
            className="board-more"
            disabled={pending}
            type="button"
            aria-busy={pending || undefined}
            onClick={loadMore}
          >
            <span>{pending ? "正在加载…" : "显示更多 Issue"}</span>
            {!pending && (
              <svg aria-hidden="true" viewBox="0 0 12 12">
                <path d="m3 4.5 3 3 3-3" />
              </svg>
            )}
          </button>
        )}
      </div>
    );
  }
  return (
    <div className="board-pages">
      {error && <span role="alert">暂时无法读取这一页。</span>}
      {error ? (
        <button className="text-button" type="button" onClick={retry}>
          重试
        </button>
      ) : (
        <button
          className="text-button"
          disabled={pending}
          type="button"
          onClick={loadMore}
        >
          {pending ? "正在加载…" : "加载更早"}
        </button>
      )}
    </div>
  );
}

const CardList = memo(function CardList({ issues }: { issues: BoardIssue[] }) {
  return (
    <ul className="board-cards">
      {issues.map((issue) => (
        <Card key={issue.id} issue={issue} />
      ))}
    </ul>
  );
});

function ColumnCards({
  settings,
  stage,
  memory,
  onReachable,
}: {
  settings: BrowseSettings;
  stage: BoardStage;
  memory: Memory;
  onReachable: Reachable;
}) {
  const read = useCallback(
    () => memory.read().columns[stage] ?? null,
    [memory, stage],
  );
  const save = useCallback(
    (value: Feed<BoardIssue>) =>
      memory.updateView(settings.generation, {
        columns: { ...memory.read().columns, [stage]: value },
      }),
    [memory, settings.generation, stage],
  );
  const load = useCallback(
    (before: string | null, signal: AbortSignal) =>
      readBoardColumn(settings.filters, stage, settings.limit, before, signal),
    [settings, stage],
  );
  const { feed, ...controls } = useFeed({
    read,
    save,
    load,
    poll: settings.limit !== "all",
    onReachable,
  });
  return (
    <>
      {!feed && !controls.error && (
        <p className="board-empty" role="status">
          正在读取…
        </p>
      )}
      {feed &&
        (feed.issues.length ? (
          <CardList issues={feed.issues} />
        ) : (
          <p className="board-empty">暂无 Issue</p>
        ))}
      <FeedControls {...controls} more={!!feed?.next_before} column />
    </>
  );
}

const SearchList = memo(function SearchList({
  issues,
}: {
  issues: BoardSearchIssue[];
}) {
  return (
    <ul className="board-cards">
      {issues.map((issue) => (
        <li className="board-card" key={issue.id}>
          <div className="board-search-meta">
            <span
              className="board-dot"
              data-column={issue.stage}
              aria-hidden="true"
            />
            {issueStageLabels[issue.stage]}
            {issue.repo_ids.length > 0 && (
              <span>· {issue.repo_ids.join(" · ")}</span>
            )}
          </div>
          <a
            className="board-card-title"
            href={issueLink(issue.id, issue.short_number)}
          >
            {issueTitle(issue.title, issue.short_number)}
          </a>
          <ScheduleHint schedule={issue.schedule} />
          {issue.parent && (
            <div className="board-card-parent">
              父 Issue{" "}
              <a href={issueLink(issue.parent.id, issue.parent.short_number)}>
                {issueTitle(issue.parent.title, issue.parent.short_number)}
              </a>
            </div>
          )}
        </li>
      ))}
    </ul>
  );
});

function SearchResults({
  settings,
  memory,
  onReachable,
  onScroll,
  scrollRef,
}: {
  settings: BrowseSettings;
  memory: Memory;
  onReachable: Reachable;
  onScroll: React.UIEventHandler<HTMLDivElement>;
  scrollRef: React.Ref<HTMLDivElement>;
}) {
  const read = useCallback(() => memory.read().search, [memory]);
  const save = useCallback(
    (value: Feed<BoardSearchIssue>) =>
      memory.updateView(settings.generation, { search: value }),
    [memory, settings.generation],
  );
  const load = useCallback(
    (before: string | null, signal: AbortSignal) =>
      searchBoardIssues(
        settings.filters,
        settings.query,
        settings.limit,
        before,
        signal,
      ),
    [settings],
  );
  const { feed, ...controls } = useFeed({
    read,
    save,
    load,
    poll: false,
    onReachable,
  });
  return (
    <div className="board-search-scroll" ref={scrollRef} onScroll={onScroll}>
      <section className="board-search-results" aria-label="搜索结果">
        <h2>
          搜索结果{" "}
          {feed && (
            <small>
              {feed.next_before ? "已加载 " : ""}
              {feed.issues.length} 条
            </small>
          )}
        </h2>
        {!feed && !controls.error && (
          <p className="board-empty" role="status">
            正在查找 Issue…
          </p>
        )}
        {feed &&
          (feed.issues.length ? (
            <SearchList issues={feed.issues} />
          ) : (
            <p className="board-empty">没有匹配的 Issue</p>
          ))}
        <FeedControls {...controls} more={!!feed?.next_before} />
      </section>
    </div>
  );
}

function BoardColumns({
  settings,
  memory,
  mobile,
  onReachable,
  scrollRef,
  onScroll,
}: {
  settings: BrowseSettings;
  memory: Memory;
  mobile: boolean;
  onReachable: Reachable;
  scrollRef: React.Ref<HTMLDivElement>;
  onScroll: React.UIEventHandler<HTMLDivElement>;
}) {
  const [counts, setCounts] = useState(() => memory.read().counts);
  const [countsError, setCountsError] = useState(false);
  const [mobileStage, setMobileStage] = useState(
    () => memory.read().mobileStage,
  );
  const [cancelledExpanded, setCancelledExpanded] = useState(() => {
    try {
      return localStorage.getItem(cancelledPreferenceKey) !== "false";
    } catch {
      return true;
    }
  });
  const mobileTabs = useRef<HTMLDivElement>(null);
  const active = settings.filters.stage || mobileStage;
  const shown = columns.filter(
    ([stage]) => !settings.filters.stage || settings.filters.stage === stage,
  );

  useEffect(() => {
    const controller = new AbortController();
    let timer: number;
    async function update() {
      try {
        const { counts } = await readBoardCounts(
          settings.filters,
          controller.signal,
        );
        if (controller.signal.aborted) return;
        const stage =
          memory.read().mobileStage ??
          mobileOrder.find((stage) => counts[stage] > 0) ??
          "in_progress";
        memory.updateView(settings.generation, { counts, mobileStage: stage });
        setMobileStage(stage);
        setCounts(counts);
        setCountsError(false);
        onReachable(true);
      } catch {
        if (!controller.signal.aborted) {
          setCountsError(true);
          onReachable(false);
        }
      }
      if (!controller.signal.aborted)
        timer = window.setTimeout(() => void update(), countsPollMs);
    }
    void update();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [settings, memory, onReachable]);

  useLayoutEffect(() => {
    const tabs = mobileTabs.current;
    const button = tabs?.querySelector('button[aria-pressed="true"]');
    if (!mobile || !tabs || !button) return;
    const strip = tabs.getBoundingClientRect();
    const target = button.getBoundingClientRect();
    if (target.left < strip.left)
      tabs.scrollLeft += target.left - strip.left - 12;
    if (target.right > strip.right)
      tabs.scrollLeft += target.right - strip.right + 12;
  }, [mobile, active]);

  function selectStage(stage: BoardStage) {
    if (stage === active) return;
    memory.update({ mobileStage: stage, scroll: origin });
    setMobileStage(stage);
    mobileTabs.current
      ?.closest(".board")
      ?.querySelector(".board-columns")
      ?.scrollTo(origin);
  }

  function toggleCancelled() {
    const expanded = !cancelledExpanded;
    setCancelledExpanded(expanded);
    try {
      localStorage.setItem(cancelledPreferenceKey, String(expanded));
    } catch {
      /* The current view still works without storage. */
    }
  }

  return (
    <>
      {countsError && (
        <p className="error" role="alert">
          暂时无法更新阶段总数
        </p>
      )}
      <div
        ref={mobileTabs}
        className="board-tabs"
        role="group"
        aria-label="选择 Issue 阶段"
      >
        {shown.map(([stage, title]) => (
          <button
            key={stage}
            type="button"
            aria-pressed={active === stage}
            onClick={() => selectStage(stage)}
          >
            <span
              className="board-dot"
              data-column={stage}
              aria-hidden="true"
            />
            {title}
            <small>{counts?.[stage] ?? "…"}</small>
          </button>
        ))}
      </div>
      <div
        ref={scrollRef}
        onScroll={onScroll}
        className="board-columns"
        data-single={!!settings.filters.stage}
        data-cancelled-expanded={cancelledExpanded}
      >
        {shown.map(([stage, title]) => {
          const cancelled = stage === "cancelled";
          const collapsed = cancelled && !cancelledExpanded;
          const count = counts?.[stage] ?? "…";
          return (
            <section
              key={stage}
              aria-labelledby={`board-${stage}`}
              className="board-column"
              data-mobile={active === stage}
              data-collapsed={collapsed}
            >
              <h2 id={`board-${stage}`}>
                <span
                  className="board-dot"
                  aria-hidden="true"
                  data-column={stage}
                />
                {cancelled ? (
                  <>
                    <button
                      type="button"
                      className="board-column-toggle"
                      aria-label={
                        cancelledExpanded ? "收起已取消" : "展开已取消"
                      }
                      aria-expanded={cancelledExpanded}
                      aria-controls="board-cancelled-content"
                      onClick={toggleCancelled}
                    >
                      <span className="board-column-title">{title}</span>
                      <small>{count}</small>
                    </button>
                    <span className="board-mobile-heading">
                      {title}
                      <small>{count}</small>
                    </span>
                  </>
                ) : (
                  <>
                    <span className="board-column-title">{title}</span>
                    <small>{count}</small>
                  </>
                )}
              </h2>
              <div
                id={cancelled ? "board-cancelled-content" : undefined}
                className="board-column-content"
              >
                {(mobile ? active === stage : !collapsed) && (
                  <ColumnCards
                    settings={settings}
                    stage={stage}
                    memory={memory}
                    onReachable={onReachable}
                  />
                )}
              </div>
            </section>
          );
        })}
      </div>
    </>
  );
}

export function IssueBoard({
  memory,
  onReachable,
}: {
  memory: Memory;
  onReachable: Reachable;
}) {
  const [settings, setSettings] = useState(() => memory.read().settings);
  const [draft, setDraft] = useState(settings.query);
  const [repositories, setRepositories] = useState(
    () => memory.read().repositories,
  );
  const [repoError, setRepoError] = useState(false);
  const [repoRevision, setRepoRevision] = useState(0);
  const mobile = useSyncExternalStore(subscribeMobile, readMobile);
  const scrollRef = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    scrollRef.current?.scrollTo(memory.read().scroll);
  }, [memory, settings.generation]);

  useEffect(() => {
    const controller = new AbortController();
    void readBoardRepositories(controller.signal)
      .then(({ repositories }) => {
        if (controller.signal.aborted) return;
        memory.update({ repositories });
        setRepositories(repositories);
        setRepoError(false);
      })
      .catch(() => {
        if (!controller.signal.aborted) setRepoError(true);
      });
    return () => controller.abort();
  }, [memory, repoRevision]);

  function update(next: Partial<BrowseSettings>, keepStage = false) {
    const value = { ...settings, ...next, generation: settings.generation + 1 };
    memory.update({
      settings: value,
      counts: null,
      columns: {},
      search: null,
      mobileStage: keepStage ? memory.read().mobileStage : null,
      scroll: origin,
    });
    setSettings(value);
  }
  function refreshRepositories() {
    setRepoRevision((revision) => revision + 1);
  }
  function refresh() {
    refreshRepositories();
    update({}, true);
  }
  function setFilters(next: Partial<BoardFilters>) {
    update({ filters: { ...settings.filters, ...next } });
  }
  const onScroll: React.UIEventHandler<HTMLDivElement> = (event) => {
    const { scrollLeft: left, scrollTop: top } = event.currentTarget;
    memory.updateView(settings.generation, { scroll: { left, top } });
  };
  const content = { settings, memory, onReachable, scrollRef, onScroll };
  const repo = settings.filters.repo;

  return (
    <main className="board">
      <div className="board-toolbar">
        <form
          className="board-query"
          role="search"
          aria-label="搜索 Issue"
          onSubmit={(event) => {
            event.preventDefault();
            const query = draft.trim();
            if (query !== settings.query) update({ query }, true);
          }}
        >
          <input
            type="search"
            aria-label="Issue 编号或标题"
            placeholder="编号 / 标题（含子 Issue）"
            value={draft}
            onChange={(event) => {
              setDraft(event.target.value);
              if (!event.target.value && settings.query)
                update({ query: "" }, true);
            }}
          />
          <button className="text-button" type="submit">
            搜索
          </button>
          {settings.query && (
            <button
              className="text-button"
              type="button"
              onClick={() => {
                setDraft("");
                update({ query: "" }, true);
              }}
            >
              退出搜索
            </button>
          )}
        </form>
        <div className="board-filters" role="group" aria-label="筛选与页大小">
          <label>
            仓库
            <select
              aria-label="仓库"
              value={repo}
              onChange={(event) => setFilters({ repo: event.target.value })}
            >
              <option value="">全部仓库</option>
              {repo && !repositories?.includes(repo) && (
                <option value={repo}>{repo}</option>
              )}
              {repositories?.map((id) => (
                <option value={id} key={id}>
                  {id}
                </option>
              ))}
            </select>
          </label>
          {repoError && (
            <button
              className="text-button"
              type="button"
              onClick={refreshRepositories}
            >
              重试读取仓库
            </button>
          )}
          <label>
            阶段
            <select
              aria-label="阶段"
              value={settings.filters.stage}
              onChange={(event) =>
                setFilters({ stage: event.target.value as BoardStage | "" })
              }
            >
              <option value="">所有阶段</option>
              {columns.map(([stage, label]) => (
                <option key={stage} value={stage}>
                  {label}
                </option>
              ))}
            </select>
          </label>
          <label>
            每页
            <select
              aria-label="每页"
              value={settings.limit}
              onChange={(event) =>
                update({ limit: event.target.value as BoardPageSize }, true)
              }
            >
              <option value="50">50</option>
              <option value="100">100</option>
              <option value="200">200</option>
              <option value="all">全部</option>
            </select>
          </label>
          <label className="board-decision">
            <input
              type="checkbox"
              checked={settings.filters.decision}
              onChange={(event) =>
                setFilters({ decision: event.target.checked })
              }
            />
            待我决定
          </label>
          <button
            className="text-button board-refresh"
            type="button"
            onClick={refresh}
          >
            刷新
          </button>
        </div>
      </div>
      {settings.query ? (
        <SearchResults key={settings.generation} {...content} />
      ) : (
        <BoardColumns key={settings.generation} {...content} mobile={mobile} />
      )}
    </main>
  );
}
