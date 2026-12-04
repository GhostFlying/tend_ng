import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const [origin, token, fixture, screenshots] = process.argv.slice(2);
const browser = await chromium.launch();
await mkdir(screenshots, { recursive: true });

const prompt = "先聊聊队列重试设计\n请看示例仓库，先讨论，不改代码。";
const title = "队列重试策略讨论";
const live = "正在读取示例仓库，核对队列的重试语义。";
const next = "已核对源码，正在整理两种重试策略的取舍。";
const first = "我查看了示例仓库。建议先保留现有退出条件，再单独决定重试预算。";
const followup = "这对失败重试有什么影响？先不改代码。";
const second = "代价是暂时保留现有失败语义。可先确认边界，再把预算独立实现。";
const reviewContext =
  "保留当前退出条件可兼容旧任务。调整退出行为需要后续验证。";
const issueCollection = origin + "/api/v1/issues";
const isIssuePost = (request) =>
  request.method() === "POST" && request.url() === issueCollection;

async function assertFits(container, selector) {
  assert.equal(
    await container.evaluate((element, selector) => {
      const { left, right } = element.getBoundingClientRect();
      return [...element.querySelectorAll(selector)].every((child) => {
        const box = child.getBoundingClientRect();
        return box.width > 0 && box.left >= left && box.right <= right;
      });
    }, selector),
    true,
    `${selector} should fit within its container`,
  );
}

async function assertFocused(locator) {
  assert.equal(
    await locator.evaluate((el) => el.ownerDocument.activeElement === el),
    true,
  );
}

async function assertFieldFocus(focused, unfocused) {
  await assertFocused(focused);
  const indicator = (el) => {
    const { boxShadow, backgroundColor } = globalThis.getComputedStyle(el);
    return {
      visible: el.matches(":focus-visible"),
      boxShadow,
      backgroundColor,
    };
  };
  const active = await focused.evaluate(indicator);
  const inactive = await unfocused.evaluate(indicator);
  assert.equal(active.visible, true);
  assert.equal(inactive.visible, false);
  assert.match(active.boxShadow, /inset/);
  assert.equal(inactive.boxShadow, "none");
  assert.notEqual(active.backgroundColor, inactive.backgroundColor);
}

async function assertNoIssuePost(page, action, reason) {
  await Promise.all([
    assert.rejects(
      page.waitForRequest(isIssuePost, { timeout: 500 }),
      {
        name: "TimeoutError",
      },
      reason,
    ),
    action(),
  ]);
}

try {
  for (const [size, viewport] of [
    ["desktop", { width: 1440, height: 1000 }],
    ["mobile", { width: 390, height: 844 }],
  ]) {
    const page = await browser.newPage({ viewport, colorScheme: "light" });
    const errors = [];
    collectPageErrors(page, errors);
    const posts = [];
    page.on("request", (request) => {
      if (isIssuePost(request)) posts.push(request);
    });
    page.setDefaultTimeout(18000);
    const capture = (name) =>
      page.screenshot({ path: join(screenshots, `${size}-${name}.png`) });
    await page.goto(origin + "/issues");
    assert.equal(await page.title(), "Tend");
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    const board = page.locator(".header");
    const entry = board.getByRole("button", {
      name: "新建 Issue",
      exact: true,
    });
    const desktopNav = page.getByRole("navigation", { name: "主导航" });
    const phoneNav = page.getByRole("navigation", { name: "手机导航" });
    const row = desktopNav.locator(".board-nav-row");
    const create = row.locator(".board-nav-create");
    const composer = page.getByRole("dialog", { name: "新建 Issue" });
    const input = composer.getByLabel("第一条消息");
    const name = composer.getByLabel("标题（可选）");
    const submit = composer.getByRole("button", { name: "开始对话" });
    const shortcut = composer.getByText("⌘ / Ctrl + Enter 发送");

    async function escapeTo(opener) {
      await page.keyboard.press("Escape");
      await composer.waitFor({ state: "hidden" });
      await assertFocused(opener);
    }

    async function captureKeyboardFields(prefix = "") {
      await page.keyboard.press("Shift+Tab");
      // Collapse the browser's title selection so the capture shows the focus style on its own.
      await page.keyboard.press("ArrowRight");
      await assertFieldFocus(name, input);
      await capture(`${prefix}composer-title-focus`);
      await page.keyboard.press("Tab");
      await assertFieldFocus(input, name);
      await capture(`${prefix}composer`);
    }

    await entry.waitFor();
    assert.equal(new URL(page.url()).pathname, "/issues");
    assert.equal(await board.getByRole("heading").innerText(), "Issue 看板");
    assert.equal((await entry.boundingBox()).height, 32);
    if (size === "mobile") {
      assert.deepEqual(
        await phoneNav.locator(".phone-item").allTextContents(),
        ["主对话", "Issues", "飞书建议", "通知", "更多"],
      );
      assert.equal(
        await phoneNav.getByRole("button", { name: "新建 Issue" }).count(),
        0,
      );
      await assertFits(board, "h1, .create-issue-entry");
      await assertFits(phoneNav, ".phone-item");
      await page
        .getByRole("group", { name: "选择 Issue 阶段" })
        .getByRole("button", { name: /已完成/ })
        .click();
    }
    await page
      .getByText("先聊聊队列重试设计", { exact: false })
      .first()
      .waitFor();
    await page.mouse.move(0, 0);
    await capture("board-entry");
    const opener = size === "desktop" ? create : entry;
    if (size === "desktop") {
      await assertFits(board, "h1, .create-issue-entry, .header-actions");
      const link = row.getByRole("link", { name: "看板" });
      const chat = desktopNav.getByRole("link", { name: "主对话" });
      assert.equal(await link.getAttribute("aria-current"), "page");
      for (const width of [761, 1000, 1023, 1024]) {
        await page.setViewportSize({ ...viewport, width });
        await assertFits(board, "h1, .create-issue-entry, .header-actions");
        if (width < 1024) {
          const sidebar = await page.locator(".sidebar").boundingBox();
          assert.equal(sidebar.width, 64);
          assert.equal(await create.isVisible(), false);
          const boardIcon = await link.locator("svg").boundingBox();
          const chatIcon = await chat.locator("svg").boundingBox();
          assert.equal(
            boardIcon.x + boardIcon.width / 2,
            chatIcon.x + chatIcon.width / 2,
          );
          if (width === 761) {
            await page.screenshot({
              path: join(screenshots, "tablet-board-entry.png"),
            });
          }
          await entry.click();
          await input.waitFor();
          await assertFocused(input);
          await escapeTo(entry);
        } else {
          await create.waitFor();
          await assertFits(row, "a, button");
          const linkBox = await link.boundingBox();
          const createBox = await create.boundingBox();
          assert.equal(createBox.width, 36);
          assert(createBox.x >= linkBox.x + linkBox.width);
          assert(Math.abs(createBox.y - linkBox.y) <= 3);
        }
      }
      await page.setViewportSize(viewport);
      await create.click();
      await input.waitFor();
      await page.setViewportSize({ ...viewport, width: 1000 });
      assert.equal(await create.isVisible(), false);
      await escapeTo(entry);
      await page.setViewportSize(viewport);
    }
    await opener.click();
    await input.waitFor();
    await assertFocused(input);
    assert.equal(await submit.isDisabled(), true);
    assert.equal(await shortcut.isVisible(), size === "desktop");
    await assertFits(page.locator(".app"), ".create-issue-dialog");
    await assertFits(
      composer,
      ".create-issue-surface, input, textarea, footer button",
    );
    if (size === "desktop") {
      await input.fill(" \n  ");
      await assertNoIssuePost(
        page,
        () => input.press("Control+Enter"),
        "whitespace must not send an Issue POST",
      );
      assert.equal(posts.length, 0);
      await name.fill(title);
    }
    await input.fill(prompt);
    await escapeTo(opener);
    await entry.click();
    assert.equal(await input.inputValue(), prompt);
    assert.equal(await name.inputValue(), size === "desktop" ? title : "");
    await assertFocused(input);
    if (size === "desktop") {
      await captureKeyboardFields();
      await composer.getByRole("button", { name: "取消" }).click();
      await composer.waitFor({ state: "hidden" });
      await assertFocused(entry);
      await page.mouse.move(0, 0);
      await page.emulateMedia({ colorScheme: "dark" });
      await capture("dark-board-entry");
      await entry.click();
      await captureKeyboardFields("dark-");
      await page.emulateMedia({ colorScheme: "light", forcedColors: "active" });
      assert.equal(
        await input.evaluate((el) =>
          el.matches(":focus-visible")
            ? globalThis.getComputedStyle(el).outlineWidth
            : null,
        ),
        "2px",
      );
      await capture("forced-colors-composer");
      await page.emulateMedia({ forcedColors: "none" });
      await name.focus();
      await assertNoIssuePost(
        page,
        () =>
          name.evaluate((el) =>
            el.dispatchEvent(
              new el.ownerDocument.defaultView.KeyboardEvent("keydown", {
                key: "Enter",
                ctrlKey: true,
                isComposing: true,
                bubbles: true,
                cancelable: true,
              }),
            ),
          ),
        "IME composition must not send an Issue POST",
      );
      assert.equal(posts.length, 0);

      const releaseReply = Promise.withResolvers();
      const serverReply = Promise.withResolvers();
      await page.route(issueCollection, async (route) => {
        if (!isIssuePost(route.request())) return route.continue();
        const response = route.fetch();
        serverReply.resolve(response);
        await releaseReply.promise;
        await route.fulfill({ response: await response });
      });
      try {
        await Promise.all([
          page.waitForRequest(isIssuePost),
          name.press("Control+Enter"),
        ]);
        assert.equal((await serverReply.promise).status(), 200);
        assert.equal(
          await composer
            .getByRole("button", { name: "正在打开…" })
            .isDisabled(),
          true,
        );
        await assertNoIssuePost(
          page,
          () => name.press("Control+Enter"),
          "a pending submission must not send another Issue POST",
        );
        assert.equal(posts.length, 1);
      } finally {
        releaseReply.resolve();
      }
    } else {
      await capture("composer");
      await submit.click();
    }
    await page.waitForURL(/\/issues\/\d+$/);
    assert.equal(posts.length, 1);
    await composer.waitFor({ state: "hidden" });
    const number = new URL(page.url()).pathname.split("/").at(-1);
    if (size === "mobile")
      await phoneNav.getByRole("link", { name: "看板" }).click();
    await opener.click();
    assert.equal(await input.inputValue(), "");
    assert.equal(await name.inputValue(), "");
    await escapeTo(opener);
    if (size === "mobile") {
      await page.goBack();
      await page.waitForURL(`${origin}/issues/${number}`);
    }
    const overview = await page.request.get(
      origin + `/api/v1/issues/${number}/overview`,
    );
    assert.equal(overview.status(), 200);
    const createdIssue = await overview.json();
    assert.equal(
      createdIssue.title,
      size === "desktop" ? title : prompt.split("\n")[0],
    );
    assert.equal(createdIssue.objective, prompt);
    const issue = createdIssue.id;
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
    console.log(
      `PASS ${size} board entry, composer draft and submission, and direct Issue conversation`,
    );
    await page.close();
  }
} finally {
  await browser.close();
}
