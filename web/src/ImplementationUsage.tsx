import { useEffect, useRef, useState } from "react";
import {
  type ImplementationCell,
  type ImplementationRange,
  type ImplementationSource,
  type ImplementationWindow,
  type ImplementationIssues,
  type ImplementationOverview,
  issueLink,
  readImplementationIssues,
  readImplementationOverview,
} from "./api";
import { replacePageQuery, usePageURL } from "./navigation";
import "./implementation-usage.css";

const sources = { router: "主 Chat Router", owner: "上级 Owner" } as const;
const ranges = { last_7_days: "近 7 天", all: "全部" } as const;
const percentage = new Intl.NumberFormat("zh-CN", {
  style: "percent",
  maximumFractionDigits: 1,
});

export function ImplementationUsage({ revision }: { revision: number }) {
  const { searchParams } = usePageURL();
  const range =
    searchParams.get("usageRange") === "all" ? "all" : "last_7_days";
  const source = searchParams.get("usageSource");
  const category = searchParams.get("usageTier");
  return (
    <section
      className="implementation-usage"
      aria-labelledby="implementation-heading"
    >
      <header className="implementation-heading">
        <h2 id="implementation-heading">实施档位选用</h2>
        <div
          className="implementation-ranges"
          role="group"
          aria-label="统计时段"
        >
          {(Object.keys(ranges) as ImplementationRange[]).map((key) => (
            <button
              key={key}
              type="button"
              aria-pressed={range === key}
              onClick={() => {
                if (range === key) return;
                replacePageQuery({
                  usageRange: key === "all" ? key : "",
                  usageSource: "",
                  usageTier: "",
                });
              }}
            >
              {ranges[key]}
            </button>
          ))}
        </div>
      </header>
      <p className="implementation-note">
        每个已领取的 Issue 只记一次原始派发。占比按列计算，点击次数查看对应
        Issue。
      </p>
      <UsageWindow
        key={`${range}:${revision}`}
        range={range}
        source={source === "router" || source === "owner" ? source : null}
        category={category}
      />
    </section>
  );
}

function UsageWindow({
  range,
  source,
  category,
}: {
  range: ImplementationRange;
  source: ImplementationSource | null;
  category: string | null;
}) {
  const [overview, setOverview] = useState<ImplementationOverview>();
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const opener = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const controller = new AbortController();
    void readImplementationOverview(range, controller.signal).then(
      (data) => {
        if (!controller.signal.aborted) setOverview(data);
      },
      () => {
        if (!controller.signal.aborted) setFailed(true);
      },
    );
    return () => controller.abort();
  }, [range, attempt]);

  if (failed) {
    return (
      <p role="status" className="implementation-note">
        暂时无法读取统计。{" "}
        <button
          type="button"
          className="text-button"
          onClick={() => {
            setFailed(false);
            setAttempt(attempt + 1);
          }}
        >
          重试
        </button>
      </p>
    );
  }
  if (!overview)
    return (
      <p className="implementation-note" role="status">
        正在读取统计…
      </p>
    );
  if (overview.tiers.length === 0) {
    return <p className="implementation-note">没有启用或已选用的实施档位。</p>;
  }
  const tier = overview.tiers.find((row) => row.category === category);
  const selected =
    source && tier ? { source, tier, count: tier[source].count } : undefined;

  function close() {
    replacePageQuery({ usageSource: "", usageTier: "" });
    opener.current?.focus({ preventScroll: true });
  }

  return (
    <>
      <table className="implementation-table" aria-label="按来源统计实际选用">
        <thead>
          <tr>
            <th scope="col">实施档位</th>
            <th scope="col">{sources.router}</th>
            <th scope="col">{sources.owner}</th>
          </tr>
        </thead>
        <tbody>
          {overview.tiers.map((row) => (
            <tr key={row.category}>
              <th scope="row">
                <span>{row.display_name}</span>
                {row.display_name !== row.category && (
                  <small>{row.category}</small>
                )}
                {!row.enabled && <small>已停用 · 历史档位</small>}
              </th>
              {(Object.keys(sources) as ImplementationSource[]).map((key) => {
                const expanded = source === key && category === row.category;
                return (
                  <td key={key}>
                    <UsageCount
                      cell={row[key]}
                      label={`${sources[key]} · ${row.category}`}
                      expanded={expanded}
                      open={(button) => {
                        if (expanded) close();
                        else {
                          opener.current = button;
                          replacePageQuery({
                            usageSource: key,
                            usageTier: row.category,
                          });
                        }
                      }}
                    />
                  </td>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
      {selected && (
        <UsageIssues
          key={`${selected.source}:${selected.tier.category}`}
          window={overview.window}
          source={selected.source}
          category={selected.tier.category}
          name={selected.tier.display_name}
          count={selected.count}
          close={close}
        />
      )}
    </>
  );
}

function UsageCount({
  cell,
  label,
  expanded,
  open,
}: {
  cell: ImplementationCell;
  label: string;
  expanded: boolean;
  open: (button: HTMLButtonElement) => void;
}) {
  const share = cell.share === null ? "" : percentage.format(cell.share);
  return (
    <button
      type="button"
      className="implementation-count"
      aria-label={`${label} · ${cell.count} 个 Issue${share ? ` · ${share}` : ""}`}
      aria-expanded={expanded}
      aria-controls={expanded ? "implementation-issues" : undefined}
      onClick={(event) => open(event.currentTarget)}
    >
      <span>{cell.count}</span>
      {share && <small>{share}</small>}
    </button>
  );
}

function UsageIssues({
  window: usageWindow,
  source,
  category,
  name,
  count,
  close,
}: {
  window: ImplementationWindow;
  source: ImplementationSource;
  category: string;
  name: string;
  count: number;
  close: () => void;
}) {
  const [page, setPage] = useState<ImplementationIssues>();
  const [query, setQuery] = useState<{ before?: string; retry?: number }>({});
  const [failed, setFailed] = useState(false);
  const [loading, setLoading] = useState(count > 0);
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    heading.current?.focus();
  }, []);
  useEffect(() => {
    if (!count) return;
    const controller = new AbortController();
    void readImplementationIssues(
      usageWindow,
      source,
      category,
      query.before,
      controller.signal,
    ).then(
      (data) => {
        if (controller.signal.aborted) return;
        setPage((current) => ({
          ...data,
          issues: [...(current?.issues ?? []), ...data.issues],
        }));
        setLoading(false);
      },
      () => {
        if (controller.signal.aborted) return;
        setFailed(true);
        setLoading(false);
      },
    );
    return () => controller.abort();
  }, [usageWindow, source, category, query, count]);

  function load(before?: string) {
    setFailed(false);
    setLoading(true);
    setQuery({ before, retry: (query.retry ?? 0) + 1 });
  }

  const dispatchDate = new Intl.DateTimeFormat("zh-CN", {
    timeZone: usageWindow.time_zone,
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
  return (
    <section
      id="implementation-issues"
      className="implementation-issues"
      aria-labelledby="implementation-issues-heading"
    >
      <header>
        <h3 ref={heading} tabIndex={-1} id="implementation-issues-heading">
          {sources[source]} · {name}
        </h3>
        <button type="button" className="text-button" onClick={close}>
          收起
        </button>
      </header>
      <p className="implementation-note">
        {ranges[usageWindow.range]} · {count} 个 Issue · 派发时间 UTC+8
      </p>
      {count === 0 && (
        <p className="implementation-note">这段时间没有对应的 Issue。</p>
      )}
      {page && page.issues.length > 0 && (
        <ul>
          {page.issues.map((issue) => (
            <li key={issue.issue_id}>
              <a href={issueLink(issue.issue_id, issue.short_number)}>
                <span className="implementation-number">
                  #{issue.short_number}
                </span>
                <span>{issue.title}</span>
                <time
                  dateTime={new Date(issue.dispatched_at * 1000).toISOString()}
                >
                  {dispatchDate.format(issue.dispatched_at * 1000)}
                </time>
              </a>
            </li>
          ))}
        </ul>
      )}
      {loading && (
        <p className="implementation-note" role="status">
          正在读取 Issue…
        </p>
      )}
      {failed && (
        <p className="implementation-note" role="status">
          暂时无法读取 Issue。
        </p>
      )}
      {failed && (
        <button
          type="button"
          className="text-button"
          onClick={() => load(query.before)}
        >
          重试
        </button>
      )}
      {!loading && !failed && page?.next_before && (
        <button
          type="button"
          className="text-button implementation-more"
          onClick={() => load(page.next_before ?? undefined)}
        >
          查看更多 Issue
        </button>
      )}
    </section>
  );
}
