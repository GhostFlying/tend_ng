import assert from "node:assert/strict";
import { copyFile, cp, mkdir, readFile, rename } from "node:fs/promises";
import { join } from "node:path";
import { URL } from "node:url";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_LIVE_DIST: live,
  TEND_NEXT_DIST: next,
  TEND_SCREENSHOTS: screenshots,
} = process.env;
assert(url && token && live && next);
const width = Number(process.argv[2]);
const mobile = width === 390;
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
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
const editor = page.getByRole("textbox", { name: "发消息给 Tend" });
const attach = page.getByRole("button", {
  name: "添加图片或文件",
  exact: true,
});
const update = page.getByRole("button", { name: "保留草稿并刷新" });
const files = page.getByRole("list", { name: "待发送附件" });
const reply = page.locator(".composer-reply");
const revision = () =>
  page
    .locator('meta[name="tend-web-build"]')
    .getAttribute("content", { timeout: 500 });
const offer = page.getByText("发现 Web 新版本", { exact: true });
const prompt = "请看看这份设计稿和验收说明。";
const textFile = {
  name: "刷新后保留的说明.txt",
  mimeType: "text/plain",
  buffer: Buffer.from("只有明确发送才会上传。\n"),
};
const image = {
  name: "刷新后保留的图片.png",
  mimeType: "image/png",
  buffer: await readFile(
    new URL(
      "../../docs/plans/designs/artifact-image-preview/chat-png-preview-design.png",
      import.meta.url,
    ),
  ),
};

const rootCheck = (response) =>
  response.url() === `${url}/` && !response.request().isNavigationRequest();
async function login() {
  await page.goto(url);
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  await page.locator("#message-fixture-60").waitFor();
}
async function publish() {
  await cp(join(next, "assets"), join(live, "assets"), { recursive: true });
  await copyFile(join(next, "index.html"), join(live, "index.next"));
  await rename(join(live, "index.next"), join(live, "index.html"));
}
async function nav(href) {
  await page.locator(`nav a[href="${href}"]:visible`).first().click();
  await page.waitForURL(`${url}${href}`);
}
async function visibility(hidden) {
  await page.evaluate((hidden) => {
    Object.defineProperty(document, "hidden", {
      configurable: true,
      value: hidden,
    });
    document.dispatchEvent(new Event("visibilitychange"));
  }, hidden);
}

async function legacy() {
  assert.equal(await attach.count(), 0);
  await nav("/issues");
  await page.getByRole("heading", { name: "Issue 看板" }).waitFor();
  await publish();
  await nav("/");
  await editor.waitFor();
  assert.equal(await attach.count(), 0);
  assert.equal(await offer.count(), 0);
  await page.reload();
  await attach.waitFor();
  assert.match(await revision(), /^[a-f0-9]{64}$/);
  console.log(
    "PASS legacy build: same-tab SPA navigation did not load the new code or show an update, document reload did",
  );
}

async function stage() {
  await page
    .locator("#message-fixture-60")
    .getByRole("button", { name: "回复", exact: true })
    .click();
  await editor.fill(prompt);
  const [picker] = await Promise.all([
    page.waitForEvent("filechooser"),
    mobile ? attach.tap() : attach.click(),
  ]);
  await picker.setFiles([image, textFile]);
  await files.getByText(textFile.name, { exact: true }).waitFor();
  await editor.focus();
  return reply.innerText();
}

async function updateAware(current) {
  const mutations = [];
  page.on("request", (request) => {
    if (
      /^\/api\/v1\/chats\/main\/(messages|uploads)\b/.test(
        new URL(request.url()).pathname,
      ) &&
      ["POST", "PUT"].includes(request.method())
    )
      mutations.push(request);
  });
  const quoted = await stage();
  // Establish a full read of the initial revision before switching the Server.
  await visibility(true);
  await Promise.all([page.waitForResponse(rootCheck), visibility(false)]);
  assert.equal(await offer.count(), 0);
  await publish();
  if (mobile) {
    await visibility(true);
    assert.equal(await offer.count(), 0);
    await Promise.all([page.waitForResponse(rootCheck), visibility(false)]);
  } else {
    // Exercise the visible-tab polling cadence without waiting a real minute.
    await Promise.all([
      page.waitForResponse(rootCheck),
      page.clock.fastForward(60_000),
    ]);
  }
  await offer.waitFor();
  assert.equal(
    await editor.evaluate((node) => node === document.activeElement),
    true,
  );
  assert.equal(await revision(), current);
  assert.equal(await editor.inputValue(), prompt);
  await files.getByText(image.name, { exact: true }).waitFor();
  assert.equal(mutations.length, 0);
  if (screenshots) {
    await mkdir(screenshots, { recursive: true });
    await page.screenshot({
      path: join(screenshots, `main-chat-version-update-${width}.png`),
    });
  }

  if (!mobile) {
    const original = await page.evaluateHandle(() =>
      Object.getOwnPropertyDescriptor(globalThis, "indexedDB"),
    );
    await page.evaluate(() => {
      Object.defineProperty(globalThis, "indexedDB", {
        configurable: true,
        get() {
          throw new Error("Fixture disables browser storage");
        },
      });
    });
    await update.click();
    await page
      .getByRole("alert")
      .filter({ hasText: "没有刷新。暂时无法保存草稿" })
      .waitFor();
    assert.equal(await revision(), current);
    assert.equal(await editor.inputValue(), prompt);
    assert.equal(await reply.innerText(), quoted);
    await files.getByText(image.name, { exact: true }).waitFor();
    assert.equal(mutations.length, 0);
    await page.evaluate((descriptor) => {
      if (descriptor)
        Object.defineProperty(globalThis, "indexedDB", descriptor);
      else Reflect.deleteProperty(globalThis, "indexedDB");
    }, original);
    await original.dispose();
  } else {
    await page.getByRole("button", { name: "稍后", exact: true }).tap();
    await offer.waitFor({ state: "hidden" });
    assert.equal(await revision(), current);
    assert.equal(await editor.inputValue(), prompt);
    await files.getByText(image.name, { exact: true }).waitFor();
    await nav("/issues");
    await nav("/");
    await offer.waitFor();
    assert.equal(await stage(), quoted);
  }
  const navigate = page.waitForNavigation({ waitUntil: "domcontentloaded" });
  await (mobile ? update.tap() : update.click());
  await navigate;
  await editor.waitFor();
  await files.getByText(image.name, { exact: true }).waitFor();
  await files.getByText(textFile.name, { exact: true }).waitFor();
  await reply.waitFor();
  assert.equal(await reply.innerText(), quoted);
  assert.equal(await editor.inputValue(), prompt);
  assert.notEqual(await revision(), current);
  assert.equal(await update.count(), 0);
  assert.equal(mutations.length, 0);
  assert.equal(
    await page.evaluate(() =>
      sessionStorage.getItem("tend.main-chat-refresh.v1"),
    ),
    null,
  );

  const sent = page.waitForResponse(
    (response) =>
      response.url() === `${url}/api/v1/chats/main/messages` &&
      response.request().method() === "POST",
  );
  await page.getByRole("button", { name: "发送", exact: true }).click();
  const response = await sent;
  assert(response.ok());
  assert.equal(response.request().postDataJSON().reply_to, "fixture-60");
  assert.equal(response.request().postDataJSON().text, prompt);
  assert.deepEqual(
    mutations.map((request) => request.method()),
    ["PUT", "PUT", "POST"],
  );
  await files.waitFor({ state: "hidden" });
  const preview = page.getByRole("button", {
    name: `放大查看 ${image.name}`,
    exact: true,
  });
  await preview.locator("img").evaluate((img) => img.decode());
  const downloaded = page.waitForEvent("download");
  await page.getByRole("button", { name: `下载 ${textFile.name}` }).click();
  const artifact = await downloaded;
  assert.deepEqual(await readFile(await artifact.path()), textFile.buffer);
  console.log(
    `PASS ${width}px update, explicit reload, reply/text/files restored without sending, then real send/download`,
  );
}

try {
  if (!mobile) await page.clock.install();
  await login();
  const current = (await page.locator('meta[name="tend-web-build"]').count())
    ? await revision()
    : null;
  if (current) await updateAware(current);
  else await legacy();
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
