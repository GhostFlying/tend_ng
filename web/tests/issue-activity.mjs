import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const { TEND_URL: url, TEND_TOKEN: token, TEND_SCREENSHOTS: out } = process.env;
await mkdir(out, { recursive: true });
const browser = await chromium.launch();
try {
  for (const [label, width, height] of [
    ["desktop", 1440, 1000],
    ["mobile", 390, 844],
  ]) {
    const page = await browser.newPage({
      viewport: { width, height },
      locale: "zh-CN",
      timezoneId: "Asia/Shanghai",
    });
    const errors = [];
    collectPageErrors(page, errors);
    await page.goto(`${url}/issues/278`);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    const heading = page.getByRole("heading", {
      name: "Issue 动态",
      exact: true,
    });
    await heading.waitFor();
    const watch = page
      .locator('[data-activity="watch"]')
      .filter({ hasText: "登记等待" });
    await watch.locator("summary").click();
    await watch
      .getByText("68077266" + "0".repeat(32), { exact: true })
      .waitFor();
    assert.equal(await page.locator('[data-activity="received"]').count(), 2);
    await watch.locator("summary").click();
    await heading.evaluate((el) => el.scrollIntoView({ block: "start" }));
    await page.evaluate(() => document.fonts.ready);
    assert.equal(await page.title(), "Tend");
    assert.equal(await page.locator("vite-error-overlay").count(), 0);
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    await page.screenshot({ path: join(out, `issue-activity-${label}.png`) });
    const old = Date.now();
    await page.goto(`${url}/issues/274#message-older-10`);
    await page.locator("#message-older-10").waitFor();
    console.log(`${label} old message deep link: ${Date.now() - old}ms`);
    const gap = page.getByRole("button", { name: "读取中间动态" }).first();
    await gap.waitFor();
    const rowCount = () => page.locator('[id^="message-older-"]').count();
    const before = await rowCount();
    assert.ok(before < 250);
    await gap.click();
    await page.waitForFunction(
      (n) => document.querySelectorAll('[id^="message-older-"]').length > n,
      before,
    );
    assert.deepEqual(errors, []);
    await page.close();
  }
} finally {
  await browser.close();
}
