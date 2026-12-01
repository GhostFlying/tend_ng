import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: output,
} = process.env;
assert(url && token && output);
await mkdir(output, { recursive: true });
const browser = await chromium.launch({ args: ["--no-proxy-server"] });

try {
  for (const width of [1440, 390, 320]) {
    const mobile = width < 760;
    const page = await browser.newPage({
      viewport: { width, height: mobile ? 844 : 900 },
      hasTouch: mobile,
      isMobile: mobile,
      colorScheme: "light",
    });
    const errors = [];
    collectPageErrors(page, errors);
    const path = "/api/v1/agents/implementation-usage";
    const calls = [];
    page.on("request", (request) => {
      const parsed = new URL(request.url());
      if (parsed.pathname === path) calls.push(parsed);
    });
    await page.goto(url + "/agents");
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    await page.getByRole("tab", { name: "派发统计" }).waitFor();
    assert.equal(await page.title(), "Tend");
    assert.equal(page.url(), url + "/agents");
    assert.equal(await page.locator("vite-error-overlay").count(), 0);
    assert.equal(calls.length, 0);
    await page.getByRole("tab", { name: "派发统计" }).click();
    const trigger = page.getByRole("button", {
      name: "追加后重新委派 · 2 次",
    });
    await trigger.waitFor();
    assert.equal(calls.length, 1);
    assert(
      await page
        .getByText("无法确认来源的历史不计入。", { exact: false })
        .isVisible(),
    );
    const result = page.waitForResponse((response) => {
      const parsed = new URL(response.url());
      return (
        parsed.pathname === path &&
        parsed.searchParams.get("source") === "additional"
      );
    });
    await trigger.click();
    const response = await result;
    assert.equal(response.status(), 200);
    const snapshot = await response.json();
    const detail = page.getByRole("region", { name: "追加后重新委派" });
    const raised = detail.getByRole("listitem").filter({ hasText: "已上调" });
    await raised.waitFor();
    assert.equal(await detail.getByRole("listitem").count(), 2);
    assert(await detail.getByText("档位顺序未知").isVisible());
    assert(
      await raised
        .getByText("implementation-economy", { exact: true })
        .isVisible(),
    );
    assert(
      await raised
        .getByText("implementation-complex", { exact: true })
        .isVisible(),
    );
    assert(
      await detail
        .getByRole("heading")
        .evaluate((node) => node === document.activeElement),
    );
    const geometry = await page.evaluate(() => [
      document.defaultView.innerWidth,
      document.documentElement.scrollWidth,
      document.querySelector(".implementation-usage").scrollWidth,
      document.querySelector(".implementation-usage").clientWidth,
    ]);
    assert.deepEqual(geometry, [width, width, geometry[3], geometry[3]]);
    assert.equal(
      calls[1].searchParams.get("through"),
      String(snapshot.window.through),
    );
    const original = raised.getByRole("link", { name: /^原 Issue/ });
    const child = raised.getByRole("link", { name: /^接手 Issue/ });
    if (width !== 320) {
      await page.screenshot({
        path: join(
          output,
          `additional-work-${mobile ? "phone" : "desktop"}.png`,
        ),
      });
    }
    const navigation = await Promise.all([
      original.getAttribute("href"),
      child.getAttribute("href"),
    ]);
    await detail.getByRole("button", { name: "收起" }).click();
    assert(await trigger.evaluate((node) => node === document.activeElement));
    await page.getByRole("button", { name: "全部", exact: true }).click();
    await trigger.click();
    await detail
      .getByRole("link", { name: "接手 Issue", exact: false })
      .first()
      .waitFor();
    for (const href of navigation) {
      const link = detail.locator(`a[href="${href}"]`).first();
      await link.click();
      await page.waitForURL(new URL(href, url).href);
      await page
        .getByRole("heading", {
          name: /整理工作区清理记录|补齐共享工作区的删除对账/,
        })
        .first()
        .waitFor();
      await page.goBack();
      await detail.waitFor();
    }
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log(
    "PASS actual Agents renders at 1440/390/320 px, lazy load, snapshot/ranges, focus, both Issue links, and no horizontal overflow or page errors",
  );
} finally {
  await browser.close();
}
