import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: base,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: output,
} = process.env;
assert(base && token);
const agentURL = (name, claim) =>
  `/agents?selected=runner-devbox%3A${name}&assignment=claim-${claim}`;
const pineURL = agentURL("Pine", "pine");
const elmURL = agentURL("Elm", "elm");
const desktop = 1440;
const phone = 390;
const browser = await chromium.launch({ args: ["--no-proxy-server"] });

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

try {
  for (const width of [desktop, phone]) {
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
    collectPageErrors(page, errors);
    page.on("request", (request) => {
      if (request.resourceType() === "document") documents.push(request.url());
      if (request.url().endsWith("/rollout")) rolloutReads.push(request.url());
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
      ["dispatch-old", "来自主会话"],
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
      "来源分配快照",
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
      "来源分配快照",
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
    await stale.getByText("目录中已无这份 Agent 的现行定义。").waitFor();
    await facts(stale, "来源分配快照", "runner-retired", "fixture-work-v1");
    assert.equal(
      await stale.getByRole("heading", { name: "现行定义" }).count(),
      0,
    );
    assert.deepEqual(errors, []);
    assert.deepEqual(statsReads, []);
    await page.close();
  }
} finally {
  await browser.close();
}

console.log(
  "PASS 1440px keyboard and 390px touch: exact Agent links, independent disclosures, snapshots, SPA history and stale-link fallback",
);
