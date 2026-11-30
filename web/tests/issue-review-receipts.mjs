import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_REVIEW_PARENT: parent,
  TEND_REVIEW_CHILD: child,
  TEND_REVIEW_SYNC: followup,
  TEND_SCREENSHOTS: screenshots,
} = process.env;
assert(url && token && parent && child && followup);

const mr = "https://code.byted.org/example/guide/merge_requests/73";
const inline = "这段可以直接说明首次启动需要联网。\n\n保留 <example> 占位符。";
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
const errors = [];

function summary(page, count, agent, issue) {
  return page.locator(".issue-review-receipt > summary").filter({
    hasText: `收到 !73 的 ${count} 条评审评论 · ${agent}（#${issue}）`,
  });
}

async function capture(page, state, width) {
  assert.equal(
    await page.evaluate(() => document.documentElement.scrollWidth),
    width,
  );
  if (screenshots) {
    await mkdir(screenshots, { recursive: true });
    await page.evaluate(() => document.fonts.ready.then(() => undefined));
    await page
      .locator("#issue-discussion")
      .evaluate((element) => element.scrollIntoView({ block: "start" }));
    await page.screenshot({
      path: join(screenshots, `review-receipts-${state}-${width}.png`),
    });
  }
}

try {
  for (const [width, height] of [
    [1440, 1000],
    [390, 844],
  ]) {
    const page = await browser.newPage({
      viewport: { width, height },
      locale: "zh-CN",
      timezoneId: "Asia/Shanghai",
    });
    collectPageErrors(page, errors);
    page.on("console", (message) => {
      if (message.type() === "warning") errors.push(message.text());
    });

    // Exercise the legacy message endpoint's receipt shape explicitly.
    await page.route(
      "**/api/v1/issues/*/messages?timeline=deliveries*",
      (route) => {
        const url = new URL(route.request().url());
        url.searchParams.delete("timeline");
        return route.continue({ url: url.toString() });
      },
    );

    await page.goto(`${url}/issues/${parent}`);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    await page
      .getByRole("heading", { name: `#${parent} 示例项目上手指南` })
      .waitFor();
    assert.equal(await page.title(), "Tend");
    assert.equal(await page.locator("vite-error-overlay").count(), 0);

    const parentNew = summary(page, 2, "Laurel", parent);
    await parentNew.waitFor();
    const parentDetails = parentNew.locator("..");
    assert.equal(await parentDetails.getAttribute("open"), null);
    assert.equal(
      await parentDetails
        .locator(".issue-review-comment-body")
        .first()
        .isVisible(),
      false,
    );
    await page.getByRole("button", { name: "读取更早的消息" }).click();
    await summary(page, 1, "Laurel", parent).waitFor();
    const childOld = summary(page, 1, "Cedar", child);
    await childOld.waitFor();
    assert(
      await childOld.evaluate(
        (element) =>
          element.closest(".run-row").id === "message-child-old" &&
          element
            .closest(".issue-review-receipts")
            .nextElementSibling.classList.contains("run-heading"),
      ),
    );

    await parentNew.focus();
    await parentNew.press("Enter");
    await parentDetails.getByText("示例评审者", { exact: true }).waitFor();
    if (width === 1440) {
      assert.equal(await summary(page, 2, "Cedar", child).count(), 0);
      const response = await fetch(`${url}/api/v1/runners/fixture/sync`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
        },
        body: followup,
      });
      assert.equal(response.status, 200);
      assert.deepEqual((await response.json()).confirmed_runs, [
        "child-new-started",
        "child-new-stopped",
      ]);
    }
    await summary(page, 2, "Cedar", child).waitFor();
    const childReply = page.locator(
      "#message-child-new-stopped .child-agent-preview",
    );
    await childReply.waitFor();
    assert.equal(
      await childReply.textContent(),
      "已在上手指南里补上首次启动和离线提示。",
    );
    assert(
      await parentDetails.getByText("示例评审者", { exact: true }).isVisible(),
    );
    assert.equal(await childOld.count(), 1);
    assert.equal(await page.locator(".issue-review-receipt").count(), 4);
    // A full reload restores the default disclosure state on the latest page.
    await page.reload();
    await parentNew.waitFor();
    assert.equal(await parentDetails.getAttribute("open"), null);
    assert.equal(await childOld.count(), 0);

    await page.goto(`${url}/issues/${child}`);
    await page
      .getByRole("heading", { name: `#${child} 复核离线启动步骤` })
      .waitFor();
    const childNew = summary(page, 2, "Cedar", child);
    await childNew.waitFor();
    assert.equal(await page.locator(".issue-review-receipt").count(), 2);
    assert.equal(await page.locator(".issue-review-receipt[open]").count(), 0);
    await capture(page, "collapsed", width);

    await childNew.click();
    const details = childNew.locator("..");
    assert.equal(
      await details.getByRole("link", { name: "MR !73" }).getAttribute("href"),
      mr,
    );
    assert.equal(
      await details.getByRole("link", { name: "原评论" }).getAttribute("href"),
      `${mr}#fixture-comment`,
    );
    assert.equal(
      await details
        .getByRole("link", { name: `接收 Issue #${child}` })
        .getAttribute("href"),
      `/issues/${child}`,
    );
    assert.equal(
      await details.locator(".issue-review-comment-body").first().textContent(),
      inline,
    );
    assert.equal(
      await details.locator(".issue-review-comment-body example").count(),
      0,
    );
    const comments = details.locator(".issue-review-comments > li");
    assert.equal(
      await comments.first().locator("time").getAttribute("datetime"),
      "2026-11-30T13:22:51.000Z",
    );
    assert.equal(await comments.last().locator("time, a").count(), 0);
    assert.equal(await childOld.locator("..").getByText("确认收件").count(), 0);
    assert(await details.getByText("确认收件").isVisible());
    assert(
      await details.evaluate(
        (element) =>
          element.closest(".run-row").id === "message-child-new" &&
          element.closest(".run-row").nextElementSibling.id ===
            "message-child-new-stopped",
      ),
    );
    await capture(page, "expanded", width);
    await childNew.click();
    assert.equal(await details.getAttribute("open"), null);
    await page.close();
  }
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
