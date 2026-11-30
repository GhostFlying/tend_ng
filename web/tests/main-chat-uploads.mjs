import assert from "node:assert/strict";
import { readFile, mkdir } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const url = process.env.TEND_URL;
const token = process.env.TEND_TOKEN;
assert(url && token);
const images = process.env.TEND_SCREENSHOTS;
const example = fileURLToPath(
  new URL(
    "../../docs/plans/designs/artifact-image-preview/chat-png-preview-design.png",
    import.meta.url,
  ),
);
const image = await readFile(example);
const notes = Buffer.from("验收标准：桌面和手机都能打开原始图片。\n");
const prompt = "请看看这份设计稿和验收说明。";
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
try {
  for (const width of [1440, 390]) {
    const context = await browser.newContext({
      viewport: { width, height: width === 390 ? 844 : 900 },
      isMobile: width === 390,
      hasTouch: width === 390,
      acceptDownloads: true,
      colorScheme: "light",
    });
    const page = await context.newPage();
    const errors = [];
    collectPageErrors(page, errors);
    await page.goto(url);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    const editor = page.getByLabel("发消息给 Tend");
    await editor.waitFor();
    if (width === 1440) {
      await page.getByLabel("选择附件").setInputFiles([
        { name: "主会话设计稿.png", mimeType: "image/png", buffer: image },
        { name: "验收说明.txt", mimeType: "text/plain", buffer: notes },
      ]);
      await editor.fill(prompt);
      assert.equal(
        await page
          .getByRole("list", { name: "待发送附件" })
          .getByRole("listitem")
          .count(),
        2,
      );
      // Exactly one submit for multiple files and their caption.
      await page.getByRole("button", { name: "发送", exact: true }).click();
    }
    const message = page
      .locator(".messages > li")
      .filter({ hasText: prompt })
      .first();
    const preview = message.getByRole("button", {
      name: "放大查看 主会话设计稿.png",
    });
    await preview.locator("img").evaluate(async (img) => {
      await img.decode();
      if (!img.naturalWidth) throw Error("empty image");
    });
    const download = page.waitForEvent("download");
    await message.getByRole("button", { name: "下载 验收说明.txt" }).click();
    const artifact = await download;
    assert.equal(artifact.suggestedFilename(), "验收说明.txt");
    assert.deepEqual(await readFile(await artifact.path()), notes);
    await page.getByText("收到设计稿和验收说明。", { exact: true }).waitFor();
    await message.getByRole("button", { name: "回复", exact: true }).click();
    await page.getByText(`回复：${prompt}`).waitFor();
    await page.getByRole("button", { name: "取消引用" }).click();
    if (images) {
      await mkdir(images, { recursive: true });
      await page.screenshot({
        path: join(images, `main-chat-files-${width}.png`),
      });
    }
    assert.deepEqual(errors, []);
    await context.close();
  }
} finally {
  await browser.close();
}
