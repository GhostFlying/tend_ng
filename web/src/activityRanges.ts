import type { Message, Page } from "./api";

import { activityPosition, comparePosition as compare } from "./api";
type Position = ReturnType<typeof activityPosition>;
type Range = {
  start: Position;
  end: Position;
  cursor: number | null;
  endCursor?: number;
  first: string;
};
export type ActivityGap = {
  before: number;
  after?: number;
  lower: Position;
};
function position(message: Message): Position | undefined {
  const entry = message.delivery;
  if (entry?.sort_ms == null) return undefined;
  return activityPosition(message);
}

// Pages reached through old bookmarks or after a burst can be disjoint.
// Keep each segment's continuation until a fetched page actually joins it.
export function addActivityRange(
  prior: Range[],
  page: Page,
  before?: number,
): Range[] {
  if (page.activity_gap) {
    const { older_count, before: gapBefore } = page.activity_gap;
    return addActivityRange(
      addActivityRange(prior, {
        messages: page.messages.slice(0, older_count),
        next_before: page.next_before,
      }),
      { messages: page.messages.slice(older_count), next_before: gapBefore },
    );
  }
  const first = page.messages[0];
  const last = page.messages.at(-1);
  if (!first || !last) {
    if (before == null || !prior.some((r) => r.cursor === before)) return prior;
    return prior.map((r) =>
      r.cursor === before ? { ...r, cursor: page.next_before } : r,
    );
  }
  const start = position(first);
  const end = position(last);
  if (!start || !end) return prior;
  let added: Range = {
    start,
    end,
    first: first.id,
    cursor: page.next_before,
    endCursor: last.delivery?.position_cursor,
  };
  const ranges: Range[] = [];
  for (const r of prior) {
    if (
      (compare(added.end, r.start) < 0 || compare(r.end, added.start) < 0) &&
      r.cursor !== before
    ) {
      ranges.push(r);
      continue;
    }
    if (compare(r.start, added.start) < 0)
      added = { ...added, start: r.start, first: r.first, cursor: r.cursor };
    if (compare(r.end, added.end) > 0)
      added = { ...added, end: r.end, endCursor: r.endCursor };
  }
  ranges.push(added);
  return ranges.sort((a, b) => compare(a.start, b.start));
}

export function activityGapRows(ranges: Range[], messages: Message[]) {
  const gaps = new Map<string, ActivityGap>();
  for (let index = 1; index < ranges.length; index++) {
    const range = ranges[index];
    if (range.cursor == null) continue;
    // A delta can remove or move the boundary row while the historical
    // cursor stays valid. Keep the control ahead of the next visible row.
    const first = messages.find((message) => {
      const pos = position(message);
      return (
        pos && compare(pos, range.start) >= 0 && compare(pos, range.end) <= 0
      );
    });
    const lower = ranges[index - 1];
    if (first)
      gaps.set(first.id, {
        before: range.cursor,
        after: lower.endCursor,
        lower: lower.end,
      });
  }
  return gaps;
}

export function limitActivityGap(page: Page, gap: ActivityGap): Page {
  // A new Server enforces the lower bound in SQLite. Keep an exact merge
  // on older Servers as well, which may return the loaded lower slice.
  if (gap.after != null) return page;
  const messages = page.messages.filter((message) => {
    const pos = position(message);
    return pos && compare(pos, gap.lower) > 0;
  });
  return messages.length === page.messages.length
    ? page
    : { ...page, messages, next_before: null };
}

export function addActivityGapPage(
  prior: Range[],
  page: Page,
  gap: ActivityGap,
): Range[] {
  if (page.next_before != null)
    return addActivityRange(prior, page, gap.before);
  const upper = prior.findIndex((range) => range.cursor === gap.before);
  if (upper < 1 || compare(prior[upper - 1].end, gap.lower) !== 0) return prior;
  const lower = prior[upper - 1];
  return [
    ...prior.slice(0, upper - 1),
    { ...lower, end: prior[upper].end, endCursor: prior[upper].endCursor },
    ...prior.slice(upper + 1),
  ];
}

export async function seekHistoryAnchor(
  before: number | null,
  indexed: number | null,
  target: string,
  read: (before: number) => Promise<Page | undefined>,
  loaded: () => boolean,
  accept: (page: Page, requested: number) => void,
) {
  if (loaded()) return true;
  let cursor = indexed ?? before;
  while (cursor !== null) {
    const page = await read(cursor);
    if (!page) return false;
    accept(page, cursor);
    if (
      loaded() ||
      page.messages.some(
        (message) =>
          message.id === target || message.delivery?.aliases?.includes(target),
      )
    )
      return true;
    cursor = page.next_before;
  }
  return false;
}
