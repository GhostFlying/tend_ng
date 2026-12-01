import assert from "node:assert/strict";
import { chromium } from "playwright";

const [address, first, second, screenshot] = process.argv.slice(2);
const browser = await chromium.launch();
try {
  const page = await browser.newPage({ viewport: { width: 960, height: 720 } });
  await page.goto(`http://${address}`);
  await page.getByLabel("访问令牌").fill(process.env.TEND_TOKEN);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const a = page.locator(`#message-${first}`);
  const b = page.locator(`#message-${second}`);
  await a.getByText("处理中", { exact: true }).waitFor();
  await b.getByText("已收到", { exact: true }).waitFor();
  await page.getByText("正在核对结果。", { exact: true }).waitFor();
  assert.equal(await page.getByText("处理中", { exact: true }).count(), 1);
  await page.screenshot({ path: screenshot });
} finally {
  await browser.close();
}
