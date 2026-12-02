import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { unlink, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { promisify } from "node:util";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  GROUP_WEB_ORIGIN: origin,
  GROUP_ROOT: root,
  TEND_SCREENSHOTS: shots,
} = process.env;
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
const errors = [];
const nav = (page) => page.getByRole("navigation", { name: "Issue 入口" });
const link = (page) => nav(page).getByRole("link", { name: "打开飞书工作群" });
const chatUrl = (id) =>
  `https://applink.feishu.cn/client/chat/open?openChatId=${id}`;
async function cli(...args) {
  const { stdout } = await promisify(execFile)(process.env.GROUP_CLI, [
    "issue",
    "feishu-group",
    "#1",
    ...args,
  ]);
  return JSON.parse(stdout);
}
async function screenshot(page, state) {
  if (!shots) return;
  await page.evaluate(() => document.fonts.ready);
  await page.screenshot({
    path: join(shots, `work-group-${page.viewportSize().width}-${state}.png`),
  });
}
async function checkReviewGroups(page) {
  const properties = page.locator("#issue-properties");
  for (const [number, chats] of [
    [17, ["oc_a", "oc_b"]],
    [18, ["oc_c"]],
    [19, []],
  ]) {
    const row = properties.getByRole("listitem").filter({
      has: page.getByRole("link", {
        name: `lynx/sample !${number}`,
        exact: true,
      }),
    });
    await row.waitFor({ state: "attached" });
    const links = row.getByRole("link", { name: /^打开评审群/ });
    assert.deepEqual(
      await links.evaluateAll((nodes) => nodes.map((n) => n.href)),
      chats.map(chatUrl),
    );
  }
  assert.equal(
    await properties.getByRole("link", { name: /^打开评审群/ }).count(),
    3,
  );
}

try {
  const pages = await Promise.all(
    [
      { width: 1440, height: 960 },
      { width: 390, height: 844 },
    ].map(async (viewport) => {
      const page = await browser.newPage({ viewport, ignoreHTTPSErrors: true });
      collectPageErrors(page, errors);
      await page.goto(`${origin}/issues/1`);
      await page.getByLabel("访问令牌").fill(process.env.TEND_TOKEN);
      await page.getByRole("button", { name: "连接", exact: true }).click();
      await nav(page).getByRole("button", { name: "创建飞书工作群" }).waitFor();
      await checkReviewGroups(page);
      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth),
        viewport.width,
      );
      await screenshot(page, "create");
      return page;
    }),
  );
  const requests = [];
  const release = Promise.withResolvers();
  const bothReady = Promise.withResolvers();
  for (const page of pages) {
    await page.route("**/api/v1/issues/*/feishu-group", async (route) => {
      assert.equal(route.request().method(), "POST");
      const body = route.request().postDataJSON();
      assert.equal(body.action, "create");
      requests.push(body.operation_id);
      if (requests.length === 2) bothReady.resolve();
      await release.promise;
      await route.continue();
    });
  }
  const receipts = pages.map(async (page) => {
    const response = page.waitForResponse((r) =>
      r.url().endsWith("/feishu-group"),
    );
    await nav(page).getByRole("button", { name: "创建飞书工作群" }).click();
    const result = await response;
    assert.equal(result.status(), 200);
    return result.json();
  });
  await bothReady.promise;
  await Promise.all(
    pages.map((page) =>
      nav(page).getByRole("button", { name: "正在提交…" }).waitFor(),
    ),
  );
  await writeFile(join(root, "release-owner-create"), "");
  const third = cli("create", "cli-create");
  release.resolve();
  const results = await Promise.all([...receipts, third]);
  const binding = results[0].binding_id;
  assert(binding);
  assert.equal(new Set(requests).size, 2);
  assert(
    results.every((r) => r.binding_id === binding && r.state === "pending"),
  );
  assert.equal((await cli("create", requests[0])).binding_id, binding);
  for (const page of pages) {
    await nav(page)
      .getByText(/^正在建群…/)
      .waitFor();
    await page.reload();
    await nav(page)
      .getByText(/^正在建群…/)
      .waitFor();
    assert.equal(await link(page).count(), 0);
  }
  await unlink(join(root, "hold-group-create"));
  for (const page of pages) {
    await link(page).waitFor({ timeout: 60000 });
    await page.reload();
    await link(page).waitFor();
    assert.equal(await link(page).getAttribute("href"), chatUrl("oc_group2"));
    assert.equal(
      await nav(page)
        .getByText(/已停止同步/)
        .count(),
      0,
    );
    await page
      .context()
      .route("https://applink.feishu.cn/**", (route) =>
        route.fulfill({ body: "Fixture group" }),
      );
    const opened = page.waitForEvent("popup");
    await link(page).click();
    const popup = await opened;
    await popup.waitForLoadState();
    assert.equal(popup.url(), chatUrl("oc_group2"));
    await popup.close();
  }
  assert.equal((await cli("stop", "stop-existing")).state, "stopped");
  for (const page of pages) {
    await page.reload();
    await nav(page)
      .getByText(/已停止同步/)
      .waitFor();
    assert.equal(await link(page).getAttribute("href"), chatUrl("oc_group2"));
    assert.equal(await nav(page).getByRole("button").count(), 0);
    await screenshot(page, "stopped");
  }
  await pages[1].goto(`${origin}/issues/other`);
  await nav(pages[1]).getByText("建群已停止", { exact: true }).waitFor();
  assert.equal(await nav(pages[1]).getByRole("button").count(), 0);
  assert.equal(await link(pages[1]).count(), 0);
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
