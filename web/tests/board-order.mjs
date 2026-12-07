import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_BOARD_ORDER_SCREENSHOTS: screenshots,
} = process.env;
assert(url && token);
if (screenshots) await mkdir(screenshots, { recursive: true });

const browser = await chromium.launch({ args: ["--no-proxy-server"] });
try {
  for (const [width, height] of [
    [1440, 1000],
    [390, 844],
  ]) {
    const page = await browser.newPage({
      viewport: { width, height },
      colorScheme: "light",
    });
    const errors = [];
    collectPageErrors(page, errors);

    await page.goto(url);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    await page.getByRole("link", { name: "看板", exact: true }).click();
    await page.getByRole("heading", { name: "Issue 看板" }).waitFor();
    assert.equal(new URL(page.url()).origin, url);
    assert.equal(await page.title(), "Tend");
    const column = page.locator('section[aria-labelledby="board-cancelled"]');
    const cards = column.locator(".board-card-title");
    if (width === 390) {
      await page.getByRole("button", { name: /^已取消/ }).click();
      assert.equal(await column.getAttribute("data-mobile"), "true");
    }

    async function assertPage(titles, step) {
      await cards.filter({ hasText: titles[0] }).waitFor();
      await column.scrollIntoViewIfNeeded();
      assert.deepEqual(
        (await cards.allTextContents()).map((title) =>
          title.replace(/^#\d+\s+/, ""),
        ),
        titles,
      );
      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth),
        width,
      );
      assert.equal(await page.locator("vite-error-overlay").count(), 0);
      if (screenshots && step) {
        await page.evaluate(() => document.fonts.ready);
        await page.screenshot({
          path: join(screenshots, `board-order-${width}-${step}.png`),
        });
      }
    }

    await assertPage(
      [
        "离开后重新进入",
        "最近取消",
        "历史卡片 Z（入列时间未知）",
        "历史卡片 A（入列时间未知）",
      ],
      "cancelled",
    );
    const backlog = page.locator('section[aria-labelledby="board-backlog"]');
    if (width === 390) {
      await page.getByRole("button", { name: /^待安排/ }).click();
    }
    await backlog.getByRole("link", { name: /待安排示例 01/ }).waitFor();
    assert.equal(await backlog.locator(".board-card-title").count(), 48);
    assert.equal(
      await backlog.getByRole("link", { name: /开放但没有后续工作/ }).count(),
      0,
    );
    assert.equal(
      await backlog.getByRole("button", { name: "显示更多 Issue" }).count(),
      0,
    );
    const waiting = page.locator('section[aria-labelledby="board-waiting"]');
    if (width === 390) {
      await page.getByRole("button", { name: /^等待中/ }).click();
    }
    await waiting.getByRole("link", { name: /开放但没有后续工作/ }).waitFor();
    await waiting.getByText("等待接续", { exact: true }).waitFor();
    if (screenshots) {
      await waiting.scrollIntoViewIfNeeded();
      await page.evaluate(() => document.fonts.ready);
      await page.screenshot({
        path: join(screenshots, `board-order-${width}-idle.png`),
      });
    }
    assert.deepEqual(errors, []);
    await page.close();
  }
} finally {
  await browser.close();
}
console.log(
  "PASS desktop and mobile board ordering, historical idle waiting, and independent column contents",
);
