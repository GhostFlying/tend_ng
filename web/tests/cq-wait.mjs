import { chromium } from "playwright";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";

const [issue, directory] = process.argv.slice(2);
const browser = await chromium.launch();
try {
  const page = await browser.newPage({
    viewport: { width: 1440, height: 960 },
  });
  await page.goto(`${process.env.TEND_URL}/issues/${issue}`);
  await page.getByLabel("访问令牌").fill(process.env.TEND_TOKEN);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const row = page
    .locator(".issue-delivery-row")
    .filter({ hasText: "Codebase CQ #71" })
    .last();
  await row.getByRole("link", { name: "打开原 MR" }).waitFor();
  await row.scrollIntoViewIfNeeded();
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  await mkdir(directory, { recursive: true });
  await page.screenshot({ path: join(directory, "cq-wait.png") });
} finally {
  await browser.close();
}
