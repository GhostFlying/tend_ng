import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_DESIGN_IMAGE,
  TEND_SMALL_IMAGE,
  TEND_NOTES,
  TEND_CORRUPT_IMAGE,
  TEND_SERVER_DB,
  TEND_SCREENSHOTS,
} = process.env;
assert(
  url &&
    token &&
    TEND_DESIGN_IMAGE &&
    TEND_SMALL_IMAGE &&
    TEND_NOTES &&
    TEND_CORRUPT_IMAGE &&
    TEND_SERVER_DB,
);

const imageName = "chat-png-preview-design.png";
const detailName = "chat-png-preview-detail.png";
const smallName = "chat-390.png";
const notesName = "verification.txt";
const corruptName = "corrupt.png";
const small = await readFile(TEND_SMALL_IMAGE);
const notes = await readFile(TEND_NOTES);
const corrupt = await readFile(TEND_CORRUPT_IMAGE);

async function browserViewport(width, height) {
  const browser = await chromium.launch({ args: ["--no-proxy-server"] });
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
}

async function waitForImage(image) {
  await image.waitFor();
  await image.evaluate(async (node) => {
    if (!node.complete || node.naturalWidth === 0) {
      await new Promise((resolve, reject) => {
        node.addEventListener("load", resolve, { once: true });
        node.addEventListener(
          "error",
          () => reject(new Error("image failed to load")),
          { once: true },
        );
      });
    }
    if (!node.complete || node.naturalWidth === 0)
      throw new Error("image has not loaded");
    if (typeof node.decode === "function")
      await node.decode().catch(() => undefined);
  });
  return image;
}

async function waitForGalleryItem(scope, artifactId) {
  const item = scope
    .locator(`.artifact-gallery-item[data-artifact-id="${artifactId}"]`)
    .first();
  await item.scrollIntoViewIfNeeded();
  await item.locator("img").waitFor();
  await waitForImage(item.locator("img"));
  return item;
}

async function waitForGalleryLoaded(scope, count) {
  await scope
    .locator('.artifact-gallery-item[data-state="loaded"]')
    .nth(count - 1)
    .waitFor({ timeout: 10_000 });
}

async function waitForSingleImage(scope, label, artifactId) {
  if (artifactId) {
    await scope
      .locator(`[data-artifact-id="${artifactId}"]`)
      .first()
      .scrollIntoViewIfNeeded();
  }
  const trigger = scope
    .getByRole("button", { name: `放大查看 ${label}` })
    .first();
  await trigger.waitFor();
  await trigger.scrollIntoViewIfNeeded();
  await waitForImage(trigger.locator("img"));
  return trigger;
}

async function imageBox(image) {
  return image.evaluate((node) => {
    const rect = node.getBoundingClientRect();
    return {
      width: rect.width,
      height: rect.height,
      naturalWidth: node.naturalWidth,
      naturalHeight: node.naturalHeight,
      objectFit:
        node.ownerDocument.defaultView?.getComputedStyle(node).objectFit ?? "",
    };
  });
}

async function zoomPercent(dialog) {
  const value = await dialog.locator(".artifact-image-zoom-value").innerText();
  return Number(value.replace("%", ""));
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
  await page.waitForTimeout(120);
  await mkdir(TEND_SCREENSHOTS, { recursive: true });
  await page.screenshot({ path: join(TEND_SCREENSHOTS, `${name}.png`) });
}

async function screenshotElement(page, locator, name) {
  if (!TEND_SCREENSHOTS) return;
  await locator.scrollIntoViewIfNeeded();
  await page.waitForTimeout(120);
  await mkdir(TEND_SCREENSHOTS, { recursive: true });
  await locator.screenshot({ path: join(TEND_SCREENSHOTS, `${name}.png`) });
}

async function verifyAvailabilityCopy(page, errors) {
  const path = "**/api/v1/artifacts/design-copy";
  let release;
  const pending = new Promise((resolve) => (release = resolve));
  const hold = async (route) => {
    await pending;
    await route.continue().catch(() => undefined);
  };
  await page.route(path, hold);
  try {
    await page.goto(`${url}/#message-design-report`);
    const report = page.locator("#message-design-report");
    const item = await waitForGalleryItem(report, "design-png");
    await item.getByRole("button").click();
    const viewer = page.locator("dialog.artifact-image-dialog[open]");
    await viewer.getByRole("button", { name: "下一张图片" }).click();
    await viewer.getByText("正在加载图片…", { exact: true }).waitFor();
    assert.equal(await viewer.getByText("文件暂不可下载").count(), 0);
    assert.equal(
      await viewer
        .getByRole("button", { name: `下载原图 ${detailName}` })
        .isEnabled(),
      true,
    );
    release();
    await waitForImage(viewer.locator(".artifact-image-dialog-stage img"));
    await viewer.getByRole("button", { name: "关闭图片预览" }).click();
  } finally {
    release();
    await page.unroute(path, hold);
  }

  const notesPath = "**/api/v1/artifacts/design-notes";
  const conflict = (route) =>
    route.fulfill({
      status: 409,
      json: { error: "artifact recovery required" },
    });
  const priorErrors = errors.length;
  await page.route(notesPath, conflict, { times: 1 });
  const report = page.locator("#message-design-report");
  await report
    .getByRole("button", { name: `下载 ${notesName}`, exact: true })
    .click();
  await report
    .getByRole("alert")
    .getByText("文件暂不可下载", { exact: true })
    .waitFor();
  const retried = await save(page, report, `下载 ${notesName}`, notesName);
  assert.deepEqual(await readFile(await retried.path()), notes);
  assert.ok(errors.slice(priorErrors).every((error) => /\b409\b/.test(error)));

  const messages = "**/api/v1/chats/main/messages*";
  const unavailable = async (route) => {
    const response = await route.fetch();
    if (!response.ok()) return route.fulfill({ response });
    const json = await response.json();
    const row = json.messages.find(({ id }) => id === "design-report");
    for (const file of row?.artifacts ?? []) {
      if (["design-copy", "design-notes"].includes(file.id))
        file.available = false;
    }
    await route.fulfill({ response, json });
  };
  await page.route(messages, unavailable);
  try {
    await page.reload();
    const file = report.getByRole("button", {
      name: `${notesName} · 文件暂不可下载`,
    });
    await file.waitFor();
    assert.equal(await file.isDisabled(), true);
    const thumb = report.locator(
      '.artifact-gallery-item[data-artifact-id="design-copy"]',
    );
    await thumb.getByText("文件暂不可下载", { exact: true }).waitFor();
    assert.equal(await thumb.getByRole("button").count(), 0);
    assert.equal(await report.getByText(/正在同步|同步中/).count(), 0);
    await alignTop(thumb);
    await screenshot(page, "artifact-unavailable-copy-1440");
    console.log(
      "PASS artifact availability, 409 retry, and loading copy for an available next image",
    );
  } finally {
    await page.unroute(messages, unavailable);
  }
}

async function waitForImages(scope) {
  await scope.locator("img").evaluateAll(async (nodes) => {
    await Promise.all(
      nodes.map(async (node) => {
        if (!node.complete || node.naturalWidth === 0) {
          await new Promise((resolve) => {
            node.addEventListener("load", resolve, { once: true });
            node.addEventListener("error", resolve, { once: true });
          });
        }
        if (typeof node.decode === "function")
          await node.decode().catch(() => undefined);
      }),
    );
  });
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
  }, label);
}

function attachSecondImage(messageId, artifactId) {
  const script = [
    "import sqlite3, sys",
    "db = sqlite3.connect(sys.argv[1], timeout=10)",
    "db.execute('INSERT OR IGNORE INTO chat_artifacts VALUES (?, ?)', (sys.argv[2], sys.argv[3]))",
    "db.commit()",
    "db.close()",
  ].join("\n");
  for (let attempt = 0; attempt < 4; attempt += 1) {
    try {
      execFileSync("python3", [
        "-c",
        script,
        TEND_SERVER_DB,
        messageId,
        artifactId,
      ]);
      return;
    } catch (error) {
      if (attempt === 3) throw error;
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 250);
    }
  }
}

async function gateGalleryRequests(page) {
  let release;
  const gate = new Promise((resolve) => {
    release = resolve;
  });
  const handler = async (route) => {
    await gate;
    await route.continue().catch(() => undefined);
  };
  await page.route("**/api/v1/artifacts/gallery-*", handler);
  return async () => {
    release();
    await page.unroute("**/api/v1/artifacts/gallery-*", handler);
  };
}

async function galleryOffsets(group, note, nextGroup) {
  const [groupBox, noteBox, nextBox] = await Promise.all([
    group.boundingBox(),
    note.boundingBox(),
    nextGroup.boundingBox(),
  ]);
  assert.ok(groupBox && noteBox && nextBox);
  return {
    note: noteBox.y - groupBox.y,
    next: nextBox.y - groupBox.y,
  };
}

try {
  for (const [width, height] of [
    [1440, 900],
    [390, 844],
  ]) {
    const mobile = width <= 760;
    const singleHeight = mobile ? 320 : 430;
    const slotHeight = mobile ? 120 : 144;
    const slotWidth = mobile ? 168 : 216;
    const singleSuffix = mobile ? "390" : "1440";
    const singleMessage = `single-message-${singleSuffix}`;
    const singleFirst = `single-first-${singleSuffix}`;
    const singleSecond = `single-second-${singleSuffix}`;
    const singleName = `single-wide-${singleSuffix}.png`;
    const { browser, context, page, errors, remote, artifactRequests } =
      await browserViewport(width, height);
    try {
      const timeline = page.locator(".timeline").first();
      const dialog = page.locator("dialog.artifact-image-dialog[open]");

      await page.goto(`${url}/#message-design-report`);
      const report = page.locator("#message-design-report");
      await report.getByText("已找回并交付 #183", { exact: false }).waitFor();
      const designItem = await waitForGalleryItem(report, "design-png");
      const detailItem = await waitForGalleryItem(report, "design-copy");
      const smallItem = await waitForGalleryItem(report, "small-image");
      const acceptanceItem = await waitForGalleryItem(
        report,
        "acceptance-image",
      );
      assert.equal(
        await report.locator(".artifact-gallery-item").count(),
        4,
        "multiple message attachments use one horizontal band",
      );
      for (const item of [designItem, detailItem, smallItem, acceptanceItem]) {
        const box = await item.boundingBox();
        assert.ok(box);
        assert.equal(Math.round(box.height), slotHeight);
        assert.equal(Math.round(box.width), slotWidth);
      }
      for (const [name, item] of [
        [smallName, smallItem],
        ["artifact-preview-lightbox-390.png", acceptanceItem],
      ]) {
        const box = await imageBox(item.locator("img"));
        assert.equal(box.objectFit, "contain");
        assert.ok(
          Math.abs(box.width / box.height - 390 / 844) < 0.01,
          `${name} must keep its full portrait aspect ratio`,
        );
        assert.ok(box.height <= slotHeight + 0.5);
      }
      const designThumb = await imageBox(designItem.locator("img"));
      assert.ok(
        Math.abs(designThumb.width / designThumb.height - 1536 / 1024) < 0.01,
      );
      assert.equal(
        await report.getByText(imageName, { exact: true }).count(),
        0,
        "thumbnail names stay in the screen-reader label",
      );

      const inlineImages = report.locator(".markdown .artifact-image-inline");
      assert.equal(await inlineImages.count(), 4);
      await waitForImages(inlineImages);
      for (const image of await inlineImages.locator("img").all()) {
        const box = await imageBox(image);
        assert.ok(
          box.height <= singleHeight + 0.5,
          `inline image height ${box.height} exceeds ${singleHeight}`,
        );
        assert.ok(
          Math.abs(
            box.width / box.height - box.naturalWidth / box.naturalHeight,
          ) < 0.01,
        );
        assert.ok(box.width <= box.naturalWidth + 0.5);
      }

      await detailItem
        .getByRole("button", {
          name: `查看第 2 张图片 ${detailName}`,
        })
        .click();
      await dialog.waitFor();
      assert.match(
        (await dialog.getAttribute("aria-label")) ?? "",
        /第 2 张，共 4 张/,
      );
      assert.equal(
        (await dialog.locator(".artifact-image-counter").innerText()).trim(),
        "2 / 4",
      );
      await waitForImage(dialog.locator(".artifact-image-dialog-stage img"));
      const readsBeforePoll = artifactRequests.filter(
        (id) => id === "design-copy",
      ).length;
      await page.waitForTimeout(2200);
      assert.equal(await dialog.count(), 1);
      assert.equal(
        artifactRequests.filter((id) => id === "design-copy").length,
        readsBeforePoll,
        "polling must not refetch the open gallery image",
      );

      const stage = dialog.locator(".artifact-image-dialog-stage");
      await dialog
        .locator(".artifact-image-dialog-stage img")
        .click({ position: { x: 12, y: 12 } });
      assert.equal(
        await dialog.count(),
        1,
        "clicking the image itself must not close the viewer",
      );
      if (mobile) {
        const box = await stage.boundingBox();
        assert.ok(box);
        const client = await context.newCDPSession(page);
        const startX = box.x + box.width * 0.72;
        const endX = box.x + box.width * 0.24;
        const y = box.y + box.height / 2;
        await client.send("Input.dispatchTouchEvent", {
          type: "touchStart",
          touchPoints: [{ x: startX, y, id: 1, radiusX: 1, radiusY: 1 }],
        });
        for (let step = 1; step <= 6; step += 1) {
          await client.send("Input.dispatchTouchEvent", {
            type: "touchMove",
            touchPoints: [
              {
                x: startX + ((endX - startX) * step) / 6,
                y,
                id: 1,
                radiusX: 1,
                radiusY: 1,
              },
            ],
          });
          await page.waitForTimeout(16);
        }
        await client.send("Input.dispatchTouchEvent", {
          type: "touchEnd",
          touchPoints: [],
        });
        await client.detach();
      } else {
        await dialog.getByRole("button", { name: "下一张图片" }).click();
      }
      await page.waitForFunction(() => {
        const value = document.querySelector(
          "dialog.artifact-image-dialog[open] .artifact-image-counter",
        )?.textContent;
        return value?.trim() === "3 / 4";
      });
      await waitForImage(dialog.locator(".artifact-image-dialog-stage img"));
      const beforeZoom = await imageBox(
        dialog.locator(".artifact-image-dialog-stage img"),
      );
      const beforePercent = await zoomPercent(dialog);
      await dialog.getByRole("button", { name: "放大图片" }).click();
      await page.waitForFunction((previousWidth) => {
        const image = document.querySelector(
          "dialog.artifact-image-dialog[open] .artifact-image-dialog-stage img",
        );
        return image && image.getBoundingClientRect().width > previousWidth + 1;
      }, beforeZoom.width);
      assert.ok((await zoomPercent(dialog)) > beforePercent);
      const expanded = await save(
        page,
        dialog,
        `下载原图 ${smallName}`,
        smallName,
      );
      assert.deepEqual(await readFile(await expanded.path()), small);
      const beforeScroll = await timeline.evaluate((node) => node.scrollTop);
      const beforeTop = await report.evaluate(
        (node) => node.getBoundingClientRect().top,
      );
      await dialog.getByRole("button", { name: "关闭图片预览" }).click();
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );
      await waitForClosedFocus(page, `查看第 2 张图片 ${detailName}`);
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

      const detailTrigger = detailItem.getByRole("button", {
        name: `查看第 2 张图片 ${detailName}`,
      });
      await detailTrigger.click();
      await dialog.waitFor();
      assert.equal(
        (await dialog.locator(".artifact-image-counter").innerText()).trim(),
        "2 / 4",
        "reopening starts from the thumbnail that was clicked",
      );
      await dialog
        .locator(".artifact-image-dialog-stage img")
        .click({ position: { x: 12, y: 12 } });
      assert.equal(await dialog.count(), 1);
      await stage.click({ position: { x: 2, y: 2 } });
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );
      await waitForClosedFocus(page, `查看第 2 张图片 ${detailName}`);
      await detailTrigger.click();
      await dialog.waitFor();
      assert.equal(
        (await dialog.locator(".artifact-image-counter").innerText()).trim(),
        "2 / 4",
      );
      await page.keyboard.press("Escape");
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );
      await waitForClosedFocus(page, `查看第 2 张图片 ${detailName}`);
      const notesDownload = await save(
        page,
        report,
        "下载 verification.txt",
        notesName,
      );
      assert.deepEqual(await readFile(await notesDownload.path()), notes);

      await page.goto(`${url}/#message-gallery-one-a`);
      const groupOne = page.locator(".message-image-gallery").first();
      const groupTwo = page.locator(".message-image-gallery").nth(1);
      const note = page.locator("#message-gallery-note");
      await groupOne.waitFor();
      await note.waitFor();
      await groupTwo.waitFor();
      await groupOne.scrollIntoViewIfNeeded();
      await waitForGalleryItem(groupOne, "gallery-wide-a");
      await groupTwo.scrollIntoViewIfNeeded();
      await waitForGalleryItem(groupTwo, "gallery-tall-b");
      assert.equal(await groupOne.locator(".artifact-gallery-item").count(), 3);
      assert.equal(await groupTwo.locator(".artifact-gallery-item").count(), 3);
      assert.equal(await page.locator(".message-image-gallery").count(), 2);
      assert.match(await note.innerText(), /第一组是横竖混合图/);
      const [oneBox, noteBox, twoBox] = await Promise.all([
        groupOne.boundingBox(),
        note.boundingBox(),
        groupTwo.boundingBox(),
      ]);
      assert.ok(oneBox && noteBox && twoBox);
      assert.ok(oneBox.y + oneBox.height < noteBox.y);
      assert.ok(noteBox.y + noteBox.height < twoBox.y);
      for (const item of await groupOne
        .locator(".artifact-gallery-item")
        .all()) {
        const box = await item.boundingBox();
        assert.ok(box);
        assert.equal(Math.round(box.height), slotHeight);
        assert.equal(Math.round(box.width), slotWidth);
      }
      const tiny = await waitForGalleryItem(groupTwo, "gallery-small");
      const tinyBox = await imageBox(tiny.locator("img"));
      assert.equal(tinyBox.naturalWidth, 48);
      assert.equal(tinyBox.naturalHeight, 32);
      assert.equal(tinyBox.width, 48);
      assert.equal(tinyBox.height, 32);
      await alignTop(groupOne);
      await waitForImages(groupOne);
      await screenshot(page, `artifact-gallery-chat-${width}`);
      await groupOne
        .locator('[data-artifact-id="gallery-tall-a"]')
        .getByRole("button", { name: /查看第 2 张图片/ })
        .click();
      await dialog.waitFor();
      await waitForImage(dialog.locator(".artifact-image-dialog-stage img"));
      assert.equal(
        (await dialog.locator(".artifact-image-counter").innerText()).trim(),
        "2 / 3",
      );
      await screenshot(page, `artifact-gallery-viewer-${width}`);
      await dialog.getByRole("button", { name: "关闭图片预览" }).click();
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );

      await page.goto(`${url}/#message-${singleMessage}`);
      const single = page.locator(`#message-${singleMessage}`);
      await single.waitFor();
      const singleTrigger = await waitForSingleImage(
        single,
        singleName,
        singleFirst,
      );
      assert.equal(await single.locator(".message-single-image").count(), 1);
      assert.equal(await single.locator(".artifact-gallery").count(), 0);
      const singleBox = await imageBox(singleTrigger.locator("img"));
      assert.ok(
        singleBox.width > slotWidth,
        `single image width ${singleBox.width} must exceed the gallery slot`,
      );
      assert.ok(
        singleBox.width >= (mobile ? 330 : 600),
        `single image width ${singleBox.width} must remain close to the message width`,
      );
      assert.ok(
        singleBox.height <= singleHeight + 0.5,
        `single image height ${singleBox.height} exceeds ${singleHeight}`,
      );
      await alignTop(single);
      await screenshotElement(page, single, `artifact-single-message-${width}`);
      attachSecondImage(singleMessage, singleSecond);
      await single.locator(".artifact-gallery").waitFor({ timeout: 10_000 });
      await waitForGalleryLoaded(single.locator(".artifact-gallery"), 2);
      assert.equal(await single.locator(".message-single-image").count(), 0);
      assert.equal(
        await single.locator(".artifact-gallery-item").count(),
        2,
        "the second image converts the message to a gallery",
      );
      const converted = await single
        .locator(".artifact-gallery-item")
        .first()
        .boundingBox();
      assert.ok(converted);
      assert.equal(Math.round(converted.height), slotHeight);
      await alignTop(single);
      await screenshotElement(
        page,
        single,
        `artifact-gallery-second-message-${width}`,
      );

      const releaseInitial = await gateGalleryRequests(page);
      await page.goto(`${url}/?slow-gallery=${width}#message-gallery-one-a`);
      const slowOne = page.locator(".message-image-gallery").first();
      const slowTwo = page.locator(".message-image-gallery").nth(1);
      const slowNote = page.locator("#message-gallery-note");
      await slowOne.locator(".artifact-gallery-item").first().waitFor();
      await slowNote.waitFor();
      await slowTwo.waitFor();
      await alignTop(slowOne);
      assert.ok(
        (await slowOne
          .locator('.artifact-gallery-item[data-state="loading"]')
          .count()) > 0,
        "gallery placeholders must exist before image decoding",
      );
      const initialOffsets = await galleryOffsets(slowOne, slowNote, slowTwo);
      const initialHeights = await slowOne
        .locator(".artifact-gallery-item")
        .evaluateAll((nodes) =>
          nodes.map((node) => node.getBoundingClientRect().height),
        );
      assert.deepEqual(
        initialHeights.map((value) => Math.round(value)),
        Array(3).fill(slotHeight),
      );
      await screenshot(page, `artifact-gallery-slow-${width}`);
      await releaseInitial();
      await slowTwo.scrollIntoViewIfNeeded();
      await waitForGalleryLoaded(slowOne, 1);
      await waitForGalleryLoaded(slowTwo, 1);
      const loadedOffsets = await galleryOffsets(slowOne, slowNote, slowTwo);
      assert.ok(Math.abs(initialOffsets.note - loadedOffsets.note) <= 1);
      assert.ok(Math.abs(initialOffsets.next - loadedOffsets.next) <= 1);

      const releaseRefresh = await gateGalleryRequests(page);
      await page.reload();
      const refreshedOne = page.locator(".message-image-gallery").first();
      const refreshedTwo = page.locator(".message-image-gallery").nth(1);
      const refreshedNote = page.locator("#message-gallery-note");
      await refreshedOne.locator(".artifact-gallery-item").first().waitFor();
      await refreshedNote.waitFor();
      await refreshedTwo.waitFor();
      await alignTop(refreshedOne);
      const refreshBefore = await galleryOffsets(
        refreshedOne,
        refreshedNote,
        refreshedTwo,
      );
      await releaseRefresh();
      await refreshedTwo.scrollIntoViewIfNeeded();
      await waitForGalleryLoaded(refreshedOne, 1);
      await waitForGalleryLoaded(refreshedTwo, 1);
      const refreshAfter = await galleryOffsets(
        refreshedOne,
        refreshedNote,
        refreshedTwo,
      );
      assert.ok(Math.abs(refreshBefore.note - refreshAfter.note) <= 1);
      assert.ok(Math.abs(refreshBefore.next - refreshAfter.next) <= 1);

      await page.goto(`${url}/#message-corrupt-message`);
      const corruptMessage = page.locator("#message-corrupt-message");
      await corruptMessage.scrollIntoViewIfNeeded();
      await corruptMessage
        .getByText("图片无法解码，可下载原图", { exact: true })
        .waitFor();
      const corruptDownload = await save(
        page,
        corruptMessage,
        `下载原图 ${corruptName}`,
        corruptName,
      );
      assert.deepEqual(await readFile(await corruptDownload.path()), corrupt);

      artifactRequests.length = 0;
      await page.goto(`${url}/issues/design-issue`);
      const issueReport = page.locator(".delivery-report").first();
      await issueReport.waitFor();
      await issueReport.scrollIntoViewIfNeeded();
      await issueReport
        .locator(".report-image-gallery")
        .scrollIntoViewIfNeeded();
      await waitForGalleryLoaded(
        issueReport.locator(".report-image-gallery"),
        1,
      );
      assert.equal(
        await issueReport
          .locator(".report-image-gallery .artifact-gallery-item")
          .count(),
        4,
      );
      assert.equal(
        await issueReport.locator(".markdown .artifact-image-inline").count(),
        4,
      );
      await issueReport
        .locator(".report-image-gallery .artifact-gallery-item")
        .first()
        .getByRole("button", { name: /查看第 1 张图片/ })
        .click();
      await dialog.waitFor();
      await waitForImage(dialog.locator(".artifact-image-dialog-stage img"));
      assert.match(
        (await dialog.getAttribute("aria-label")) ?? "",
        /第 1 张，共 4 张/,
      );
      await dialog.getByRole("button", { name: "关闭图片预览" }).click();
      await page.waitForFunction(
        () => !document.querySelector("dialog.artifact-image-dialog[open]"),
      );

      await page.goto(`${url}/discussions?chat=discussion-image`);
      const discussion = page.locator("#message-discussion-artifact");
      await discussion.getByText("讨论里的设计稿", { exact: false }).waitFor();
      await discussion.scrollIntoViewIfNeeded();
      const discussionImage = discussion
        .locator(".markdown .artifact-image-inline img")
        .first();
      await waitForImage(discussionImage);
      const discussionBox = await imageBox(discussionImage);
      assert.ok(
        discussionBox.height <= singleHeight + 0.5,
        `discussion inline image height ${discussionBox.height} exceeds ${singleHeight}`,
      );
      assert.ok(discussionBox.width <= discussionBox.naturalWidth + 0.5);

      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth),
        width,
      );
      assert.deepEqual(remote, []);
      assert.deepEqual(errors, []);
      if (!mobile) await verifyAvailabilityCopy(page, errors);
      console.log(
        `PASS gallery preview at ${width}×${height}: slots ${slotWidth}×${slotHeight}, single cap ${singleHeight}, indexed viewer, transition and stable refresh`,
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
