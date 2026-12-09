import assert from "node:assert/strict";
import { mkdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_ISSUE_NUMBER: number,
  TEND_ISSUE_ID: issue,
  TEND_OFFICE_FIXTURE: office,
  TEND_SCREENSHOTS: screenshots,
} = process.env;
assert(url && token && number && issue && office);
const width = Number(process.argv[2]);
const mobile = width === 390;
const png = await readFile(
  new URL(
    "../../docs/plans/designs/artifact-image-preview/chat-png-preview-design.png",
    import.meta.url,
  ),
);
const selected = { name: "页面截图.png", mimeType: "image/png", buffer: png };
const removed = {
  name: "删除本项.txt",
  mimeType: "text/plain",
  buffer: Buffer.from("remove"),
};
const pasted = { ...selected, name: "剪贴板截图.png" };
const dragged = {
  name: "验收 说明.docx",
  mimeType:
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  buffer: await readFile(office),
};
const message =
  '请核对截图和验收说明。\n\n<b id="raw-html-fixture">原始标签不会渲染</b>';
const uploads = [];
const probes = [];
const sends = [];
const errors = [];
let committed;
const browser = await chromium.launch({ args: ["--no-proxy-server"] });

async function decoded(locator) {
  await locator.evaluate(async (image) => {
    await image.decode();
    if (!image.naturalWidth) throw Error("empty image");
  });
}

async function dispatch(editor, event, file) {
  await editor.evaluate(
    (node, { type, name, mime, bytes }) => {
      const data = new globalThis.DataTransfer();
      data.items.add(new File([new Uint8Array(bytes)], name, { type: mime }));
      node.dispatchEvent(
        type === "paste"
          ? new globalThis.ClipboardEvent("paste", {
              clipboardData: data,
              bubbles: true,
              cancelable: true,
            })
          : new globalThis.DragEvent("drop", {
              dataTransfer: data,
              bubbles: true,
              cancelable: true,
            }),
      );
    },
    {
      type: event,
      name: file.name,
      mime: file.mimeType,
      bytes: Array.from(file.buffer),
    },
  );
}

try {
  const page = await browser.newPage({
    viewport: { width, height: mobile ? 844 : 900 },
    isMobile: mobile,
    hasTouch: mobile,
    acceptDownloads: true,
    colorScheme: "light",
  });
  collectPageErrors(page, errors);
  await page.route(`**/api/v1/issues/${issue}/uploads/**`, async (route) => {
    if (route.request().method() === "GET") {
      probes.push(route.request().url());
      return route.continue();
    }
    uploads.push(route.request().url());
    if (uploads.length !== 1) return route.continue();
    // Save the bytes on the Server, then lose the reply before the browser reads it.
    const response = await route.fetch();
    assert.equal(response.status(), 200);
    return route.abort("failed");
  });
  await page.route(`**/api/v1/issues/${issue}/messages`, async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    sends.push(route.request().postDataJSON());
    if (sends.length !== 1) return route.continue();
    // Commit the message, then lose the acknowledgement independently.
    const response = await route.fetch();
    assert.equal(response.status(), 200);
    committed = await response.json();
    return route.abort("failed");
  });
  await page.goto(`${url}/issues/${number}`);
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const attach = page.getByRole("button", { name: "添加图片或文件" });
  const input = page.getByLabel("发消息给负责人");
  const drafts = page.getByRole("list", { name: "待发送附件" });
  const send = page.getByRole("button", { name: "发送", exact: true });
  await attach.waitFor();
  const [picker] = await Promise.all([
    page.waitForEvent("filechooser"),
    attach.click(),
  ]);
  assert(picker.isMultiple());
  await picker.setFiles([selected, removed]);
  await drafts.getByRole("button", { name: `移除 ${removed.name}` }).click();
  await dispatch(input, "paste", pasted);
  await dispatch(input, "drop", dragged);
  assert.deepEqual(await drafts.locator("li > span").allTextContents(), [
    selected.name,
    pasted.name,
    dragged.name,
  ]);
  await decoded(drafts.locator("img").first());
  await decoded(drafts.locator("img").last());
  assert.equal(await drafts.locator("small").count(), 3);
  await input.fill("请核对截图和验收说明。");
  await input.blur();
  if (screenshots) {
    await mkdir(screenshots, { recursive: true });
    await page.screenshot({
      path: join(screenshots, `issue-attachment-draft-${width}.png`),
    });
  }

  await input.fill(message);
  await send.click();
  await page.getByText("附件尚未发送", { exact: false }).waitFor();
  assert.equal(uploads.length, 1);
  assert.equal(sends.length, 0);
  await send.click();
  await page.getByText("暂未确认送达，可重试。", { exact: false }).waitFor();
  assert.equal(probes.length, 1);
  assert.equal(probes[0], uploads[0]);
  assert.equal(uploads.length, 3); // the known original was queried, not uploaded again
  assert.equal(new Set(sends[0].attachment_ids).size, 3);
  assert.equal(sends[0].text, message);
  assert(committed);

  await page.reload();
  await drafts.waitFor();
  assert.equal(await input.inputValue(), message);
  await decoded(drafts.locator("img").first());
  const [retry] = await Promise.all([
    page.waitForResponse(
      (response) =>
        response.request().method() === "POST" &&
        new URL(response.url()).pathname === `/api/v1/issues/${issue}/messages`,
    ),
    send.click(),
  ]);
  assert.deepEqual(await retry.json(), committed);
  assert.deepEqual(sends[1], sends[0]);
  assert.equal(uploads.length, 3);
  await drafts.waitFor({ state: "hidden" });
  const row = page.locator(`#message-${committed.message_id}`);
  const document = row.getByRole("button", { name: `下载 ${dragged.name}` });
  await document.waitFor();
  assert.equal(await page.locator("#raw-html-fixture").count(), 0);
  assert.equal(await row.count(), 1);
  const [download] = await Promise.all([
    page.waitForEvent("download"),
    document.click(),
  ]);
  assert.equal(download.suggestedFilename(), dragged.name);
  assert.deepEqual(await readFile(await download.path()), dragged.buffer);
  if (screenshots) {
    await row.scrollIntoViewIfNeeded();
    await page.screenshot({
      path: join(screenshots, `issue-attachment-sent-${width}.png`),
    });
  }
  const preview = row.getByRole("button", {
    name: `查看第 1 张图片 ${selected.name}`,
  });
  await preview.click();
  const viewer = page.getByRole("dialog");
  await viewer.waitFor();
  await decoded(viewer.locator("img"));
  await page.keyboard.press("Escape");
  await viewer.waitFor({ state: "hidden" });
  assert.deepEqual(
    errors,
    Array(2).fill("Failed to load resource: net::ERR_FAILED"),
  );
  console.log(
    `PASS ${width}px Issue picker/paste/drop, removal, thumbnails, receipt-only retries, safe Markdown, download and gallery`,
  );
} finally {
  await browser.close();
}
