import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const { TEND_URL: url, TEND_TOKEN: token, TEND_SCREENSHOTS: out } = process.env;
assert.ok(
  url && token && out,
  "Provide the URL, token and screenshot directory",
);
await mkdir(out, { recursive: true });
const browser = await chromium.launch();
const errors = [];
const desktopView = { width: 1360, height: 960 };
const mobileView = { width: 390, height: 844 };

async function open(colorScheme, viewport, issue = 1, message, forcedColors) {
  const page = await browser.newPage({
    viewport,
    deviceScaleFactor: 2,
    locale: "zh-CN",
    timezoneId: "Asia/Shanghai",
    colorScheme,
    forcedColors,
  });
  collectPageErrors(page, errors);
  await page.goto(
    `${url}/issues/${issue}${message ? `#message-${message}` : ""}`,
  );
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  return page;
}

const feed = (page) => page.getByRole("list", { name: "对话记录" });
const reply = (page) => feed(page).locator("#message-recent-reply");
const chain = (page) =>
  feed(page).locator(":scope > .activity-group > details").last();

async function focused(page, id) {
  await page.waitForFunction(
    (id) => document.activeElement?.id === `message-${id}`,
    id,
  );
  const row = feed(page).locator(`#message-${id}`);
  assert.equal(await row.isVisible(), true);
  assert.equal(await page.getByText("没有找到链接指向的原消息。").count(), 0);
  return row;
}

async function setHash(page, id) {
  await page.evaluate((id) => {
    globalThis.location.hash = `message-${id}`;
  }, id);
}

async function post(page, path, data) {
  const response = await page.request.post(`${url}/api/v1/${path}`, {
    headers: { Authorization: `Bearer ${token}` },
    data,
  });
  const payload = await response.json();
  assert.equal(response.status(), 200, JSON.stringify(payload));
  return payload;
}

async function capture(page, name) {
  await page.evaluate(() => document.fonts.ready);
  assert.equal(
    await page.evaluate(() => document.documentElement.scrollWidth),
    page.viewportSize().width,
  );
  await page.screenshot({
    path: join(out, `${name}.png`),
    animations: "disabled",
  });
}

async function folded(page) {
  const row = reply(page);
  await row.waitFor();
  assert.match(await row.innerText(), /沿用原任务，不重复触发执行/);
  const group = chain(page);
  assert.equal(await page.title(), "Tend");
  assert.equal(await page.locator("vite-error-overlay").count(), 0);
  const headline = group.locator(":scope > summary");
  assert.match(await headline.innerText(), /66 条流转记录/);
  assert.match(
    await headline.innerText(),
    /Runner 交接、登记等待 · CI、Rowan 已接手/,
  );
  assert.equal(await group.getAttribute("data-anomaly"), null);
  const ci = feed(page).locator(
    ":scope > .issue-delivery-row[data-milestone][data-anomaly]",
  );
  assert.match(await ci.innerText(), /GitHub CI · failure/);
  assert.match(
    await feed(page).locator(":scope > #message-root-event-68").innerText(),
    /Rowan 已接手/,
  );
  assert.equal(await group.getAttribute("open"), null);
  await feed(page)
    .locator(":scope > .run-row")
    .getByText(/执行中/)
    .waitFor();
  assert.equal(
    await feed(page).getByRole("button", { name: "读取中间动态" }).count(),
    0,
  );
  await row.evaluate((node) => node.scrollIntoView({ block: "center" }));
  return headline;
}

async function hierarchy(page) {
  const timeline = feed(page);
  await timeline
    .locator("#message-hierarchy-question")
    .getByText(/你能结合 krypton 代码/)
    .waitFor();
  await timeline
    .locator("#message-hierarchy-reply")
    .getByText(/问题出在上下文销毁顺序/)
    .waitFor();
  const milestone = timeline.locator(
    ':scope > .activity-row[data-activity="pull_link"][data-milestone]',
  );
  await milestone.getByText("PR #81", { exact: true }).waitFor();
  const group = chain(page);
  const summary = group.locator(":scope > summary");
  assert.equal(
    await summary.locator(".activity-group-title").innerText(),
    "4 条流转记录",
  );
  assert.equal(
    await summary.locator(".activity-group-preview").innerText(),
    "· 消息入队、Task 执行中、Willow 已收到、飞书群已同步",
  );
  assert.doesNotMatch(
    await summary.innerText(),
    /飞书群投递已确认|前有 3 条事件/,
  );
  assert.equal(await group.getAttribute("open"), null);
  assert.equal(await group.getAttribute("data-anomaly"), null);
  await summary.evaluate((node) => node.scrollIntoView({ block: "center" }));
  return { group, summary, milestone };
}

async function expandHierarchy(group, summary) {
  await summary.focus();
  await summary.press("Enter");
  assert.equal(await group.getAttribute("open"), "");
  const rows = group.locator(":scope > ol > li");
  assert.deepEqual(
    await rows.evaluateAll((nodes) => nodes.map((row) => row.dataset.activity)),
    ["message_enqueued", "task_phase", "received", "group_delivery"],
  );
  assert.deepEqual(
    await group.evaluate((node) => {
      const edge = (element) =>
        globalThis.getComputedStyle(element).borderInlineStartWidth;
      const list = node.querySelector(":scope > ol");
      return [edge(node), edge(list), ...[...list.children].map(edge)];
    }),
    ["2px", "0px", "0px", "0px", "0px", "0px"],
  );
  assert.doesNotMatch(
    await rows.first().locator("summary").innerText(),
    /本 Issue #/,
  );
  await rows.first().locator("summary").click();
  assert.equal(
    await rows.first().locator(".activity-evidence a").first().innerText(),
    "本 Issue #8",
  );
  await rows.first().locator("summary").click();
}

try {
  const desktop = await open("light", desktopView);
  const headline = await folded(desktop);
  await capture(desktop, "desktop-timeline-folded");
  await headline.focus();
  await headline.press("Enter");
  const group = chain(desktop);
  assert.equal(await group.getAttribute("open"), "");
  const rows = group.locator(":scope > ol > li");
  assert.equal(await rows.count(), 66);
  assert.match(await rows.first().innerText(), /Runner 交接/);
  assert.match(await rows.last().innerText(), /Rowan 已接手/);
  await rows.first().locator("summary").click();
  assert.match(await rows.first().innerText(), /前驱 Runner/);
  await headline.evaluate((node) => node.scrollIntoView({ block: "start" }));
  await desktop.mouse.click(10, 80);
  await capture(desktop, "desktop-timeline-expanded");

  await headline.click();
  assert.equal(await group.getAttribute("open"), null);
  const alreadyLoadedReads = [];
  desktop.on("request", (request) => {
    if (new URL(request.url()).searchParams.has("before"))
      alreadyLoadedReads.push(request.url());
  });
  await setHash(desktop, "root-event-66");
  await focused(desktop, "root-event-66");
  assert.equal(await group.getAttribute("open"), "");
  assert.deepEqual(alreadyLoadedReads, []);
  await desktop.close();

  const dark = await open("dark", desktopView);
  await folded(dark);
  await capture(dark, "desktop-dark-timeline");
  await dark.close();

  const mobile = await open("light", mobileView);
  await folded(mobile);
  await capture(mobile, "mobile-timeline-folded");
  await mobile.close();

  for (const [size, viewport] of [
    ["desktop", desktopView],
    ["mobile", mobileView],
  ]) {
    for (const [name, colorScheme, forcedColors] of [
      ["light", "light", "none"],
      ["dark", "dark", "none"],
      ["forced-colors", "light", "active"],
    ]) {
      const scene = await open(
        colorScheme,
        viewport,
        8,
        undefined,
        forcedColors,
      );
      const { group, summary, milestone } = await hierarchy(scene);
      await capture(scene, `issue-355-${size}-${name}`);
      if (size === "desktop" && name === "light") {
        await expandHierarchy(group, summary);
        await milestone.evaluate((node) =>
          node.scrollIntoView({ block: "center" }),
        );
        await capture(scene, "issue-355-desktop-light-expanded");
      }
      await scene.close();
    }
  }

  const gap = await open("light", desktopView, 5);
  const gapFeed = feed(gap);
  const middle = gapFeed.getByRole("button", { name: "读取中间动态" });
  await middle.waitFor();
  await gapFeed.locator("#message-gap-reply-0").waitFor();
  assert.equal(await gapFeed.locator("#message-gap-event-3").count(), 0);
  const middleIds = [];
  const sizes = [];
  for (let page = 0; page < 4; page++) {
    const response = gap.waitForResponse((r) =>
      new URL(r.url()).searchParams.has("after"),
    );
    await middle.click();
    const payload = await (await response).json();
    const entries = payload.delivery_entries.map(
      (row) => row.activity_seq ?? row.seq,
    );
    middleIds.push(...entries);
    sizes.push(entries.length);
    await gap.waitForFunction(
      () => !document.querySelector(".issue-activity-gap button:disabled"),
    );
  }
  assert.deepEqual(sizes, [50, 50, 50, 23]);
  assert.equal(new Set(middleIds).size, 173);
  assert.equal(await middle.count(), 0);
  assert.equal(await gapFeed.locator("#message-gap-reply-5").count(), 0);
  const all = await gapFeed
    .locator("li[id^='message-']")
    .evaluateAll((rows) => rows.map(({ id }) => id));
  assert.equal(new Set(all).size, all.length);
  assert.ok(
    all.indexOf("message-gap-reply-0") < all.indexOf("message-gap-event-3"),
  );
  assert.ok(
    all.indexOf("message-gap-event-3") < all.indexOf("message-gap-event-223"),
  );
  await gap.getByRole("button", { name: "读取更早的消息" }).click();
  await gapFeed.locator("#message-gap-reply-5").waitFor();
  await gap.close();

  const bookmark = await open("light", desktopView, 5, "gap-event-3");
  const bookmarked = await focused(bookmark, "gap-event-3");
  assert.equal(
    await bookmarked
      .locator("xpath=ancestor::li[contains(@class, 'activity-group')]/details")
      .getAttribute("open"),
    "",
  );
  assert.equal(
    await feed(bookmark).locator("#message-gap-reply-5").isVisible(),
    true,
  );
  await bookmark.close();

  const hashChange = await open("light", desktopView, 5);
  await feed(hashChange)
    .getByRole("button", { name: "读取中间动态" })
    .waitFor();
  await setHash(hashChange, "gap-event-3");
  await focused(hashChange, "gap-event-3");
  await hashChange.close();

  const olderBookmark = await open("light", desktopView, 5, "gap-reply-5");
  await focused(olderBookmark, "gap-reply-5");
  assert.equal(
    await feed(olderBookmark).locator("#message-gap-event-3").count(),
    0,
  );
  await olderBookmark.close();

  const proposal = await open("light", desktopView, 6);
  const proposalFeed = feed(proposal);
  const prompt = proposalFeed.getByRole("link", { name: "查看 v1 方案并决定" });
  await prompt.waitFor();
  const promptId = await prompt.evaluate((link) => link.closest("li")?.id);
  assert.ok(promptId);
  await proposalFeed.getByRole("button", { name: "读取中间动态" }).waitFor();
  const ack = await post(
    proposal,
    "runners/runner/sync",
    JSON.parse(process.env.TEND_TIMELINE_REVISION_SYNC),
  );
  assert.ok(ack.confirmed_operations.includes("proposal-revise"));
  const samePrompt = proposalFeed.locator(`#${promptId}`);
  await samePrompt.getByRole("link", { name: "查看 v2 方案并决定" }).waitFor();
  assert.match(await samePrompt.innerText(), /请审阅更新后的版本/);
  assert.equal(
    await proposalFeed
      .getByRole("link", { name: "查看 v1 方案并决定" })
      .count(),
    0,
  );
  await post(proposal, "chats/main/attentions/proposal-ask/approve", {
    version: 2,
  });
  await samePrompt
    .locator("a")
    .filter({ hasText: "查看 v2 方案并决定" })
    .waitFor({ state: "detached" });
  await proposal.close();

  const blocked = await open("light", desktopView, 7);
  await blocked.emulateMedia({ forcedColors: "active" });
  const approval = feed(blocked).locator(":scope > .approval-event");
  await approval.getByText("批准后未继续执行", { exact: true }).waitFor();
  assert.match(await approval.innerText(), /你批准了 v1/);
  await blocked.close();
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
