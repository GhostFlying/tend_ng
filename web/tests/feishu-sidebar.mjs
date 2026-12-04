import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";

// Compare the shared global sidebar on the main Chat and Feishu suggestions
// pages at the desktop, collapsed, and phone breakpoints.
const base = process.env.TEND_URL;
const output = process.env.TEND_SCREENSHOTS;
if (!base) throw new Error("Set TEND_URL to the locally served Web build.");
if (output) await mkdir(output, { recursive: true });
const now = Date.parse("2026-12-02T18:40:00+08:00") / 1000;
const activity = {
  seq: 1,
  issue_id: "issue-329",
  short_number: 329,
  issue_title: "校验签名",
  previous: "waiting",
  current: "running",
  changed_at: now,
};
const group = {
  chat_id: "oc_apps",
  chat_name: "移动端测试协作与跨端发布验收联合沟通群",
  headline: "验证应用 B 的签名",
  mine_count: 1,
  waiting_count: 0,
  open_count: 1,
  source_at: now,
  last_assessed_at: now,
};
const item = {
  id: "confirm",
  revision: 2,
  title: "验证应用 B 的签名",
  background: "测试包需要校验签名，设备才能正常安装。",
  progress: "发布同学已给出待验证的测试包。",
  state: "mine",
  todos: [
    {
      id: "verify",
      tracking: "mine",
      text: "核对应用 B 两个测试包的签名和发布记录。",
      assignee: "me",
      status: "open",
    },
  ],
  evidence_ids: [],
  evidence: [],
  ignored: false,
};
const browser = await chromium.launch();
try {
  for (const width of [1440, 1100, 1024, 900, 761, 760, 390]) {
    const mobile = width <= 760;
    const context = await browser.newContext({
      viewport: { width, height: 900 },
      isMobile: mobile,
      hasTouch: mobile,
      locale: "zh-CN",
      timezoneId: "Asia/Shanghai",
      colorScheme: "light",
    });
    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.clock.setFixedTime(now * 1000);
    await context.route("**/api/v1/**", async (route) => {
      const req = route.request();
      const { pathname } = new URL(req.url());
      const json = (body) => route.fulfill({ json: body });
      if (pathname === "/api/v1/web/session")
        return route.fulfill({ status: 204 });
      if (pathname === "/api/v1/chats/main/messages")
        return json({ messages: [], next_before: null });
      if (pathname === "/api/v1/chats/main/notifications")
        return json({ activities: [activity], next_before: null });
      if (pathname === "/api/v1/feishu-suggestions/boards")
        return json({
          boards: [group],
          ignored_chats: [],
          next_before: null,
          scan: { phase: "idle", last_success_at: now },
        });
      if (pathname === "/api/v1/feishu-suggestions/boards/oc_apps")
        return json({
          ...group,
          items: [item],
          next_before: null,
          status: "idle",
          gaps: [],
        });
      return json({});
    });

    async function open(path, selector) {
      await page.goto(base + path);
      await page.locator(selector).waitFor();
    }
    async function measure() {
      return page.evaluate(() => {
        const sidebar = document.querySelector(".sidebar");
        const navLabel = sidebar?.querySelector("nav a span");
        const noticeLabel = document.querySelector(
          ".fs-rail-notice .notifications-label",
        );
        const brandMark = document.querySelector(".brand-mark");
        const feed = document.querySelector(".fs-feed");
        const panel = document.querySelector(".fs-panel");
        const detail = document.querySelector(".fs-detail");
        const phone = document.querySelector(".phone-nav");
        const width = (element) =>
          Math.round(element?.getBoundingClientRect().width ?? 0);
        const display = (element) =>
          element ? globalThis.getComputedStyle(element).display : null;
        return {
          sidebarWidth: width(sidebar),
          sidebarDisplay: display(sidebar),
          navLabelDisplay: display(navLabel),
          noticeLabelDisplay: display(noticeLabel),
          brandMarkRight: Math.round(
            brandMark?.getBoundingClientRect().right ?? 0,
          ),
          feedWidth: width(feed),
          panelWidth: width(panel),
          detailWidth: width(detail),
          detailOverflow: detail ? detail.scrollWidth - detail.clientWidth : 0,
          phoneDisplay: display(phone),
          overflow:
            document.documentElement.scrollWidth -
            document.documentElement.clientWidth,
        };
      });
    }
    async function expectSteady(metrics) {
      assert.equal(metrics.overflow, 0, `no page overflow at ${width}`);
      if (width >= 1024) {
        assert.equal(metrics.sidebarWidth, 288, `wide rail at ${width}`);
        assert.notEqual(
          metrics.navLabelDisplay,
          "none",
          `nav labels stay visible at ${width}`,
        );
      } else if (!mobile) {
        assert.equal(metrics.sidebarWidth, 64, `collapsed rail at ${width}`);
        assert.equal(
          metrics.navLabelDisplay,
          "none",
          `nav labels collapse at ${width}`,
        );
        assert.ok(
          metrics.brandMarkRight <= 64,
          `brand stays inside the rail at ${width}`,
        );
      } else {
        assert.equal(metrics.sidebarDisplay, "none", "mobile rail is hidden");
        assert.equal(metrics.phoneDisplay, "flex", "phone nav is available");
      }
      if (!mobile) {
        for (const name of ["飞书建议", "维护建议"]) {
          assert.equal(
            await page.getByRole("link", { name, exact: true }).count(),
            1,
            `${name} keeps an accessible name at ${width}`,
          );
        }
      }
    }

    await open("/", ".app.connected .content");
    await expectSteady(await measure());

    await open(
      mobile ? "/feishu-suggestions" : "/feishu-suggestions?chat=oc_apps",
      ".fs-page",
    );
    const metrics = await measure();
    await expectSteady(metrics);
    assert.equal(metrics.detailOverflow, 0, `detail fits at ${width}`);
    if (!mobile) {
      assert.ok(metrics.feedWidth > 0, "group list keeps its width");
      assert.ok(metrics.detailWidth > 0, "group detail keeps its width");
      assert.equal(
        metrics.noticeLabelDisplay === "none",
        width <= 1023,
        `notification label follows the rail at ${width}`,
      );
    }

    await page.getByRole("button", { name: "更多扫描设置" }).click();
    const menu = page.locator(".fs-menu");
    await menu.waitFor();
    const menuBox = await menu.boundingBox();
    assert.ok(menuBox, "scan menu is visible");
    assert.ok(menuBox.x >= 0 && menuBox.x + menuBox.width <= width + 1);
    await page.getByRole("button", { name: "更多扫描设置" }).click();

    if (!mobile) {
      await page.locator(".fs-rail-notice > button").click();
      const notifications = page.locator(".fs-rail-notice .notifications");
      await notifications.waitFor();
      const box = await notifications.boundingBox();
      assert.ok(box, "notification popover is visible");
      assert.ok(box.x >= metrics.sidebarWidth - 1);
      assert.ok(box.x + box.width <= width + 1);
      const activityLink = notifications.locator(".activity > a").first();
      await activityLink.waitFor();
      assert.equal(await activityLink.getAttribute("href"), "/issues/329");
      const activityLayout = await activityLink.evaluate((link) => {
        const style = globalThis.getComputedStyle(link);
        return {
          justifyContent: style.justifyContent,
          paddingLeft: style.paddingLeft,
        };
      });
      assert.equal(
        activityLayout.justifyContent,
        "start",
        `popover links keep their alignment at ${width}`,
      );
      assert.equal(
        activityLayout.paddingLeft,
        "14px",
        `popover links keep their inset at ${width}`,
      );
      await page.locator(".fs-rail-notice > button").click();
    } else {
      const list = page.getByRole("region", { name: "群列表" });
      await list.getByRole("link", { name: /移动端测试协作/ }).click();
      await page
        .getByRole("region", { name: "群看板" })
        .getByRole("heading", { name: group.chat_name })
        .waitFor();
      assert.equal(await list.isVisible(), false);
      await page.getByRole("link", { name: "返回群列表" }).click();
      await list.getByRole("link", { name: /移动端测试协作/ }).waitFor();
    }
    if (output)
      await page.screenshot({
        path: join(output, `feishu-sidebar-${width}.png`),
      });
    assert.deepEqual(errors, []);
    await context.close();
  }
} finally {
  await browser.close();
}
console.log("Feishu sidebar alignment verification passed.");
