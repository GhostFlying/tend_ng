import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import {
  activityGapRows,
  addActivityRange,
  addActivityGapPage,
  limitActivityGap,
  seekHistoryAnchor,
  type ActivityGap,
} from "./activityRanges";
import { mergeMessages, readIssueDeliveryAnchor, readMessages } from "./api";
import type { IssueDeliveryEntry, IssueMessage, Message } from "./api";
import {
  IssueTimelineRows,
  approvalBlockedText,
  externalSummary,
  issueDisplayUnit,
  markTimelineMirrors,
  messageAnchorId,
  TimelineAliases,
} from "./IssueTimelineRows";
import { IssueDeliveryRow, TimelinePrompt } from "./IssueDelivery";
import { beginSession } from "./webSession";

const at = 1_796_320_800;
const issue = { id: "issue", number: 320, title: "交接后保持等待" };

function row(index: number, overrides: Partial<Message> = {}): Message {
  return {
    id: `row-${index}`,
    author: "router",
    text: "",
    reply_to: null,
    router_state: null,
    router_error: null,
    created_at: at + index,
    ...overrides,
  };
}

function entry(
  index: number,
  type: string,
  fact: Record<string, unknown> = {},
  kind = "activity",
): IssueDeliveryEntry {
  return {
    seq: index,
    position_cursor: -index,
    sort_ms: (at + index) * 1000,
    recorded_ms: (at + index) * 1000,
    message_id: null,
    approval: null,
    event: {
      kind,
      source_issue: issue,
      source_task: null,
      source_run: null,
      fact: { type, ...fact },
    },
    receipts: { receipts: [], next_after: null },
  };
}

function authored(index: number, kind: IssueMessage["kind"], text = "") {
  const r = row(index, { text, delivery: entry(index, "message") });
  return {
    ...r,
    issue: {
      id: r.id,
      issue_id: issue.id,
      issue_title: issue.title,
      short_number: issue.number,
      kind,
      text,
      author: "Rowan",
      reply_to: null,
      run_id: kind === "run" ? "run" : null,
      source_message_id: null,
    },
  };
}

function render(
  messages: Message[],
  opts: {
    anchor?: string;
    gaps?: ReadonlyMap<string, ActivityGap>;
  } = {},
) {
  const rows = messages.map((message) => (
    <li id={`message-${message.id}`} key={message.id}>
      <TimelineAliases message={message} />
      <a href={`/original/${message.id}`}>原条目 {message.id}</a>
      {approvalBlockedText(message)}
    </li>
  ));
  return renderToStaticMarkup(
    <IssueTimelineRows
      messages={messages}
      rows={rows}
      anchor={opts.anchor}
      gaps={opts.gaps ?? new Map()}
      onLoadGap={() => {}}
    />,
  );
}

function summaries(html: string) {
  return [...html.matchAll(/<summary>(.*?)<\/summary>/g)].map((m) => m[1]);
}

describe("Issue timeline units", () => {
  const activity = (
    index: number,
    type: string,
    fact = {},
    kind = "activity",
  ) => row(index, { delivery: entry(index, type, fact, kind) });

  it("folds the four #355 plumbing records with a neutral count and chronological preview", () => {
    const messages = [
      authored(0, "user", "你能结合 krypton 代码定位问题么"),
      activity(1, "message_enqueued"),
      activity(2, "task_phase", {
        task: "task",
        previous: "waiting",
        state: "running",
      }),
      activity(3, "received", { agent: "Willow" }),
      activity(4, "group_delivery"),
      authored(5, "agent", "定位到纹理释放顺序"),
    ];
    const html = render(messages);
    const [summary] = summaries(html);
    expect(summary).toContain('class="activity-group-title">4 条流转记录');
    expect(summary).toContain(
      "· 消息入队、Task 执行中、Willow 已收到、飞书群已同步",
    );
    expect(summary).not.toMatch(/飞书群投递已确认|前有 3 条事件/);
    expect(summary).toContain(new Date((at + 4) * 1000).toISOString());
    expect(html).not.toMatch(/<details (?:open|data-anomaly)/);
    expect(
      [...html.matchAll(/href="\/original\/(row-\d+)"/g)].map((m) => m[1]),
    ).toEqual(messages.map(({ id }) => id));
  });

  it("deduplicates first-seen labels, caps the preview, and falls back to the last recorded time", () => {
    const messages = [
      activity(1, "message_enqueued"),
      activity(2, "transition", { task: "task", state: "waiting" }),
      activity(3, "message_enqueued"),
      activity(4, "received"),
      authored(5, "takeover"),
      activity(6, "steer_received"),
      row(7, { created_at: null }),
    ];
    const [summary] = summaries(render(messages));
    expect(summary).toContain("7 条流转记录");
    expect(summary).toContain(
      "· 消息入队、Task 等待中、Agent 已收到、Rowan 已接手等",
    );
    expect(summary).toContain(new Date((at + 6) * 1000).toISOString());
  });

  const approval = row(3, {
    approval: {
      decision: {
        id: "answer",
        version: 3,
        decided_at: at + 3,
        continuation_blocked: true,
      },
      issue_id: issue.id,
      report_title: "交付方案",
      before_message_id: null,
    },
  });
  const withdrawal = authored(3, "agent");
  it.each([
    ["approval", approval],
    [
      "title change",
      row(3, {
        title_change: {
          operation_id: "rename",
          old_title: "旧标题",
          new_title: "新标题",
          changed_at: at + 3,
          actor: { kind: "user" },
        },
      }),
    ],
    [
      "attention withdrawal",
      {
        ...withdrawal,
        issue: {
          ...withdrawal.issue,
          attention_withdrawal: {
            attention_id: "ask",
            operation_id: "withdraw",
            agent_id: "Rowan",
            recorded_at: at + 3,
          },
        },
      },
    ],
    [
      "Issue transition",
      activity(3, "transition", { previous: "open", state: "closed" }),
    ],
    ["external delivery", activity(3, "external", {}, "external_fact")],
    ...[
      "created",
      "state_request",
      "close_request",
      "user_closed",
      "admission",
      "pull_link",
      "external",
      "group_state",
      "schedule_operation",
    ].map((type) => [type, activity(3, type)] as const),
  ] as const)("keeps %s standalone between trace folds", (_name, milestone) => {
    const messages = [
      activity(1, "assignment"),
      authored(2, "takeover"),
      milestone,
      activity(4, "handoff"),
      activity(5, "group_delivery"),
      activity(6, "watch", { state: "failure", event: "ci" }),
    ];
    expect(messages.map(issueDisplayUnit)).toEqual([
      "trace",
      "trace",
      "milestone",
      "trace",
      "trace",
      "trace",
    ]);
    const html = render(messages, { anchor: milestone.id });
    const [before, after] = summaries(html);
    expect(summaries(html)).toHaveLength(2);
    expect(before).toContain("2 条流转记录");
    expect(after).toContain("3 条流转记录");
    expect(after).not.toContain("项异常");
    expect(html).toMatch(
      /<\/ol><\/details><\/li><li id="message-row-3".*?<\/li><li.*?class="activity-group"/,
    );
    expect(html).not.toContain("<details open");
    if (milestone === approval)
      expect(html).toMatch(/id="message-row-3".*批准后未继续执行<\/li>/);
  });

  it.each([0, 2])(
    "reports an anomaly at index %d, including the last trace",
    (position) => {
      const messages = [
        activity(1, "assignment"),
        activity(2, "handoff"),
        activity(3, "group_delivery"),
      ];
      messages[position] = activity(position + 1, "steer_result", {
        state: "unknown",
      });
      const html = render(messages);
      expect(html).toContain('<details data-anomaly="">');
      expect(summaries(html)[0]).toContain(
        "含 1 项异常 · 送入当前回合 · 送达未确认",
      );
    },
  );

  it("counts repeated anomalies without repeating the reason", () => {
    const first = activity(1, "steer_result", { state: "unknown" });
    const last = activity(3, "steer_result", { state: "unknown" });
    const other = activity(2, "watch", {}, "no_candidate");
    expect(summaries(render([first, last]))[0]).toContain(
      "含 2 项异常 · 送入当前回合 · 送达未确认",
    );
    expect(summaries(render([first, other, last]))[0]).toContain(
      "含 3 项异常</span>",
    );
  });

  it.each([
    ["issue", "no_candidate", null],
    ["parent", "no_candidate", "来源 Issue"],
    ["issue", "external_fact", "本 Issue"],
    ["issue", "codebase_review_comment", "本 Issue"],
  ] as const)(
    "shows the needed delivery provenance for %s and %s",
    (opened, kind, provenance) => {
      const html = renderToStaticMarkup(
        <IssueDeliveryRow
          delivery={entry(1, kind, {}, kind)}
          issue={opened}
          id="delivery"
        />,
      );
      const heading = html.match(
        /class="issue-delivery-heading">(.*?)<\/div>/,
      )?.[1];
      expect(heading).toBeDefined();
      if (provenance) expect(heading).toContain(provenance);
      else expect(heading).not.toMatch(/本 Issue|来源 Issue/);
    },
  );

  it.each([
    [
      "https://code.byted.org/lynx/lynx/merge_requests/76627",
      "approved",
      "Codebase !76627 · 审批已通过",
      "MR !76627 审批 已通过",
    ],
    [
      "https://github.com/example/guide/pull/73",
      "review_required",
      "GitHub PR #73 · 新增审批（待补齐门禁）",
      "PR #73 审批 待补齐",
    ],
    [
      "https://code.byted.org/lynx/lynx/merge_requests/76451",
      "changes_requested",
      "Codebase !76451 · 请求修改",
      "MR !76451 审批 请求修改",
    ],
  ])("displays the review delivery for %s", (url, state, title, summary) => {
    const delivery = entry(
      1,
      "external",
      {
        fact: { event: "review", url, state, approved_by: ["alice", "zoe"] },
      },
      "external_fact",
    );
    expect(externalSummary(delivery)).toBe(summary);
    const html = renderToStaticMarkup(
      <IssueDeliveryRow delivery={delivery} issue={issue.id} id="review" />,
    );
    expect(html).toContain(title);
    expect(html).toContain("批准者 · alice、zoe");
  });

  it("never folds original dialogue or a Run into neighboring events", () => {
    const messages = [
      authored(1, "takeover"),
      authored(2, "takeover"),
      authored(3, "dispatch", "请核对交接结果"),
      authored(4, "takeover"),
      authored(5, "takeover"),
      authored(6, "run"),
      authored(7, "takeover"),
      authored(8, "agent", "交付结论"),
    ];
    expect(messages.map(issueDisplayUnit)).toEqual([
      "trace",
      "trace",
      "dialogue",
      "trace",
      "trace",
      "run",
      "trace",
      "dialogue",
    ]);
    const html = render(messages);
    expect(summaries(html)).toHaveLength(2);
    expect(
      html.match(/<\/details><\/li><li id="message-row-3"/),
    ).not.toBeNull();
    expect(
      html.match(/<\/details><\/li><li id="message-row-6"/),
    ).not.toBeNull();
  });

  it("keeps the native primary as the visible report body and its mirror as evidence", () => {
    const primary = authored(2, "agent", "结论通过");
    const rows = markTimelineMirrors([
      row(1, {
        delivery: entry(1, "report", {
          report: "report-id",
          summary: "结论通过",
        }),
      }),
      {
        ...primary,
        issue: {
          ...primary.issue,
          native_reply: {
            primary: "report",
            source_id: "report-id",
            user_message_ids: [],
          },
        },
      },
    ]);
    expect(rows.map(issueDisplayUnit)).toEqual(["trace", "dialogue"]);
    expect(rows[0].delivery?.event?.fact.original_anchor).toBe(primary.id);
  });

  it("auto-opens exactly the chain containing the hash or resolved alias", () => {
    const messages = [
      row(1, {
        delivery: {
          ...entry(1, "rename"),
          aliases: ["title-change-user:rename"],
        },
      }),
      authored(2, "takeover"),
      authored(3, "agent", "交付正文"),
      authored(4, "takeover"),
      authored(5, "takeover"),
    ];
    const anchor = messageAnchorId("#message-title-change-user%3Arename");
    expect(anchor).toBe("title-change-user:rename");
    const html = render(messages, { anchor });
    expect(html.match(/<details open=""/g)).toHaveLength(1);
    expect(html.indexOf("<details open")).toBeLessThan(
      html.indexOf("message-title-change-user:rename"),
    );
  });

  it("shows the first-screen gap between the anchor slice and the latest chain", () => {
    const messages = [
      authored(1, "agent", "最新交付"),
      authored(2, "takeover"),
      authored(201, "takeover"),
      authored(202, "takeover"),
    ];
    const ranges = addActivityRange([], {
      messages,
      next_before: -1,
      activity_gap: { older_count: 2, before: -201 },
    });
    expect(ranges.map(({ first, cursor }) => [first, cursor])).toEqual([
      ["row-1", -1],
      ["row-201", -201],
    ]);
    expect(
      activityGapRows(
        ranges,
        messages.filter(({ id }) => id !== "row-201"),
      ).get("row-202"),
    ).toMatchObject({ before: -201, after: -2 });
    const html = render(messages, {
      gaps: activityGapRows(ranges, messages),
    });
    expect(html).toMatch(
      /message-row-1.*message-row-2.*读取中间动态.*<summary>.*message-row-201.*message-row-202/,
    );
    expect(summaries(html)[0]).toContain("2 条流转记录");
    const joined = addActivityRange(
      ranges,
      {
        messages: [messages[1], authored(200, "takeover")],
        next_before: -2,
      },
      -201,
    );
    expect(joined.map(({ first, cursor }) => [first, cursor])).toEqual([
      ["row-1", -1],
    ]);
  });

  it("exhausts a 173-row gap without consuming any of the lower slice or its continuation", () => {
    const older = [authored(2, "agent", "最新交付"), authored(3, "takeover")];
    const latest = Array.from({ length: 50 }, (_, i) =>
      authored(177 + i, "takeover"),
    );
    let messages: Message[] = [...older, ...latest];
    let ranges = addActivityRange([], {
      messages,
      next_before: -2,
      activity_gap: { older_count: 2, before: -177 },
    });
    const merged: Message[] = [];
    const sizes: number[] = [];
    for (const cursor of [-177, -127, -77, -27]) {
      const gap = [...activityGapRows(ranges, messages).values()][0];
      expect(gap).toMatchObject({ before: cursor, after: -3 });
      const end = -cursor - 1;
      // An older Server can overlap the stop on the final page. The client
      // must join exactly there without replacing the older cursor.
      const start = Math.max(1, end - 49);
      const page = limitActivityGap(
        {
          messages: Array.from({ length: end - start + 1 }, (_, i) =>
            authored(start + i, "takeover"),
          ),
          next_before: -start,
        },
        { ...gap, after: undefined },
      );
      merged.unshift(...page.messages);
      sizes.push(page.messages.length);
      ranges = addActivityGapPage(ranges, page, gap);
      messages = mergeMessages(messages, page.messages, true);
      expect(ranges[0]?.cursor).toBe(-2);
    }
    expect(sizes).toEqual([50, 50, 50, 23]);
    expect(merged.map((m) => m.id)).toEqual(
      Array.from({ length: 173 }, (_, i) => `row-${4 + i}`),
    );
    expect(activityGapRows(ranges, messages).size).toBe(0);
    expect(messages).toHaveLength(225);
  });

  it.each(["initial bookmark", "in-page hashchange"])(
    "seeks a gap directly for an %s even with a finite older slice",
    async () => {
      const read = vi.fn(async (cursor: number) => ({
        messages:
          cursor === -122
            ? [authored(3, "takeover")]
            : [authored(1, "agent", "更早")],
        next_before: null,
      }));
      const accept = vi.fn();
      const target = messageAnchorId("#message-row-3");
      expect(
        await seekHistoryAnchor(-115, -122, target, read, () => false, accept),
      ).toBe(true);
      expect(read.mock.calls).toEqual([[-122]]);
      expect(accept).toHaveBeenCalledTimes(1);
    },
  );

  it("does not seek a mounted row, and preserves the finite older-history fallback", async () => {
    const read = vi.fn(async () => ({
      messages: [authored(1, "agent", "更早")],
      next_before: null,
    }));
    const accept = vi.fn();
    expect(
      await seekHistoryAnchor(-2, -3, "row-4", read, () => true, accept),
    ).toBe(true);
    expect(read).not.toHaveBeenCalled();
    expect(
      await seekHistoryAnchor(-2, null, "row-1", read, () => false, accept),
    ).toBe(true);
    expect(read.mock.calls).toEqual([[-2]]);
  });

  it("uses the frozen older continuation when v115 only resolves the current position", async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(
        Response.json({ error: "invalid message anchor" }, { status: 400 }),
      )
      .mockResolvedValueOnce(
        Response.json({ message_id: "delivery-3", before: -2 }),
      )
      .mockResolvedValueOnce(
        Response.json({
          title: issue.title,
          activity_version: 78,
          next_before: null,
          messages: [],
          delivery_entries: [entry(3, "handoff"), entry(4, "handoff")],
        }),
      );
    vi.stubGlobal("fetch", fetch);
    const endSession = beginSession(() => {});
    const signal = new AbortController().signal;
    try {
      const anchor = await readIssueDeliveryAnchor(
        issue.id,
        "old-alias",
        signal,
        78,
      );
      expect(anchor).toEqual({ message_id: "delivery-3", before: null });
      const target = anchor!.message_id!;
      const accepted: Message[] = [];
      expect(
        await seekHistoryAnchor(
          -29,
          anchor?.before ?? null,
          target,
          (cursor) =>
            readMessages(cursor, signal, issue.id, undefined, { snapshot: 78 }),
          () => false,
          (page) => accepted.push(...page.messages),
        ),
      ).toBe(true);
      expect(fetch.mock.calls.map(([path]) => path)).toEqual([
        "/api/v1/issues/issue/deliveries/message/old-alias?snapshot=78",
        "/api/v1/issues/issue/deliveries/message/old-alias",
        "/api/v1/issues/issue/messages?timeline=activity&snapshot=78&before=-29",
      ]);
      expect(render(accepted, { anchor: target })).toMatch(
        /<details open="".*id="message-delivery-3"/,
      );
    } finally {
      endSession();
      vi.unstubAllGlobals();
    }
  });

  it("updates an anchored proposal card in place on the live revision and removes its action when settled", () => {
    const original = row(1, {
      delivery: {
        ...entry(1, "attention"),
        prompt: {
          attention_id: "ask",
          question_id: "question",
          question: "请审阅第一版",
          proposal_version: 1,
        },
      },
    });
    const revised = {
      ...original,
      delivery: {
        ...original.delivery!,
        prompt: {
          ...original.delivery!.prompt!,
          question: "请审阅更新后的版本",
          proposal_version: 2,
        },
      },
    };
    const renderCard = (message: Message) =>
      renderToStaticMarkup(
        message.delivery?.prompt ? (
          <TimelinePrompt
            prompt={message.delivery.prompt}
            source={issue}
            issue={issue.id}
          />
        ) : null,
      );
    const initial = [original, authored(300, "takeover")];
    expect(renderCard(initial[0])).toContain("查看 v1 方案并决定");
    const live = mergeMessages(initial, [revised]);
    expect(live).toHaveLength(2);
    expect(live[0].id).toBe(original.id);
    expect(renderCard(live[0])).toContain("查看 v2 方案并决定");
    expect(renderCard(live[0])).toContain("请审阅更新后的版本");
    const settled = mergeMessages(live, [
      { ...original, delivery: { ...original.delivery!, prompt: undefined } },
    ]);
    expect(issueDisplayUnit(settled[0])).toBe("trace");
    expect(renderCard(settled[0])).toBe("");
  });
});
