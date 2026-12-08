import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { BoardIssue } from "./api";
import { Card } from "./IssueBoard";

const issue: BoardIssue = {
  id: "fixture-issue",
  short_number: 42,
  parent_issue_id: null,
  title: "示例卡片",
  issue_state: "cancelled",
  task_state: "running",
  stage: "cancelled",
  running: 2,
  repo_ids: ["demo-web", "demo-api"],
  attention: { chat_id: "main", question_message_id: "fixture-question" },
  pulls: [
    {
      number: 73,
      provider: "github",
      repository: "example/demo-web",
      observed_at: 1234,
      url: "https://github.com/example/demo-web/pull/73",
      facts: { state: "closed", draft: false, ci: "success" },
      observation_error: null,
    },
  ],
};

describe("board card status", () => {
  it("shows a known preparation without claiming a native Run", () => {
    const html = renderToStaticMarkup(
      <Card
        issue={{
          ...issue,
          issue_state: "open",
          task_state: "accepted",
          stage: "todo",
          running: 0,
          preparation: { agent: "Iris", phase: "checkout", repo_id: "florak" },
        }}
      />,
    );
    expect(html).toContain("Iris 已接手 · 正在检出 florak");
    expect(html).not.toContain("项运行中");
  });

  it.each([
    [undefined, "", ""],
    [{ next_ms: 0, paused: 0 }, "下次执行", "暂停"],
    [{ next_ms: 0, paused: 2 }, "另有 2 项暂停", ""],
    [{ next_ms: null, paused: 1 }, "定时已暂停", "下次执行"],
    [{ next_ms: null, paused: 3 }, "3 项定时已暂停", "下次执行"],
  ] as const)(
    "renders schedule hints for %j",
    (schedule, included, excluded) => {
      const html = renderToStaticMarkup(
        <Card issue={{ ...issue, schedule }} />,
      );
      if (included) expect(html).toContain(included);
      if (excluded) expect(html).not.toContain(excluded);
      if (!schedule) expect(html).not.toContain("board-schedule");
    },
  );
  it("omits badges on cancelled cards but preserves their links and repositories", () => {
    const html = renderToStaticMarkup(<Card issue={issue} />);

    expect(html).not.toMatch(
      /board-card-state|board-attention|pull-status|待你决定|2 项运行中|已关闭|CI 通过/,
    );
    expect(html).toContain('href="/issues/42">#42 示例卡片</a>');
    expect(html).toContain("demo-web · demo-api");
    expect(html).toContain(
      'href="https://github.com/example/demo-web/pull/73"',
    );
    expect(html).toContain("example/demo-web #73");
  });

  it.each(["waiting", "in_progress"] as const)(
    "marks only the pull that a task in the %s tree is waiting for",
    (stage) => {
      const pr = issue.pulls[0];
      const mr = {
        ...pr,
        provider: "codebase" as const,
        url: "https://code.byted.org/example/demo-web/merge_requests/73",
        facts: { state: "open", draft: true, ci: "pending" },
      };
      const html = renderToStaticMarkup(
        <Card
          issue={{
            ...issue,
            issue_state: "open",
            stage,
            pulls: [pr, mr],
            waiting_ci_urls: [pr.url],
          }}
        />,
      );
      expect(html).toContain(
        'aria-label="example/demo-web #73 · 已关闭 · 等待 CI · CI 汇总：通过"',
      );
      expect(html).toContain('aria-label="example/demo-web !73 · 草稿"');
      expect(html.match(/class="board-pull-ci"/g)).toHaveLength(1);
    },
  );

  it.each(["in_progress", "done"] as const)(
    "shows the pull state without CI on %s cards with collected facts",
    (stage) => {
      const html = renderToStaticMarkup(
        <Card
          issue={{
            ...issue,
            stage,
            issue_state: stage === "done" ? "closed" : "open",
          }}
        />,
      );

      expect(html).toContain("2 项运行中");
      expect(html).toContain('href="/#message-fixture-question">待你决定</a>');
      expect(html).toContain("已关闭");
      expect(html).not.toMatch(/等待 CI|board-pull-ci/);
    },
  );
});
