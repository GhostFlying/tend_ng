import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: screenshots,
  NAV_ISSUE_A: issueA,
  NAV_ISSUE_A_NUMBER: issueANumber,
  NAV_ISSUE_A_TITLE: issueATitle,
  NAV_ISSUE_B: issueB,
  NAV_ISSUE_B_NUMBER: issueBNumber,
  NAV_ISSUE_B_TITLE: issueBTitle,
  NAV_LONG_TITLE: longTitle,
  NAV_ANCHOR: anchor,
  NAV_CLI: cli,
} = process.env;
assert(
  url &&
    token &&
    issueA &&
    issueANumber &&
    issueATitle &&
    issueB &&
    issueBNumber &&
    issueBTitle &&
    longTitle &&
    anchor &&
    cli,
);

const browser = await chromium.launch({ args: ["--no-proxy-server"] });
const errors = [];

function rename(issue, title, operation) {
  execFileSync(cli, ["issue", "rename", issue, title, operation], {
    env: process.env,
    timeout: 15000,
  });
}

async function currentCrumb(page, number, title) {
  const label = `#${number} ${title}`;
  const current = page.locator(".issue-crumb-current");
  await current.waitFor();
  assert.equal(await current.getAttribute("aria-label"), label);
  assert.equal(await current.getAttribute("title"), label);
  assert.equal(await current.getAttribute("href"), `/issues/${number}`);
  assert.equal(
    await current.locator(".issue-crumb-number").textContent(),
    `#${number}`,
  );
  const text = current.locator(".issue-crumb-title");
  assert.equal(await text.textContent(), title);
  return { current, label, text };
}

async function checkScreenshot(page, label, name) {
  if (!screenshots) return;
  await mkdir(screenshots, { recursive: true });
  await page.evaluate(() => document.fonts.ready);
  await page.screenshot({ path: join(screenshots, `${name}-${label}.png`) });
}

try {
  for (const [label, width, height] of [
    ["desktop", 1440, 1000],
    ["narrow", 390, 844],
    ["minimum", 320, 800],
  ]) {
    const page = await browser.newPage({ viewport: { width, height } });
    collectPageErrors(page, errors);
    const overviewReads = [];
    const writes = [];
    page.on("request", (request) => {
      const address = new URL(request.url());
      if (
        request.method() === "GET" &&
        address.pathname === `/api/v1/issues/${issueA}/overview`
      )
        overviewReads.push(address.href);
      if (!["GET", "HEAD"].includes(request.method()))
        writes.push(address.pathname);
    });

    await page.goto(`${url}/issues/${issueA}`);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    const aLabel = `#${issueANumber} ${issueATitle}`;
    await page.getByRole("heading", { name: aLabel, exact: true }).waitFor();
    const aCrumb = await currentCrumb(page, issueANumber, issueATitle);
    assert.equal(
      overviewReads.length,
      1,
      "the top navigation reuses the Issue detail overview",
    );
    const crumbBox = await aCrumb.current.boundingBox();
    assert(crumbBox);
    assert(crumbBox.x >= 0 && crumbBox.x + crumbBox.width <= width);
    assert.equal(
      await page.getByRole("link", { name: "返回看板" }).getAttribute("href"),
      "/issues",
    );
    if (width > 760) {
      assert.equal(
        await page
          .getByRole("button", { name: "断开连接", exact: true })
          .isVisible(),
        true,
      );
      const actionsBox = await page.locator(".header-actions").boundingBox();
      assert(actionsBox);
      assert(crumbBox.x + crumbBox.width <= actionsBox.x);
    } else {
      assert.equal(await page.locator(".phone-nav").isVisible(), true);
      assert.equal(await page.locator(".header-actions").isVisible(), false);
    }
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    if (label !== "minimum")
      await checkScreenshot(page, String(width), "issue-navigation");

    const bLabel = `#${issueBNumber} ${issueBTitle}`;
    await page
      .locator("#issue-properties")
      .getByRole("link", { name: bLabel, exact: true })
      .click();
    await page.waitForURL(`${url}/issues/${issueBNumber}`);
    await page.getByRole("heading", { name: bLabel, exact: true }).waitFor();
    const bCrumb = await currentCrumb(page, issueBNumber, issueBTitle);
    assert.notEqual(bCrumb.label, aLabel);

    if (label !== "minimum") {
      rename(issueB, longTitle, `navigation-long-${width}`);
      const longLabel = `#${issueBNumber} ${longTitle}`;
      await page
        .getByRole("heading", { name: longLabel, exact: true })
        .waitFor({ timeout: 9000 });
      const longCrumb = await currentCrumb(page, issueBNumber, longTitle);
      assert.equal(
        await longCrumb.text.evaluate(
          (node) => node.scrollWidth > node.clientWidth,
        ),
        true,
        "the long title is visually truncated",
      );
      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth),
        width,
      );
      await page.locator("main").evaluate((node) => {
        node.scrollTop = 0;
      });
      await checkScreenshot(page, String(width), "issue-navigation-long");
      rename(issueB, issueBTitle, `navigation-restore-${width}`);
    }

    await page.goto(
      `${url}/issues/%23${issueANumber}/overview#message-${anchor}`,
    );
    await page.locator(`#message-${anchor}`).waitFor();
    await page.getByRole("heading", { name: aLabel, exact: true }).waitFor();
    const deepCrumb = await currentCrumb(page, issueANumber, issueATitle);
    await deepCrumb.current.click();
    await page.waitForURL(`${url}/issues/${issueANumber}`);
    await page.getByRole("heading", { name: aLabel, exact: true }).waitFor();
    await page.getByRole("link", { name: "返回看板" }).click();
    await page.waitForURL(`${url}/issues`);
    await page
      .getByRole("heading", { name: "Issue 看板", exact: true })
      .waitFor();
    assert.deepEqual(writes, ["/api/v1/web/session"]);
    await page.close();
  }
  assert.deepEqual(errors, []);
  console.log(
    "PASS Issue navigation title, number, long labels, switch, rename, and links",
  );
} finally {
  await browser.close();
}
