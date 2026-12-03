import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_RECEIPTS_ISSUE: issue,
  TEND_RECEIPTS_WEB_INPUT: webInput,
  TEND_SCREENSHOTS: screenshots,
} = process.env;
assert(url && token && issue && webInput);
const issueUrl = `${url}/issues/${issue}`;
const delayedText =
  /^已收到 3 条消息 · 等待合并发送（窗口剩余 (\d+):(\d\d)） · Laurel$/;
const queuedText = "已收到 1 条消息 · 已排队等待接手（Laurel）";
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
const errors = [];

async function open(viewport, mockClock = false) {
  const page = await browser.newPage({ viewport });
  if (mockClock) await page.clock.install();
  collectPageErrors(page, errors);
  page.on("console", (message) => {
    if (message.type() === "warning") errors.push(message.text());
  });
  // This regression asserts the compatibility projection and its countdown.
  await page.route(
    "**/api/v1/issues/*/messages?timeline=activity*",
    (route) => {
      const url = new URL(route.request().url());
      url.searchParams.delete("timeline");
      return route.continue({ url: url.toString() });
    },
  );
  await page.goto(issueUrl);
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  await page
    .getByRole("heading", { name: `#${issue} 示例项目上手指南` })
    .waitFor();
  return page;
}

async function verifyCountdown(page) {
  const delayed = page.locator("#message-sample-2 .issue-input-receipt");
  await delayed.getByText(delayedText).waitFor();
  await page
    .locator("#message-sample-2 summary")
    .getByText("Agent 原答复", { exact: true })
    .waitFor();
  assert.equal(await page.locator(".issue-input-receipt").count(), 2);
  assert.equal(
    await page.locator("#message-sample-0 .issue-input-receipt").count(),
    0,
  );
  assert.equal(
    await page.locator("#message-sample-1 .issue-input-receipt").count(),
    0,
  );
  await page
    .locator("#message-earlier")
    .getByText(queuedText, { exact: true })
    .waitFor();
  const [, minutes, seconds] = delayedText.exec(await delayed.innerText());
  return Number(minutes) * 60 + Number(seconds);
}

try {
  if (screenshots) await mkdir(screenshots, { recursive: true });
  const desktop = await open({ width: 1440, height: 1000 });
  const mobile = await open({ width: 390, height: 920 }, true);
  for (const [label, page] of [
    ["desktop", desktop],
    ["mobile", mobile],
  ]) {
    await page
      .getByText(/^已收到 3 条消息 · 等待合并发送（窗口剩余 4:\d\d）/)
      .waitFor();
    const before = await verifyCountdown(page);
    assert.equal(page.url(), issueUrl);
    assert.equal(await page.title(), "Tend");
    assert.equal(await page.locator("vite-error-overlay").count(), 0);
    await page.reload();
    const after = await verifyCountdown(page);
    assert(after <= before && after > 0, [before, after]);

    const last = page.locator("#message-sample-2 .issue-input-receipt");
    if (label === "mobile") {
      await page.locator("#message-earlier").evaluate((element) => {
        element.scrollIntoView({ block: "start" });
      });
    } else {
      await last.scrollIntoViewIfNeeded();
    }
    await page.evaluate(() => document.fonts.ready.then(() => undefined));
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      page.viewportSize().width,
    );
    for (const line of [
      last,
      page.locator("#message-earlier .issue-input-receipt"),
    ]) {
      const bounds = await line.boundingBox();
      assert(
        bounds.x >= 0 && bounds.x + bounds.width <= page.viewportSize().width,
      );
      const top = await page.locator(".timeline").boundingBox();
      assert(
        bounds.y >= top.y && bounds.y + bounds.height <= top.y + top.height,
        JSON.stringify({ label, bounds, top }),
      );
    }
    if (screenshots) {
      await page.screenshot({
        path: join(screenshots, `issue-input-receipts-${label}.png`),
      });
    }
  }

  // Hold a real pre-deadline response across the local deadline. Even after
  // that older observation arrives, the same batch must stay queued.
  let nextPoll;
  const blocked = new Promise((resolve) => {
    nextPoll = resolve;
  });
  let release;
  const resume = new Promise((resolve) => {
    release = resolve;
  });
  let followupReads = 0;
  const messagesPath = "**/api/v1/issues/*/messages?timeline=activity";
  await mobile.route(messagesPath, async (route) => {
    followupReads += 1;
    const url = new URL(route.request().url());
    url.searchParams.delete("timeline");
    const snapshot = await route.fetch({ url: url.toString() });
    nextPoll(await snapshot.json());
    await resume;
    await route.fulfill({ response: snapshot });
  });
  const held = await blocked;
  const stale = held.receipts.batches.find(
    (b) => b.after_message_id === "sample-2",
  );
  assert.equal(stale.state, "delayed");
  assert(held.receipts.observed_at_ms < stale.due_at_ms);
  await mobile.clock.fastForward(301_000);
  const timedOut = mobile.locator("#message-sample-2 .issue-input-receipt");
  await timedOut
    .getByText("已收到 3 条消息 · 合并窗口已结束，送达未确认（Laurel）", {
      exact: true,
    })
    .waitFor();
  assert.equal(followupReads, 1);
  assert.equal(
    await mobile.locator('[aria-controls="run-parent-handoff"]').count(),
    0,
  );
  // The next normal poll cannot start until the held response has been
  // processed, including the React render/effect from that observation.
  const nextRead = mobile.waitForRequest(messagesPath);
  release();
  await nextRead;
  assert.equal(await timedOut.getAttribute("data-state"), "queued");
  await mobile.unrouteAll({ behavior: "wait" });
  await mobile.close();

  const editor = desktop.getByRole("textbox", { name: "发消息给负责人" });
  await editor.fill(webInput);
  const response = desktop.waitForResponse(
    (response) =>
      response.url().endsWith("/messages") &&
      response.request().method() === "POST",
  );
  await editor.press("Enter");
  assert((await response).ok());
  const immediate = desktop
    .locator(".message")
    .filter({ has: desktop.getByText(webInput, { exact: true }) });
  await immediate.waitFor();
  assert.equal(await immediate.locator(".issue-input-receipt").count(), 0);
  await desktop
    .locator("#message-sample-2")
    .getByText("已收到 3 条消息 · 已排队等待接手（Laurel）", { exact: true })
    .waitFor();
  assert.deepEqual(errors, []);
  console.log(
    "PASS Chromium 1440×1000 and 390×920: merged reply anchor, reload, slow poll across local deadline, and real Web send",
  );
} finally {
  await browser.close();
}
