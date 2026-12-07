import type { TokenRange } from "./api";

export const ranges = [
  ["24h", "最近 24 小时"],
  ["today", "今天"],
  ["7d", "最近 7 天"],
  ["this_week", "本周"],
  ["30d", "最近 30 天"],
  ["this_month", "本月"],
  ["all", "全部"],
] as const satisfies readonly (readonly [TokenRange, string])[];

export const tabs = [
  ["overview", "总览"],
  ["sources", "按来源"],
  ["issues", "按 Issue"],
] as const;

export const scopes = [
  ["subtree", "含全部子 Issue"],
  ["direct", "仅本 Issue"],
] as const;

export type TokenUsageFilters = {
  range: TokenRange;
  tab: (typeof tabs)[number][0];
  scope: (typeof scopes)[number][0];
};

const storageKey = "tend.ng.token-usage.filters.v1";

type FilterInput = Partial<Record<keyof TokenUsageFilters, unknown>>;

function validFilters({ range, tab, scope }: FilterInput) {
  return {
    range: ranges.find(([value]) => value === range)?.[0],
    tab: tabs.find(([value]) => value === tab)?.[0],
    scope: scopes.find(([value]) => value === scope)?.[0],
  };
}

function readStoredFilters(): Partial<TokenUsageFilters> {
  try {
    const raw = globalThis.localStorage.getItem(storageKey);
    const saved: unknown = raw === null ? null : JSON.parse(raw);
    if (saved && typeof saved === "object" && !Array.isArray(saved)) {
      return validFilters(saved);
    }
  } catch {
    // Storage can be disabled, or the saved value may be damaged.
  }
  return {};
}

export function readTokenUsageFilters(
  query: URLSearchParams,
): TokenUsageFilters {
  const range = query.get("range");
  const tab = query.get("tab");
  const scope = query.get("scope");
  const filters =
    range !== null || tab !== null || scope !== null
      ? validFilters({ range, tab, scope })
      : readStoredFilters();
  return {
    range: filters.range ?? "7d",
    tab: filters.tab ?? "overview",
    scope: filters.scope ?? "subtree",
  };
}

export function rememberTokenUsageFilter(change: Partial<TokenUsageFilters>) {
  try {
    globalThis.localStorage.setItem(
      storageKey,
      JSON.stringify({ ...readStoredFilters(), ...change }),
    );
  } catch {
    // The active selection still works when storage is unavailable.
  }
}
