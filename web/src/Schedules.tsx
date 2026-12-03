import { useEffect, useState } from "react";
import { issueLink, readSchedules, readScheduleHistory } from "./api";
import type { Schedule, ScheduleSummary, ScheduleHistoryItem } from "./api";
import "./schedules.css";

const states: Record<string, string> = {
  active: "已启用",
  paused: "已暂停",
  finished: "已结束",
  queued: "已排队",
  admitted: "已准入",
  awaiting_assignment: "待分配",
  reserved: "已预留",
  awaiting_receipt: "等待领取",
  accepted: "已领取",
  running: "进行中",
  waiting: "等待接续",
  completed: "已完成",
  failed: "失败",
  cancelled: "已取消",
  overlap: "重叠跳过",
};
const rules: Record<string, string> = {
  hourly: "每小时",
  daily: "每天 09:00",
  weekdays: "工作日 09:00",
  weekly: "每周一 09:00",
};
function time(ms: number, zone?: string) {
  return new Intl.DateTimeFormat("zh-CN", {
    timeZone: zone,
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  }).format(ms);
}
export function ScheduleHint({ schedule }: { schedule?: ScheduleSummary }) {
  if (!schedule) return null;
  const { next_ms: next, paused } = schedule;
  if (next == null && !paused) return null;
  return (
    <div className="board-schedule">
      {next != null ? (
        <>
          下次执行 ·{" "}
          <time dateTime={new Date(next).toISOString()}>{time(next)}</time>
          {paused > 0 && <span> · 另有 {paused} 项暂停</span>}
        </>
      ) : paused === 1 ? (
        "定时已暂停"
      ) : (
        `${paused} 项定时已暂停`
      )}
    </div>
  );
}

function History({ item }: { item: Schedule }) {
  const [items, setItems] = useState<ScheduleHistoryItem[]>([]);
  const [next, setNext] = useState<number | null>(null);
  const [cursor, setCursor] = useState<number | null>(null);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState(false);
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    readScheduleHistory(item.issue_id, item.id, cursor, controller.signal).then(
      (page) => {
        if (controller.signal.aborted) return;
        setItems((old) =>
          cursor === null ? page.items : [...old, ...page.items],
        );
        setNext(page.next_before);
        setBusy(false);
        setError(false);
      },
      () => {
        if (!controller.signal.aborted) {
          setBusy(false);
          setError(true);
        }
      },
    );
    return () => controller.abort();
  }, [item.issue_id, item.id, cursor, retry]);
  return (
    <div className="schedule-history">
      {items.length > 0 && (
        <ol>
          {items.map((row) => (
            <li key={row.seq}>
              <time dateTime={new Date(row.planned_ms).toISOString()}>
                {time(row.planned_ms, item.timezone)}
              </time>
              <span>
                {row.manual ? "立即运行" : "定时"} ·{" "}
                {states[row.result] ?? row.result}
              </span>
              {row.reason && <small>{row.reason}</small>}
              {row.task_id && <small>Task {row.task_id}</small>}
            </li>
          ))}
        </ol>
      )}
      {!items.length && !busy && !error && <p>暂无执行记录</p>}
      {busy && <p role="status">正在读取历史…</p>}
      {error && (
        <p role="alert">
          读取历史失败{" "}
          <button
            type="button"
            onClick={() => {
              setBusy(true);
              setError(false);
              setRetry((n) => n + 1);
            }}
          >
            重试
          </button>
        </p>
      )}
      {next != null && !busy && !error && (
        <button
          type="button"
          onClick={() => {
            setBusy(true);
            setCursor(next);
          }}
        >
          更早记录
        </button>
      )}
    </div>
  );
}

function ScheduleRow({ item, global }: { item: Schedule; global: boolean }) {
  const [expanded, setExpanded] = useState(false);
  return (
    <article className="schedule-row">
      <div className="schedule-row-heading">
        <h3>{item.id}</h3>
        <span className="schedule-state" data-state={item.state}>
          {states[item.state]}
        </span>
      </div>
      {global && (
        <a href={issueLink(item.issue_id, item.number)}>
          #{item.number} {item.title}
        </a>
      )}
      <p className="schedule-objective">{item.objective}</p>
      <dl>
        <div>
          <dt>执行规则</dt>
          <dd>{rules[item.rule] ?? item.rule}</dd>
        </div>
        <div>
          <dt>时区</dt>
          <dd>{item.timezone}</dd>
        </div>
        <div>
          <dt>下次执行</dt>
          <dd>
            {item.next_ms != null ? time(item.next_ms, item.timezone) : "—"}
          </dd>
        </div>
        <div>
          <dt>创建者</dt>
          <dd title={item.creator_ref}>
            {item.creator === "router" ? "主 Chat Router" : item.creator}
          </dd>
        </div>
        <div>
          <dt>最近结果</dt>
          <dd>
            {item.latest ? (states[item.latest] ?? item.latest) : "暂无记录"}
          </dd>
        </div>
        <div>
          <dt>通知</dt>
          <dd>{item.notify === "each" ? "每次执行" : "仅异常"}</dd>
        </div>
      </dl>
      <details onToggle={(event) => setExpanded(event.currentTarget.open)}>
        <summary>执行历史</summary>
        {expanded && (
          <History key={`${item.latest}:${item.latest_seq}`} item={item} />
        )}
      </details>
    </article>
  );
}
export function ScheduleList({
  items,
  global = false,
}: {
  items: Schedule[];
  global?: boolean;
}) {
  return (
    <div className="schedule-list">
      {items.map((item) => (
        <ScheduleRow
          key={item.issue_id + "/" + item.id}
          item={item}
          global={global}
        />
      ))}
    </div>
  );
}
export function Schedules() {
  const [items, setItems] = useState<Schedule[] | null>(null);
  const [error, setError] = useState(false);
  useEffect(() => {
    const c = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    const refresh = async () => {
      try {
        const list = await readSchedules(c.signal);
        if (!c.signal.aborted) {
          setItems(list);
          setError(false);
        }
      } catch {
        if (!c.signal.aborted) setError(true);
      } finally {
        if (!c.signal.aborted) timer = setTimeout(() => void refresh(), 5000);
      }
    };
    void refresh();
    return () => {
      c.abort();
      clearTimeout(timer);
    };
  }, []);
  return (
    <main className="resource-page schedules-page" aria-label="Issue 定时任务">
      {error && <p role="alert">暂时无法读取定时任务</p>}
      {items === null ? (
        !error && <p role="status">正在读取定时任务…</p>
      ) : items.length ? (
        <ScheduleList items={items} global />
      ) : (
        <p>暂无定时任务</p>
      )}
    </main>
  );
}
