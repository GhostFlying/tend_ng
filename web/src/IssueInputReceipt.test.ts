import { describe, expect, it } from "vitest";
import type { IssueInputReceipt } from "./api";
import { reconcileReceipts } from "./IssueInputReceipt";

const batch: IssueInputReceipt = {
  task_id: "parent",
  batch_id: "batch",
  after_message_id: "first",
  message_count: 1,
  due_at_ms: 300_000,
  state: "delayed",
};

describe("Issue receipt time", () => {
  it("does not extend a deadline when a slow response moves its anchor", () => {
    const first = reconcileReceipts(
      undefined,
      { observed_at_ms: 290_000, batches: [batch] },
      100,
    );
    const second = reconcileReceipts(
      first,
      {
        observed_at_ms: 297_000,
        batches: [
          { ...batch, after_message_id: "second", message_count: 2 },
          { ...batch, task_id: "other", after_message_id: "second" },
        ],
      },
      11_000,
    );
    expect(second?.byAnchor.has("first")).toBe(false);
    expect(second?.byAnchor.get("second")).toMatchObject([
      { deadlineMs: 10_100, receipt: { message_count: 2 } },
      { deadlineMs: 14_000, receipt: { task_id: "other" } },
    ]);
    expect(reconcileReceipts(second, undefined, 12_000)).toBeUndefined();
  });
});
