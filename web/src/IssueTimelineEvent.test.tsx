import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import {
  DispatchAuthor,
  IssueTakeoverEvent,
  IssueTitleChangeEvent,
} from "./IssueTimelineEvent";
import { ChatTimeScope } from "./chatTime";

it("labels an unnamed historical dispatch as coming from the main session", () => {
  const html = renderToStaticMarkup(
    <DispatchAuthor provenance={{ origin: "main_chat" }} />,
  );
  expect(html).toBe('<span class="author">来自主对话</span>');
});

it("displays only the stored name, with main-session provenance when applicable", () => {
  const main = renderToStaticMarkup(
    <DispatchAuthor provenance={{ origin: "main_chat", agent_name: "Tend" }} />,
  );
  const child = renderToStaticMarkup(
    <DispatchAuthor
      provenance={{ origin: "issue_delegation", agent_name: "coordinator" }}
    />,
  );
  expect(main).toContain("Tend");
  expect(main).toContain("来自主对话");
  expect(child).toBe('<span class="author">coordinator</span>');
});

it("does not label another Router Chat as the main session", () => {
  const html = renderToStaticMarkup(
    <DispatchAuthor provenance={{ origin: "other_chat" }} />,
  );
  expect(html).toBe('<span class="author">来自其他会话</span>');
});

it("renders a distinct, non-replyable takeover with the descendant Issue link", () => {
  const html = renderToStaticMarkup(
    <IssueTakeoverEvent
      message={{
        id: "event",
        kind: "takeover",
        issue_id: "child",
        short_number: 12,
        issue_title: "Child task",
        author: "worker",
        text: "",
        reply_to: null,
        run_id: null,
        source_message_id: null,
      }}
      descendant
    />,
  );
  expect(html).toContain("<strong>worker</strong> 已接手");
  expect(html).toContain('href="/issues/12"');
  expect(html).not.toContain("<button");
});

it("renders an Owner rename as a non-replyable work event with both titles", () => {
  const html = renderToStaticMarkup(
    <IssueTitleChangeEvent
      change={{
        sequence: 1,
        operation_id: "rename",
        old_title: "核查 Crash 复查结论",
        new_title: "拣入 weekly 并发布 SDK",
        actor: { kind: "owner", agent_id: "Iris" },
        changed_at: 1_796_205_775,
      }}
    />,
  );
  expect(html).toContain("<strong>Iris</strong>");
  expect(html).toContain("「核查 Crash 复查结论」");
  expect(html).toContain("「拣入 weekly 并发布 SDK」");
  expect(html).toContain('data-title-change="owner:rename"');
  expect(html).toContain('data-title-operation="rename"');
  expect(html).not.toContain("<button");
});

it("labels a user rename without inventing an Agent identity", () => {
  const html = renderToStaticMarkup(
    <IssueTitleChangeEvent
      change={{
        sequence: 2,
        operation_id: "user-rename",
        old_title: "Old",
        new_title: "New",
        actor: { kind: "user" },
        changed_at: 1_796_205_775,
      }}
    />,
  );
  expect(html).toContain("<strong>用户</strong>");
  expect(html).not.toContain("agent-name-link");
});

it("keeps time rows distinct for a user and Owner record sharing an operation ID", () => {
  const html = renderToStaticMarkup(
    <ChatTimeScope enabled>
      <IssueTitleChangeEvent
        change={{
          sequence: 1,
          operation_id: "same",
          old_title: "A",
          new_title: "B",
          actor: { kind: "owner", agent_id: "Iris" },
          changed_at: 1_796_205_775,
        }}
      />
      <IssueTitleChangeEvent
        change={{
          sequence: 2,
          operation_id: "same",
          old_title: "B",
          new_title: "C",
          actor: { kind: "user" },
          changed_at: 1_796_205_776,
        }}
      />
    </ChatTimeScope>,
  );
  expect(html).toContain('data-time-row="title-change:owner:same"');
  expect(html).toContain('data-time-row="title-change:user:same"');
  expect(html).toContain('data-title-change="owner:same"');
  expect(html).toContain('data-title-change="user:same"');
});
