import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_PARENT: parent,
  TEND_SOURCE_ENTRY: source,
  TEND_OTHER_ENTRY: second,
  TEND_SYNC_BODY: sync,
  TEND_NATIVE_MESSAGE: note,
  TEND_SCREENSHOTS: screenshots,
} = process.env;
assert(url && token && parent && source && second && sync && note);

const browser = await chromium.launch({ args: ["--no-proxy-server"] });
const errors = [];
try {
  for (const [width, height] of [
    [1440, 1000],
    [390, 844],
  ]) {
    const page = await browser.newPage({
      viewport: { width, height },
      locale: "zh-CN",
      timezoneId: "Asia/Shanghai",
    });
    collectPageErrors(page, errors);
    await page.goto(`${url}/issues/${parent}#message-delivery-${source}`);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    const primary = page.locator(`#message-delivery-${source}`);
    await primary.getByText("Codebase !73 · 评审评论").waitFor();
    assert.equal(await primary.count(), 1);
    assert.equal(
      await primary.locator(".issue-delivery-original").getAttribute("open"),
      null,
    );
    await primary.locator(".issue-delivery-original > summary").click();
    await primary
      .getByText("建议在安装步骤后面补一条离线提示。", { exact: true })
      .waitFor();
    assert.equal(
      await primary
        .getByRole("link", { name: "打开原 MR" })
        .getAttribute("href"),
      "https://code.byted.org/example/guide/merge_requests/73",
    );
    const details = primary.locator(".issue-delivery-details").first();
    await details.locator(":scope > summary").click();
    await details.getByText("Laurel", { exact: true }).waitFor();
    if (width === 1440) {
      await details.locator('[data-state="queued"]').waitFor({ timeout: 8000 });
      if (screenshots) {
        await mkdir(screenshots, { recursive: true });
        await page.evaluate(() => document.fonts.ready.then(() => undefined));
        await primary.evaluate((element) =>
          element.scrollIntoView({ block: "center" }),
        );
        await page.screenshot({
          path: join(screenshots, "issue-deliveries-1440.png"),
        });
      }
      const replay = await page.request.post(
        `${url}/api/v1/runners/fixture/sync`,
        {
          headers: {
            Authorization: `Bearer ${token}`,
            "Content-Type": "application/json",
          },
          data: sync,
        },
      );
      assert.equal(replay.status(), 200);
      assert.equal((await replay.json()).confirmed_runs.length, 2);
      await details
        .getByRole("button", { name: "刷新凭证", exact: true })
        .click();
    }
    await details.getByText("Cedar", { exact: true }).waitFor();
    assert.equal(
      await details.getByText("已确认原生收件", { exact: true }).count(),
      2,
    );
    await details.getByText("原投递凭证", { exact: true }).first().click();
    await details.getByText("parent-first", { exact: true }).waitFor();
    assert.equal(
      await page
        .locator(`#message-${note}`)
        .getByText("请核对首次启动的离线提示。")
        .count(),
      1,
    );
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    if (screenshots && width === 390) {
      await mkdir(screenshots, { recursive: true });
      await page.evaluate(() => document.fonts.ready.then(() => undefined));
      await primary.evaluate((element) =>
        element.scrollIntoView({ block: "center" }),
      );
      await page.screenshot({
        path: join(screenshots, `issue-deliveries-${width}.png`),
      });
    }
    await page.evaluate((id) => {
      globalThis.location.hash = `message-delivery-${id}`;
    }, second);
    const other = page.locator(`#message-delivery-${second}`);
    await other.locator(".issue-delivery-original > summary").click();
    await other
      .getByText("保留 <example> 占位符。", { exact: false })
      .waitFor();
    assert.match(
      await other
        .getByRole("link", { name: "原评论链接" })
        .getAttribute("href"),
      /#fixture-comment$/,
    );
    await page.close();
  }
  assert.deepEqual(errors, []);
  console.log(
    "PASS Chromium desktop and mobile real rendering, lazy receipts, original anchors, late Run update",
  );
} finally {
  await browser.close();
}
