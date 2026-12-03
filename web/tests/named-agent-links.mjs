import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: base,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: output,
  TEND_ASTER_RETIRED: retired,
  TEND_ASTER_RETIRE_SIGNAL: retireSignal,
} = process.env;
assert(base && token);
const agentURL = (name, claim) =>
  `/agents?selected=runner-devbox%3A${name}&assignment=claim-${claim}`;
const pineURL = agentURL("Pine", "pine");
const elmURL = agentURL("Elm", "elm");
const desktop = 1440;
const phone = 390;
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
const previewSelector = ".agent-name-preview";

function directoryRead(request) {
  const path = new URL(request.url()).pathname;
  return path === "/api/v1/agents" || path.startsWith("/api/v1/agents/");
}

async function capture(page, name) {
  if (!output) return;
  await mkdir(output, { recursive: true });
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  await page.screenshot({ path: join(output, name), animations: "disabled" });
}

async function checkPage(page, width) {
  assert.equal(await page.title(), "Tend");
  assert.equal(await page.locator("vite-error-overlay").count(), 0);
  assert.equal(
    await page.evaluate(() => document.documentElement.scrollWidth),
    width,
  );
}

async function definition(page, width, name) {
  const panel = page.locator(
    width === phone ? ".agent-standalone" : ".agent-inspector",
  );
  const heading = panel.getByRole("heading", { name, exact: true });
  await heading.waitFor();
  assert.ok(await heading.evaluate((node) => node === document.activeElement));
  await checkPage(page, width);
  return panel;
}

async function facts(panel, heading, ...values) {
  const list = panel
    .getByRole("heading", { name: heading, exact: true })
    .locator("xpath=following-sibling::dl[1]");
  for (const value of values)
    await list.getByText(value, { exact: true }).waitFor();
}

async function checkPreview(page, ...values) {
  const card = page.locator(previewSelector);
  await card.waitFor();
  for (const value of values)
    await card.getByText(value, { exact: true }).first().waitFor();
  const box = await card.boundingBox();
  const viewport = page.viewportSize();
  assert.ok(box && box.x >= 0 && box.x + box.width <= viewport.width);
  assert.ok(box && box.y >= 0 && box.y + box.height <= viewport.height);
  return card;
}

async function tabTo(page, name) {
  // Real keyboard focus. The fixture origin is next to the targeted signature
  // so this works without coupling the test to unrelated navigation order.
  await name.evaluate((node) => {
    const before = document.createElement("button");
    before.textContent = "fixture focus origin";
    before.style.cssText = "position:absolute;width:1px;height:1px;opacity:0";
    node.before(before);
    before.focus({ preventScroll: true });
  });
  await page.keyboard.press("Tab");
  assert.ok(await name.evaluate((node) => node === document.activeElement));
  await name.evaluate((node) => node.previousElementSibling.remove());
}

async function asterHistory(width) {
  const mobile = width === phone;
  const page = await browser.newPage({
    viewport: { width, height: 900 },
    hasTouch: mobile,
    isMobile: mobile,
  });
  const errors = [];
  const agentReads = [];
  collectPageErrors(page, errors);
  page.on("request", (request) => {
    if (directoryRead(request)) agentReads.push(request.url());
  });
  const path = "/issues/188#message-aster-history-note";
  await page.goto(`${base}${path}`);
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  await page
    .getByRole("heading", { name: "#188 历史署名与 Runner 换代" })
    .waitFor();
  const row = page.locator("#message-aster-history-note");
  const name = retired
    ? row.locator(".agent-name-history")
    : row.getByRole("link", { name: "Aster", exact: true });
  await name.waitFor();
  const href =
    "/agents?selected=runner-aster-previous%3AAster&assignment=claim-aster";
  assert.equal(await name.getAttribute("href"), retired ? null : href);
  for (const id of ["aster-unproven", "aster-wrong-author"])
    assert.equal(
      await page.locator(`#message-${id} [aria-describedby]`).count(),
      0,
    );
  await checkPage(page, width);
  if (!mobile) {
    await name.hover();
    const card = await checkPreview(
      page,
      "Aster",
      "当时分配的配置",
      "runner-aster-previous",
      "devbox-fixture",
      "investigation",
      "Codex · history-codex",
      "fixture-aster-original",
      "未记录",
      retired ? "无可确认的现行定义" : "所示字段与现行定义一致",
    );
    assert.equal(await card.getByText("fixture-aster-successor").count(), 0);
    assert.equal(await card.getByText("现行定义", { exact: true }).count(), 0);
    assert.match(await name.getAttribute("aria-describedby"), /\S/);
    const description = await name.evaluate(
      (node) =>
        node.ownerDocument.getElementById(node.getAttribute("aria-describedby"))
          .textContent,
    );
    assert.match(description, /当时分配的配置.*fixture-aster-original/);
    await card.hover();
    await page.waitForTimeout(180);
    assert.ok(await card.isVisible());
    await capture(
      page,
      retired
        ? "agent-preview-aster-retired-1440.png"
        : "agent-preview-aster-before-1440.png",
    );
    await page.keyboard.press("Escape");
    await card.waitFor({ state: "detached" });

    // A real Tab (not a click) focuses the non-link historical trigger too.
    await tabTo(page, name);
    await checkPreview(page, "fixture-aster-original");
    await page.keyboard.press("Escape");
    await card.waitFor({ state: "detached" });
    if (retired) {
      await page.keyboard.press("Enter");
      assert.equal(new URL(page.url()).pathname, "/issues/188");
    }
  } else {
    assert.equal(await page.locator(previewSelector).count(), 0);
    if (retired) {
      await name.tap();
      assert.equal(await page.locator(previewSelector).count(), 0);
      assert.equal(new URL(page.url()).pathname, "/issues/188");
      await capture(page, "agent-preview-aster-retired-390.png");
    }
  }
  assert.deepEqual(agentReads, []);
  if (!retired && mobile) {
    await name.tap();
    await page.waitForURL(`${base}${href}`);
    const panel = await definition(page, width, "Aster");
    await facts(
      panel,
      "当时分配的配置",
      "runner-aster-previous",
      "fixture-aster-original",
    );
    await capture(page, "agent-preview-aster-definition-390.png");
  }
  assert.deepEqual(errors, []);
  await page.close();
}

async function liveAsterHistory() {
  assert(retireSignal);
  const page = await browser.newPage({
    viewport: { width: desktop, height: 900 },
  });
  const errors = [];
  const agentReads = [];
  const historicalReads = [];
  const documents = [];
  collectPageErrors(page, errors);
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (directoryRead(request)) agentReads.push(url.href);
    if (request.resourceType() === "document") documents.push(url.pathname);
    if (
      url.pathname === "/api/v1/issues/188/messages" &&
      url.searchParams.has("before")
    )
      historicalReads.push(url.href);
  });
  await page.goto(`${base}/issues/188#message-aster-history-note`);
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const note = page.locator("#message-aster-history-note");
  const signature = note.locator("a[aria-describedby]");
  await signature.hover();
  await tabTo(page, signature);
  const card = await checkPreview(
    page,
    "所示字段与现行定义一致",
    "fixture-aster-original",
  );
  assert.equal(historicalReads.length, 1);
  assert.match(await signature.getAttribute("href"), /runner-aster-previous/);

  await writeFile(retireSignal, "", { flag: "wx" });
  await card
    .getByText("无可确认的现行定义", { exact: true })
    .waitFor({ timeout: 12000 });
  assert.equal(await signature.getAttribute("href"), null);
  assert.ok(
    await signature.evaluate((node) => node === document.activeElement),
  );
  assert.equal(await note.getByRole("link", { name: "Aster" }).count(), 0);
  await checkPreview(
    page,
    "当时分配的配置",
    "runner-aster-previous",
    "fixture-aster-original",
    "未记录",
  );
  assert.equal(await card.getByText("fixture-aster-successor").count(), 0);
  assert.equal(await card.getByText("所示字段与现行定义一致").count(), 0);
  await capture(page, "agent-preview-aster-live-retired-1440.png");
  await page.keyboard.press("Enter");
  assert.equal(new URL(page.url()).pathname, "/issues/188");
  await page.keyboard.press("Escape");
  await card.waitFor({ state: "detached" });
  assert.equal(
    historicalReads.length,
    1,
    "no extra history requests after the first cursor load",
  );
  assert.deepEqual(agentReads, []);
  assert.deepEqual(documents, ["/issues/188"]);
  assert.deepEqual(errors, []);
  await page.close();
}

async function scrollPreviewWithKeyboard() {
  const page = await browser.newPage({
    viewport: { width: desktop, height: 380 },
  });
  const errors = [];
  collectPageErrors(page, errors);
  await page.goto(`${base}/issues/168`);
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const owner = page
    .getByRole("complementary", { name: "工作属性" })
    .getByRole("link", { name: "Pine" });
  await owner.waitFor();
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  await tabTo(page, owner);
  const card = await checkPreview(page, "方向键滚动");
  assert.ok(
    await card.evaluate(
      (node) => node.scrollHeight > node.clientHeight && node.scrollTop === 0,
    ),
  );
  await page.keyboard.press("ArrowDown");
  assert.ok(await card.evaluate((node) => node.scrollTop > 0));
  await page.keyboard.press("End");
  await page.waitForFunction(
    (selector) => {
      const card = document.querySelector(selector);
      const effort = card?.querySelector(
        "section:last-of-type dl > div:last-child > dd",
      );
      if (!effort || effort.textContent !== "medium" || card.scrollTop <= 0)
        return false;
      const row = effort.getBoundingClientRect();
      const viewport = card.getBoundingClientRect();
      return row.top >= viewport.top && row.bottom <= viewport.bottom;
    },
    previewSelector,
    { timeout: 3000 },
  );
  await capture(page, "agent-preview-keyboard-1440x380.png");
  assert.ok(await owner.evaluate((node) => node === document.activeElement));
  await page.keyboard.press("Home");
  assert.equal(await card.evaluate((node) => node.scrollTop), 0);
  await page.keyboard.press("Escape");
  await card.waitFor({ state: "detached" });
  await page.keyboard.press("Enter");
  await page.waitForURL(`${base}${pineURL}`);
  await definition(page, desktop, "Pine");
  assert.deepEqual(errors, []);
  await page.close();
}

try {
  for (const width of [desktop, phone]) await asterHistory(width);
  for (const width of retired ? [] : [desktop, phone]) {
    const mobile = width === phone;
    const page = await browser.newPage({
      viewport: { width, height: 900 },
      hasTouch: mobile,
      isMobile: mobile,
    });
    const errors = [];
    const documents = [];
    const rolloutReads = [];
    const statsReads = [];
    const agentReads = [];
    collectPageErrors(page, errors);
    page.on("request", (request) => {
      if (request.resourceType() === "document") documents.push(request.url());
      if (request.url().endsWith("/rollout")) rolloutReads.push(request.url());
      if (directoryRead(request)) agentReads.push(request.url());
      if (
        new URL(request.url()).pathname ===
        "/api/v1/agents/implementation-usage"
      )
        statsReads.push(request.url());
    });
    await page.goto(`${base}/issues/168`);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();

    const issue = page.getByRole("heading", {
      name: "#168 完善任务归属与定义导航",
    });
    const properties = page.getByRole("complementary", { name: "工作属性" });
    const owner = properties.getByRole("link", { name: "Pine", exact: true });
    await issue.waitFor();
    assert.equal(await owner.getAttribute("href"), pineURL);
    if (!mobile) {
      await owner.hover();
      const card = await checkPreview(
        page,
        "Pine",
        "runner-devbox",
        "devbox-fixture",
        "当时分配的配置",
        "现行定义",
        "implementation",
        "implementation-economy",
        "Codex · work-codex",
        "fixture-work-v1",
        "fixture-work-v2",
        "high",
        "medium",
      );
      await capture(page, "agent-preview-owner-1440.png");
      await issue.hover();
      await card.waitFor({ state: "detached" });
      const router = page
        .locator("#message-dispatch-root")
        .getByRole("link", { name: "调度助手" });
      await router.hover();
      await checkPreview(
        page,
        "Server 本机",
        "router",
        "Codex · app-server",
        "fixture-router",
        "未指定",
        "现行定义",
        "历史派发配置未记录",
      );
      await page.keyboard.press("Escape");
      await card.waitFor({ state: "detached" });
    }
    assert.equal(
      await page
        .locator("#message-note-pine")
        .getByRole("link", { name: "Pine", exact: true })
        .getAttribute("href"),
      pineURL,
    );
    assert.equal(
      await page
        .locator("#message-final-pine")
        .getByRole("link", { name: "Pine", exact: true })
        .getAttribute("href"),
      pineURL,
    );
    assert.equal(
      await page
        .locator("#message-claim-work")
        .getByRole("link", { name: "Pine", exact: true })
        .getAttribute("href"),
      pineURL,
    );
    assert.equal(
      await page
        .locator("#message-delegate-review")
        .getByRole("link", { name: "Pine", exact: true })
        .getAttribute("href"),
      pineURL,
    );
    assert.equal(
      await page
        .locator("#message-forward-review")
        .getByRole("link", { name: "Pine", exact: true })
        .getAttribute("href"),
      pineURL,
    );
    assert.equal(
      await page
        .locator("#message-dispatch-root")
        .getByRole("link", { name: "调度助手" })
        .getAttribute("href"),
      "/agents?selected=router&router=%E8%B0%83%E5%BA%A6%E5%8A%A9%E6%89%8B",
    );
    for (const [id, author] of [
      ["claim-old", "Pine"],
      ["run-old-pine", "Pine"],
      ["old-elm", "Elm"],
      ["question", "Pine"],
      ["question", "Elm"],
      ["system-note", "系统"],
      ["router-relay", "Router"],
      ["dispatch-old", "来自主对话"],
    ]) {
      const row = page.locator(`#message-${id}`);
      await row.getByText(author, { exact: true }).waitFor();
      assert.equal(
        await row.getByRole("link", { name: author, exact: true }).count(),
        0,
      );
    }

    const workRun = page.locator("#message-run-pine");
    const runName = workRun.getByRole("link", { name: "Pine", exact: true });
    const runToggle = workRun.getByRole("button", { name: /执行过程/ });
    assert.equal(await runName.getAttribute("href"), pineURL);
    assert.equal(await runToggle.getAttribute("aria-expanded"), "false");
    assert.deepEqual(rolloutReads, []);
    if (mobile) await runToggle.tap();
    else await runToggle.press("Enter");
    await workRun.getByText("按原 Run 读取执行过程。").waitFor();
    assert.deepEqual(rolloutReads, [`${base}/api/v1/runs/run-pine/rollout`]);
    await runToggle.press("Space");
    assert.equal(await runToggle.getAttribute("aria-expanded"), "false");

    const reviewRow = page.locator("#message-final-elm");
    const reviewer = reviewRow.getByRole("link", { name: "Elm", exact: true });
    const arrow = reviewRow.getByRole("button", { name: /子 Issue 答复/ });
    assert.equal(await reviewer.getAttribute("href"), elmURL);
    assert.equal(await arrow.getAttribute("aria-expanded"), "false");
    if (mobile) await arrow.tap();
    else await arrow.press("Enter");
    await reviewRow
      .getByText("已区分当前定义、历史分配和另一台主机的同名候选。", {
        exact: true,
      })
      .waitFor();
    assert.equal(await arrow.getAttribute("aria-expanded"), "true");
    await arrow.press("Space");
    assert.equal(await arrow.getAttribute("aria-expanded"), "false");

    if (!mobile) {
      await reviewer.hover();
      const card = await checkPreview(
        page,
        "Elm",
        "review",
        "runner-devbox",
        "Codex · review-codex",
        "fixture-review-v1",
        "fixture-review-v2",
        "high",
        "medium",
      );
      assert.equal(await card.getByText("other-host-review").count(), 0);
      assert.equal(await arrow.getAttribute("aria-expanded"), "false");
      assert.deepEqual(agentReads, []);
      await capture(page, "agent-preview-review-1440.png");
      await page.keyboard.press("Escape");
      await card.waitFor({ state: "detached" });
      // A regular modified click opens another tab and never expands the row.
      const popup = page.context().waitForEvent("page");
      await reviewer.click({ modifiers: ["Control"] });
      const tab = await popup;
      await tab.waitForURL(`${base}${elmURL}`);
      await tab
        .locator(".agent-inspector")
        .getByRole("heading", { name: "Elm", exact: true })
        .waitFor();
      assert.equal(page.url(), `${base}/issues/168`);
      assert.equal(await arrow.getAttribute("aria-expanded"), "false");
      await tab.close();
    }
    await reviewRow.evaluate((row) => row.scrollIntoView({ block: "center" }));
    await checkPage(page, width);
    await capture(page, `agent-links-issue-${width}.png`);

    if (mobile) await reviewer.tap();
    else await reviewer.press("Enter");
    await page.waitForURL(`${base}${elmURL}`);
    assert.equal(await page.locator(previewSelector).count(), 0);
    const elm = await definition(page, width, "Elm");
    await facts(
      elm,
      "现行定义",
      "review",
      "devbox-fixture",
      "runner-devbox",
      "Codex · review-codex",
      "fixture-review-v2",
      "medium",
      "elm-2",
    );
    await facts(
      elm,
      "当时分配的配置",
      "review",
      "devbox-fixture",
      "runner-devbox",
      "Codex · review-codex",
      "fixture-review-v1",
      "high",
      "elm-1",
    );
    assert.equal(
      await elm.getByText("other-host-review", { exact: true }).count(),
      0,
    );
    assert.deepEqual(rolloutReads, [`${base}/api/v1/runs/run-pine/rollout`]);
    await capture(page, `agent-links-definition-${width}.png`);
    await page.goBack({ waitUntil: "commit" });
    await page.waitForURL(`${base}/issues/168`);
    await issue.waitFor();
    assert.equal(await arrow.getAttribute("aria-expanded"), "false");

    if (!mobile) {
      await properties.evaluate((pane) =>
        pane.scrollIntoView({ block: "center" }),
      );
      await capture(page, "agent-links-owner-1440.png");
    }
    if (mobile) await owner.tap();
    else await owner.press("Enter");
    await page.waitForURL(`${base}${pineURL}`);
    const pine = await definition(page, width, "Pine");
    await facts(
      pine,
      "现行定义",
      "implementation-economy",
      "fixture-work-v2",
      "medium",
    );
    await facts(
      pine,
      "当时分配的配置",
      "implementation",
      "fixture-work-v1",
      "high",
    );
    await page.goBack({ waitUntil: "commit" });
    await issue.waitFor();

    await page.locator(".issue-title-history > summary").click();
    assert.equal(
      await page
        .locator(".issue-title-history")
        .getByRole("link", { name: "Pine", exact: true })
        .getAttribute("href"),
      pineURL,
    );

    if (mobile) await runName.tap();
    else await runName.press("Enter");
    await page.waitForURL(`${base}${pineURL}`);
    await definition(page, width, "Pine");
    assert.deepEqual(rolloutReads, [`${base}/api/v1/runs/run-pine/rollout`]);
    await page.goBack({ waitUntil: "commit" });
    await issue.waitFor();

    if (mobile) await page.getByRole("link", { name: "更多" }).click();
    await page.getByRole("link", { name: "主机", exact: true }).click();
    const host = page.getByRole("region", { name: "主机 devbox-fixture" });
    const running = host.getByRole("link", { name: "Pine", exact: true });
    assert.equal(await running.getAttribute("href"), pineURL);
    if (mobile) await running.tap();
    else await running.press("Enter");
    await page.waitForURL(`${base}${pineURL}`);
    await definition(page, width, "Pine");
    assert.deepEqual(documents, [`${base}/issues/168`]);

    // A previously copied URL is still informative after the Runner is gone,
    // and never opens the successor or the other host's same-name definition.
    const staleLink = `${base}/agents?selected=runner-retired%3APine&assignment=claim-old-pine`;
    await page.goto(`${staleLink}&category=withdrawn-demo-tier`);
    // Clearing an invalid filter must not remove an independent source link.
    await page.waitForURL(staleLink);
    const stale = await definition(page, width, "Pine");
    await stale.getByText("该 Agent 已从当前配置中移除").waitFor();
    await facts(stale, "当时分配的配置", "runner-retired", "fixture-work-v1");
    assert.equal(
      await stale.getByRole("heading", { name: "现行定义" }).count(),
      0,
    );
    assert.deepEqual(errors, []);
    assert.deepEqual(statsReads, []);
    await page.close();
  }
  if (!retired) {
    await scrollPreviewWithKeyboard();
    await liveAsterHistory();
  }
} finally {
  await browser.close();
}

console.log(
  retired
    ? "PASS 1440px hover / Tab and 390px touch: same Aster message keeps exact history after Runner retirement, with no link"
    : "PASS hover / Tab, live retirement in a loaded cursor page, short-window keyboard scrolling, 390px touch, and no extra directory or history requests",
);
