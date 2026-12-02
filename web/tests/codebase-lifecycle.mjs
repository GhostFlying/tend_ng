import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";

const { TEND_URL, TEND_TOKEN, TEND_ISSUE, TEND_SCREENSHOTS } = process.env;
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
try {
  await mkdir(TEND_SCREENSHOTS, { recursive: true });
  const page = await browser.newPage({
    viewport: { width: 1200, height: 1000 },
    locale: "zh-CN",
  });
  await page.goto(`${TEND_URL}/issues/${TEND_ISSUE}`);
  await page.getByLabel("访问令牌").fill(TEND_TOKEN);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const rows = page
    .locator(".issue-delivery-row")
    .filter({ hasText: "Codebase !73" });
  for (const state of ["关闭未合入", "重新打开", "已合入"]) {
    await rows.getByText(`Codebase !73 · ${state}`, { exact: true }).waitFor();
  }
  assert.equal(await rows.count(), 3);
  const merged = rows.filter({ hasText: "已合入" });
  await merged.locator(".issue-delivery-details > summary").first().click();
  await merged.getByText("Laurel", { exact: true }).waitFor();
  await merged.getByText("Cedar", { exact: true }).waitFor();
  assert.equal(
    await merged.getByText("已确认原生收件", { exact: true }).count(),
    2,
  );
  assert.equal(
    await merged.getByRole("link", { name: "打开原 MR" }).getAttribute("href"),
    "https://code.byted.org/example/guide/merge_requests/73",
  );
  await page.evaluate(() => document.fonts.ready);
  await page
    .getByText("Issue 对话与工作记录", { exact: true })
    .evaluate((node) => node.scrollIntoView({ block: "start" }));
  await page.screenshot({ path: join(TEND_SCREENSHOTS, "mr-lifecycle.png") });
} finally {
  await browser.close();
}
