import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";

const [source, route, cancelledIssue] = process.argv.slice(2);
const {
  TEND_URL: base,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: output,
} = process.env;
assert(base && token && output && route);
const browser = await chromium.launch({ args: ["--no-sandbox"] });
await mkdir(output, { recursive: true });
try {
  let number;
  for (const [device, width, height] of [
    ["desktop", 1440, 1000],
    ["mobile", 390, 844],
  ]) {
    const context = await browser.newContext({ viewport: { width, height } });
    const login = await context.request.post(base + "/api/v1/web/session", {
      headers: {
        Origin: base,
        "X-Tend-Web": "1",
        Authorization: `Bearer ${token}`,
      },
      data: { remember: false },
    });
    assert.equal(login.status(), 204, await login.text());
    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    const navName = device === "desktop" ? "主导航" : "手机导航";
    const nav = page.getByRole("navigation", { name: navName });
    const capture = (name) =>
      page.screenshot({ path: join(output, `${device}-${name}.png`) });
    if (source === "feishu-cancelled") {
      assert(cancelledIssue);
      await page.goto(base + route);
      await page
        .getByRole("button", { name: `将新版带入 Issue #${cancelledIssue}` })
        .click();
      const message = page.getByRole("alert").filter({
        hasText: `Issue #${cancelledIssue} 已取消。请重开后再带入新版。`,
      });
      await message.scrollIntoViewIfNeeded();
      const reopen = message.getByRole("link", {
        name: `打开 Issue #${cancelledIssue} ↗`,
      });
      assert.equal(
        await reopen.getAttribute("href"),
        `/issues/${cancelledIssue}`,
      );
      assert.equal(new URL(page.url()).pathname, "/feishu-suggestions");
      await capture(source);
      await reopen.click();
      await page.waitForURL(base + `/issues/${cancelledIssue}`);
      assert.deepEqual(errors, []);
      await context.close();
      console.log(
        `PASS ${source} ${device} ${width}x${height}: recovery link opens the cancelled Issue`,
      );
      continue;
    }
    await page.goto(base + "/issues");
    const create = { name: "新建 Issue", exact: true };
    await page.locator(".header").getByRole("button", create).waitFor();
    if (device === "desktop") {
      await nav.getByRole("button", create).waitFor();
    } else {
      assert.equal(await nav.getByRole("button", create).count(), 0);
    }
    assert.equal(await page.locator('nav a[href="/discussions"]').count(), 0);
    if (source === "feishu") {
      await page
        .locator(".board-card:visible, .board-empty:not([role=status]):visible")
        .first()
        .waitFor();
      await capture("navigation");
    }
    await page.goto(base + route);
    if (number === undefined) {
      const action = page
        .getByRole("button", { name: "新建 Issue 探讨" })
        .first();
      await action.waitFor();
      await action.click();
      await page.waitForURL(/\/issues\/\d+$/);
      number = Number(new URL(page.url()).pathname.split("/").at(-1));
    } else {
      await page
        .getByRole("link", { name: `打开 Issue #${number} ↗` })
        .first()
        .click();
      await page.waitForURL(base + `/issues/${number}`);
    }
    await page.getByRole("textbox", { name: "发消息给负责人" }).waitFor();
    assert.equal(await page.locator("vite-error-overlay").count(), 0);
    await capture(`${source}-issue`);

    await page.goto(base + route);
    const linked = page
      .getByRole("link", { name: `打开 Issue #${number} ↗` })
      .first();
    await linked.scrollIntoViewIfNeeded();
    assert.equal(await linked.getAttribute("href"), `/issues/${number}`);
    await capture(`${source}-link`);
    assert.deepEqual(errors, []);
    await context.close();
    console.log(
      `PASS ${source} ${device} ${width}x${height}: opened Issue #${number} and verified the saved source link`,
    );
  }
} finally {
  await browser.close();
}
