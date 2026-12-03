import { useEffect, useState } from "react";
import type { IssueInputReceipt, IssueInputReceipts } from "./api";

export type TimedReceipt = {
  key: string;
  receipt: IssueInputReceipt;
  deadlineMs: number;
};

export type ReceiptSnapshot = {
  observedMs: number;
  deadlines: ReadonlyMap<string, number>;
  byAnchor: ReadonlyMap<string, TimedReceipt[]>;
};

export function reconcileReceipts(
  previous: ReceiptSnapshot | undefined,
  receipts: IssueInputReceipts | undefined,
  observedMs: number,
): ReceiptSnapshot | undefined {
  if (!receipts) return undefined;
  const deadlines = new Map<string, number>();
  const byAnchor = new Map<string, TimedReceipt[]>();
  for (const receipt of receipts.batches) {
    const key = JSON.stringify([
      receipt.task_id,
      receipt.batch_id,
      receipt.due_at_ms,
    ]);
    const estimated = observedMs + receipt.due_at_ms - receipts.observed_at_ms;
    // Time in flight must not extend the same fixed deadline. Retain this
    // by batch identity even when a new member moves the anchor to another row.
    const deadlineMs = Math.min(
      previous?.deadlines.get(key) ?? estimated,
      estimated,
    );
    deadlines.set(key, deadlineMs);
    const anchored = byAnchor.get(receipt.after_message_id) ?? [];
    anchored.push({ key, receipt, deadlineMs });
    byAnchor.set(receipt.after_message_id, anchored);
  }
  return { observedMs, deadlines, byAnchor };
}

function receiptText(receipt: IssueInputReceipt, seconds: number) {
  const name = receipt.recipient_name;
  const received = `已收到 ${receipt.message_count} 条消息`;
  if (receipt.state === "queued") {
    return `${received} · 已排队等待接手${name ? `（${name}）` : ""}`;
  }
  if (seconds <= 0) {
    return `${received} · 合并窗口已结束，送达未确认${name ? `（${name}）` : ""}`;
  }
  const time = `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
  return `${received} · 等待合并发送（窗口剩余 ${time}）${name ? ` · ${name}` : ""}`;
}

function ReceiptLine({
  timed,
  observedMs,
}: {
  timed: TimedReceipt;
  observedMs: number;
}) {
  const { receipt, deadlineMs } = timed;
  const { state } = receipt;
  const [tickMs, setTickMs] = useState(observedMs);
  useEffect(() => {
    if (state !== "delayed") return;
    let timer: number;
    function tick() {
      const now = performance.now();
      const remaining = deadlineMs - now;
      setTickMs(now);
      if (remaining > 0) {
        // Recompute from elapsed time even after background tab throttling.
        timer = window.setTimeout(tick, remaining % 1000 || 1000);
      }
    }
    tick();
    return () => window.clearTimeout(timer);
  }, [deadlineMs, state]);

  const seconds = Math.ceil((deadlineMs - Math.max(observedMs, tickMs)) / 1000);
  const queued = state === "queued" || seconds <= 0;
  return (
    <p
      className="issue-input-receipt"
      data-state={queued ? "queued" : "delayed"}
    >
      {receiptText(receipt, seconds)}
    </p>
  );
}

export function ReceiptLines({
  receipts,
  observedMs,
}: {
  receipts: readonly TimedReceipt[];
  observedMs: number;
}) {
  return (
    <div className="issue-input-receipts">
      {receipts.map((timed) => (
        <ReceiptLine key={timed.key} timed={timed} observedMs={observedMs} />
      ))}
    </div>
  );
}
