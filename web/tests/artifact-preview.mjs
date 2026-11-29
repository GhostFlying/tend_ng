import assert from "node:assert/strict";
import { mkdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_DESIGN_IMAGE,
  TEND_NOTES,
  TEND_CORRUPT_IMAGE,
  TEND_SCREENSHOTS,
} = process.env;
assert(url && token && TEND_DESIGN_IMAGE && TEND_NOTES && TEND_CORRUPT_IMAGE);

const imageName = "chat-png-preview-design.png";
const detailName = "chat-png-preview-detail.png";
const workName = "chat-png-preview-work.png";
const notesName = "verification.txt";
const corruptName = "corrupt.png";
const design = await readFile(TEND_DESIGN_IMAGE);
const notes = await readFile(TEND_NOTES);
const corrupt = await readFile(TEND_CORRUPT_IMAGE);

async function browserViewport(width, height) {
  return chromium
    .launch({ args: ["--no-proxy-server"] })
    .then(async (browser) => {
      const context = await browser.newContext({
        viewport: { width, height },
        colorScheme: "light",
        isMobile: width < 761,
        hasTouch: width < 761,
        acceptDownloads: true,
      });
      const page = await context.newPage();
      const errors = [];
      const remote = [];
      const artifactRequests = [];
      collectPageErrors(page, errors);
      page.on("request", (request) => {
        const match = /^\/api\/v1\/artifacts\/([^/]+)$/.exec(
          new URL(request.url()).pathname,
        );
        if (match) artifactRequests.push(decodeURIComponent(match[1]));
      });
      await page.route("https://example.test/**", async (route) => {
        remote.push(route.request().url());
        await route.abort();
      });
      await page.goto(url);
      await page.getByLabel("访问令牌").fill(token);
      await page.getByRole("button", { name: "连接", exact: true }).click();
      await page.getByLabel("发消息给 Tend").waitFor();
      return { browser, context, page, errors, remote, artifactRequests };
    });
}

async function waitForThumbnail(scope, label) {
  const trigger = scope
    .getByRole("button", { name: `放大查看 ${label}` })
    .first();
  await trigger.waitFor();
  await trigger.scrollIntoViewIfNeeded();
  const image = trigger.locator("img");
  await image.waitFor();
  await image.evaluate(async (node) => {
    if (node.complete && node.naturalWidth > 0) return;
    await new Promise((resolve, reject) => {
      node.addEventListener("load", resolve, { once: true });
      node.addEventListener(
        "error",
        () => reject(new Error("thumbnail failed to load")),
        { once: true },
      );
    });
    if (!node.complete || node.naturalWidth === 0)
      throw new Error("thumbnail has not loaded");
  });
  return trigger;
}

async function save(page, scope, label, filename) {
  const complete = page.waitForEvent("download");
  await scope.getByRole("button", { name: label }).click();
  const download = await complete;
  assert.equal(download.suggestedFilename(), filename);
  return download;
}

async function screenshot(page, name) {
  if (!TEND_SCREENSHOTS) return;
  await mkdir(TEND_SCREENSHOTS, { recursive: true });
  await page.screenshot({ path: join(TEND_SCREENSHOTS, `${name}.png`) });
}

async function alignTop(scope) {
  await scope.evaluate((node) => {
    const scroller = node.closest("main");
    if (!scroller) return;
    scroller.scrollTop +=
      node.getBoundingClientRect().top -
      scroller.getBoundingClientRect().top -
      16;
  });
}

async function waitForClosedFocus(page, label) {
  await page.waitForFunction((value) => {
    const active = document.activeElement;
    return (
      active?.getAttribute("aria-label") === value &&
      active.getAttribute("aria-expanded") === "false"
    );
  }, `放大查看 ${label}`);
}

try {
  for (const [width, height] of [
    [1440, 1000],
    [390, 844],
  ]) {
    const { browser, context, page, errors, remote, artifactRequests } =
      await browserViewport(width, height);
    try {
      const timeline = page.locator(".timeline").first();
      await page.goto(`${url}/#message-design-report`);
      const report = page.locator("#message-design-report");
      const dialog = page.locator("dialog.artifact-image-dialog[open]");
      await report.getByText("已找回并交付 #183", { exact: false }).waitFor();
      const first = await waitForThumbnail(
        report.locator(".artifact-images"),
        imageName,
      );
      await waitForThumbnail(report.locator(".artifact-images"), detailName);
      assert.equal(
        await report.locator(".artifact-images .artifact-image").count(),
        2,
      );
      assert.equal(
        await report.locator(".markdown .artifact-image-inline").count(),
        4,
      );
      assert.equal(
        await report.getByText("外部图片", { exact: true }).count(),
        1,
      );
      assert.equal(
        await report.getByText("未登记文件", { exact: true }).count(),
        1,
      );
      assert.equal(
        await report.getByText("带查询参数", { exact: true }).count(),
        1,
      );
      assert.equal(
        await report.getByText("点段地址", { exact: true }).count(),
        1,
      );
      assert.equal(
        await report.getByText("大写相对路径", { exact: true }).count(),
        1,
      );
      assert.equal(
        await report.getByText("大写绝对路径", { exact: true }).count(),
        1,
      );
      assert.equal(await page.locator(".message .artifact-images").count(), 32);
      await page.waitForTimeout(400);
      const firstHistory = Array.from(
        { length: 20 },
        (_, index) => `history-image-${String(index).padStart(2, "0")}`,
      );
      assert.equal(
        artifactRequests.some((id) => firstHistory.includes(id)),
        false,
        "far off-screen history images must not fetch",
      );
      const nearbyHistory = artifactRequests.filter((id) =>
        id.startsWith("history-image-"),
      );
      assert.ok(
        nearbyHistory.length <= 8,
        "only visible or nearby history images should load",
      );
      assert.ok(artifactRequests.includes("design-png"));
      assert.equal(
        artifactRequests.filter((id) => id === "design-png").length,
        1,
        "duplicate previews must share one original read",
      );
      assert.equal(
        artifactRequests.filter((id) => id === "design-copy").length,
        1,
        "duplicate previews must share one original read",
      );
      console.log(
        `LAZY ${width}: ${nearbyHistory.length} of 30 history images fetched (${nearbyHistory.join(", ") || "none"})`,
      );
      assert.equal(remote.length, 0);
      await alignTop(report);
      await screenshot(page, `artifact-preview-chat-${width}`);

      const chatUrl = page.url();
      const nestedPreview = report
        .locator(".artifact-linked-image")
        .getByRole("button", { name: `放大查看 ${imageName}` });
      const nestedLink = report
        .locator(".artifact-linked-image")
        .getByRole("link", { name: "打开链接" });
      assert.equal(
        await nestedLink.getAttribute("href"),
        `${url}/issues/design-issue`,
      );
      await nestedPreview.click();
      await dialog.waitFor();
      assert.equal(page.url(), chatUrl);
      await dialog.getByRole("button", { name: "关闭图片预览" }).click();
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );
      await waitForClosedFocus(page, imageName);

      const inlinePreview = report
        .locator(".markdown")
        .getByRole("button", { name: `放大查看 ${detailName}` })
        .first();
      await inlinePreview.click();
      await dialog.waitFor();
      const readsBeforePoll = artifactRequests.filter(
        (id) => id === "design-copy",
      ).length;
      await page.waitForTimeout(2200);
      assert.equal(
        await dialog.count(),
        1,
        "Chat poll must preserve inline preview",
      );
      assert.equal(
        artifactRequests.filter((id) => id === "design-copy").length,
        readsBeforePoll,
      );
      await dialog.getByRole("button", { name: "关闭图片预览" }).click();
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );
      await waitForClosedFocus(page, detailName);

      await first.scrollIntoViewIfNeeded();
      const beforeScroll = await timeline.evaluate((node) => node.scrollTop);
      const beforeTop = await report.evaluate(
        (node) => node.getBoundingClientRect().top,
      );
      await first.click();
      await dialog.waitFor();
      await dialog.locator("img").evaluate((image) => {
        if (!image.complete || image.naturalWidth === 0)
          throw new Error("expanded image has not loaded");
      });
      assert.equal(
        await dialog.getByText(imageName, { exact: true }).count(),
        1,
      );
      await screenshot(page, `artifact-preview-lightbox-${width}`);
      const imageDownload = page.waitForEvent("download");
      await dialog
        .getByRole("button", { name: `下载原图 ${imageName}` })
        .click();
      const expanded = await imageDownload;
      assert.equal(expanded.suggestedFilename(), imageName);
      assert.deepEqual(await readFile(await expanded.path()), design);

      await dialog.getByRole("button", { name: "关闭图片预览" }).click();
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );
      await waitForClosedFocus(page, imageName);
      assert.equal(
        await timeline.evaluate((node) => node.scrollTop),
        beforeScroll,
      );
      assert.ok(
        Math.abs(
          (await report.evaluate((node) => node.getBoundingClientRect().top)) -
            beforeTop,
        ) <= 1,
      );

      await first.press("Enter");
      await dialog.waitFor();
      await page.keyboard.press("Escape");
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );
      await waitForClosedFocus(page, imageName);

      const cardDownload = await save(
        page,
        report,
        `下载原图 ${imageName}`,
        imageName,
      );
      assert.deepEqual(await readFile(await cardDownload.path()), design);
      const notesDownload = await save(
        page,
        report,
        "下载 verification.txt",
        notesName,
      );
      assert.deepEqual(await readFile(await notesDownload.path()), notes);
      assert.equal(await page.locator("dialog[open]").count(), 0);

      const corruptMessage = page.locator("#message-corrupt-message");
      await corruptMessage.scrollIntoViewIfNeeded();
      await corruptMessage
        .getByText("图片无法解码，可下载原图", { exact: true })
        .waitFor();
      assert.equal(
        await corruptMessage
          .getByRole("button", { name: `放大查看 ${corruptName}` })
          .count(),
        0,
      );
      const corruptDownload = await save(
        page,
        corruptMessage,
        `下载原图 ${corruptName}`,
        corruptName,
      );
      assert.deepEqual(await readFile(await corruptDownload.path()), corrupt);

      artifactRequests.length = 0;
      await page.goto(`${url}/issues/design-issue`);
      const issueReport = page.locator("#message-design-report");
      await issueReport
        .getByText("已找回并交付 #183", { exact: false })
        .waitFor();
      await waitForThumbnail(issueReport, imageName);
      await waitForThumbnail(issueReport, detailName);
      assert.equal(
        await issueReport.locator(".markdown .artifact-image-inline").count(),
        4,
      );
      assert.equal(
        artifactRequests.some((id) => id.startsWith("history-image-")),
        false,
        "collapsed Issue history must not fetch image originals",
      );
      assert.equal(await remote.length, 0);
      await alignTop(issueReport);
      await screenshot(page, `artifact-preview-issue-${width}`);

      const issueInline = issueReport
        .locator(".markdown")
        .getByRole("button", { name: `放大查看 ${detailName}` })
        .first();
      await issueInline.click();
      await dialog.waitFor();
      const issueReadsBeforePoll = artifactRequests.filter(
        (id) => id === "design-copy",
      ).length;
      await page.waitForTimeout(5500);
      assert.equal(
        await dialog.count(),
        1,
        "Issue poll must preserve inline preview",
      );
      assert.equal(
        artifactRequests.filter((id) => id === "design-copy").length,
        issueReadsBeforePoll,
      );
      await dialog.getByRole("button", { name: "关闭图片预览" }).click();
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );
      await waitForClosedFocus(page, detailName);

      const native = page.locator("#message-native-report");
      await native.scrollIntoViewIfNeeded();
      await native.getByText("原生报告已交回。", { exact: false }).waitFor();
      assert.equal(
        await native.locator(".markdown .artifact-image-inline").count(),
        1,
      );
      const nativePreview = await waitForThumbnail(native, detailName);
      await nativePreview.click();
      await dialog.waitFor();
      assert.equal(page.url(), `${url}/issues/design-issue`);
      await dialog.getByRole("button", { name: "关闭图片预览" }).click();
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );
      await waitForClosedFocus(page, detailName);

      const work = page.locator(".work-deliveries");
      assert.equal(
        artifactRequests.includes("work-image"),
        false,
        "collapsed work delivery must not fetch its original",
      );
      await page.getByText("其他工作交付", { exact: false }).first().click();
      await waitForThumbnail(work, workName);
      assert.ok(artifactRequests.includes("work-image"));
      assert.equal(
        artifactRequests.some((id) => firstHistory.includes(id)),
        false,
        "off-screen Issue history images must not fetch",
      );
      const workCard = work.locator(".delivery-file").filter({
        hasText: workName,
      });
      assert.equal(
        await workCard.getByRole("button", { name: "下载原图" }).count(),
        1,
      );
      const notesCard = work.locator(".delivery-file").filter({
        hasText: "work-notes.md",
      });
      await notesCard.getByText("阅读 Markdown 原件", { exact: true }).click();
      await notesCard
        .getByText("another report image", { exact: true })
        .waitFor();
      assert.equal(
        await notesCard.locator(".markdown .artifact-image-inline").count(),
        0,
        "standalone work Markdown must not borrow another report's attachment",
      );

      await page.goto(`${url}/discussions?chat=discussion-image`);
      const discussion = page.locator("#message-discussion-artifact");
      await discussion.getByText("讨论里的设计稿", { exact: false }).waitFor();
      await waitForThumbnail(discussion, imageName);

      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth),
        width,
      );
      assert.deepEqual(remote, []);
      assert.deepEqual(errors, []);
      console.log(
        `PASS artifact preview at ${width}×${height}: Chat, Issue, Discussion, lightbox, focus, scroll, downloads and safety`,
      );
    } finally {
      await context.close();
      await browser.close();
    }
  }
} catch (error) {
  console.error(error);
  process.exitCode = 1;
}
