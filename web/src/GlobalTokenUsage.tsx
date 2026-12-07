import { useEffect, useState } from "react";
import type { KeyboardEvent } from "react";
import { issueLink, readTokenOverview } from "./api";
import type {
  TokenBreakdown,
  TokenOverviewIssue,
  TokenOverviewPage,
  TokenUsageSource,
  TokenWindow,
} from "./api";
import {
  RawTokenFields,
  RequestCount,
  coverageLabel,
} from "./TokenUsageSummary";
import { Cost, Models, Overview, Share } from "./TokenUsageModels";
import {
  compareTokens,
  format,
  percent,
  shortTokens,
  tokens,
} from "./tokenDisplay";
import {
  ranges,
  readTokenUsageFilters,
  rememberTokenUsageFilter,
  scopes,
  tabs,
} from "./tokenUsageFilters";
import type { TokenUsageFilters } from "./tokenUsageFilters";
import "./global-token-usage.css";

type Scope = TokenUsageFilters["scope"];
const sources: Record<string, string> = {
  runner: "Issue Agent",
  router: "主对话 Router",
  discussion: "讨论回复",
  discussion_summary: "讨论转交总结",
  handoff_receiver: "讨论转交接收",
  feishu: "飞书研判",
};

function useUsagePage(
  window: TokenWindow,
  parent?: string,
  onReachable?: (value: boolean) => void,
) {
  const { range, time_zone, as_of } = window;
  const [attempt, setAttempt] = useState<{
    before: string | null;
    cutoff?: number;
  }>({ before: null, cutoff: as_of });
  const [state, setState] = useState<{
    status: "loading" | "ready" | "error";
    page: TokenOverviewPage | null;
  }>({ status: "loading", page: null });
  useEffect(() => {
    const controller = new AbortController();
    void readTokenOverview(
      parent,
      attempt.before,
      { range, time_zone, as_of: attempt.cutoff },
      controller.signal,
    ).then(
      (page) => {
        if (controller.signal.aborted) return;
        setState((previous) => ({
          status: "ready",
          page:
            attempt.before && previous.page
              ? {
                  ...previous.page,
                  issues: [...previous.page.issues, ...page.issues],
                  next_before: page.next_before,
                }
              : page,
        }));
        onReachable?.(true);
      },
      () => {
        if (controller.signal.aborted) return;
        setState((previous) => ({ ...previous, status: "error" }));
        onReachable?.(false);
      },
    );
    return () => controller.abort();
  }, [parent, attempt, range, time_zone, onReachable]);
  function load() {
    const before =
      state.status === "error"
        ? attempt.before
        : (state.page?.next_before ?? null);
    setAttempt({ before, cutoff: state.page?.window?.as_of ?? as_of });
    setState((previous) => ({ ...previous, status: "loading" }));
  }
  return { ...state, load, paging: attempt.before !== null };
}
type PageRead = ReturnType<typeof useUsagePage>;

function LoadState({
  read,
  child = false,
  more = false,
}: {
  read: PageRead;
  child?: boolean;
  more?: boolean;
}) {
  const { status, page, load, paging } = read;
  if (paging && !more) return null;
  return (
    <>
      {status === "loading" && !page && (
        <p role="status">{child ? "正在加载子 Issue…" : "正在读取用量…"}</p>
      )}
      {status === "error" && (
        <p role="alert">
          {paging
            ? "暂时无法读取下一页。"
            : child
              ? "暂时无法加载子 Issue。"
              : "暂时无法读取用量。"}
        </p>
      )}
      {(status === "error" || (more && page?.next_before)) && (
        <button
          className="token-action"
          type="button"
          disabled={status === "loading"}
          onClick={load}
        >
          {status === "error"
            ? "重试"
            : status === "loading"
              ? "正在加载…"
              : child
                ? "加载子 Issue"
                : "加载更多"}
        </button>
      )}
    </>
  );
}

function DetailTitle({
  title,
  usage,
}: {
  title: string;
  usage?: TokenBreakdown;
}) {
  return (
    <header className="ut-detail-title">
      <h2>{title}</h2>
      <span>
        <small>合计</small> {usage ? shortTokens(usage.total_tokens) : "—"}{" "}
        Token · <Cost estimate={usage?.estimate} />
      </span>
    </header>
  );
}

function SourceAudit({
  row,
  filtered,
}: {
  row: TokenUsageSource;
  filtered: boolean;
}) {
  const { usage } = row;
  const notes = [
    row.source === "runner" && "含该 Run 的原生子 Agent",
    !filtered &&
      `已观测 ${format.format(usage.observed_runs)} / ${format.format(usage.started_runs)} 个${row.source === "runner" ? "Run" : "回合"}`,
    usage.unobserved_before_collection > 0 &&
      `采集启用前 ${usage.unobserved_before_collection} 个`,
    !!row.responses_without_usage &&
      `${row.responses_without_usage} 条请求用量未知`,
    row.attempts_without_turn > 0 &&
      `${row.attempts_without_turn} 次启动未确认回合`,
    row.shared_turn_attempts > 0 &&
      `${row.shared_turn_attempts} 次共享回合已合并`,
    row.shared_issue_responses > 0 &&
      `${row.shared_issue_responses} 条重叠请求已计入对应 Issue`,
    row.conflicts > 0 && `${row.conflicts} 条请求用量冲突`,
  ].filter(Boolean);
  return (
    <details className="ut-source-audit">
      <summary>来源对账</summary>
      <RequestCount usage={usage} />
      <p>{notes.join(" · ")}</p>
      <RawTokenFields usage={usage} />
    </details>
  );
}

function Source({
  row,
  total,
  filtered,
  initial,
}: {
  row: TokenUsageSource;
  total: TokenBreakdown;
  filtered: boolean;
  initial: boolean;
}) {
  const [open, setOpen] = useState(initial);
  return (
    <div className="ut-source">
      <button
        type="button"
        className="ut-source-line ut-source-grid"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
      >
        <strong>
          <i className="ut-caret" aria-hidden="true" />
          {sources[row.source] ?? row.source}
        </strong>
        <b title={tokens(row.usage.total_tokens)}>
          {shortTokens(row.usage.total_tokens)}
        </b>
        <Share part={row.usage.total_tokens} whole={total.total_tokens} />
        <b>
          <Cost estimate={row.usage.estimate} />
        </b>
      </button>
      {open && (
        <div className="ut-indent">
          {row.usage.reported_requests > 0 ? (
            <Models label="该来源的模型明细" usage={row.usage} />
          ) : (
            <p className="ut-note">该来源暂无已记录请求。</p>
          )}
          <SourceAudit row={row} filtered={filtered} />
        </div>
      )}
    </div>
  );
}

function Sources({
  rows,
  total,
  filtered,
}: {
  rows: TokenUsageSource[];
  total: TokenBreakdown;
  filtered: boolean;
}) {
  const [zeros, setZeros] = useState(false);
  const ranked = [...rows].sort((left, right) =>
    compareTokens(left.usage.total_tokens, right.usage.total_tokens),
  );
  const zeroUsage = ({ usage }: TokenUsageSource) =>
    usage.reported_requests === 0 ||
    (usage.total_tokens.tokens === "0" &&
      usage.total_tokens.reported_requests === usage.reported_requests);
  const active = ranked.filter((row) => !zeroUsage(row));
  const empty = ranked.filter(zeroUsage);
  const absent = filtered
    ? Object.keys(sources).filter(
        (key) => !rows.some((row) => row.source === key),
      )
    : [];
  const count = empty.length + absent.length;
  return (
    <section aria-label="按调用来源">
      <DetailTitle title="调用来源" usage={total} />
      <p className="ut-note">按来源用量排序</p>
      <div className="ut-group-head ut-source-grid">
        <span>来源</span>
        <span>Token</span>
        <span>占总用量</span>
        <span>预估费用</span>
      </div>
      {active.map((row, index) => (
        <Source
          key={row.source}
          row={row}
          total={total}
          filtered={filtered}
          initial={index === 0}
        />
      ))}
      {count > 0 && (
        <button
          className="ut-disclose"
          aria-expanded={zeros}
          onClick={() => setZeros(!zeros)}
        >
          {zeros ? "收起" : "显示"}零用量来源（{count}）
        </button>
      )}
      {zeros && (
        <>
          {empty.map((row) => (
            <Source
              key={row.source}
              row={row}
              total={total}
              filtered={filtered}
              initial={false}
            />
          ))}
          {absent.length > 0 && (
            <p className="ut-note">
              时段内无已记录请求：{absent.map((key) => sources[key]).join("、")}
            </p>
          )}
        </>
      )}
    </section>
  );
}

function IssueRow({
  issue,
  scope,
  window,
  depth,
}: {
  issue: TokenOverviewIssue;
  scope: Scope;
  window: TokenWindow;
  depth: number;
}) {
  const [expanded, setExpanded] = useState(false);
  const [models, setModels] = useState(false);
  const usage = issue[scope];
  const label = `#${issue.number} 模型明细 · ${scope === "subtree" && issue.has_children ? "含全部子 Issue" : "仅本 Issue"}`;
  return (
    <li>
      <div className="ut-issue-grid ut-issue-line">
        <div className="ut-issue-cell">
          {issue.has_children ? (
            <button
              className="ut-branch"
              aria-expanded={expanded}
              aria-label={
                expanded
                  ? `收起 #${issue.number} 的子级`
                  : `加载子 Issue（#${issue.number}）`
              }
              onClick={() => setExpanded(!expanded)}
            >
              <i className="ut-caret" />
            </button>
          ) : (
            <span aria-hidden="true" className="ut-leaf">
              ·
            </span>
          )}
          <div>
            <a href={issueLink(issue.issue_id, issue.number)}>
              <span>#{issue.number}</span> {issue.title}
            </a>{" "}
            {usage.reported_requests > 0 && (
              <button
                className="ut-model-toggle"
                aria-label={`${models ? "收起" : "展开"} #${issue.number} 模型明细`}
                aria-expanded={models}
                onClick={() => setModels(!models)}
              >
                {models ? "收起模型" : "模型"}
              </button>
            )}
            {window.range === "all" && (
              <small className="ut-run-coverage">
                {coverageLabel(usage)}
                {usage.started_runs > 0 &&
                  ` · 已观测 ${format.format(usage.observed_runs)} / ${format.format(usage.started_runs)} 个已开始 Run`}
              </small>
            )}
          </div>
        </div>
        <b title={tokens(usage.total_tokens)}>
          {shortTokens(usage.total_tokens)}
        </b>
        <b>
          <Cost estimate={usage.estimate} />
        </b>
      </div>
      {models && usage.reported_requests > 0 && (
        <div className="ut-indent">
          <Models label={label} usage={usage} />
          <small className="ut-note">
            <RequestCount usage={usage} />
          </small>
        </div>
      )}
      {expanded && (
        <div className={depth < 2 ? "ut-children" : ""}>
          <Children
            issue={issue}
            scope={scope}
            window={window}
            depth={depth + 1}
          />
        </div>
      )}
    </li>
  );
}

function IssueList({
  rows,
  label,
  scope,
  window,
  depth,
}: {
  rows: TokenOverviewIssue[];
  label: string;
  scope: Scope;
  window: TokenWindow;
  depth: number;
}) {
  return (
    <ul className="ut-issue-list" aria-label={label}>
      {rows.map((issue) => (
        <IssueRow
          key={issue.issue_id}
          issue={issue}
          scope={scope}
          window={window}
          depth={depth}
        />
      ))}
    </ul>
  );
}
function Children({
  issue,
  scope,
  window,
  depth,
}: {
  issue: TokenOverviewIssue;
  scope: Scope;
  window: TokenWindow;
  depth: number;
}) {
  const read = useUsagePage(window, issue.issue_id);
  return (
    <>
      {read.page &&
        (read.page.issues.length ? (
          <IssueList
            rows={read.page.issues}
            label={`#${issue.number} 的直接子级`}
            scope={scope}
            window={window}
            depth={depth}
          />
        ) : (
          <p className="ut-note">没有匹配的直接子级。</p>
        ))}
      <LoadState read={read} child more />
    </>
  );
}

function WindowDates({
  window,
}: {
  window: NonNullable<TokenOverviewPage["window"]>;
}) {
  const display = new Intl.DateTimeFormat("zh-CN", {
    timeZone: window.time_zone,
    year: "numeric",
    month: "long",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  });
  return (
    <p
      className="ut-window"
      title={`${window.time_zone} · ${window.starts_at === null ? "含无时刻历史" : "只统计有请求时刻的记录"}`}
    >
      {window.starts_at === null
        ? `截至 ${display.format(window.as_of)}`
        : display.formatRange(window.starts_at, window.as_of)}
    </p>
  );
}

function WindowView({
  tab,
  scope,
  setScope,
  window,
  onReachable,
}: {
  tab: TokenUsageFilters["tab"];
  scope: Scope;
  setScope: (value: Scope) => void;
  window: TokenWindow;
  onReachable: (value: boolean) => void;
}) {
  const read = useUsagePage(window, undefined, onReachable);
  const { page } = read;
  const filtered = window.range !== "all";
  const runner = page?.sources?.find((row) => row.source === "runner")?.usage;
  return (
    <>
      {page?.window && <WindowDates window={page.window} />}
      {filtered && page?.total?.reported_requests === 0 ? (
        <p role="status">所选时段内没有已记录请求。</p>
      ) : (
        page?.total &&
        (tab === "overview" ? (
          <Overview usage={page.total} filtered={filtered} />
        ) : tab === "sources" ? (
          <Sources
            rows={page.sources ?? []}
            total={page.total}
            filtered={filtered}
          />
        ) : (
          <section aria-label="按 Issue">
            <DetailTitle title="Issue 用量" usage={runner} />
            <div className="ut-scope-bar">
              <small>
                仅统计 Issue Agent · 占全系统{" "}
                {percent(
                  runner?.total_tokens.tokens ?? (runner ? null : "0"),
                  page.total.total_tokens.tokens,
                )}
              </small>
              <div className="ut-scope">
                {scopes.map(([key, label]) => (
                  <button
                    key={key}
                    aria-pressed={scope === key}
                    onClick={() => setScope(key)}
                  >
                    {label}
                  </button>
                ))}
              </div>
            </div>
            <div className="ut-group-head ut-issue-grid">
              <span>Issue</span>
              <span>Token</span>
              <span>预估费用</span>
            </div>
            {page.issues.length ? (
              <IssueList
                rows={page.issues}
                label="顶层 Issue"
                scope={scope}
                window={page.window ?? window}
                depth={0}
              />
            ) : (
              <p className="ut-note">没有匹配的 Issue。</p>
            )}
            <p className="ut-note">合计按各 Issue 直属用量汇总一次。</p>
          </section>
        ))
      )}
      <LoadState read={read} more={tab === "issues"} />
    </>
  );
}

export function GlobalTokenUsage({
  query,
  onReachable,
}: {
  query: URLSearchParams;
  onReachable: (value: boolean) => void;
}) {
  const [revision, setRevision] = useState(0);
  const [{ range, tab, scope }, setFilters] = useState(() =>
    readTokenUsageFilters(query),
  );
  const [zone] = useState(
    () => Intl.DateTimeFormat().resolvedOptions().timeZone || "Asia/Shanghai",
  );
  function choose(change: Partial<TokenUsageFilters>) {
    setFilters((previous) => ({ ...previous, ...change }));
    rememberTokenUsageFilter(change);
  }
  function navigate(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    const target = {
      ArrowLeft: (index + 2) % 3,
      ArrowRight: (index + 1) % 3,
      Home: 0,
      End: 2,
    }[event.key];
    if (target === undefined) return;
    event.preventDefault();
    choose({ tab: tabs[target][0] });
    document.getElementById(`usage-tab-${target}`)?.focus();
  }
  return (
    <main className="resource-page">
      <div className="usage-page-inner">
        <div className="ut-toolbar">
          <div className="ut-tabs" role="tablist" aria-label="用量视图">
            {tabs.map(([value, name], index) => (
              <button
                key={value}
                id={`usage-tab-${index}`}
                role="tab"
                aria-controls="usage-panel"
                aria-selected={tab === value}
                tabIndex={tab === value ? 0 : -1}
                onKeyDown={(event) => navigate(event, index)}
                onClick={() => choose({ tab: value })}
              >
                {name}
              </button>
            ))}
          </div>
          <label className="ut-range">
            <svg viewBox="0 0 20 20" aria-hidden="true">
              <rect x="3" y="4" width="14" height="13" rx="2" />
              <path d="M6 2v5m8-5v5M3 9h14" />
            </svg>
            <select
              aria-label="时间范围"
              value={range}
              onChange={(event) => {
                const value = ranges.find(([id]) => id === event.target.value);
                if (value) choose({ range: value[0] });
              }}
            >
              {ranges.map(([value, label]) => (
                <option key={value} value={value}>
                  {label}
                </option>
              ))}
            </select>
          </label>
        </div>
        <div
          id="usage-panel"
          role="tabpanel"
          aria-labelledby={`usage-tab-${tabs.findIndex(([value]) => value === tab)}`}
        >
          <WindowView
            key={`${range}-${revision}`}
            tab={tab}
            scope={scope}
            setScope={(value) => choose({ scope: value })}
            window={{ range, time_zone: zone }}
            onReachable={onReachable}
          />
        </div>
        <button
          className="ut-disclose"
          onClick={() => setRevision((value) => value + 1)}
        >
          刷新用量
        </button>
      </div>
    </main>
  );
}
