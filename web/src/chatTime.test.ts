import { expect, it } from "vitest";
import { businessTimeLabel } from "./chatTime";

function local(
  year: number,
  month: number,
  day: number,
  hour = 12,
  minute = 0,
  second = 0,
) {
  return Math.floor(
    new Date(year, month - 1, day, hour, minute, second).getTime() / 1000,
  );
}

it("formats today and the previous five calendar days in local time", () => {
  const now = local(2026, 11, 30, 12) * 1000;
  expect(businessTimeLabel(local(2026, 11, 30, 9, 5, 4), now)).toBe("09:05:04");
  expect(businessTimeLabel(local(2026, 11, 29, 23, 59, 59), now)).toBe(
    "昨天 23:59:59",
  );
  expect(businessTimeLabel(local(2026, 11, 28, 8, 30), now)).toBe(
    "周六 08:30:00",
  );
  expect(businessTimeLabel(local(2026, 11, 25, 8, 30), now)).toBe(
    "周三 08:30:00",
  );
  expect(businessTimeLabel(local(2026, 11, 24, 8, 30), now)).toBe(
    "周二 08:30:00",
  );
  expect(businessTimeLabel(local(2026, 11, 23, 8, 30), now)).toBe(
    "周一 08:30:00",
  );
  expect(businessTimeLabel(local(2026, 11, 22, 8, 30), now)).toBe(
    "2026-11-22 08:30:00",
  );
});

it("uses the reader's local calendar around midnight, month and year changes", () => {
  expect(
    businessTimeLabel(
      local(2026, 11, 30, 23, 59, 59),
      local(2026, 12, 1, 0, 0, 5) * 1000,
    ),
  ).toBe("昨天 23:59:59");
  expect(
    businessTimeLabel(
      local(2026, 1, 1, 0, 0, 0),
      local(2026, 1, 1, 0, 0, 1) * 1000,
    ),
  ).toBe("00:00:00");
  expect(
    businessTimeLabel(
      local(2025, 12, 31, 23, 59, 59),
      local(2026, 1, 1, 0, 0, 1) * 1000,
    ),
  ).toBe("昨天 23:59:59");
  expect(
    businessTimeLabel(
      local(2025, 12, 30, 23, 59, 59),
      local(2026, 1, 1, 0, 0, 1) * 1000,
    ),
  ).toBe("周二 23:59:59");
  expect(
    businessTimeLabel(
      local(2025, 12, 25, 23, 59, 59),
      local(2026, 1, 1, 0, 0, 1) * 1000,
    ),
  ).toBe("周四 23:59:59");
  expect(
    businessTimeLabel(
      local(2025, 12, 24, 23, 59, 59),
      local(2026, 1, 1, 0, 0, 1) * 1000,
    ),
  ).toBe("2025-12-24 23:59:59");
});

it("does not invent a label for a missing or invalid timestamp", () => {
  const now = local(2026, 11, 30, 12) * 1000;
  expect(businessTimeLabel(null, now)).toBeNull();
  expect(businessTimeLabel(undefined, now)).toBeNull();
  expect(businessTimeLabel(Number.NaN, now)).toBeNull();
  expect(businessTimeLabel(Number.POSITIVE_INFINITY, now)).toBeNull();
});
