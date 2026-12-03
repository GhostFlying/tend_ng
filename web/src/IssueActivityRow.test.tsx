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
