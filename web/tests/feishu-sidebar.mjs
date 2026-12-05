import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";

// Click between the main Chat and Feishu suggestions in the same document and
// compare the shared navigation at desktop, collapsed, and phone breakpoints.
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

    async function openMain() {
      await page.locator(".app.connected .lane.chat").waitFor();
    }
    async function openFeishu() {
      await page.locator(".fs-page").waitFor();
      if (mobile) {
        await page.getByRole("region", { name: "群列表" }).waitFor();
      } else {
        await page.locator(".fs-detail").waitFor();
      }
    }
    async function capture(label) {
      const snapshot = await page.evaluate(() => {
        const box = (element) => {
          if (!element) return null;
          const rect = element.getBoundingClientRect();
          const round = (value) => Math.round(value * 10) / 10;
          return {
            x: round(rect.x),
            y: round(rect.y),
            width: round(rect.width),
            height: round(rect.height),
          };
        };
        const style = (element) => {
          if (!element) return null;
          const computed = globalThis.getComputedStyle(element);
          return {
            fontSize: computed.fontSize,
            fontWeight: computed.fontWeight,
            borderRightColor: computed.borderRightColor,
          };
        };
        const visible = (element) =>
          !!element && element.getClientRects().length > 0;
        const sidebar = document.querySelector(".sidebar");
        const nav = sidebar?.querySelector("nav");
        const link = (selector) => ({
          box: box(nav?.querySelector(selector)),
          style: style(nav?.querySelector(selector)),
          current: nav?.querySelector(selector)?.getAttribute("aria-current"),
        });
        const phone = document.querySelector(".phone-nav");
        const labelDisplay = (selector) => {
          const label = nav?.querySelector(`${selector} span`);
          return label ? globalThis.getComputedStyle(label).display : null;
        };
        return {
          probe: globalThis.__feishuSidebarProbe,
          overflow:
            document.documentElement.scrollWidth -
            document.documentElement.clientWidth,
          sidebar: box(sidebar),
          sidebarBackground: sidebar
            ? globalThis.getComputedStyle(sidebar).backgroundColor
            : null,
          sidebarDisplay: sidebar
            ? globalThis.getComputedStyle(sidebar).display
            : null,
          brand: box(document.querySelector(".brand")),
          brandMark: box(document.querySelector(".brand-mark")),
          navOrder: nav
            ? [...nav.children].map((element) => {
                if (element.matches(".board-nav-row")) return "board-row";
                if (element.matches(".resource-nav")) return "resources";
                return (
                  element.getAttribute("aria-label") ||
                  element.textContent.trim()
                );
              })
            : [],
          links: {
            chat: link('a[href="/"]'),
            board: link(".board-nav-row > a"),
            feishu: link('a[href="/feishu-suggestions"]'),
            maintenance: link('a[href="/maintenance-suggestions"]'),
            schedules: link('.resource-nav a[href="/schedules"]'),
          },
          resources: box(nav?.querySelector(".resource-nav")),
          feishuLabelDisplay: labelDisplay('a[href="/feishu-suggestions"]'),
          maintenanceLabelDisplay: labelDisplay(
            'a[href="/maintenance-suggestions"]',
          ),
          phoneItems: phone
            ? [...phone.children].map((element) => ({
                label:
                  element.getAttribute("aria-label") ||
                  element.textContent.trim(),
                box: box(element),
                current: element.getAttribute("aria-current"),
              }))
            : [],
          phoneDisplay: phone
            ? globalThis.getComputedStyle(phone).display
            : null,
          notifications: {
            header: visible(
              document.querySelector(
                '.header-actions button[aria-label="通知"]',
              ),
            ),
            intro: visible(
              document.querySelector(
                '.fs-intro-notice button[aria-label="通知"]',
              ),
            ),
            phone: visible(
              document.querySelector('.phone-nav button[aria-label="通知"]'),
            ),
          },
        };
      });
      if (output)
        await page.screenshot({
          path: join(output, `${label}-sidebar-${width}.png`),
        });
      return snapshot;
    }
    function expectNavigationStable(before, after, stage) {
      assert.equal(after.probe, before.probe, `same document at ${width}`);
      assert.equal(after.overflow, 0, `no page overflow at ${width}`);
      assert.deepEqual(
        after.sidebar,
        before.sidebar,
        `${stage} sidebar at ${width}`,
      );
      assert.equal(
        after.sidebarBackground,
        before.sidebarBackground,
        `${stage} sidebar background at ${width}`,
      );
      assert.deepEqual(after.brand, before.brand, `${stage} brand at ${width}`);
      assert.deepEqual(
        after.brandMark,
        before.brandMark,
        `${stage} brand mark at ${width}`,
      );
      assert.deepEqual(
        after.navOrder,
        before.navOrder,
        `${stage} navigation order at ${width}`,
      );
      for (const name of [
        "chat",
        "board",
        "feishu",
        "maintenance",
        "schedules",
      ]) {
        assert.deepEqual(
          after.links[name].box,
          before.links[name].box,
          `${stage} ${name} entry stays put at ${width}`,
        );
        assert.deepEqual(
          after.links[name].style,
          before.links[name].style,
          `${stage} ${name} entry keeps its type at ${width}`,
        );
      }
      assert.deepEqual(
        after.resources,
        before.resources,
        `${stage} resource area at ${width}`,
      );
      assert.deepEqual(
        after.phoneItems.map(({ label, box }) => ({ label, box })),
        before.phoneItems.map(({ label, box }) => ({ label, box })),
        `${stage} phone navigation at ${width}`,
      );
      if (mobile) {
        assert.equal(
          after.phoneItems.length,
          5,
          `notification stays in phone navigation at ${width}`,
        );
        assert.equal(after.sidebarDisplay, "none", "mobile rail is hidden");
        assert.equal(
          after.phoneDisplay,
          "flex",
          "phone navigation is available",
        );
      } else if (width >= 1024) {
        assert.equal(after.sidebar.width, 288, `wide rail at ${width}`);
        assert.notEqual(
          after.feishuLabelDisplay,
          "none",
          `Feishu label stays visible at ${width}`,
        );
      } else {
        assert.equal(after.sidebar.width, 64, `collapsed rail at ${width}`);
        assert.equal(
          after.feishuLabelDisplay,
          "none",
          `Feishu label collapses at ${width}`,
        );
        assert.equal(
          after.maintenanceLabelDisplay,
          "none",
          `maintenance label collapses at ${width}`,
        );
        assert.ok(
          after.brandMark.x + after.brandMark.width <= 64,
          `brand stays inside the rail at ${width}`,
        );
      }
    }
    async function expectNotificationPopover(trigger, panel) {
      await trigger.click();
      await panel.waitFor();
      const rect = await panel.boundingBox();
      assert.ok(rect, "notification popover is visible");
      assert.ok(rect.x >= 0 && rect.x + rect.width <= width + 1);
      assert.ok(rect.y >= 0 && rect.y + rect.height <= 900 + 1);
      const activityLink = panel.locator(".activity > a").first();
      await activityLink.waitFor();
      assert.equal(await activityLink.getAttribute("href"), "/issues/329");
      await trigger.click();
    }

    await page.goto(base + "/");
    await openMain();
    const probe = await page.evaluate(() => {
      globalThis.__feishuSidebarProbe = `probe-${Math.random()}`;
      return globalThis.__feishuSidebarProbe;
    });
    await page.waitForTimeout(100);
    const main = await capture("main");
    assert.equal(main.probe, probe, "probe survives the first measurement");
    if (mobile) {
      assert.equal(
        main.notifications.phone,
        true,
        "phone notification is visible",
      );
      await expectNotificationPopover(
        page.locator('.phone-nav button[aria-label="通知"]'),
        page.locator(".phone-nav .notifications"),
      );
      await page.locator('.phone-nav a[href="/feishu-suggestions"]').click();
    } else {
      assert.equal(
        main.notifications.header,
        true,
        "header notification is visible",
      );
      await expectNotificationPopover(
        page.locator('.header-actions button[aria-label="通知"]'),
        page.locator(".header-actions .notifications"),
      );
      await page
        .locator('.sidebar nav > a[href="/feishu-suggestions"]')
        .click();
    }
    await openFeishu();
    const feishu = await capture("feishu");
    expectNavigationStable(main, feishu, "feishu");
    if (mobile) {
      assert.equal(
        main.phoneItems.find((entry) => entry.current === "page")?.label,
        "主对话",
        "main Chat starts current in phone navigation",
      );
      assert.equal(
        feishu.phoneItems.find((entry) => entry.current === "page")?.label,
        "飞书建议",
        "Feishu is current in phone navigation",
      );
    } else {
      assert.equal(feishu.links.chat.current, null, "main Chat is not current");
      assert.equal(
        feishu.links.feishu.current,
        "page",
        "Feishu entry is current",
      );
      assert.equal(main.links.chat.current, "page", "main Chat starts current");
      assert.equal(
        main.links.feishu.current,
        null,
        "Feishu entry starts inactive",
      );
    }
    assert.equal(feishu.overflow, 0, `Feishu page has no overflow at ${width}`);
    if (mobile) {
      assert.equal(
        feishu.notifications.phone,
        true,
        "phone notification remains",
      );
      await expectNotificationPopover(
        page.locator('.phone-nav button[aria-label="通知"]'),
        page.locator(".phone-nav .notifications"),
      );
    } else {
      for (const name of ["飞书建议", "维护建议"]) {
        assert.equal(
          await page.getByRole("link", { name, exact: true }).count(),
          1,
          `${name} keeps an accessible name at ${width}`,
        );
      }
      assert.equal(
        feishu.notifications.intro,
        true,
        "Feishu notification is visible",
      );
      assert.equal(
        feishu.notifications.header,
        false,
        "header action is not duplicated",
      );
      await expectNotificationPopover(
        page.locator('.fs-intro-notice button[aria-label="通知"]'),
        page.locator(".fs-intro-notice .notifications"),
      );
      const detail = await page.locator(".fs-detail").evaluate((element) => ({
        width: element.getBoundingClientRect().width,
        overflow: element.scrollWidth - element.clientWidth,
      }));
      assert.ok(detail.width > 0, "group detail keeps its width");
      assert.equal(detail.overflow, 0, `detail fits at ${width}`);
      const feed = await page.locator(".fs-feed").boundingBox();
      assert.ok(feed?.width > 0, "group list keeps its width");
    }

    await page.getByRole("button", { name: "更多扫描设置" }).click();
    const menu = page.locator(".fs-menu");
    await menu.waitFor();
    const menuBox = await menu.boundingBox();
    assert.ok(menuBox, "scan menu is visible");
    assert.ok(menuBox.x >= 0 && menuBox.x + menuBox.width <= width + 1);
    await page.getByRole("button", { name: "更多扫描设置" }).click();

    if (mobile) {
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

    if (mobile) {
      await page.locator('.phone-nav a[href="/"]').click();
    } else {
      await page.locator('.sidebar nav > a[href="/"]').click();
    }
    await openMain();
    const returned = await capture("main-return");
    expectNavigationStable(main, returned, "return");
    assert.equal(returned.probe, probe, "round trip stays in one document");
    assert.deepEqual(errors, []);
    await context.close();
  }
} finally {
  await browser.close();
}
console.log("Feishu sidebar same-document alignment verification passed.");
