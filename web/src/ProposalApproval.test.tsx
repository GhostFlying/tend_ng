import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import type { ApprovalDecision } from "./api";
import { ProposalApproval } from "./ProposalApproval";

const labels = [
  "已批准，等待继续执行",
  "Agent 已继续处理",
  "批准已记录，任务未能继续执行",
] as const;

it.each<[Partial<ApprovalDecision>, (typeof labels)[number]]>([
  [{}, labels[0]],
  [{ continuation_run_id: "run" }, labels[1]],
  [{ continuation_blocked: true }, labels[2]],
])("renders only the supported continuation status for %j", (state, label) => {
  const html = renderToStaticMarkup(
    <ProposalApproval
      chat="main"
      attention="attention"
      status={{
        issue_id: "issue",
        version: 2,
        question: "Approve version 2?",
        action: "Approve v2",
        can_approve: true,
        decision: { id: "decision", version: 2, decided_at: 1, ...state },
      }}
      onRefresh={() => {}}
    />,
  );
  expect(labels.filter((text) => html.includes(text))).toEqual([label]);
  expect(html).toContain("查看批准记录");
  expect(html).not.toContain("当前不可批准");
  expect(html).not.toContain("<button");
});
