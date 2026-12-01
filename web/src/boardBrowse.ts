import { useEffect, useState } from "react";
import type {
  BoardCounts,
  BoardFilters,
  BoardIssue,
  BoardPage,
  BoardPageSize,
  BoardSearchIssue,
  BoardStage,
} from "./api";

export type Feed<T> = BoardPage<T> & { extended: boolean };
export type BrowseSettings = {
  filters: BoardFilters;
  limit: BoardPageSize;
  query: string;
  generation: number;
};
type BoardSnapshot = {
  settings: BrowseSettings;
  repositories: string[] | null;
  counts: BoardCounts | null;
  columns: Partial<Record<BoardStage, Feed<BoardIssue>>>;
  search: Feed<BoardSearchIssue> | null;
  mobileStage: BoardStage | null;
  scroll: { left: number; top: number };
};

export const origin = { top: 0, left: 0 };

function freshBoard(): BoardSnapshot {
  return {
    settings: {
      filters: { repo: "", stage: "", decision: false },
      limit: "50",
      query: "",
      generation: 0,
    },
    repositories: null,
    counts: null,
    columns: {},
    search: null,
    mobileStage: null,
    scroll: origin,
  };
}

// Retain completed pages only in the current signed-in app session. Detail
// navigation unmounts the board and its network work, but not this snapshot.
export function createBoardMemory() {
  let saved = freshBoard();
  return {
    read: () => saved,
    update: (patch: Partial<BoardSnapshot>) => {
      saved = { ...saved, ...patch };
    },
    updateView: (generation: number, patch: Partial<BoardSnapshot>) => {
      if (saved.settings.generation === generation)
        saved = { ...saved, ...patch };
    },
    reset: () => {
      saved = freshBoard();
    },
  };
}
export type Memory = ReturnType<typeof createBoardMemory>;
export type Reachable = (ok: boolean) => void;

const firstPagePollMs = 8_000;

export function useFeed<T extends { id: string }>({
  read,
  save,
  load,
  poll,
  onReachable,
}: {
  read: () => Feed<T> | null;
  save: (value: Feed<T>) => void;
  load: (before: string | null, signal: AbortSignal) => Promise<BoardPage<T>>;
  poll: boolean;
  onReachable: Reachable;
}) {
  const [feed, setFeed] = useState(read);
  const [intent, setIntent] = useState<{
    base: Feed<T> | null;
    immediate?: boolean;
  }>({ base: null });
  const [pending, setPending] = useState(false);
  const [error, setError] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    const base = intent.base;
    const before = base?.next_before ?? null;
    let timer: number;
    const canPoll = poll && !base && !read()?.extended;
    function schedule() {
      if (canPoll && !controller.signal.aborted)
        timer = window.setTimeout(() => void update(), firstPagePollMs);
    }
    async function update() {
      try {
        const result = await load(before, controller.signal);
        if (controller.signal.aborted) return;
        const seen = base && new Set(base.issues.map(({ id }) => id));
        const value: Feed<T> = {
          issues: base
            ? [
                ...base.issues,
                ...result.issues.filter(({ id }) => !seen?.has(id)),
              ]
            : result.issues,
          next_before: result.next_before,
          extended: base !== null,
        };
        save(value);
        setFeed(value);
        setError(false);
        onReachable(true);
      } catch {
        if (!controller.signal.aborted) {
          setError(true);
          onReachable(false);
        }
      } finally {
        if (!controller.signal.aborted) {
          setPending(false);
          schedule();
        }
      }
    }

    // Revalidate a bounded first page on return from Issue detail so changes
    // made there do not wait for the next poll. Keep the cached DOM and scroll.
    if (intent.immediate || base || !read() || canPoll) void update();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [intent, load, onReachable, poll, read, save]);

  function loadMore() {
    if (!feed?.next_before || pending) return;
    setPending(true);
    setError(false);
    setIntent({ base: feed });
  }
  function retry() {
    setPending(true);
    setError(false);
    setIntent({ ...intent, immediate: true });
  }
  return { feed, pending, error, loadMore, retry };
}
