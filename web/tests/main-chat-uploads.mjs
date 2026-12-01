import assert from "node:assert/strict";
import { copyFile, cp, mkdir, readFile, rename } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath, URL } from "node:url";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const url = process.env.TEND_URL;
const token = process.env.TEND_TOKEN;
const images = process.env.TEND_SCREENSHOTS;
const live = process.env.TEND_LIVE_DIST;
const candidate = process.env.TEND_CANDIDATE_DIST;
assert(url && token);
const messagesPath = "/api/v1/chats/main/messages";
const attachLabel = "添加图片或文件";
const image = await readFile(
  fileURLToPath(
    new URL(
      "../../docs/plans/designs/artifact-image-preview/chat-png-preview-design.png",
      import.meta.url,
    ),
  ),
);
const secondImage = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAEAAAAAoCAIAAADBrGu+AAAAWUlEQVR4nO3PUQkAIBTAwJfQIua2hyH8OITBAtxm7fN1wwUNaEEDWtCAFjSgBQ1oQQNa0IAWNKAFDWhBA1rQgBY0oAUNaEEDWtCAFjSgBQ1oQQNa0IAWPHYB8jks8UZCDrIAAAAASUVORK5CYII=",
  "base64",
);
const notes = Buffer.from("验收标准：桌面和手机都能打开原始图片。\n");
const prompt = "请看看这份设计稿和验收说明。";
const browser = await chromium.launch({ args: ["--no-proxy-server"] });

function isMessage(response, method) {
  return (
    new URL(response.url()).pathname === messagesPath &&
    response.request().method() === method
  );
}

async function decoded(locator) {
  await locator.evaluate(async (img) => {
    await img.decode();
    if (!img.naturalWidth) throw Error("empty image");
  });
}

async function download(page, button, file) {
  const [result] = await Promise.all([
    page.waitForEvent("download"),
    button.click(),
  ]);
  assert.equal(result.suggestedFilename(), file.name);
  assert.deepEqual(await readFile(await result.path()), file.buffer);
}

async function openChat(width) {
  const mobile = width === 390;
  const context = await browser.newContext({
    viewport: { width, height: mobile ? 844 : 900 },
    isMobile: mobile,
    hasTouch: mobile,
    acceptDownloads: true,
    colorScheme: "light",
  });
  const page = await context.newPage();
  const errors = [];
  collectPageErrors(page, errors);
  await page.goto(url);
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  await page.locator("#message-fixture-60").waitFor();
  assert.equal(await page.title(), "Tend");
  assert.equal(page.url(), `${url}/`);
  const editor = page.getByRole("textbox", { name: "发消息给 Tend" });
  const attach = page.getByRole("button", { name: attachLabel, exact: true });
  const send = page.getByRole("button", { name: "发送", exact: true });
  return { context, page, editor, attach, send, errors, mobile, width };
}

async function checkUpgrade({ context, page, attach, editor, width }) {
  const oldDraft = "留在已打开页面的草稿";
  await attach.waitFor();
  // An accessibility query can find the old icon, but its label is not rendered.
  assert.equal((await attach.innerText()).trim(), "");
  assert.equal(await attach.getAttribute("title"), attachLabel);
  if (images)
    await page.screenshot({
      path: join(images, `previous-main-chat-${width}.png`),
    });
  await editor.fill(oldDraft);
  await page.evaluate(() =>
    document.documentElement.setAttribute("data-test-open-document", "old"),
  );

  // Keep serving both sets of immutable assets and publish the new HTML last.
  await cp(join(candidate, "assets"), join(live, "assets"), {
    recursive: true,
  });
  const nextHtml = join(live, "index.next");
  await copyFile(join(candidate, "index.html"), nextHtml);
  await rename(nextHtml, join(live, "index.html"));

  await page.bringToFront();
  await page.waitForResponse((response) => isMessage(response, "GET"));
  assert.equal(
    await page.locator("html").getAttribute("data-test-open-document"),
    "old",
  );
  assert.equal((await attach.innerText()).trim(), "");
  assert.equal(await editor.inputValue(), oldDraft);

  const newTab = await context.newPage();
  await newTab.goto(url);
  const freshAttach = newTab.getByRole("button", {
    name: attachLabel,
    exact: true,
  });
  await freshAttach.waitFor();
  assert.equal((await freshAttach.innerText()).trim(), attachLabel);
  await newTab.close();

  const response = await page.reload();
  assert.equal(response.headers()["cache-control"], "no-store");
  await attach.waitFor();
  assert.equal((await attach.innerText()).trim(), attachLabel);
  assert.equal(
    await page.locator("html").getAttribute("data-test-open-document"),
    null,
  );
  console.log(
    `PASS ${width}px same-URL update: open document keeps old composer and draft; fresh tab and reload show visible label`,
  );
}

async function choose({ page, attach, mobile }, files, keyboard = false) {
  const [picker] = await Promise.all([
    page.waitForEvent("filechooser"),
    mobile ? attach.tap() : keyboard ? attach.press("Enter") : attach.click(),
  ]);
  assert.equal(picker.isMultiple(), true);
  await picker.setFiles(files);
}

async function submit({ page, send, mobile }, text, files) {
  const uploads = [];
  const onResponse = (response) => {
    const request = response.request();
    const target = new URL(response.url());
    if (
      request.method() === "PUT" &&
      target.pathname.startsWith("/api/v1/chats/main/uploads/")
    ) {
      uploads.push({ response, name: target.searchParams.get("name") });
    }
  };
  page.on("response", onResponse);
  try {
    const [receipt] = await Promise.all([
      page.waitForResponse((response) => isMessage(response, "POST")),
      mobile ? send.tap() : send.click(),
    ]);
    assert(receipt.ok(), `send failed: ${receipt.status()}`);
    const payload = receipt.request().postDataJSON();
    assert.equal(payload.text, text);
    assert.deepEqual(
      uploads.map(({ name }) => name),
      files.map(({ name }) => name),
    );
    const ids = [];
    for (const { response } of uploads) {
      assert(response.ok());
      const artifact = await response.json();
      ids.push(artifact.id);
    }
    assert.deepEqual(payload.attachment_ids, ids);
    const drafts = page.getByRole("list", { name: "待发送附件" });
    await drafts.waitFor({ state: "hidden" });
  } finally {
    page.off("response", onResponse);
  }
}

async function checkMobileComposer({ page, editor, attach, send }) {
  const collapsed = page.getByRole("button", { name: "发消息…", exact: true });
  const timeline = page.locator(".timeline");
  await editor.fill("手机草稿");
  await timeline.evaluate((view) => {
    view.focus({ preventScroll: true });
    view.scrollTop = (view.scrollHeight - view.clientHeight) * 0.65;
  });
  await page.keyboard.press("PageDown");
  await collapsed.waitFor();
  assert.equal(await attach.isVisible(), false);
  await collapsed.tap();
  await attach.waitFor();
  assert.equal(await editor.inputValue(), "手机草稿");
  await editor.fill("");
  await editor.blur();
  await page.setViewportSize({ width: 320, height: 720 });
  const [button, arrow] = await Promise.all([
    attach.boundingBox(),
    send.boundingBox(),
  ]);
  assert(button && arrow && button.height >= 44);
  assert(button.x >= 0 && button.x + button.width < arrow.x);
  assert(arrow.x + arrow.width <= 320);
  await page.setViewportSize({ width: 390, height: 844 });
}

async function checkAttachments(layout) {
  const { context, page, editor, attach, send, errors, mobile, width } = layout;
  const a = {
    name: `页面示例-${width}.png`,
    mimeType: "image/png",
    buffer: image,
  };
  const b = { ...a, name: `补充示例-${width}.png`, buffer: secondImage };
  const plain = {
    name: `验收说明-${width}.txt`,
    mimeType: "text/plain",
    buffer: notes,
  };
  const staged = page.getByRole("list", { name: "待发送附件" });
  await attach.waitFor();
  assert.equal((await attach.innerText()).trim(), attachLabel);
  if (images)
    await page.screenshot({
      path: join(images, `main-chat-attachment-${width}.png`),
    });
  if (mobile) await checkMobileComposer(layout);
  assert.equal(await send.isEnabled(), false);
  await choose(layout, [a, b, plain], true);
  await staged.getByText(plain.name, { exact: true }).waitFor();
  assert.equal(await staged.getByRole("listitem").count(), 3);
  assert.equal(await editor.inputValue(), "");
  assert.equal(await send.isEnabled(), true);
  await submit(layout, "", [a, b, plain]);

  await page
    .getByText("Read the attached originals.", { exact: true })
    .first()
    .waitFor();
  const open = page.getByRole("button", { name: `查看第 1 张图片 ${a.name}` });
  await decoded(open.locator("img"));
  await (mobile ? open.tap() : open.click());
  const dialog = page.getByRole("dialog");
  await decoded(dialog.getByRole("img", { name: a.name }));
  await dialog.getByRole("button", { name: "下一张图片" }).click();
  await decoded(dialog.getByRole("img", { name: b.name }));
  await download(
    page,
    dialog.getByRole("button", { name: `下载原图 ${b.name}` }),
    b,
  );
  await dialog.getByRole("button", { name: "关闭图片预览" }).click();
  await dialog.waitFor({ state: "hidden" });
  await download(
    page,
    page.getByRole("button", { name: `下载 ${plain.name}` }),
    plain,
  );

  // Use Chromium's system clipboard and keyboard paste, not setInputFiles.
  await context.grantPermissions(["clipboard-read", "clipboard-write"], {
    origin: url,
  });
  await page.bringToFront();
  await editor.fill(prompt);
  await page.evaluate(async (base64) => {
    const bytes = Uint8Array.from(atob(base64), (byte) => byte.charCodeAt(0));
    const blob = new Blob([bytes], { type: "image/png" });
    await navigator.clipboard.write([
      new globalThis.ClipboardItem({ [blob.type]: blob }),
    ]);
  }, image.toString("base64"));
  await editor.press("Control+v");
  const pasted = staged.getByRole("listitem").locator("span");
  await pasted.waitFor();
  const pastedName = await pasted.innerText();
  assert.match(pastedName, /\.png$/i);
  assert.equal(await editor.inputValue(), prompt);
  const mixed = { ...plain, name: `图文说明-${width}.txt` };
  await choose(layout, [mixed]);
  await staged.getByText(mixed.name, { exact: true }).waitFor();
  assert.equal(await staged.getByRole("listitem").count(), 2);
  await submit(layout, prompt, [{ name: pastedName }, mixed]);

  const message = page.locator(".messages > li").filter({
    has: page.getByRole("button", { name: `下载 ${mixed.name}` }),
  });
  await message.getByText(prompt, { exact: true }).waitFor();
  await decoded(
    message
      .getByRole("button", { name: `放大查看 ${pastedName}` })
      .locator("img"),
  );
  await download(
    page,
    message.getByRole("button", { name: `下载 ${mixed.name}` }),
    mixed,
  );
  await page
    .getByText("收到设计稿和验收说明。", { exact: true })
    .first()
    .waitFor();
  await message.getByRole("button", { name: "回复", exact: true }).click();
  await page.getByText(`回复：${prompt}`).waitFor();
  await page.getByRole("button", { name: "取消引用" }).click();
  assert.deepEqual(errors, []);
  console.log(
    `PASS ${width}px visible picker, multi-select, files-only, clipboard, mixed send, preview, downloads, reply`,
  );
}

try {
  if (images) await mkdir(images, { recursive: true });
  const width = Number(process.argv[2]);
  assert([1440, 390].includes(width));
  const layout = await openChat(width);
  if (live && candidate) await checkUpgrade(layout);
  await checkAttachments(layout);
} finally {
  await browser.close();
}
