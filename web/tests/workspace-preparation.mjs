import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  FIXTURE_ISSUE: issue,
  FIXTURE_ROOT: root,
  FIXTURE_SCENARIO: scenario,
  TEND_SCREENSHOTS: out,
} = process.env;
await mkdir(out, { recursive: true });
const browser = await chromium.launch();
try {
  const context = await browser.newContext({
    viewport: { width: 1440, height: 1000 },
    locale: "zh-CN",
    timezoneId: "Asia/Shanghai",
  });
  const activity = await context.newPage();
  const board = await context.newPage();
  const errors = [];
  for (const page of [activity, board]) collectPageErrors(page, errors);
  await activity.goto(`${url}/issues/${issue}`);
  await activity.getByLabel("访问令牌").fill(token);
  await activity.getByRole("button", { name: "连接", exact: true }).click();
  await activity
    .getByRole("heading", { name: "Issue 动态", exact: true })
    .waitFor();
  await board.goto(`${url}/issues`);
  const row = activity.locator('[data-activity="workspace_preparation"]');
  const card = (column) =>
    board
      .locator(`section[aria-labelledby="board-${column}"] .board-card`)
      .filter({ has: board.locator(`a[href="/issues/${issue}"]`) });
  const images = async (label, column) => {
    await row.scrollIntoViewIfNeeded();
    await card(column).scrollIntoViewIfNeeded();
    for (const [page, name] of [
      [activity, "activity"],
      [board, "board"],
    ]) {
      await page.evaluate(() => document.fonts.ready);
      await page.screenshot({
        path: join(out, `preparation-${label}-${name}.png`),
      });
    }
  };

  await row.getByText("正在检出 florak-fixture", { exact: true }).waitFor();
  await row.getByText(/^已耗时 /).waitFor();
  await card("todo")
    .getByText("Iris 已接手 · 正在检出 florak-fixture")
    .waitFor();
  assert.equal(await card("in_progress").count(), 0);
  const original = await row.getAttribute("id");
  if (scenario === "success") await images("slow-checkout", "todo");
  await writeFile(join(root, `${scenario}.checkout.release`), "");

  const success = scenario === "success";
  await row
    .getByText(success ? "工作区准备完成" : "工作区准备失败", { exact: true })
    .waitFor();
  await row.getByText(/检出 florak-fixture · 耗时 /).waitFor();
  assert.equal(await row.count(), 1);
  assert.equal(await row.getAttribute("id"), original);
  assert.equal(await row.getByText(/^已耗时 /).count(), 0);
  await card("waiting").waitFor();
  assert.equal(
    await card("waiting")
      .getByText(/正在检出|项运行中/)
      .count(),
    0,
  );
  await images(scenario, "waiting");
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
