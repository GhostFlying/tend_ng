import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { chromium } from "playwright";
import { isAnonymousSessionProbe } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: images,
  TEND_FIXTURE_TIME_ZONE: zone,
} = process.env;
const [root] = process.argv.slice(2);
assert(root && token && zone);
assert.equal(new URL(url).hostname, "127.0.0.1");
const usage = `${url}/token-usage`;
const key = "tend.ng.token-usage.filters.v1";
if (images) await mkdir(images, { recursive: true });

for (const [width, height] of [
  [1400, 850],
  [390, 844],
]) {
  const profile = await mkdtemp(join(tmpdir(), "tend-usage-filter-profile-"));
  const errors = [];
  const queries = [];
  let context, page;
  async function launch() {
    context = await chromium.launchPersistentContext(profile, {
      viewport: { width, height },
      timezoneId: zone,
      colorScheme: "light",
    });
    page = context.pages()[0];
    page.setDefaultTimeout(8000);
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("console", (message) => {
      if (message.type() === "error" && !isAnonymousSessionProbe(message))
        errors.push(message.text());
    });
    page.on("request", (request) => {
      const target = new URL(request.url());
      if (target.pathname === "/api/v1/token-usage")
        queries.push(Object.fromEntries(target.searchParams));
    });
  }

  const range = () => page.getByRole("combobox", { name: "时间范围" });
  const tab = (name) => page.getByRole("tab", { name, exact: true });
  const button = (name) => page.getByRole("button", { name, exact: true });
  const goto = (search = "") => page.goto(usage + search);
  const saved = () =>
    page.evaluate(
      (storageKey) => globalThis.localStorage.getItem(storageKey),
      key,
    );

  async function assertWindow(action, expectedRange, expectedTab) {
    const start = queries.length;
    await action();
    const login = page.getByLabel("访问令牌");
    await login.or(range()).waitFor();
    if (await login.isVisible()) {
      await login.fill(token);
      await button("连接").click();
    }
    await page.locator(".ut-window").waitFor();
    assert.equal(await range().inputValue(), expectedRange);
    assert.equal(await tab(expectedTab).getAttribute("aria-selected"), "true");
    const requests = queries.slice(start);
    assert.deepEqual(requests, [{ range: expectedRange, time_zone: zone }]);
    return requests[0];
  }

  async function assertDirect() {
    assert.equal(
      await button("仅本 Issue").getAttribute("aria-pressed"),
      "true",
    );
    await page
      .locator(".ut-issue-line")
      .filter({
        has: page.getByRole("link", { name: new RegExp(`^#${root} `) }),
      })
      .getByText("16.4K", { exact: true })
      .waitFor();
  }

  async function shot(name) {
    if (images)
      await page.screenshot({
        path: join(images, `usage-filters-${name}-${width}.png`),
        animations: "disabled",
      });
  }

  const evidence = {};
  try {
    await launch();
    evidence.defaults = await assertWindow(goto, "7d", "总览");
    assert.equal(await saved(), null, "opening defaults does not write memory");
    await range().selectOption("today");
    await page.getByText("102,400 Token", { exact: true }).waitFor();
    const reads = queries.length;
    await tab("按 Issue").click();
    await button("仅本 Issue").click();
    await assertDirect();
    assert.equal(queries.length, reads, "view and scope use the loaded window");
    const preference = await saved();
    assert.deepEqual(JSON.parse(preference), {
      range: "today",
      tab: "issues",
      scope: "direct",
    });

    const nav = page.getByRole("navigation", {
      name: width === 390 ? "手机导航" : "主导航",
    });
    await nav.getByRole("link", { name: "看板", exact: true }).click();
    await page.waitForURL(`${url}/issues`);
    // Wait for the lazy board to commit, not just its Suspense fallback.
    await page.getByLabel("Issue 编号或标题").waitFor();
    if (width === 390)
      await nav.getByRole("link", { name: "更多", exact: true }).click();
    const back = page
      .getByRole("navigation", { name: width === 390 ? "更多导航" : "主导航" })
      .getByRole("link", { name: "Token 用量", exact: true });
    evidence.return = await assertWindow(
      () => back.click(),
      "today",
      "按 Issue",
    );
    await assertDirect();
    evidence.reload = await assertWindow(
      () => page.reload(),
      "today",
      "按 Issue",
    );
    await assertDirect();

    await context.close();
    await launch();
    evidence.reopen = await assertWindow(goto, "today", "按 Issue");
    await assertDirect();
    await shot("reopened");

    evidence.explicit = await assertWindow(
      () => goto("?range=all&tab=sources&scope=subtree"),
      "all",
      "按来源",
    );
    assert.equal(await saved(), preference, "URL does not write memory");
    await tab("按 Issue").click();
    assert.equal(
      await button("含全部子 Issue").getAttribute("aria-pressed"),
      "true",
    );
    assert.equal(await saved(), preference, "only the clicked field is saved");
    await page.goBack();
    await range().waitFor();
    assert.equal(await range().inputValue(), "today");
    await assertDirect();
    evidence.invalidUrl = await assertWindow(
      () => goto("?range=unknown&tab=invalid&scope="),
      "7d",
      "总览",
    );
    assert.equal(
      await saved(),
      preference,
      "invalid URL does not erase memory",
    );

    for (const [label, raw] of [
      ["brokenJson", "{invalid"],
      ["obsolete", '{"range":"90d","tab":"retired","scope":1}'],
    ]) {
      await page.evaluate(
        ([storageKey, value]) =>
          globalThis.localStorage.setItem(storageKey, value),
        [key, raw],
      );
      evidence[label] = await assertWindow(goto, "7d", "总览");
    }

    await page.evaluate(
      ([storageKey, value]) =>
        globalThis.localStorage.setItem(storageKey, value),
      [key, preference],
    );
    await context.addInitScript((storageKey) => {
      const storage = globalThis.Storage.prototype;
      const { getItem, setItem } = storage;
      storage.getItem = function (name) {
        if (name === storageKey)
          throw new DOMException("Blocked", "SecurityError");
        return getItem.call(this, name);
      };
      storage.setItem = function (name, value) {
        if (name === storageKey)
          throw new DOMException("Quota", "QuotaExceededError");
        return setItem.call(this, name, value);
      };
    }, key);
    evidence.storageThrows = await assertWindow(
      () => page.reload(),
      "7d",
      "总览",
    );
    await range().selectOption("today");
    await page.getByText("102,400 Token", { exact: true }).waitFor();
    assert.deepEqual(queries.at(-1), { range: "today", time_zone: zone });
    evidence.afterFailedWrite = await assertWindow(
      () => page.reload(),
      "7d",
      "总览",
    );
    await shot("fallback");
    assert.deepEqual(errors, []);
    console.log(
      `PASS ${width}x${height} token filter memory: ${JSON.stringify(evidence)}`,
    );
  } finally {
    await context?.close();
    await rm(profile, { recursive: true, force: true });
  }
}
