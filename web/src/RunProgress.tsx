import { useMemo, useState, type ReactNode } from "react";
import { Markdown } from "./Markdown";
import type { RunTurn } from "./api";
import { groupCalls, traceSteps } from "./runProgress";
import type { TraceCall, TraceStep } from "./runProgress";

function Disclosure({
  className,
  summary,
  children,
}: {
  className?: string;
  summary: ReactNode;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  return (
    <details
      className={className}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>{summary}</summary>
      {open && children}
    </details>
  );
}

function At({ ms }: { ms?: number }) {
  if (ms === undefined) return null;
  const date = new Date(ms);
  return (
    <time dateTime={date.toISOString()}>
      {date.toLocaleTimeString("zh-CN", {
        hour12: false,
        hour: "2-digit",
        minute: "2-digit",
        second: "2-digit",
      })}
    </time>
  );
}
function Call({ call }: { call: TraceCall }) {
  return (
    <Disclosure
      className="trace-call"
      summary={
        <>
          <At ms={call.at} />
          {call.title}
        </>
      }
    >
      {call.input && <pre>{call.input}</pre>}
      {call.output && <pre>{call.output}</pre>}
      {call.returnedAt !== undefined && (
        <small>
          工具返回 · <At ms={call.returnedAt} />
        </small>
      )}
    </Disclosure>
  );
}
function Step({ step }: { step: TraceStep }) {
  const { calls, body, title } = step;
  return (
    <li>
      <At ms={step.at} />
      <div>
        <span className="trace-title">{title}</span>
        {(calls.length > 0 || (body && body !== title)) && (
          <Disclosure
            className="trace-record"
            summary={
              <>
                查看记录{calls.length > 0 && " · " + calls.length + " 次调用"}
              </>
            }
          >
            {body && body !== title && <Markdown text={body} variant="chat" />}
            {groupCalls(calls).map((group, i) =>
              group.length === 1 ? (
                <Call key={i} call={group[0]} />
              ) : (
                <Disclosure
                  key={i}
                  summary={
                    <>
                      {group[0].title} · {group.length} 次
                    </>
                  }
                >
                  {group.map((call, j) => (
                    <Call key={j} call={call} />
                  ))}
                </Disclosure>
              ),
            )}
          </Disclosure>
        )}
      </div>
    </li>
  );
}
export function RunProgress({ turn }: { turn: RunTurn }) {
  const steps = useMemo(() => traceSteps(turn.items), [turn]);
  if (!steps.length) return <span>这次执行暂无过程记录</span>;
  const older = steps.slice(0, -3);
  const list = (rows: TraceStep[]) => (
    <ol className="trace-steps">
      {rows.map((step) => (
        <Step key={step.index} step={step} />
      ))}
    </ol>
  );
  return (
    <>
      {older.length > 0 && (
        <Disclosure
          className="trace-older"
          summary={<>较早的 {older.length} 项进展</>}
        >
          {list(older)}
        </Disclosure>
      )}
      {list(steps.slice(-3))}
    </>
  );
}
