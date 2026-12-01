import type { TokenField } from "./api";

export const format = new Intl.NumberFormat("zh-CN");

export function tokens(field: TokenField) {
  return field.tokens === null ? "—" : format.format(BigInt(field.tokens));
}

export function shortTokens(field: TokenField) {
  if (field.tokens === null) return "—";
  const value = BigInt(field.tokens);
  for (const [unit, divisor, precision] of [
    ["T", 10n ** 12n, 2],
    ["B", 10n ** 9n, 2],
    ["M", 10n ** 6n, 1],
    ["K", 1000n, 1],
  ] as const) {
    if (value < divisor) continue;
    const scale = 10n ** BigInt(precision);
    const rounded = (value * scale + divisor / 2n) / divisor;
    return `${format.format(rounded / scale)}.${String(rounded % scale).padStart(precision, "0")}${unit}`;
  }
  return tokens(field);
}

export function percent(part?: string | null, whole?: string | null) {
  if (part == null || whole == null || BigInt(whole) === 0n) return "—";
  const numerator = BigInt(part) * 1000n;
  const denominator = BigInt(whole);
  if (numerator > 0n && numerator < denominator) return "<0.1%";
  const tenths = (numerator + denominator / 2n) / denominator;
  return `${tenths / 10n}.${tenths % 10n}%`;
}

export function compareTokens(left: TokenField, right: TokenField) {
  const first = BigInt(left.tokens ?? -1);
  const second = BigInt(right.tokens ?? -1);
  return first === second ? 0 : first > second ? -1 : 1;
}

export function compactTokens(field: TokenField) {
  if (field.tokens === null) return "—";
  const value = BigInt(field.tokens);
  for (const [unit, size] of [
    ["T", 10n ** 12n],
    ["B", 10n ** 9n],
    ["M", 10n ** 6n],
  ] as const) {
    if (value < size) continue;
    const tenths = (value * 10n + size / 2n) / size;
    const digit = tenths % 10n;
    return `${format.format(tenths / 10n)}${digit ? `.${digit}` : ""}${unit}`;
  }
  return tokens(field);
}

// Estimates are fixed-point decimal strings. Don't convert the ledger value
// to a float before rounding or infer a missing amount from its display.
export function displayUsd(usd: string) {
  const [whole, fraction = ""] = usd.split(".");
  const tenths =
    BigInt(whole) * 10n +
    BigInt(fraction[0] ?? "0") +
    (Number(fraction[1] ?? "0") >= 5 ? 1n : 0n);
  return tenths === 0n && /[1-9]/.test(usd)
    ? "<$0.1"
    : `$${format.format(tenths / 10n)}.${tenths % 10n}`;
}
