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
  TEND_MIXED_SCREENSHOTS: mixedScreenshots,
  TEND_MIXED: mixed,
  TEND_MIXED_AUTHOR: author,
  TEND_ALIASES: aliases,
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
      await details.getByText("Agent 已收到", { exact: true }).count(),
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
  assert(mixed && author && aliases);
  const mixedPage = await browser.newPage({
    viewport: { width: 1440, height: 1000 },
    locale: "zh-CN",
    timezoneId: "Asia/Shanghai",
  });
  collectPageErrors(mixedPage, errors);
  await mixedPage.goto(`${url}/issues/${mixed}`);
  await mixedPage.getByLabel("访问令牌").fill(token);
  await mixedPage.getByRole("button", { name: "连接", exact: true }).click();
  for (const [title, state] of [
    ["GitHub PR · merged", "queued"],
    ["GitHub CI · success", "received"],
    ["Attention 请求转交", "received"],
    ["子 Issue 结算回传", "delayed"],
  ]) {
    const item = mixedPage
      .locator(".issue-delivery-row")
      .filter({ has: mixedPage.getByText(title, { exact: true }) });
    await item.locator(":scope > .issue-delivery-details > summary").click();
    await item.locator(`[data-state="${state}"]`).waitFor();
    if (state === "received") {
      assert.match(
        await item
          .getByRole("link", { name: "原 Run" })
          .last()
          .getAttribute("href"),
        /#message-mixed-received$/,
      );
    }
  }
  assert.equal(
    await mixedPage.evaluate(() => document.documentElement.scrollWidth),
    1440,
  );
  if (mixedScreenshots) {
    // Leave the CI evidence expanded. The other summary lines preserve their
    // states while keeping the whole mixed timeline in one viewport.
    for (const title of [
      "GitHub PR · merged",
      "Attention 请求转交",
      "子 Issue 结算回传",
    ]) {
      const item = mixedPage
        .locator(".issue-delivery-row")
        .filter({ has: mixedPage.getByText(title, { exact: true }) });
      await item.locator(":scope > .issue-delivery-details > summary").click();
    }
    await mkdir(mixedScreenshots, { recursive: true });
    await mixedPage.evaluate(() => document.fonts.ready.then(() => undefined));
    await mixedPage
      .locator("#issue-discussion")
      .evaluate((node) => node.scrollIntoView({ block: "start" }));
    await mixedPage.screenshot({
      path: join(mixedScreenshots, "issue-deliveries-mixed-1440.png"),
    });
  }
  await mixedPage.goto(`${url}/issues/${author}#message-mixed-review-request`);
  const review = mixedPage.locator("#message-mixed-review-request");
  await review
    .getByText("独立核对发布材料的变更范围。", { exact: true })
    .waitFor();
  assert.equal(
    await review.getByRole("button", { name: "回复", exact: true }).count(),
    0,
  );
  assert.equal(
    await review.getByRole("link", { name: /独立审阅打包改动/ }).count(),
    1,
  );
  const aliasReads = [];
  mixedPage.on("request", (request) => {
    if (request.url().includes("/deliveries/message/"))
      aliasReads.push(request.url());
  });
  await mixedPage.goto(`${url}/issues/${aliases}`);
  const previewReply = mixedPage.locator(
    "#message-alias-reply-preview .reference",
  );
  await previewReply.waitFor();
  assert.equal(
    await previewReply.getAttribute("href"),
    "#message-alias-message-2",
  );
  assert.equal(await previewReply.textContent(), "多方采用同一个原说明。");
  const lazyReply = mixedPage.locator("#message-alias-reply-lazy");
  const lazyLink = lazyReply.getByRole("link", {
    name: "查看原消息",
    exact: true,
  });
  assert.equal(
    await lazyReply
      .locator(".reference")
      .getAttribute("href", { timeout: 4000 }),
    "#message-alias-message-7",
  );
  assert.equal(await mixedPage.locator("#message-alias-message-7").count(), 0);
  assert.deepEqual(
    aliasReads,
    [],
    "rendering replies does not resolve each alias",
  );
  const lazyAnchor = mixedPage.waitForResponse((response) =>
    response.url().endsWith("/deliveries/message/alias-message-7"),
  );
  await lazyLink.click();
  assert.equal((await (await lazyAnchor).json()).message_id, "original-alias");
  assert.match(mixedPage.url(), /#message-alias-message-7$/);

  await mixedPage.goto(`${url}/issues/${aliases}#message-alias-message-35`);
  await mixedPage.locator("#message-original-alias").waitFor();
  await mixedPage.waitForFunction(() => {
    const original = document.getElementById("message-original-alias");
    if (!original) return false;
    const bounds = original.getBoundingClientRect();
    return bounds.top >= 0 && bounds.bottom < globalThis.innerHeight;
  });
  assert.match(mixedPage.url(), /#message-alias-message-35$/);
  assert.equal(
    await mixedPage
      .locator(".message")
      .filter({
        has: mixedPage
          .locator("p")
          .filter({ hasText: "多方采用同一个原说明。" }),
      })
      .count(),
    1,
  );
  await mixedPage.close();
  console.log(
    "PASS mixed GitHub PR/CI, Attention and child outcome states, cross-Issue review read-only, and high-fanout legacy anchor",
  );
  assert.deepEqual(errors, []);
  console.log(
    "PASS Chromium desktop and mobile real rendering, lazy receipts, original anchors, late Run update",
  );
} finally {
  await browser.close();
}
