import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { IssueActivityRow } from "./IssueActivityRow";

it.each([
  ["Owner", "负责人请求已结案"],
  ["用户接口", "用户接口请求已结案"],
])(
  "renders the user-facing request from %s without changing its recorded actor",
  (actor, heading) => {
    const html = renderToStaticMarkup(
      <IssueActivityRow
        delivery={{
          seq: 1,
          message_id: null,
          recorded_ms: null,
          event: {
            kind: "activity",
            source_issue: { id: "issue", title: "Issue", number: 1 },
            source_task: null,
            source_run: null,
            fact: { type: "state_request", actor, state: "closed" },
          },
          approval: null,
          receipts: { receipts: [], next_after: null },
        }}
        issue="issue"
        id="record"
      />,
    );
    expect(html).toContain(`<span class="activity-heading">${heading}</span>`);
    expect(html).toContain(`<dt>发起者</dt><dd>${actor}</dd>`);
  },
);

it.each([
  ["issue", "时间未记录", "本 Issue"],
  ["parent", "子 Issue #355 · 时间未记录", "子 Issue"],
])(
  "retains expanded provenance with %s as the open Issue",
  (issue, meta, ownership) => {
    const html = renderToStaticMarkup(
      <IssueActivityRow
        delivery={{
          seq: 1,
          message_id: null,
          recorded_ms: null,
          event: {
            kind: "activity",
            source_issue: { id: "issue", title: "Issue", number: 355 },
            source_task: null,
            source_run: null,
            fact: { type: "message_enqueued" },
          },
          approval: null,
          receipts: { receipts: [], next_after: null },
        }}
        issue={issue}
        id="receipt"
      />,
    );
    const [summary, evidence] = html.split("</summary>");
    expect(summary).toContain(`class="activity-meta">${meta}</span>`);
    expect(summary).not.toContain("本 Issue #");
    expect(evidence).toContain(
      `<div class="activity-evidence"><a href="/issues/355">${ownership} #355</a>`,
    );
  },
);

it("shows the user closure as its own event without labeling it as an answer", () => {
  const html = renderToStaticMarkup(
    <IssueActivityRow
      delivery={{
        seq: 1,
        message_id: null,
        recorded_ms: 1796860800000,
        event: {
          kind: "activity",
          source_issue: { id: "issue", title: "Issue", number: 1 },
          source_task: null,
          source_run: null,
          fact: { type: "user_closed", actor: "你" },
        },
        approval: null,
        receipts: { receipts: [], next_after: null },
      }}
      issue="issue"
      id="user-closed"
    />,
  );
  expect(html).toContain("你已将 Issue 结案");
  expect(html).not.toMatch(/已答复|已批准|负责人请求/);
});
