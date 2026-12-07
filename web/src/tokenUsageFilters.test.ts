import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ranges,
  readTokenUsageFilters,
  rememberTokenUsageFilter,
} from "./tokenUsageFilters";

const key = "tend.ng.token-usage.filters.v1";
const defaults = { range: "7d", tab: "overview", scope: "subtree" };
const read = (search = "") =>
  readTokenUsageFilters(new URLSearchParams(search));

function browserStorage(value: string | null = null) {
  const getItem = vi.fn(() => value);
  const setItem = vi.fn((_key: string, next: string) => (value = next));
  vi.stubGlobal("localStorage", { getItem, setItem });
  return { getItem, setItem };
}

afterEach(() => vi.unstubAllGlobals());

describe("global token usage preferences", () => {
  it.each([
    null,
    "{broken",
    "null",
    '"today"',
    '["today"]',
    '{"range":9,"tab":["issues"],"scope":true}',
    '{"range":"90d","tab":"retired","scope":"unknown"}',
  ])("defaults with unusable storage %s", (raw) => {
    browserStorage(raw);
    expect(read()).toEqual(defaults);
  });

  it("restores valid fields independently of missing or obsolete fields", () => {
    const storage = browserStorage('{"range":"today","scope":"retired"}');
    expect(read("?other=value")).toEqual({ ...defaults, range: "today" });
    expect(storage.getItem).toHaveBeenCalledWith(key);
    expect(storage.setItem).not.toHaveBeenCalled();
  });

  it.each(ranges)("recognizes URL range %s", (range) => {
    expect(read(`?range=${range}`)).toEqual({ ...defaults, range });
  });

  it("uses explicit URL filters and defaults without reading or writing storage", () => {
    const storage = browserStorage(
      '{"range":"30d","tab":"issues","scope":"direct"}',
    );
    expect(read("?range=today&tab=sources&scope=subtree")).toEqual({
      range: "today",
      tab: "sources",
      scope: "subtree",
    });
    expect(read("?tab=issues")).toEqual({ ...defaults, tab: "issues" });
    expect(read("?range=&tab=retired&scope=all")).toEqual(defaults);
    expect(storage.getItem).not.toHaveBeenCalled();
    expect(storage.setItem).not.toHaveBeenCalled();
  });

  it("persists only the changed field with other valid saved selections", () => {
    const storage = browserStorage(
      '{"range":"today","tab":"retired","scope":"direct","transient":42}',
    );
    expect(read("?range=all&tab=issues&scope=subtree")).toEqual({
      range: "all",
      tab: "issues",
      scope: "subtree",
    });
    rememberTokenUsageFilter({ tab: "overview" });
    expect(storage.setItem).toHaveBeenCalledExactlyOnceWith(
      key,
      '{"range":"today","tab":"overview","scope":"direct"}',
    );
    expect(read()).toEqual({
      range: "today",
      tab: "overview",
      scope: "direct",
    });
  });

  it("uses defaults when storage is unavailable", () => {
    vi.stubGlobal("localStorage", undefined);
    expect(read()).toEqual(defaults);
    expect(() => rememberTokenUsageFilter({ range: "all" })).not.toThrow();
  });

  it("uses defaults and keeps editing available when storage throws", () => {
    const storage = browserStorage();
    storage.getItem.mockImplementation(() => {
      throw new DOMException("Blocked", "SecurityError");
    });
    storage.setItem.mockImplementation(() => {
      throw new DOMException("Quota", "QuotaExceededError");
    });
    expect(read()).toEqual(defaults);
    expect(() => rememberTokenUsageFilter({ range: "all" })).not.toThrow();
    expect(storage.setItem).toHaveBeenCalledExactlyOnceWith(
      key,
      '{"range":"all"}',
    );
  });
});
