import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";

const [origin, token, fixture, screenshots] = process.argv.slice(2);
const browser = await chromium.launch();
await mkdir(screenshots, { recursive: true });

const prompt = "先聊聊队列重试设计\n请看示例仓库，先讨论，不改代码。";
const live = "正在读取示例仓库，核对队列的重试语义。";
const next = "已核对源码，正在整理两种重试策略的取舍。";
const first = "我查看了示例仓库。建议先保留现有退出条件，再单独决定重试预算。";
const followup = "这对失败重试有什么影响？先不改代码。";
const second = "代价是暂时保留现有失败语义。可先确认边界，再把预算独立实现。";
const reviewContext =
  "保留当前退出条件可兼容旧任务。调整退出行为需要后续验证。";

try {
  for (const [size, viewport] of [
    ["desktop", { width: 1440, height: 1000 }],
    ["mobile", { width: 390, height: 844 }],
  ]) {
    const page = await browser.newPage({ viewport, colorScheme: "light" });
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.setDefaultTimeout(18000);
    const capture = (name) =>
      page.screenshot({ path: join(screenshots, `${size}-${name}.png`) });
    await page.goto(origin + "/issues");
    assert.equal(await page.title(), "Tend");
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    const board = page.locator(".header");
    const entry = board.getByRole("button", { name: "新建 Issue" });
    await entry.waitFor();
    if (size === "mobile") {
      await page
        .getByRole("group", { name: "选择 Issue 阶段" })
        .getByRole("button", { name: /已完成/ })
        .click();
    }
    await page
      .getByText("先聊聊队列重试设计", { exact: false })
      .first()
      .waitFor();
    await capture("board-entry");
    const nav = page.getByRole("navigation", {
      name: size === "mobile" ? "手机导航" : "主导航",
    });
    await nav.getByRole("button", { name: "新建 Issue" }).click();
    const composer = page.getByRole("dialog", { name: "新建 Issue" });
    const input = composer.getByLabel("第一条消息");
    await input.fill(prompt);
    await page.keyboard.press("Escape");
    await composer.waitFor({ state: "hidden" });
    await entry.click();
    assert.equal(await input.inputValue(), prompt);
    await capture("composer");
    await composer.getByRole("button", { name: "开始对话" }).click();
    await page.waitForURL(/\/issues\/\d+$/);
    const number = new URL(page.url()).pathname.split("/").at(-1);
    const overview = await page.request.get(
      origin + `/api/v1/issues/${number}/overview`,
    );
    assert.equal(overview.status(), 200);
    const issue = (await overview.json()).id;
    const progress = page.locator(".run-live-commentary");
    await progress.getByText(live, { exact: true }).waitFor();
    const properties = page.locator(".issue-properties");
    await properties.getByText("investigator", { exact: true }).waitFor();
    await properties.getByText("进行中", { exact: true }).waitFor();
    const lineHeight = (await progress.boundingBox()).height;
    const editor = page.getByRole("textbox", { name: "发消息给负责人" });
    await editor.fill(followup);
    await writeFile(join(fixture, issue, "advance"), "");
    await progress.getByText(next, { exact: true }).waitFor();
    assert.equal((await progress.boundingBox()).height, lineHeight);
    assert.equal(await editor.inputValue(), followup);
    assert.equal(
      await editor.evaluate((el) => document.activeElement === el),
      true,
    );
    await progress.scrollIntoViewIfNeeded();
    await capture("live-commentary");
    await writeFile(join(fixture, issue, "finish"), "");
    await page.getByText(first, { exact: true }).first().waitFor();
    await page.getByRole("button", { name: "发送", exact: true }).click();
    const final = page.getByText(second, { exact: true }).first();
    await final.waitFor();
    await progress.waitFor({ state: "hidden" });
    const history = page.locator(".run-commentary-history");
    await history.locator("summary").waitFor();
    assert.equal(await history.evaluate((el) => el.open), false);
    await final.scrollIntoViewIfNeeded();
    await capture("settled-conversation");
    await history.locator("summary").scrollIntoViewIfNeeded();
    await capture("settled-commentary");
    await history.locator("summary").click();
    assert.equal(
      await history.getByText(live, { exact: true }).isVisible(),
      true,
    );
    assert.equal(
      await history.getByText(next, { exact: true }).isVisible(),
      true,
    );

    const created = await page.request.post(origin + "/api/v1/issues", {
      headers: { Origin: origin, "X-Tend-Web": "1" },
      data: {
        operation_id: `browser-attention-${size}`,
        prompt: "交付一份正式调查和一个可批准的候选。",
      },
    });
    assert.equal(created.status(), 200);
    const attentionIssue = (await created.json()).short_number;
    await page.goto(origin + `/issues/${attentionIssue}`);
    const choices = page.getByRole("list", { name: "可选方案" });
    await choices.getByText("接受当前结论", { exact: true }).waitFor();
    await choices.getByText("继续核对退出行为", { exact: true }).waitFor();
    assert.equal(
      await page.getByText(reviewContext, { exact: true }).isVisible(),
      true,
    );
    await page
      .getByText("回答此问题", { exact: true })
      .scrollIntoViewIfNeeded();
    await capture("issue-attention");
    await page.getByText("回答此问题", { exact: true }).click();
    await page.getByRole("textbox", { name: "你的答复" }).fill("接受当前结论");
    await page.getByRole("button", { name: "提交答复", exact: true }).click();
    await page
      .locator(".attention-recorded")
      .getByText("接受当前结论", { exact: true })
      .waitFor();
    assert.deepEqual(errors, []);
    await page.close();
  }
} finally {
  await browser.close();
}
