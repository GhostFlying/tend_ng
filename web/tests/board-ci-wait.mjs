import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_CI_WAIT_SCREENSHOTS: screenshots,
} = process.env;
await mkdir(screenshots, { recursive: true });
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
    await page.goto(url);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    await page.getByRole("link", { name: "看板", exact: true }).click();
    const waiting = page.getByRole("link", {
      name: /example\/guide #82 · 开启 · 等待 CI/,
    });
    await waiting.waitFor();
    assert.equal(
      await waiting.getAttribute("href"),
      "https://github.com/example/guide/pull/82",
    );
    assert.equal(await waiting.locator(".board-pull-ci").count(), 1);
    const other = page.getByRole("link", {
      name: "example/guide #73 · 开启",
      exact: true,
    });
    await other.waitFor();
    assert.equal(await other.locator(".board-pull-ci").count(), 0);
    assert.equal(await page.locator(".board-pull-ci").count(), 1);
    await page.evaluate(() => document.fonts.ready);
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    await page.screenshot({
      path: join(screenshots, `board-ci-wait-${width}.png`),
    });
    await page.close();
  }
} finally {
  await browser.close();
}
