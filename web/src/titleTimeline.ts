import type { IssueTitleChange, IssueTitleHistory, Message } from "./api";

function visible(change: IssueTitleChange) {
  return change.old_title !== change.new_title;
}

export function titleChangeKey(change: IssueTitleChange) {
  return `${change.actor.kind}:${change.operation_id}`;
}

function ordered(left: IssueTitleChange, right: IssueTitleChange) {
  const byTime = left.changed_at - right.changed_at;
  if (byTime) return byTime;
  // Legacy pages without a sequence cannot be interleaved exactly. Keep each
  // such record before sequenced records in the same second, then use the
  // namespaced identity. This is a total order and never disturbs the known
  // sequence order when old and new Server pages are mixed.
  if (left.sequence === undefined && right.sequence !== undefined) return -1;
  if (left.sequence !== undefined && right.sequence === undefined) return 1;
  if (left.sequence !== undefined && right.sequence !== undefined) {
    const bySequence = left.sequence - right.sequence;
    if (bySequence) return bySequence;
  }
  return titleChangeKey(left).localeCompare(titleChangeKey(right));
}

export function titleChangeId(change: IssueTitleChange) {
  return `title-change-${titleChangeKey(change)}`;
}

export function mergeTitleChanges(
  current: readonly IssueTitleChange[],
  incoming: readonly IssueTitleChange[],
) {
  const byIdentity = new Map<string, IssueTitleChange>();
  let changed = false;
  function add(changes: readonly IssueTitleChange[], markChanged: boolean) {
    for (const change of changes) {
      if (!visible(change)) {
        changed = true;
        continue;
      }
      const identity = titleChangeKey(change);
      const previous = byIdentity.get(identity);
      const merged = previous
        ? previous.sequence !== undefined && change.sequence === undefined
          ? previous
          : {
              ...previous,
              ...change,
              sequence: change.sequence ?? previous.sequence,
            }
        : change;
      if (previous && JSON.stringify(previous) === JSON.stringify(merged))
        continue;
      byIdentity.set(identity, merged);
      if (markChanged) changed = true;
      else if (previous) changed = true;
    }
  }
  add(current, false);
  add(incoming, true);
  return changed
    ? Array.from(byIdentity.values()).sort(ordered)
    : (current as IssueTitleChange[]);
}

function titleSequenceRange(changes: readonly IssueTitleChange[]) {
  let minimum = Number.POSITIVE_INFINITY;
  let maximum = Number.NEGATIVE_INFINITY;
  let found = false;
  for (const change of changes) {
    if (change.sequence === undefined) continue;
    found = true;
    minimum = Math.min(minimum, change.sequence);
    maximum = Math.max(maximum, change.sequence);
  }
  return found ? { minimum, maximum } : null;
}

export type TitleHistoryGap = { cursor: number; target: number };

export type TitleHistoryState = {
  older: number | null | undefined;
  gaps: TitleHistoryGap[];
};

export type TitleHistoryPageKind = "latest" | "older" | "gap";

/**
 * Folds one bounded title-history page into the loaded records. A latest page
 * that is entirely newer than the known range opens a gap at its own cursor
 * until the fetched pages overlap the known range. The older cursor remains
 * separate so new activity cannot discard older conversation coverage.
 */
export function applyTitleHistoryPage(
  current: readonly IssueTitleChange[],
  state: TitleHistoryState,
  page: IssueTitleHistory,
  kind: TitleHistoryPageKind,
  gapTarget?: number,
) {
  const previousRange = titleSequenceRange(current);
  const changes = mergeTitleChanges(current, page.changes);
  const nextBefore = page.next_before ?? null;
  let older = state.older;
  let gaps = state.gaps;

  if (kind === "latest") {
    if (!current.length) older = nextBefore;
    const incomingRange = titleSequenceRange(page.changes);
    if (
      previousRange &&
      incomingRange &&
      incomingRange.minimum > previousRange.maximum + 1 &&
      !gaps.some((gap) => gap.target === previousRange.maximum) &&
      nextBefore !== null
    ) {
      gaps = [
        ...gaps,
        { cursor: nextBefore, target: previousRange.maximum },
      ].sort((left, right) => left.target - right.target);
    }
  } else if (kind === "older") {
    older = nextBefore;
  } else {
    const gap = gaps.find((gap) => gap.target === gapTarget);
    if (!gap) return { changes, state: { older, gaps } };
    const incomingRange = titleSequenceRange(page.changes);
    if (
      nextBefore === null ||
      (incomingRange && incomingRange.minimum <= gap.target)
    ) {
      gaps = gaps.filter((gap) => gap.target !== gapTarget);
    } else {
      gaps = gaps.map((gap) =>
        gap.target === gapTarget ? { ...gap, cursor: nextBefore } : gap,
      );
    }
    if (
      incomingRange &&
      (!previousRange || incomingRange.minimum < previousRange.minimum)
    ) {
      older = nextBefore;
    }
  }
  return { changes, state: { older, gaps } };
}

export function messageTimelineTime(message: Message) {
  if (message.created_at != null) return message.created_at;
  const recorded = message.delivery?.recorded_ms;
  return recorded == null ? null : Math.floor(recorded / 1000);
}

function titleChangeMessage(change: IssueTitleChange): Message {
  return {
    id: titleChangeId(change),
    text: "",
    author: "router",
    created_at: change.changed_at,
    reply_to: null,
    router_state: null,
    router_error: null,
    title_change: change,
  };
}

/**
 * Places title records among the loaded conversation by recorded business
 * time. Rows without a persisted clock inherit the previous row's time so they
 * keep their page order; title rows win equal-second ties before message rows.
 */
export function titleTimelineMessages(
  messages: readonly Message[],
  changes: readonly IssueTitleChange[],
) {
  if (!changes.length) return messages as Message[];
  const orderedChanges = changes.filter(visible).sort(ordered);
  if (!orderedChanges.length) return messages as Message[];
  const items: {
    time: number;
    kind: number;
    order: number;
    message: Message;
  }[] = [];
  let fallback = 0;
  messages.forEach((message, order) => {
    const time = messageTimelineTime(message);
    if (time !== null) fallback = time;
    items.push({ time: time ?? fallback, kind: 1, order, message });
  });
  orderedChanges.forEach((change, order) => {
    items.push({
      time: change.changed_at,
      kind: 0,
      order,
      message: titleChangeMessage(change),
    });
  });
  items.sort(
    (left, right) =>
      left.time - right.time ||
      left.kind - right.kind ||
      left.order - right.order,
  );
  return items.map(({ message }) => message);
}
