import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { isAnonymousSessionProbe } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: images,
  TEND_FIXTURE_TIME_ZONE: zone,
} = process.env;
const [root, missing, metered, empty, parent] = process.argv.slice(2);
assert(root && missing && metered && empty && parent && token && zone);
assert.equal(new URL(url).hostname, "127.0.0.1");
if (images) await mkdir(images, { recursive: true });
const browser = await chromium.launch();
try {
  for (const [width, height] of [
    [1400, 850],
    [390, 844],
  ]) {
    const page = await browser.newPage({
      viewport: { width, height },
      timezoneId: zone,
      colorScheme: "light",
    });
    const errors = [],
      queries = [];
    const endpoint = "/api/v1/token-usage";
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("console", (message) => {
      if (
        isAnonymousSessionProbe(message) ||
        (message.location().url.includes(endpoint) &&
          /\b503\b/.test(message.text()))
      )
        return;
      if (["error", "warning"].includes(message.type()))
        errors.push(message.text());
    });
    page.on("request", (request) => {
      const target = new URL(request.url());
      if (target.pathname === endpoint)
        queries.push(Object.fromEntries(target.searchParams));
    });
    const tab = (name) => page.getByRole("tab", { name, exact: true });
    const button = (name) => page.getByRole("button", { name, exact: true });
    const text = (label, container = page) =>
      container.getByText(label, { exact: true });
    const total = (value) => text(value, page.locator(".ut-stats")).waitFor();
    const range = page.getByRole("combobox", { name: "时间范围" });
    const children = page.getByRole("list", { name: `#${root} 的直接子级` });
    const tree = page.getByRole("list", { name: "顶层 Issue" });
    const title = (number) =>
      page.getByRole("link", { name: new RegExp(`^#${number} `) });
    const selectRange = async (value) => {
      const response = page.waitForResponse(
        (r) =>
          new URL(r.url()).pathname === endpoint &&
          new URL(r.url()).searchParams.get("range") === value,
      );
      await range.selectOption(value);
      return (await response).json();
    };
    async function shot(name) {
      await page.locator("main").evaluate((node) => {
        node.scrollTop = 0;
      });
      await page.locator(".ut-window").click();
      await page.mouse.move(0, 0);
      const sizes = await page.evaluate(() =>
        [
          document.documentElement,
          ...document.querySelectorAll(
            "main,.usage-page-inner,.ut-model-panel,.ut-model-audit",
          ),
        ].map((el) => [el.scrollWidth, el.clientWidth]),
      );
      assert.equal(sizes[0][1], width);
      for (const [scroll, client] of sizes)
        assert(scroll <= client + 1, JSON.stringify(sizes));
      if (images)
        await page.screenshot({
          path: join(images, `usage-${name}-${width}.png`),
          animations: "disabled",
        });
    }
    await page.goto(`${url}/token-usage`);
    await page.getByLabel("访问令牌").fill(token);
    await button("连接").click();
    await total("127,200 Token");
    assert.equal(await range.inputValue(), "7d");
    assert.deepEqual(queries, [{ range: "7d", time_zone: zone }]);
    await page.reload();
    await total("127,200 Token");
    if (width === 390) {
      await page
        .getByRole("navigation", { name: "手机导航" })
        .getByRole("link", { name: "更多" })
        .click();
      await page
        .getByRole("navigation", { name: "更多导航" })
        .getByRole("link", { name: "Token 用量" })
        .click();
    } else {
      assert.equal(
        await page
          .getByRole("navigation", { name: "主导航" })
          .getByRole("link", { name: "Token 用量" })
          .getAttribute("aria-current"),
        "page",
      );
    }
    const overview = page.getByRole("region", { name: "按模型" });
    const model = (name) =>
      overview.locator(".ut-model").filter({ hasText: name });
    await model("gpt-6.2-astra").waitFor();
    assert.deepEqual(
      await overview.locator(".ut-model-name").allTextContents(),
      ["deepseek-v4.1-flash", "gpt-6.2-sol", "gpt-6.2-astra"],
    );
    await model("gpt-6.2-astra")
      .locator(".ut-hit")
      .filter({ hasText: "25.6%" })
      .waitFor();
    await shot("overview");
    await model("gpt-6.2-astra").locator("summary").click();
    await model("gpt-6.2-astra")
      .getByRole("link", { name: "openai/gpt-6.2-astra" })
      .waitFor();
    await text(
      "缓存写入",
      model("gpt-6.2-astra").locator(".model-fee-items"),
    ).waitFor();
    await model("gpt-6.2-astra").locator("summary").click();
    await text("统计口径").click();
    await page.getByRole("link", { name: "OpenRouter 公示标准价" }).waitFor();
    await text("统计口径").click();
    const reads = queries.length;
    await tab("总览").focus();
    await page.keyboard.press("ArrowRight");
    await text("调用来源").waitFor();
    await text("该来源的模型明细").waitFor();
    await shot("sources");
    await button("显示零用量来源（5）").click();
    await page.getByText(/时段内无已记录请求：.*飞书研判/).waitFor();
    await tab("按 Issue").click();
    assert.equal(queries.length, reads, "tabs use one loaded root window");
    await title(root).waitFor();
    assert.equal(await tree.locator(".ut-run-coverage").count(), 0);
    assert.equal(await tree.locator(":scope > li").count(), 1);
    const header = page.locator(".ut-detail-title > span");
    const initial = await header.innerText();
    const branch = button(`加载子 Issue（#${root}）`);
    await page.route(
      (target) =>
        target.pathname === endpoint &&
        target.searchParams.get("parent") === parent,
      (route) =>
        route.fulfill({ status: 503, json: { error: "fixture unavailable" } }),
      { times: 1 },
    );
    await branch.click();
    await page.getByRole("alert").waitFor();
    await button("重试").click();
    await title(metered).waitFor();
    const cutoff = queries.at(-1).as_of;
    assert.match(cutoff, /^\d+$/);
    assert.equal(queries.at(-2).as_of, cutoff);
    assert.equal(queries.at(-1).range, "7d");
    await button(`展开 #${root} 模型明细`).click();
    const panel = page.getByRole("region", {
      name: `#${root} 模型明细 · 含全部子 Issue`,
    });
    await text("deepseek-v4.1-flash", panel).waitFor();
    await shot("issues");
    await button("仅本 Issue").click();
    const direct = page.getByRole("region", {
      name: `#${root} 模型明细 · 仅本 Issue`,
    });
    await text("gpt-6.2-sol", direct).waitFor();
    assert.equal(await text("deepseek-v4.1-flash", direct).count(), 0);
    assert.equal(await header.innerText(), initial);
    assert.equal(
      await tree.locator(".ut-issue-line > b").first().textContent(),
      "41.2K",
    );
    await selectRange("today");
    await header.filter({ hasText: "102.4K Token" }).waitFor();
    assert.equal(await children.count(), 0);
    await branch.click();
    await title(metered).waitFor();
    assert.equal(queries.at(-1).range, "today");
    assert.equal(await title(missing).count(), 0);
    await tab("总览").click();
    await total("102,400 Token");
    assert.equal(await model("gpt-6.2-sol").count(), 0);
    const all = await selectRange("all");
    await total("127,200 Token");
    await tab("按 Issue").click();
    assert.equal(
      await button("仅本 Issue").getAttribute("aria-pressed"),
      "true",
    );
    await button("含全部子 Issue").click();
    await title(empty).waitFor();
    assert.equal(await tree.locator(":scope > li").count(), 30);
    await button("加载更多").click();
    await page.waitForFunction(
      () =>
        document.querySelectorAll(
          '.ut-issue-list[aria-label="顶层 Issue"] > li',
        ).length === 34,
    );
    assert.equal(queries.at(-1).as_of, String(all.window.as_of));
    assert.match(queries.at(-1).before, /^v1\./);
    await branch.click();
    await title(missing).waitFor();
    const issueLine = (number) =>
      tree.locator(".ut-issue-line").filter({ has: title(number) });
    await text("没有已开始的 Run", issueLine(empty)).waitFor();
    await text(
      "完全未观测 · 已观测 0 / 1 个已开始 Run",
      issueLine(missing),
    ).waitFor();
    await text(
      "部分覆盖 · 已观测 2 / 3 个已开始 Run",
      issueLine(root),
    ).waitFor();
    await button("仅本 Issue").click();
    await text(
      "已观测全部 Run · 已观测 1 / 1 个已开始 Run",
      issueLine(root),
    ).waitFor();
    await text(
      "完全未观测 · 已观测 0 / 1 个已开始 Run",
      issueLine(missing),
    ).waitFor();
    await title(metered).click();
    await page
      .getByRole("heading", { name: new RegExp(`^#${metered} `) })
      .waitFor();
    await page.locator(".token-section > summary").click();
    await text("86,000", page.locator(".token-total")).waitFor();
    await page.goto(`${url}/token-usage`);
    await tab("按 Issue").and(page.locator('[aria-selected="true"]')).waitFor();
    await tab("总览").click();
    await total("127,200 Token");
    await page.route(
      (target) =>
        target.pathname === endpoint &&
        target.searchParams.get("range") === "today",
      (route) => {
        const pinned = new URL(route.request().url());
        pinned.searchParams.set("as_of", "946684800000");
        return route.continue({ url: pinned.href });
      },
      { times: 1 },
    );
    await range.selectOption("today");
    await text("所选时段内没有已记录请求。").waitFor();
    await button("刷新用量").click();
    await total("102,400 Token");
    assert.deepEqual(errors, []);
    console.log(
      `PASS ${width}px: three tabs, audit, weighted metrics, stable cutoff, tree scopes, retry, pagination, empty and refresh`,
    );
    await page.close();
  }
} finally {
  await browser.close();
}
