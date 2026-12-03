import type { Message, Page } from "./api";

type Position = readonly [number, number];
type Range = {
  start: Position;
  end: Position;
  cursor: number | null;
  first: string;
};
const compare = (a: Position, b: Position) => a[0] - b[0] || a[1] - b[1];
function position(message: Message): Position | undefined {
  const entry = message.delivery;
  if (entry?.sort_ms == null) return undefined;
  return [entry.sort_ms, entry.activity_seq ?? entry.seq];
}

// Pages reached through old bookmarks or after a burst can be disjoint.
// Keep each segment's continuation until a fetched page actually joins it.
export function addActivityRange(
  prior: Range[],
  page: Page,
  before?: number,
): Range[] {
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
  let added: Range = { start, end, first: first.id, cursor: page.next_before };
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
    if (compare(r.end, added.end) > 0) added = { ...added, end: r.end };
  }
  ranges.push(added);
  return ranges.sort((a, b) => compare(a.start, b.start));
}
