import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { IssueAttention } from "./IssueAttention";

it("renders the Owner's original options with the Issue-local answer action", () => {
  const html = renderToStaticMarkup(
    <IssueAttention
      issue="issue"
      decisions={[
        {
          message_id: "question",
          text: "Which path?",
          context: "**Keep** preserves compatibility.",
          options: ["Keep", "<Remove>"],
          reply: { attention_id: "original-attention", answer: null },
        },
      ]}
      onRefresh={() => {}}
    />,
  );
  expect(html).toContain("Which path?");
  expect(html).toContain("<strong>Keep</strong> preserves compatibility.");
  expect(html).toContain("<li>Keep</li><li>&lt;Remove&gt;</li>");
  expect(html).toContain("回答此问题");
  expect(html).not.toContain("在原对话处理");
});
