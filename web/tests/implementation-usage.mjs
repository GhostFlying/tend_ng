import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: output,
  TEND_USAGE_EDGE: edge,
} = process.env;
assert(url && token && output && edge);
await mkdir(output, { recursive: true });
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
const usagePath = "/api/v1/agents/implementation-usage";
try {
  for (const width of [1440, 390, 320]) {
    const mobile = width < 760;
    const page = await browser.newPage({
      viewport: { width, height: mobile ? 844 : 900 },
      hasTouch: mobile,
      isMobile: mobile,
      timezoneId: "America/Los_Angeles",
      colorScheme: "light",
    });
    const errors = [];
    collectPageErrors(page, errors);
    const requests = [];
    page.on("request", (request) => {
      if (new URL(request.url()).pathname === usagePath) {
        requests.push(request.url());
      }
    });
    await page.goto(url + "/agents");
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();

    const suffix = mobile ? "phone" : "desktop";
    const tabs = page.getByRole("tablist", { name: "目录内容" });
    const agentsTab = tabs.getByRole("tab", {
      name: "Agent 列表",
      exact: true,
    });
    const categoriesTab = tabs.getByRole("tab", { name: "任务类别" });
    const dispatchTab = tabs.getByRole("tab", { name: "派发统计" });
    const agents = page.getByRole("tabpanel", {
      name: "Agent 列表",
      exact: true,
    });
    const usage = page.getByRole("region", { name: "实施档位选用" });
    await agents.getByRole("button", { name: /Cedar/ }).waitFor();
    assert.equal(page.url(), url + "/agents");
    assert.equal(await page.title(), "Tend");
    assert.equal(await page.locator("vite-error-overlay").count(), 0);
    assert.equal(await agentsTab.getAttribute("aria-selected"), "true");
    assert(await agents.getByRole("searchbox").isVisible());
    assert.equal(await usage.count(), 0);
    if (width !== 320) {
      await page.screenshot({
        path: join(output, `agents-directory-${suffix}.png`),
      });
    }
    await agentsTab.press("ArrowRight");
    const categories = page.getByRole("tabpanel", { name: "任务类别" });
    await categories.getByRole("searchbox", { name: "搜索类别" }).waitFor();
    await categories
      .getByText("Implementation Complex", { exact: true })
      .waitFor();
    assert.equal(await categoriesTab.getAttribute("aria-selected"), "true");
    assert(
      await categoriesTab.evaluate(
        (element) => element === document.activeElement,
      ),
    );
    assert.equal(await usage.count(), 0);
    assert.deepEqual(requests, []);

    const [overviewResponse] = await Promise.all([
      page.waitForResponse((response) => {
        const request = new URL(response.url());
        return (
          request.pathname === usagePath &&
          request.search === "?range=last_7_days"
        );
      }),
      mobile ? dispatchTab.tap() : categoriesTab.press("ArrowRight"),
    ]);
    assert.equal(overviewResponse.status(), 200);
    assert.equal(requests.length, 1);
    assert.equal(await dispatchTab.getAttribute("aria-selected"), "true");
    assert.equal(new URL(page.url()).searchParams.get("tab"), "dispatch");
    assert.equal(await page.getByRole("searchbox").count(), 0);
    assert(await page.getByRole("tabpanel", { name: "派发统计" }).isVisible());
    const row = (category) =>
      usage.getByRole("row").filter({
        has: page.getByRole("rowheader").filter({
          has: page.getByText(category, { exact: true }),
        }),
      });
    const regular = row("implementation");
    const economy = row("implementation-economy");
    const complex = row("implementation-complex");
    await regular
      .getByRole("button", { name: /Router.*12 个 Issue/ })
      .waitFor();
    assert.equal(
      (await regular.locator("button small").allTextContents()) + "",
      "92.3%,94.7%",
    );
    assert.equal(
      (await economy.locator("button span").allTextContents()) + "",
      "1,1",
    );
    assert.equal(
      (await complex.locator("button span").allTextContents()) + "",
      "0,0",
    );
    assert.equal(
      await usage
        .getByRole("button", { name: "近 7 天" })
        .getAttribute("aria-pressed"),
      "true",
    );
    const geometry = await usage.evaluate((element) => {
      const table = element.querySelector("table");
      const cell = table.querySelector("tbody button");
      return {
        viewport: document.documentElement.clientWidth,
        page: document.documentElement.scrollWidth,
        card: element.clientWidth,
        contents: element.scrollWidth,
        touchHeight: cell.getBoundingClientRect().height,
      };
    });
    assert(geometry.page <= geometry.viewport, JSON.stringify(geometry));
    assert(geometry.contents <= geometry.card, JSON.stringify(geometry));
    assert(geometry.touchHeight >= 44, JSON.stringify(geometry));
    if (width === 320) {
      assert.deepEqual(errors, []);
      await page.close();
      continue;
    }
    await page.screenshot({
      path: join(output, `agents-implementation-${suffix}.png`),
    });
    const drill = page.locator("#implementation-issues");
    const [recentResponse] = await Promise.all([
      page.waitForResponse((response) => {
        const request = new URL(response.url());
        return (
          request.pathname === usagePath &&
          request.searchParams.get("source") === "router" &&
          request.searchParams.get("category") === "implementation"
        );
      }),
      regular.getByRole("button", { name: /Router.*12 个 Issue/ }).click(),
    ]);
    assert.equal(recentResponse.status(), 200, recentResponse.url());
    const { window: recentWindow } = await overviewResponse.json();
    const recentParams = new URL(recentResponse.url()).searchParams;
    assert.equal(recentWindow.range, "last_7_days");
    for (const key of ["range", "as_of", "through"]) {
      assert.equal(recentParams.get(key), String(recentWindow[key]));
    }
    const recent = await recentResponse.json();
    assert.deepEqual(recent.window, recentWindow);
    assert.equal(recent.issues.length, 12);
    assert.deepEqual(
      recent.issues.map(({ issue_id }) => issue_id).sort(),
      Array.from({ length: 12 }, (_, index) => `router-${index}`).sort(),
    );
    await drill.getByRole("link").nth(11).waitFor();
    assert.equal(await drill.getByRole("link").count(), 12);
    await drill.getByText("近 7 天 · 12 个 Issue", { exact: false }).waitFor();
    await page.screenshot({
      path: join(output, `agents-implementation-recent-${suffix}.png`),
    });
    const recentLink = drill.getByRole("link").first();
    const recentHref = await recentLink.getAttribute("href");
    await recentLink.click();
    await page.waitForURL(`**${recentHref}`);
    await page.getByRole("heading", { name: /#\d+ / }).first().waitFor();
    await page.goBack();
    await drill.getByRole("link").nth(11).waitFor();
    await drill.getByRole("button", { name: "收起" }).click();

    await usage.getByRole("button", { name: "全部", exact: true }).click();
    const routerCount = regular.getByRole("button", {
      name: /Router.*24 个 Issue/,
    });
    await routerCount.click();
    await drill.getByRole("link").first().waitFor();
    assert.equal(await drill.getByRole("link").count(), 24);
    assert.match(await drill.locator("time").first().textContent(), /月.*日/);
    const routerLink = drill.getByRole("link").first();
    const routerHref = await routerLink.getAttribute("href");
    await routerLink.click();
    await page.waitForURL(`**${routerHref}`);
    await page.getByRole("heading", { name: /#\d+ / }).first().waitFor();
    await page.goBack();
    await drill.getByRole("link").first().waitFor();
    await drill.getByRole("button", { name: "收起" }).click();

    // Show the short list in the screenshots so the matching Issues and both
    // count columns remain visible together, including on the phone.
    const economyOwner = economy.getByRole("button", {
      name: /上级负责人.*1 个 Issue/,
    });
    await economyOwner.click();
    await drill
      .getByRole("link", { name: /整理 Agents 页说明与提示/ })
      .waitFor();
    await page.screenshot({
      path: join(output, `agents-implementation-drill-${suffix}.png`),
    });
    await drill.getByRole("button", { name: "收起" }).click();
    assert(await economyOwner.evaluate((e) => e === document.activeElement));
    const ownerCount = regular.getByRole("button", {
      name: /上级负责人.*45 个 Issue/,
    });
    await ownerCount.click();
    const loadMore = drill.getByRole("button", { name: "查看更多 Issue" });
    await loadMore.waitFor();
    assert.equal(await drill.getByRole("link").count(), 30);
    await loadMore.click();
    await drill.getByRole("link").nth(44).waitFor();
    assert.equal(await drill.getByRole("link").count(), 45);
    const hrefs = await drill
      .getByRole("link")
      .evaluateAll((links) => links.map((a) => a.getAttribute("href")));
    assert.equal(new Set(hrefs).size, 45);
    await complex.getByRole("button", { name: /Router.*0 个 Issue/ }).click();
    await drill
      .getByText("这段时间没有对应的 Issue。", { exact: true })
      .waitFor();
    await usage.getByRole("button", { name: "近 7 天" }).click();
    assert.equal(await drill.count(), 0);
    if (!mobile) {
      // Pin the real API to the fixture date with no Owner selections.
      await page.route(
        "**/api/v1/agents/implementation-usage?range=last_7_days",
        (route) =>
          route.continue({ url: `${route.request().url()}&as_of=${edge}` }),
      );
      await dispatchTab.press("Home");
      await agents.getByRole("searchbox").waitFor();
      const readsBeforeReopen = requests.length;
      assert.equal(await usage.count(), 0);
      assert(
        await agentsTab.evaluate(
          (element) => element === document.activeElement,
        ),
      );
      await agentsTab.press("End");
      const zero = regular.getByRole("button", {
        name: /上级负责人.*0 个 Issue/,
      });
      await zero.waitFor();
      assert.equal(requests.length, readsBeforeReopen + 1);
      assert.equal(await zero.textContent(), "0");
      assert.deepEqual(
        await regular.locator("button small").allTextContents(),
        ["100%"],
      );
      const readsBeforeWrap = requests.length;
      await dispatchTab.press("ArrowRight");
      await agents.getByRole("searchbox").waitFor();
      assert.equal(requests.length, readsBeforeWrap);
      assert.equal(await usage.count(), 0);

      // Hold an actual summary request open and prove leaving aborts it.
      const pending = Promise.withResolvers();
      const release = Promise.withResolvers();
      const matcher = "**/api/v1/agents/implementation-usage?range=last_7_days";
      await page.unroute(matcher);
      await page.route(matcher, async (route) => {
        pending.resolve(route.request());
        await release.promise;
        await route.abort();
      });
      try {
        await agentsTab.press("ArrowLeft");
        const request = await pending.promise;
        const cancelled = page.waitForEvent("requestfailed", {
          predicate: (failed) => failed === request,
          timeout: 3000,
        });
        await dispatchTab.press("ArrowLeft");
        assert.equal((await cancelled).failure().errorText, "net::ERR_ABORTED");
        await categories.getByRole("searchbox").waitFor();
        assert.equal(await usage.count(), 0);
      } finally {
        release.resolve();
        await page.unrouteAll({ behavior: "wait" });
      }
    }
    assert.deepEqual(errors, []);
    await page.close();
  }
} finally {
  await browser.close();
}
console.log(
  "PASS real Agents render, lazy third tab, request cancellation, ranges, keyboard focus, two-source drill-down, pagination, Issue navigation and mobile geometry",
);
