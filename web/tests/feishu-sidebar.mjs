import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

// Click between the main Chat and Feishu suggestions in the same document and
// compare the shared navigation at desktop, collapsed, and phone breakpoints.
const base = process.env.TEND_URL;
const output = process.env.TEND_SCREENSHOTS;
if (!base) throw new Error("Set TEND_URL to the locally served Web build.");
if (output) await mkdir(output, { recursive: true });
const now = Date.parse("2026-12-02T18:40:00+08:00") / 1000;
const activity = {
  seq: 2,
  issue_id: "issue-329",
  short_number: 329,
  issue_title: "校验签名",
  previous: "waiting",
  current: "running",
  changed_at: now,
};
const earlierActivity = {
  ...activity,
  seq: 1,
  issue_id: "issue-328",
  short_number: 328,
  issue_title: "准备验收",
  previous: "running",
  current: "completed",
  changed_at: now - 3600,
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
  const cases = [
    ...[1440, 1100, 1024, 900, 761, 760, 390].map((width) => ({ width })),
    { width: 1440, feishuFirst: true },
    { width: 900, feishuFirst: true },
  ];
  for (const { width, feishuFirst } of cases) {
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
    page.setDefaultTimeout(10000);
    const errors = [];
    collectPageErrors(page, errors);
    await page.clock.setFixedTime(now * 1000);
    await context.route("**/api/v1/**", async (route) => {
      const req = route.request();
      const { pathname, searchParams } = new URL(req.url());
      const json = (body) => route.fulfill({ json: body });
      if (pathname === "/api/v1/web/session")
        return route.fulfill({ status: 204 });
      if (pathname === "/api/v1/chats/main/messages")
        return json({ messages: [], next_before: null });
      if (pathname === "/api/v1/chats/main/notifications")
        return searchParams.get("before") === "2"
          ? json({ activities: [earlierActivity], next_before: null })
          : json({ activities: [activity], next_before: 2 });
      if (pathname === "/api/v1/issues/329/overview")
        return json({
          id: activity.issue_id,
          short_number: activity.short_number,
          title: activity.issue_title,
          stage: "running",
          objective: "核对测试包签名。",
          repo_ids: [],
          chat_id: "main",
          source_message_id: "",
          children: [],
          pulls: [],
          artifacts: [],
        });
      if (pathname === "/api/v1/issues/329/messages")
        return json({ messages: [], next_before: null });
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

    const online = page.locator('.sidebar .connection[data-online="true"]');
    const navLink = (href) =>
      page.locator(
        `${mobile ? ".phone-nav" : ".sidebar nav"} a[href="${href}"]`,
      );
    async function expectOneNotificationTrigger(route) {
      const visibleTriggers = page
        .getByRole("button", { name: "通知", exact: true })
        .filter({ visible: true });
      assert.equal(
        await visibleTriggers.count(),
        1,
        `${route} shows exactly one notification control at ${width}`,
      );
    }
    async function openMain() {
      await page.locator(".app.connected .lane.chat").waitFor();
      await page.waitForURL(base + "/");
      await online.waitFor({ state: "attached" });
      await expectOneNotificationTrigger("Chat");
    }
    async function openFeishu() {
      await page.waitForURL(base + "/feishu-suggestions");
      await page.getByRole("heading", { name: "飞书建议" }).waitFor();
      if (mobile) {
        await page.getByRole("region", { name: "群列表" }).waitFor();
      } else {
        await page.locator(".fs-detail").waitFor();
      }
      await online.waitFor({ state: "attached" });
      await expectOneNotificationTrigger("Feishu");
    }
    async function capture(label, withScreenshot = true) {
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
            lineHeight: computed.lineHeight,
            padding: computed.padding,
            borderRightColor: computed.borderRightColor,
          };
        };
        const visible = (element) =>
          !!element && element.getClientRects().length > 0;
        const sidebar = document.querySelector(".sidebar");
        const connection = sidebar?.querySelector(".connection");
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
          navPadding: style(nav)?.padding,
          brand: box(document.querySelector(".brand")),
          brandStyle: style(document.querySelector(".brand")),
          brandMark: box(document.querySelector(".brand-mark")),
          connection: {
            box: visible(connection) ? box(connection) : null,
            text: connection?.textContent,
          },
          createIssue: box(nav?.querySelector(".board-nav-create")),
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
      if (output && label) {
        const name = `${label}-sidebar-${width}`;
        await writeFile(
          join(output, `${name}.json`),
          JSON.stringify(snapshot, null, 2),
        );
        if (withScreenshot)
          await page.screenshot({ path: join(output, `${name}.png`) });
      }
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
        after.brandStyle,
        before.brandStyle,
        `${stage} brand style at ${width}`,
      );
      assert.equal(
        after.navPadding,
        before.navPadding,
        `${stage} nav padding at ${width}`,
      );
      assert.deepEqual(
        after.brandMark,
        before.brandMark,
        `${stage} brand mark at ${width}`,
      );
      assert.deepEqual(
        after.connection,
        before.connection,
        `${stage} connection at ${width}`,
      );
      assert.deepEqual(
        after.createIssue,
        before.createIssue,
        `${stage} create issue button at ${width}`,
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
        assert.ok(after.connection.box, `connection stays visible at ${width}`);
        assert.notEqual(
          after.feishuLabelDisplay,
          "none",
          `Feishu label stays visible at ${width}`,
        );
      } else {
        assert.equal(after.sidebar.width, 64, `collapsed rail at ${width}`);
        assert.equal(
          after.connection.box,
          null,
          `connection stays hidden at ${width}`,
        );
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
      await panel.getByText("已接续", { exact: true }).waitFor();
      await panel.getByRole("button", { name: "关闭", exact: true }).click();
      await panel.waitFor({ state: "hidden" });
    }

    await page.goto(base + (feishuFirst ? "/feishu-suggestions" : "/"));
    await (feishuFirst ? openFeishu() : openMain());
    assert.equal(await page.title(), "Tend");
    const probe = await page.evaluate(() => {
      globalThis.__feishuSidebarProbe = `probe-${Math.random()}`;
      return globalThis.__feishuSidebarProbe;
    });

    if (feishuFirst) {
      const direct = await capture("feishu-direct");
      assert.equal(direct.links.feishu.current, "page");
      await navLink("/").click();
      await openMain();
      const switched = await capture("main-from-feishu");
      expectNavigationStable(direct, switched, "from direct Feishu to Chat");
      assert.equal(switched.links.chat.current, "page");
      await navLink("/feishu-suggestions").click();
      await openFeishu();
      const returned = await capture("feishu-return");
      expectNavigationStable(direct, returned, "back to direct Feishu");
      assert.equal(returned.links.feishu.current, "page");

      // The rail collapses responsively, without a manual toggle.
      await page.setViewportSize({
        width: width === 1440 ? 900 : 1440,
        height: 900,
      });
      const resized = await capture();
      assert.equal(resized.sidebar.width, width === 1440 ? 64 : 288);
      assert.equal(resized.feishuLabelDisplay === "none", width === 1440);
      assert.equal(resized.connection.box === null, width === 1440);
      assert.equal(resized.links.feishu.current, "page");
      await page.setViewportSize({ width, height: 900 });
      expectNavigationStable(direct, await capture(), "after viewport resize");

      const trigger = page
        .locator(".fs-intro-notice")
        .getByRole("button", { name: "通知" });
      const panel = page.getByRole("region", { name: "工作通知" });
      await trigger.press("Enter");
      const next = panel.getByRole("button", { name: "读取更早的通知" });
      await next.click();
      const older = panel.getByRole("link", { name: "#328 准备验收" });
      await older.waitFor();
      assert.deepEqual(
        await panel
          .locator(".activity > a")
          .filter({ visible: true })
          .allTextContents(),
        ["#329 校验签名", "#328 准备验收"],
        `loading older notifications keeps the newest activity first at ${width}`,
      );
      await panel.getByText("执行完成", { exact: true }).waitFor();
      await next.waitFor({ state: "hidden" });
      await capture("feishu-notifications");
      await older.press("Escape");
      await panel.waitFor({ state: "hidden" });
      assert.equal(
        await trigger.evaluate((element) => element === document.activeElement),
        true,
      );
      await trigger.press("Enter");
      await panel.getByRole("link", { name: "#329 校验签名" }).click();
      await page.waitForURL(base + "/issues/329");
      await page.getByRole("heading", { name: "#329 校验签名" }).waitFor();
      await panel.waitFor({ state: "hidden" });
      assert.equal(
        await page.evaluate(() => globalThis.__feishuSidebarProbe),
        probe,
      );
      assert.deepEqual(errors, []);
      await context.close();
      continue;
    }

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
    }
    if (width === 1440 || width === 900) {
      // The shell has switched routes but the lazy page stylesheet has not
      // arrived. Measure that intermediate state before opening the gate.
      const stylesheet = /\/assets\/FeishuSuggestions-[^/]+\.css$/;
      const release = Promise.withResolvers();
      await context.route(stylesheet, async (route) => {
        await release.promise;
        await route.continue();
      });
      try {
        await Promise.all([
          page.waitForRequest(stylesheet),
          navLink("/feishu-suggestions").click(),
        ]);
        await page
          .locator(
            '.sidebar a[href="/feishu-suggestions"][aria-current="page"]',
          )
          .waitFor();
        assert.equal(await page.locator(".fs-page").count(), 0);
        const pending = await capture("feishu-css-pending", false);
        expectNavigationStable(main, pending, "before Feishu stylesheet");
      } finally {
        release.resolve();
      }
    } else {
      await navLink("/feishu-suggestions").click();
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
      assert.equal(
        feishu.notifications.intro,
        false,
        "desktop notification stays hidden on phones",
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

    await navLink("/").click();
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
