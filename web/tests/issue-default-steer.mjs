import assert from "node:assert/strict";
import { chromium } from "playwright";

const browser = await chromium.launch();
try {
  const page = await browser.newPage({
    viewport: { width: 1280, height: 900 },
  });
  await page.goto(`${process.env.TEND_URL}/issues/${process.env.TEND_ISSUE}`);
  await page.getByLabel("访问令牌").fill(process.env.TEND_TOKEN);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const message = page.locator(`#message-${process.env.TEND_MESSAGE}`);
  const receipt = message
    .locator("summary")
    .filter({ hasText: "已送达当前回合" });
  await receipt.click();
  assert.match(await message.innerText(), /验证命令也适用于离线环境吗/);
  await message.scrollIntoViewIfNeeded();
  await page.screenshot({ path: process.env.TEND_SCREENSHOT });
} finally {
  await browser.close();
}
