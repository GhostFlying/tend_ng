import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_SCHEDULE_SCREENSHOTS: out,
} = process.env;
assert(url && token);
if (out) await mkdir(out, { recursive: true });
const browser = await chromium.launch();
try {
  for (const [width, height] of [
    [1440, 1000],
    [390, 844],
  ]) {
    const page = await browser.newPage({
      viewport: { width, height },
      timezoneId: "Asia/Shanghai",
      colorScheme: "light",
    });
    const errors = [];
    collectPageErrors(page, errors);
    const evidence = async (name) => {
      assert.equal(await page.title(), "Tend");
      assert.equal(await page.locator("vite-error-overlay").count(), 0);
      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth),
        width,
      );
      assert.deepEqual(errors, []);
      if (out) {
        await page.evaluate(() => document.fonts.ready);
        await page.screenshot({ path: join(out, `${name}-${width}.png`) });
      }
    };
    await page.goto(url);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    await page.getByRole("link", { name: "看板", exact: true }).click();
    if (width < 760)
      await page.getByRole("button", { name: /^待安排/ }).click();
    const card = (title) =>
      page
        .locator(".board-card")
        .filter({ has: page.getByRole("link", { name: new RegExp(title) }) });
    await card("工作日 CI 简报")
      .getByText(/另有 1 项暂停/)
      .waitFor();
    await card("依赖更新检查")
      .getByText(/下次执行/)
      .waitFor();
    await card("发布窗口核对").getByText("定时已暂停").waitFor();
    assert.equal(
      await card("文档索引维护").locator(".board-schedule").count(),
      0,
    );
    await evidence("board");
    if (width < 760)
      await page.getByRole("link", { name: "更多", exact: true }).click();
    await page.getByRole("link", { name: "定时任务", exact: true }).click();
    const list = page.getByRole("main", { name: "Issue 定时任务" });
    await list.getByRole("heading", { name: "weekday-ci" }).waitFor();
    assert.equal(await list.getByRole("article").count(), 5);
    assert.equal(new URL(page.url()).pathname, "/schedules");
    await evidence("schedules");
    await list
      .getByRole("article")
      .filter({ has: page.getByRole("heading", { name: "weekday-ci" }) })
      .getByRole("link")
      .click();
    const section = page.getByRole("region", { name: "定时任务" });
    const row = section
      .getByRole("article")
      .filter({ has: page.getByRole("heading", { name: "weekday-ci" }) });
    await row.getByText("执行历史", { exact: true }).click();
    await row.getByText("立即运行 · 已完成").waitFor();
    assert.equal(await section.getByRole("textbox").count(), 0);
    assert.equal(
      await section
        .getByRole("button", { name: /创建|恢复|暂停|立即运行/ })
        .count(),
      0,
    );
    await row.scrollIntoViewIfNeeded();
    await evidence("issue-history");
    const denied = await page.request.post(url + "/api/v1/schedules", {
      headers: { "X-Tend-Web": "1", Origin: url },
      data: {},
    });
    assert.ok(
      [401, 403, 405].includes(denied.status()),
      String(denied.status()),
    );
    await page.close();
  }
} finally {
  await browser.close();
}
console.log(
  "PASS desktop and mobile board, global navigation, Issue history, read-only session and console",
);
