import assert from "node:assert/strict";
import { join } from "node:path";
import { chromium } from "playwright";
import { isAnonymousSessionProbe } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_ISSUE: number,
  TEND_ISSUE_ID: issueId,
  TEND_REVIEW: review,
  TEND_OTHER_REVIEW: other,
  TEND_SCREENSHOTS: screenshots,
} = process.env;
assert(url && token && number && issueId && review && other && screenshots);
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
const errors = [];
try {
  for (const width of [1280, 390]) {
    const compact = width === 390;
    const page = await browser.newPage({
      ignoreHTTPSErrors: true,
      viewport: { width, height: compact ? 844 : 800 },
    });
    page.setDefaultTimeout(10000);
    let writes = 0;
    page.on("request", (request) => {
      if (
        request.method() === "POST" &&
        new URL(request.url()).pathname === `/api/v1/issues/${issueId}/close`
      )
        writes++;
    });
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("console", (message) => {
      if (message.type() === "error" && !isAnonymousSessionProbe(message))
        errors.push(message.text());
    });

    const link = `${url}/issues/${number}`;
    await page.goto(link);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    await page
      .getByRole("heading", { name: new RegExp(`^#${number} `) })
      .waitFor();
    assert.equal(page.url(), link);
    assert.match(await page.title(), /Tend/);
    const close = page.getByRole("button", { name: "结案", exact: true });
    const section = page.locator("main.timeline");
    const composer = page.getByRole("textbox", { name: "发消息给负责人" });
    const card = page.getByRole("complementary", { name: "工作属性" });
    const toolbar = page.getByRole("group", { name: "Issue 操作" });
    const controls = compact ? toolbar : card;
    await close.waitFor();
    const initial = await controls.boundingBox();
    const header = await page.locator(".header").boundingBox();

    await section.evaluate((el) => {
      el.scrollTop = el.scrollHeight;
    });
    assert(await section.evaluate((el) => el.scrollTop > 0));
    const [fixed, timeline, dock] = await Promise.all([
      controls.boundingBox(),
      section.boundingBox(),
      page.locator(".dock").boundingBox(),
    ]);
    assert.equal(fixed.x, initial.x);
    assert(fixed.y >= header.y + header.height - 1);
    assert(fixed.y <= initial.y);
    assert(fixed.y + fixed.height <= dock.y + 1);
    if (compact) {
      assert(fixed.y + fixed.height <= timeline.y + 1);
      await page.screenshot({
        path: join(screenshots, "issue-close-mobile-toolbar.png"),
      });
      await toolbar.getByRole("button", { name: "工作属性" }).click();
      const panel = page.getByRole("dialog", { name: "工作属性" });
      for (const name of ["阶段", "负责人", "仓库", "来源"]) {
        assert(await panel.getByText(name, { exact: true }).isVisible());
      }
      const bounds = await panel.boundingBox();
      assert(bounds.x >= 0 && bounds.x + bounds.width <= 390);
      await page.screenshot({
        path: join(screenshots, "issue-close-mobile-properties.png"),
      });
      await panel.getByRole("button", { name: "返回" }).click();
      assert(
        await toolbar
          .getByRole("button", { name: "工作属性" })
          .evaluate((button) => button === document.activeElement),
      );
    } else {
      const activity = await page.locator(".issue-discussion").boundingBox();
      assert(fixed.x > activity.x + activity.width);
      assert(fixed.y - timeline.y <= 32);
      await page.screenshot({
        path: join(screenshots, "issue-close-desktop-scrolled.png"),
      });
    }
    await composer.fill("未发送的草稿");
    await close.click();
    const confirm = page.getByRole("dialog", { name: `结案 #${number}？` });
    assert(await confirm.getByText(/本次操作不会启动 Agent/).isVisible());
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    if (compact) {
      await page.screenshot({
        path: join(screenshots, "issue-close-mobile-confirm.png"),
      });
    }
    await confirm.getByRole("button", { name: "返回" }).click();
    assert.equal(writes, 0);
    assert(await close.isEnabled());
    assert.equal(await composer.inputValue(), "未发送的草稿");
    const reviewRow = page.locator(
      `.issue-decisions #issue-attention-${review}`,
    );
    const otherRow = page.locator(`.issue-decisions #issue-attention-${other}`);
    await reviewRow.waitFor({ state: "attached" });

    if (compact) {
      await close.click();
      console.log("390px confirmation opened for submission");
      const accepted = page.waitForResponse(
        (response) =>
          response.request().method() === "POST" &&
          new URL(response.url()).pathname ===
            `/api/v1/issues/${issueId}/close`,
        { timeout: 10000 },
      );
      const [response] = await Promise.all([
        accepted,
        confirm.getByRole("button", { name: "确认结案" }).click(),
      ]);
      assert.equal(response.status(), 200);
      console.log("390px confirmation recorded by Server");
      await toolbar.getByText("已结案", { exact: true }).waitFor();
      console.log("390px toolbar refreshed");
      await page.getByText("你已将 Issue 结案", { exact: true }).waitFor();
      await reviewRow.waitFor({ state: "detached" });
      assert.equal(await otherRow.count(), 1);
      assert.equal(await composer.inputValue(), "未发送的草稿");
      assert.equal(writes, 1);
      assert.equal(await close.count(), 0);
      await section.evaluate((el) => {
        el.scrollTop = el.scrollHeight;
      });
      await page.screenshot({
        path: join(screenshots, "issue-close-mobile-closed.png"),
      });
    }
    console.log(`${width}px product layout and interactions verified`);
    await page.close();
  }
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
