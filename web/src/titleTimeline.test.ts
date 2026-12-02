import { expect, it } from "vitest";
import type { IssueTitleChange, Message } from "./api";
import {
  applyTitleHistoryPage,
  mergeTitleChanges,
  titleChangeId,
  titleChangeKey,
  titleTimelineMessages,
} from "./titleTimeline";

function message(id: string, created_at: number): Message {
  return {
    id,
    text: "",
    author: "router",
    created_at,
    reply_to: null,
    router_state: null,
    router_error: null,
  };
}

function change(
  sequence: number,
  operation_id: string,
  old_title: string,
  new_title: string,
  changed_at: number,
  actor: IssueTitleChange["actor"] = { kind: "owner", agent_id: "Iris" },
): IssueTitleChange {
  return {
    sequence,
    operation_id,
    old_title,
    new_title,
    actor,
    changed_at,
  };
}

function sequenceChange(sequence: number, changed_at: number) {
  return change(
    sequence,
    `op-${sequence}`,
    `Title ${sequence - 1}`,
    `Title ${sequence}`,
    changed_at,
  );
}

it("places the four reference renames at their actual times once each", () => {
  const messages = [
    message("dispatch", 100),
    message("weekly-user", 200),
    message("weekly-run", 201),
    message("weekly-agent", 300),
    message("hourly-run", 400),
    message("hourly-agent", 500),
    message("pick-user", 600),
    message("pick-run", 601),
    message("wrong-send", 700),
    message("stop-agent", 800),
    message("publish-blocker", 801),
    message("stop-reply", 900),
  ];
  const changes = [
    change(1, "rename-1", "核查 Crash 复查结论", "核查 weekly 独灰群", 205),
    change(2, "rename-2", "核查 weekly 独灰群", "每小时复查", 450),
    change(3, "rename-3", "每小时复查", "拣入 weekly 并发布 SDK", 610),
    change(4, "rename-4", "拣入 weekly 并发布 SDK", "每小时复查", 820),
  ];

  const timeline = titleTimelineMessages(messages, changes);
  expect(timeline.map((row) => row.id)).toEqual([
    "dispatch",
    "weekly-user",
    "weekly-run",
    titleChangeId(changes[0]!),
    "weekly-agent",
    "hourly-run",
    titleChangeId(changes[1]!),
    "hourly-agent",
    "pick-user",
    "pick-run",
    titleChangeId(changes[2]!),
    "wrong-send",
    "stop-agent",
    "publish-blocker",
    titleChangeId(changes[3]!),
    "stop-reply",
  ]);
});

it("deduplicates a rename by its durable sequence across pages", () => {
  const first = change(1, "rename-1", "Old", "Middle", 200);
  const second = change(2, "rename-2", "Middle", "New", 400);
  const merged = mergeTitleChanges([second], [second, first]);
  expect(merged.map((row) => row.sequence)).toEqual([1, 2]);
  expect(mergeTitleChanges(merged, [first, second])).toBe(merged);
});

it("does not collide a user and Owner record that share an operation ID", () => {
  const owner = change(1, "same", "A", "B", 200, {
    kind: "owner",
    agent_id: "Iris",
  });
  const user = change(2, "same", "B", "C", 300, { kind: "user" });
  const merged = mergeTitleChanges([], [user, owner]);
  expect(merged).toHaveLength(2);
  expect(new Set(merged.map(titleChangeId)).size).toBe(2);
});

it("keeps the durable sequence for renames in the same second", () => {
  const first = change(1, "rename-a", "Start", "One", 300);
  const second = change(2, "rename-b", "One", "Two", 300);
  const third = change(3, "rename-c", "Two", "Three", 300);
  const fourth = change(4, "rename-d", "Three", "Four", 300);
  const latest = mergeTitleChanges([], [fourth, third]);
  const merged = mergeTitleChanges(latest, [second, first]);
  expect(merged.map((row) => row.operation_id)).toEqual([
    "rename-a",
    "rename-b",
    "rename-c",
    "rename-d",
  ]);
});

it("fills a gap when a latest page jumps past the known range", () => {
  const current = Array.from({ length: 12 }, (_, index) =>
    sequenceChange(index + 1, 100 + index),
  );
  const latest = Array.from({ length: 12 }, (_, index) =>
    sequenceChange(14 + index, 200 + index),
  );
  const afterLatest = applyTitleHistoryPage(
    current,
    { older: 1, gaps: [] },
    { changes: latest, next_before: 14 },
    "latest",
  );
  expect(afterLatest.state.gaps).toEqual([{ cursor: 14, target: 12 }]);
  expect(afterLatest.state.older).toBe(1);

  const gapPage = Array.from({ length: 12 }, (_, index) =>
    sequenceChange(2 + index, 150 + index),
  );
  const afterGap = applyTitleHistoryPage(
    afterLatest.changes,
    afterLatest.state,
    { changes: gapPage, next_before: 2 },
    "gap",
    12,
  );
  expect(afterGap.state.gaps).toEqual([]);
  expect(afterGap.changes.map((row) => row.sequence)).toEqual(
    Array.from({ length: 25 }, (_, index) => index + 1),
  );
});

it("keeps a second gap while the first one is still being filled", () => {
  const first = sequenceChange(1, 100);
  const firstLatest = Array.from({ length: 12 }, (_, index) =>
    sequenceChange(15 + index, 200 + index),
  );
  const secondLatest = Array.from({ length: 12 }, (_, index) =>
    sequenceChange(28 + index, 300 + index),
  );
  let state = applyTitleHistoryPage(
    [first],
    { older: 1, gaps: [] },
    { changes: firstLatest, next_before: 15 },
    "latest",
  );
  state = applyTitleHistoryPage(
    state.changes,
    state.state,
    { changes: secondLatest, next_before: 28 },
    "latest",
  );
  expect(state.state.gaps).toEqual([
    { cursor: 15, target: 1 },
    { cursor: 28, target: 26 },
  ]);

  const lower = Array.from({ length: 12 }, (_, index) =>
    sequenceChange(3 + index, 150 + index),
  );
  state = applyTitleHistoryPage(
    state.changes,
    state.state,
    { changes: lower, next_before: 3 },
    "gap",
    1,
  );
  expect(state.state.gaps).toEqual([
    { cursor: 3, target: 1 },
    { cursor: 28, target: 26 },
  ]);
  const bottom = [first, sequenceChange(2, 102)];
  state = applyTitleHistoryPage(
    state.changes,
    state.state,
    { changes: bottom, next_before: null },
    "gap",
    1,
  );
  expect(state.state.gaps).toEqual([{ cursor: 28, target: 26 }]);

  const middle = Array.from({ length: 12 }, (_, index) =>
    sequenceChange(16 + index, 250 + index),
  );
  state = applyTitleHistoryPage(
    state.changes,
    state.state,
    { changes: middle, next_before: 16 },
    "gap",
    26,
  );
  expect(state.state.gaps).toEqual([]);
  expect(state.changes.map((row) => row.sequence)).toEqual(
    Array.from({ length: 39 }, (_, index) => index + 1),
  );
});

it("reconciles an old page without sequence and keeps the sequence evidence", () => {
  const ownerWithSequence = change(1, "original", "Old", "New", 100);
  const ownerWithoutSequence = {
    ...change(1, "original", "Old", "New", 100),
    sequence: undefined,
  };
  expect(
    mergeTitleChanges([], [ownerWithoutSequence, ownerWithSequence]),
  ).toEqual([ownerWithSequence]);

  const current = Array.from({ length: 12 }, (_, index) =>
    change(
      13 + index,
      `new-${index}`,
      `New ${index}`,
      `New ${index + 1}`,
      200 + index,
    ),
  );
  const legacy = Array.from({ length: 12 }, (_, index) => ({
    ...change(
      1 + index,
      `legacy-${index}`,
      `Legacy ${index}`,
      `Legacy ${index + 1}`,
      100 + index,
    ),
    sequence: undefined,
  }));
  let state = applyTitleHistoryPage(
    current,
    { older: 13, gaps: [] },
    { changes: legacy, next_before: 1 },
    "older",
  );
  const latest = Array.from({ length: 12 }, (_, index) =>
    change(
      26 + index,
      `latest-${index}`,
      `Latest ${index}`,
      `Latest ${index + 1}`,
      300 + index,
    ),
  );
  state = applyTitleHistoryPage(
    state.changes,
    state.state,
    { changes: latest, next_before: 26 },
    "latest",
  );
  expect(state.state.gaps).toEqual([{ cursor: 26, target: 24 }]);
  const bridge = Array.from({ length: 12 }, (_, index) =>
    change(
      14 + index,
      `bridge-${index}`,
      `Bridge ${index}`,
      `Bridge ${index + 1}`,
      250 + index,
    ),
  );
  state = applyTitleHistoryPage(
    state.changes,
    state.state,
    { changes: bridge, next_before: 14 },
    "gap",
    24,
  );
  expect(state.state.gaps).toEqual([]);
  expect(state.changes.some((row) => row.sequence === 25)).toBe(true);
});

it("uses a total same-second order when legacy and sequenced records mix", () => {
  const seq1 = change(1, "z", "A", "B", 300);
  const seq2 = change(2, "a", "B", "C", 300);
  const legacy = {
    ...change(1, "m", "C", "D", 300),
    sequence: undefined,
  };
  const merged = mergeTitleChanges([], [seq2, legacy, seq1]);
  expect(merged.map(titleChangeKey)).toEqual(["owner:m", "owner:z", "owner:a"]);
  expect(
    merged
      .filter((row) => row.sequence !== undefined)
      .map((row) => row.sequence),
  ).toEqual([1, 2]);
});

it("keeps known sequence order when an old page shares the same second", () => {
  const current = Array.from({ length: 12 }, (_, index) =>
    sequenceChange(13 + index, 300),
  );
  const legacy = Array.from({ length: 12 }, (_, index) => ({
    ...change(
      1 + index,
      `legacy-${index}`,
      `Legacy ${index}`,
      `Legacy ${index + 1}`,
      300,
    ),
    sequence: undefined,
  }));
  const latest = Array.from({ length: 12 }, (_, index) =>
    sequenceChange(14 + index, 300),
  );
  let state = applyTitleHistoryPage(
    current,
    { older: 13, gaps: [] },
    { changes: legacy, next_before: 1 },
    "older",
  );
  state = applyTitleHistoryPage(
    state.changes,
    state.state,
    { changes: latest, next_before: 14 },
    "latest",
  );
  expect(
    state.changes
      .filter((row) => row.sequence !== undefined)
      .map((row) => row.sequence),
  ).toEqual(Array.from({ length: 13 }, (_, index) => index + 13));
  expect(
    state.changes.slice(0, 12).every((row) => row.sequence === undefined),
  ).toBe(true);
});

it("never renders a same-title rename", () => {
  const noChange = change(1, "no-change", "Same", "Same", 300);
  expect(mergeTitleChanges([], [noChange])).toEqual([]);
  expect(
    titleTimelineMessages([message("only", 100)], [noChange]).map(
      (row) => row.id,
    ),
  ).toEqual(["only"]);
});

it("sorts a non-monotonic message page by recorded business time", () => {
  const timeline = titleTimelineMessages(
    [message("dispatch", 0), message("web", 80), message("late-feishu", 20)],
    [change(1, "rename", "Old", "New", 50)],
  );
  expect(timeline.map((row) => row.id)).toEqual([
    "dispatch",
    "late-feishu",
    titleChangeId(change(1, "rename", "Old", "New", 50)),
    "web",
  ]);
});

it("uses delivery time when a synthetic timeline row has no message clock", () => {
  const delivery: Message = {
    id: "delivery-9",
    text: "",
    author: "router",
    reply_to: null,
    router_state: null,
    router_error: null,
    delivery: {
      seq: 9,
      recorded_ms: 250_000,
      message_id: null,
      message_in_scope: true,
      event: null,
      approval: null,
      receipts: { receipts: [], next_after: null },
    },
  };
  const timeline = titleTimelineMessages(
    [message("before", 200), delivery, message("after", 300)],
    [change(1, "rename", "Old", "New", 250)],
  );
  expect(timeline.map((row) => row.id)).toEqual([
    "before",
    titleChangeId(change(1, "rename", "Old", "New", 250)),
    "delivery-9",
    "after",
  ]);
});
