import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout } from "node:timers/promises";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const [root, number] = process.argv.slice(2);
const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_FOLLOWUP_SCREENSHOTS: screenshots,
} = process.env;
assert(root && number && url && token && screenshots);
await mkdir(screenshots, { recursive: true });
const labels = {
  backlog: "待安排",
  in_progress: "进行中",
  done: "已完成",
  todo: "待推进",
  waiting: "等待中",
  cancelled: "已取消",
};
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
try {
  const views = await Promise.all(
    [
      [1440, 1000],
      [390, 844],
    ].map(async ([width, height]) => {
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
      return { page, errors, width };
    }),
  );
  for (const step of [
    "settled",
    "accepted",
    "running",
    "stopped",
    "reclosed",
    "explicit",
    "parked",
    "cancelled",
  ]) {
    let stage;
    for (let attempt = 0; attempt < 600 && !stage; attempt++) {
      try {
        stage = await readFile(join(root, `web-${step}`), "utf8");
      } catch (error) {
        if (error.code !== "ENOENT") throw error;
        await setTimeout(50);
      }
    }
    assert(stage, step);
    await Promise.all(
      views.map(async ({ page, errors, width }) => {
        const column = page.locator(
          `section[aria-labelledby="board-${stage}"]`,
        );
        if (width === 390)
          await page
            .getByRole("button", { name: new RegExp(`^${labels[stage]}`) })
            .click();
        const title = column.locator(
          `a.board-card-title[href="/issues/${number}"]`,
        );
        await title.waitFor({ timeout: 12000 });
        await title.scrollIntoViewIfNeeded();
        assert.equal(
          await page
            .locator(`a.board-card-title[href="/issues/${number}"]`)
            .count(),
          1,
        );
        if (step === "running")
          assert.equal(await column.getByText("1 项运行中").count(), 1);
        if (step === "stopped")
          await column.getByText("等待接续", { exact: true }).waitFor();
        assert.equal(
          await page.evaluate(() => document.documentElement.scrollWidth),
          width,
        );
        if (["running", "stopped", "reclosed", "parked"].includes(step)) {
          await column.locator("h2 small").filter({ hasText: /^1$/ }).waitFor();
          await page.evaluate(() => document.fonts.ready);
          await page.screenshot({
            path: join(screenshots, `closed-followup-${width}-${step}.png`),
          });
        }
        assert.deepEqual(errors, []);
      }),
    );
    await writeFile(join(root, `web-done-${step}`), "");
  }
  console.log(
    "PASS live desktop and mobile board transitions after native follow-ups",
  );
} finally {
  await browser.close();
}
