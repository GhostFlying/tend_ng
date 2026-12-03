import assert from "node:assert/strict";
import { chromium } from "playwright";

const browser = await chromium.launch();
try {
  const page = await browser.newPage({
    ignoreHTTPSErrors: true,
    viewport: { width: 1280, height: 900 },
  });
  await page.goto(`${process.env.TEND_URL}/issues/${process.env.TEND_ISSUE}`);
  await page.getByLabel("访问令牌").fill(process.env.TEND_TOKEN);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  await page.getByRole("link", { name: "查看讨论中的调查结论" }).click();
  const message = page.locator(`#message-${process.env.TEND_MESSAGE}`);
  await message.getByRole("link", { name: "录屏 A" }).waitFor();
  assert.equal(await message.count(), 1);
  assert.equal(await page.getByRole("link", { name: "录屏 A" }).count(), 1);
  for (const name of ["录屏 A", "同期记录", "补充录屏"]) {
    const evidence = page.getByRole("link", { name, exact: true });
    assert.equal(
      await evidence.getAttribute("href"),
      "https://example.invalid/a",
    );
  }
  await message.scrollIntoViewIfNeeded();
  await page.screenshot({ path: process.env.TEND_SCREENSHOT });
} finally {
  await browser.close();
}
