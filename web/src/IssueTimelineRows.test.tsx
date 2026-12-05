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
  issueDisplayUnit,
  markTimelineMirrors,
  messageAnchorId,
  TimelineAliases,
} from "./IssueTimelineRows";
import { TimelinePrompt } from "./IssueDelivery";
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
  it("folds assignment, claim, handover, another claim, rename and approval together", () => {
    const messages = [
      row(1, { delivery: entry(1, "assignment") }),
      authored(2, "takeover"),
      row(3, { delivery: entry(3, "handoff") }),
      authored(4, "takeover"),
      row(5, {
        title_change: {
          operation_id: "rename",
          old_title: "旧标题",
          new_title: "新标题",
          changed_at: at + 5,
          actor: { kind: "user" },
        },
      }),
      row(6, {
        approval: {
          decision: { id: "answer", version: 3, decided_at: at + 6 },
          issue_id: issue.id,
          report_title: "交付方案",
          before_message_id: null,
        },
      }),
    ];
    const html = render(messages);
    expect(summaries(html)).toHaveLength(1);
    expect(summaries(html)[0]).toContain("你批准了 v3");
    expect(summaries(html)[0]).toContain("前有 5 条事件");
    expect(summaries(html)[0]).toContain("<time");
    expect(html).not.toContain("<details open");
    expect(
      [...html.matchAll(/href="\/original\/(row-\d+)"/g)].map((m) => m[1]),
    ).toEqual(messages.map(({ id }) => id));
  });

  it("exposes a folded CI failure even when the latest event is a healthy claim", () => {
    const messages = [
      row(1, {
        delivery: entry(
          1,
          "external",
          {
            fact: {
              event: "ci",
              state: "failure",
              url: "https://github.com/example/repo/pull/52",
            },
          },
          "external_fact",
        ),
      }),
      row(2, {
        delivery: entry(2, "watch", { state: "failure", event: "ci" }),
      }),
      authored(3, "takeover"),
    ];
    const [latest] = summaries(render(messages));
    expect(latest).toContain("Rowan 已接手");
    expect(latest).toContain("含 1 项异常 · CI 失败");
    expect(summaries(render(messages.slice(0, 2)))).toHaveLength(1);
    const passed = row(4, {
      delivery: entry(
        4,
        "external",
        {
          fact: {
            event: "ci",
            state: "success",
            url: "https://github.com/example/repo/pull/52",
          },
        },
        "external_fact",
      ),
    });
    expect(summaries(render([...messages, passed]))[0]).toContain(
      "PR #52 CI 已通过",
    );
  });

  it("renders a latest blocked approval in text in the summary and the expanded original", () => {
    const messages = [
      row(1, { delivery: entry(1, "waitfor", { state: "failure" }) }),
      row(2, { delivery: entry(2, "subscribe", { state: "failed" }) }),
      row(3, {
        approval: {
          decision: {
            id: "blocked",
            version: 2,
            decided_at: at + 3,
            continuation_blocked: true,
          },
          issue_id: issue.id,
          report_title: "修订方案",
          before_message_id: null,
        },
      }),
    ];
    const html = render(messages, { anchor: messages[2].id });
    expect(summaries(html)[0]).toContain("你批准了 v2");
    expect(summaries(html)[0]).toContain("批准后未继续执行");
    expect(summaries(html)[0]).not.toContain("项异常");
    expect(html.split("</summary>")[1]).toContain("批准后未继续执行");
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
      "event",
      "event",
      "dialogue",
      "event",
      "event",
      "run",
      "event",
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
    expect(rows.map(issueDisplayUnit)).toEqual(["event", "dialogue"]);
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
    expect(summaries(html)[0]).toContain("前有 1 条事件");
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
    expect(issueDisplayUnit(settled[0])).toBe("event");
    expect(renderCard(settled[0])).toBe("");
  });
});
