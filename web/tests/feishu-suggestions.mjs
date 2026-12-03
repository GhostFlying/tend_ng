import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";

// Exercise the shipped page with the public HTTP contracts and sanitized group
// history. The Python/store suites separately exercise the real reader/DB.
const base = process.env.TEND_URL;
const output = process.env.TEND_SCREENSHOTS;
if (!base) throw new Error("Set TEND_URL to the locally served Web build.");
if (output) await mkdir(output, { recursive: true });
const now = Date.parse("2026-12-02T18:40:00+08:00") / 1000;
const group = {
  chat_id: "oc_apps",
  chat_name: "移动端测试协作与跨端发布验收联合沟通群",
  headline: "验证应用 B 的签名",
  mine_count: 2,
  waiting_count: 1,
  open_count: 3,
  source_at: now,
  last_assessed_at: now,
};
const second = {
  ...group,
  chat_id: "oc_weekly",
  chat_name: "发布周会",
  headline: "等待测试结果",
  mine_count: 0,
  open_count: 1,
  source_at: now - 3600,
};
const third = {
  ...group,
  chat_id: "oc_archive",
  chat_name: "历史项目",
  headline: "回归已验收",
  mine_count: 0,
  open_count: 0,
  source_at: now - 86400,
};
const evidence = [
  {
    id: "om_quota",
    sender: "经办人",
    text: "我按对照应用的 1 万台额度申请，生效后同步。",
    created_at: now - 1200,
    updated_at: now - 1200,
    href: "https://applink.feishu.cn/client/chat/open?openChatId=oc_apps&position=6",
  },
];
const firstItem = {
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
      text: "核对应用 B 两个测试包的签名和发布记录，确认每个渠道展示的版本与验收清单一致，并在协作群里补充设备型号、验证步骤和对应的截图，方便下一位同事复核。",
      assignee: "me",
      status: "open",
    },
    {
      id: "recheck",
      tracking: "mine",
      text: "在备用设备上重新安装测试版本，逐一检查首次启动、切换账号和恢复会话后的页面状态，将观察到的差异记录到验收表，并标明需要跟进的条目和下一次复查时间。",
      assignee: "me",
      status: "open",
    },
  ],
  evidence_ids: ["om_verify"],
  evidence: [
    {
      ...evidence[0],
      id: "om_verify",
      text: "应用 B 的测试包已准备好，请你帮忙确认一下签名。",
      href: "https://applink.feishu.cn/client/chat/open?openChatId=oc_apps&position=9",
    },
  ],
  ignored: false,
};
const quota = {
  id: "quota",
  revision: 3,
  title: "测试应用设备上限申请",
  background: "测试设备池已超过原有安装额度，需要扩容并对齐对照应用。",
  progress: "包名已确认，经办人将按 1 万台申请，尚待生效。",
  state: "waiting",
  todos: [
    {
      id: "package",
      text: "提供测试应用的包名",
      assignee: "me",
      status: "done",
    },
    {
      id: "apply",
      tracking: "waiting",
      owner_next_step: "验收扩容结果",
      text: "确认测试设备额度生效",
      assignee: "other",
      status: "open",
    },
  ],
  evidence_ids: ["om_quota"],
  evidence,
  ignored: false,
};
const old = {
  ...quota,
  revision: 1,
  progress: "先核对设备池的规模，再确定申请额度。",
  evidence: [],
};
const result = {
  operation_id: "handoff-op",
  request: {
    message_id: "test-message",
    status: "sent",
    generation: 1,
    error: null,
  },
};
const errors = [];
const browser = await chromium.launch({ channel: "chromium" });
try {
  for (const [name, viewport] of Object.entries({
    desktop: { width: 1440, height: 900 },
    mobile: { width: 390, height: 844 },
  })) {
    if (process.env.TEND_FEISHU_STAGE && process.env.TEND_FEISHU_STAGE !== name)
      continue;
    const mobile = name === "mobile";
    const context = await browser.newContext({
      viewport,
      isMobile: mobile,
      hasTouch: mobile,
      locale: "zh-CN",
      timezoneId: "Asia/Shanghai",
      colorScheme: "light",
    });
    const page = await context.newPage();
    if (process.env.TEND_FEISHU_BOARD) {
      await checkServerBoard(page, name, mobile);
      await context.close();
      continue;
    }
    await page.clock.setFixedTime(now * 1000);
    page.on("pageerror", (e) => errors.push(e.message));
    const ignored = new Set();
    const item = structuredClone(firstItem);
    const root = "/api/v1/feishu-suggestions";
    let handoff = false;
    const reads = [];
    await context.route("**/api/v1/**", async (route) => {
      const req = route.request();
      const { pathname, searchParams } = new URL(req.url());
      const get = req.method() === "GET";
      const json = (body) => route.fulfill({ json: body });
      if (pathname === "/api/v1/web/session")
        return route.fulfill({ status: 204 });
      if (pathname === "/api/v1/discussions") return json({ discussions: [] });
      if (pathname === "/api/v1/chats/main/notifications")
        return json({ activities: [], next_before: null });
      if (pathname === root + "/boards" && get) {
        const next = searchParams.has("before");
        return json({
          boards: (next ? [third] : [group, second]).filter(
            (g) => !ignored.has(g.chat_id),
          ),
          ignored_chats: [...ignored].map((chat_id) => ({
            chat_id,
            chat_name: group.chat_name,
          })),
          next_before: next ? null : "after-two",
          scan: { phase: "idle", last_success_at: now },
        });
      }
      if (pathname === root + "/ignored-chats" && !get) {
        const data = req.postDataJSON();
        if (data.ignored) ignored.add(data.chat_id);
        else ignored.delete(data.chat_id);
        return json(data);
      }
      if (pathname === root + "/boards/oc_weekly")
        return json({
          ...second,
          items: [],
          next_before: null,
          status: "idle",
        });
      if (pathname === root + "/boards/oc_apps") {
        const next = searchParams.has("before");
        return json({
          ...group,
          items: next
            ? [
                {
                  ...quota,
                  id: "retired",
                  title: "旧版测试包归档",
                  state: "done",
                  todos: [],
                },
              ]
            : [
                {
                  ...item,
                  handoffs: handoff
                    ? [{ revision: item.revision, handoff: result }]
                    : [],
                },
                quota,
              ],
          status: ignored.has(group.chat_id) ? "ignored" : "idle",
          next_before: next ? null : "after-items",
          gaps: [
            "page_incomplete",
            "message_unavailable:om_missing",
            "storage_unavailable",
            "permission_denied",
          ],
          assessment_usage: {
            input: "8440",
            cached: "6100",
            output: "420",
            rounds: [
              {
                attempt: "run-3",
                revision: 3,
                started_at: now,
                turn_confirmed: true,
                requests: 1,
                input: "8440",
                cached: "6100",
                output: "420",
              },
            ],
          },
        });
      }
      if (pathname === root + "/boards/oc_apps/items/quota" && get) {
        const all = [
          { revision: 3, body: quota },
          { revision: 1, body: old },
        ];
        const before = Number(searchParams.get("before_revision") || 4);
        const visible = all.filter((v) => v.revision < before);
        return json({
          ...quota,
          history: visible.slice(0, 1),
          history_next_before: visible.length > 1 ? visible[0].revision : null,
        });
      }
      if (pathname === root + "/boards/oc_apps/items/confirm/ignore") {
        const body = req.postDataJSON();
        assert.equal(body.revision, 2);
        item.ignored = body.ignored;
        for (const todo of item.todos)
          todo.tracking = body.ignored ? null : "mine";
        return json({});
      }
      if (pathname === root + "/boards/oc_apps/items/confirm/handoff") {
        assert.deepEqual(req.postDataJSON(), { revision: 2 });
        handoff = true;
        return json(result);
      }
      if (pathname.startsWith(root)) {
        reads.push(pathname);
        return route.fulfill({ status: 404 });
      }
      return json({});
    });
    await page.goto(base + "/feishu-suggestions");
    const list = page.getByRole("region", { name: "群列表" }),
      detail = page.getByRole("region", { name: "群看板" });
    const groupLink = list.getByRole("link", { name: /移动端测试协作/ });
    await groupLink.waitFor();
    assert.equal(await list.locator(".fs-row").count(), 2);
    await page.getByRole("button", { name: "全部群" }).click();
    if (mobile) await shot("list");
    await groupLink.click();
    await detail.getByRole("heading", { name: group.chat_name }).waitFor();
    const controls = detail.locator(".fs-board-controls");
    await controls.getByRole("button", { name: "静音", exact: true }).waitFor();
    await controls.getByRole("button", { name: "忽略此会话" }).waitFor();
    assert.equal(
      await detail.getByRole("button", { name: "群操作" }).count(),
      0,
    );
    const [titleBox, controlBox] = await Promise.all([
      detail.getByRole("heading", { name: group.chat_name }).boundingBox(),
      controls.boundingBox(),
    ]);
    assert.ok(titleBox && controlBox);
    assert.ok(
      controlBox.y >= titleBox.y + titleBox.height,
      "group actions wrap below a long title",
    );
    const mine = detail.getByRole("region", { name: firstItem.title });
    const rows = mine.locator(".fs-todos li");
    assert.equal(await rows.count(), 2);
    for (const row of await rows.all()) {
      const layout = await row.evaluate((li) => {
        const text = li.querySelector(".fs-todo-text");
        const range = document.createRange();
        range.selectNodeContents(text);
        const lines = [...range.getClientRects()];
        const marker = globalThis.getComputedStyle(li, "::before");
        const markerY =
          li.getBoundingClientRect().top +
          parseFloat(globalThis.getComputedStyle(li).borderTopWidth) +
          parseFloat(globalThis.getComputedStyle(li).paddingTop) +
          parseFloat(marker.marginTop) +
          parseFloat(marker.height) / 2;
        const actions = [...li.querySelector(".fs-todo-actions").children];
        return {
          aligned:
            lines.length > 1 &&
            lines.every((line) => Math.abs(line.left - lines[0].left) < 1),
          markerOnFirstLine:
            lines[0].top <= markerY && markerY <= lines[0].bottom,
          actionsBelow:
            actions.length === 3 &&
            actions.every((action) => {
              const box = action.getBoundingClientRect();
              return (
                box.top >= lines.at(-1).bottom &&
                box.left >= lines[0].left &&
                box.right <= li.getBoundingClientRect().right + 1
              );
            }),
        };
      });
      assert.deepEqual(layout, {
        aligned: true,
        markerOnFirstLine: true,
        actionsBelow: true,
      });
    }
    if (output)
      await mine.screenshot({ path: join(output, `feishu-todos-${name}.png`) });
    const waiting = detail
      .locator(".fs-items")
      .filter({ has: page.locator("summary", { hasText: "我在等" }) });
    await waiting.locator("summary").first().click();
    const itemPanel = detail.getByRole("region", { name: quota.title });
    assert.ok(await itemPanel.getByText(quota.progress).isVisible());
    const onlyAction = detail.locator(".fs-board > .fs-button");
    assert.equal(await onlyAction.count(), 1);
    assert.equal(
      await onlyAction.evaluate(
        (el) => globalThis.getComputedStyle(el).marginBottom,
      ),
      "18px",
    );
    const [onlyActionBox, usageBox] = await Promise.all([
      onlyAction.boundingBox(),
      detail.locator(".fs-usage").boundingBox(),
    ]);
    assert.ok(onlyActionBox && usageBox);
    assert.ok(
      Math.abs(usageBox.y - onlyActionBox.y - onlyActionBox.height - 18) <=
        0.75,
      "the final action keeps an 18px gap above usage",
    );
    await shot("board");
    const readGaps = detail.locator(".fs-read-gaps");
    const gapsSummary = readGaps.getByText("部分内容未读全", { exact: true });
    await gapsSummary.click();
    for (const reason of [
      "飞书返回的消息页不完整",
      "无法读取原文 om_missing",
      "本轮读取结果尚未保存",
      "当前飞书身份无权读取这部分内容。",
    ]) {
      await readGaps.getByText(reason, { exact: true }).waitFor();
    }
    await shot("read-gaps");
    await gapsSummary.click();
    if (output) {
      await detail.locator(".fs-usage").scrollIntoViewIfNeeded();
      await shot("board-bottom");
      await detail.locator(".fs-detail-head").first().scrollIntoViewIfNeeded();
    }
    await detail.getByRole("button", { name: "更多事项" }).click();
    await detail
      .locator(".fs-items > summary")
      .filter({ hasText: "已结束" })
      .click();
    await detail.getByRole("heading", { name: "旧版测试包归档" }).waitFor();
    assert.equal(
      await detail.locator(".fs-board > .fs-button").count(),
      0,
      "the all-groups view ends without an action button",
    );
    const [lastGroupBox, usageBox2] = await Promise.all([
      detail.locator(".fs-items").last().boundingBox(),
      detail.locator(".fs-usage").boundingBox(),
    ]);
    assert.ok(lastGroupBox && usageBox2);
    assert.ok(
      usageBox2.y - (lastGroupBox.y + lastGroupBox.height) <= 1,
      "usage keeps the existing list spacing when no action follows",
    );
    await itemPanel.getByText("飞书原文", { exact: false }).first().click();
    assert.equal(
      await itemPanel
        .getByRole("link", { name: "查看飞书原文 ↗" })
        .getAttribute("href"),
      evidence[0].href,
    );
    await detail
      .getByRole("button", { name: "仅同步整项到主对话" })
      .first()
      .click();
    await detail.getByRole("link", { name: "查看转交 ↗" }).waitFor();
    async function changeItem(ignore) {
      await detail
        .getByRole("button", { name: firstItem.title + "的操作" })
        .click();
      await detail
        .getByRole("button", { name: ignore ? "忽略此事项" : "恢复此事项" })
        .click();
    }
    await changeItem(true);
    await detail
      .locator(".fs-items > summary")
      .filter({ hasText: "已忽略" })
      .click();
    await changeItem(false);
    await detail.getByRole("button", { name: "忽略此会话" }).click();
    await page
      .getByRole("dialog")
      .getByRole("button", { name: "确认忽略会话" })
      .click();
    await detail.getByRole("button", { name: "恢复此会话" }).waitFor();
    await detail.getByRole("button", { name: "恢复此会话" }).click();
    await detail.getByRole("button", { name: "忽略此会话" }).waitFor();
    await detail.getByRole("button", { name: "忽略此会话" }).click();
    await page
      .getByRole("dialog")
      .getByRole("button", { name: "确认忽略会话" })
      .click();
    if (mobile) await page.getByRole("link", { name: "返回群列表" }).click();
    await groupLink.waitFor({ state: "hidden" });
    await page.getByRole("button", { name: "更多扫描设置" }).click();
    await page.getByRole("button", { name: "已忽略会话" }).click();
    await page.getByRole("button", { name: /恢复会话 移动端/ }).click();
    await page
      .getByRole("dialog")
      .getByRole("button", { name: "关闭" })
      .click();
    await groupLink.waitFor();
    await list.getByRole("button", { name: "更多会话" }).click();
    await list.getByRole("link", { name: /历史项目/ }).waitFor();
    await page.goto(
      base + "/feishu-suggestions?chat=oc_apps&item=quota&revision=1",
    );
    await detail.getByText(old.progress, { exact: true }).waitFor();
    assert.equal(
      await detail.getByText(quota.progress, { exact: true }).count(),
      0,
    );
    await page.goto(base + "/feishu-suggestions?id=old-card");
    await detail.getByRole("heading", { name: "旧版建议已清理" }).waitFor();
    await detail.getByRole("link", { name: "查看群看板" }).click();
    await groupLink.waitFor();
    await page.goto(base + "/feishu-suggestions?chat=oc_apps");
    await detail.getByRole("heading", { name: group.chat_name }).waitFor();
    const viewAll = detail.getByRole("button", {
      name: "查看群内全部事项",
    });
    await viewAll.waitFor();
    const actions = detail.locator(".fs-board > .fs-button");
    assert.equal(await actions.count(), 2);
    assert.deepEqual(
      await actions.evaluateAll((els) =>
        els.map((el) => globalThis.getComputedStyle(el).marginBottom),
      ),
      ["16px", "18px"],
      "only the final action receives the extra bottom margin",
    );
    const [viewAllBox, usageBox3] = await Promise.all([
      viewAll.boundingBox(),
      detail.locator(".fs-usage").boundingBox(),
    ]);
    assert.ok(viewAllBox && usageBox3);
    const gap = usageBox3.y - (viewAllBox.y + viewAllBox.height);
    assert.ok(
      Math.abs(gap - 18) <= 0.75,
      `last action keeps an 18px gap above usage, got ${gap}`,
    );
    if (mobile) {
      await page.goto(base + "/feishu-suggestions?chat=oc_weekly");
      await detail.getByRole("heading", { name: second.chat_name }).waitFor();
      const [titleBox, shortControlsBox] = await Promise.all([
        detail.getByRole("heading", { name: second.chat_name }).boundingBox(),
        detail.locator(".fs-board-controls").boundingBox(),
      ]);
      assert.ok(titleBox && shortControlsBox);
      assert.ok(
        shortControlsBox.y >= titleBox.y + titleBox.height,
        "short group actions stay below the title on mobile",
      );
    } else {
      for (const width of [1152, 1024]) {
        await page.setViewportSize({ width, height: 768 });
        await page.goto(base + "/feishu-suggestions?chat=oc_weekly");
        await detail.getByRole("heading", { name: second.chat_name }).waitFor();
        const shortControls = detail.locator(".fs-board-controls");
        await shortControls
          .getByRole("button", { name: "静音", exact: true })
          .waitFor();
        const head = detail.locator(".fs-detail-head").first();
        assert.equal(
          await head.evaluate((el) =>
            el.classList.contains("fs-board-head-stacked"),
          ),
          false,
          `short title stays unstacked at ${width}px`,
        );
        const [titleBox, controlsBox] = await Promise.all([
          detail.getByRole("heading", { name: second.chat_name }).boundingBox(),
          shortControls.boundingBox(),
        ]);
        assert.ok(titleBox && controlsBox);
        assert.ok(
          controlsBox.x >= titleBox.x + titleBox.width &&
            controlsBox.y < titleBox.y + titleBox.height,
          `short group actions stay beside the title at ${width}px`,
        );
      }
    }
    assert.deepEqual(reads, []);
    assert.ok(
      await page.evaluate(
        () =>
          document.documentElement.scrollWidth <=
          document.documentElement.clientWidth,
      ),
    );
    await context.close();
    async function shot(stage) {
      if (output)
        await page.screenshot({
          path: join(output, `feishu-board-${name}-${stage}.png`),
        });
    }
  }
} finally {
  await browser.close();
}
assert.deepEqual(errors, []);
console.log("Feishu group board desktop/mobile verification passed.");

async function checkServerBoard(page, name, mobile) {
  const chat = process.env.TEND_FEISHU_BOARD;
  const id = process.env.TEND_FEISHU_ITEM;
  const token = process.env.TEND_TOKEN;
  assert.ok(id && token);
  const headers = { Authorization: "Bearer " + token };
  const resource =
    base + "/api/v1/feishu-suggestions/boards/" + encodeURIComponent(chat);
  const response = await fetch(resource + "/items/" + encodeURIComponent(id), {
    headers,
  });
  assert.equal(response.status, 200);
  const item = await response.json();
  const board = await (await fetch(resource, { headers })).json();
  const path = "/feishu-suggestions?chat=" + encodeURIComponent(chat);
  await page.goto(base + "/feishu-suggestions");
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const row = page
    .getByRole("region", { name: "群列表" })
    .locator(`a[href="${path}"]`);
  await row.waitFor();
  await page.getByRole("button", { name: "更多扫描设置" }).click();
  await page.getByRole("button", { name: "群名排除规则" }).click();
  const rules = page.getByRole("dialog", { name: "群名排除规则" });
  await rules.getByLabel("群名关键词").fill("[样例].");
  await rules.getByRole("button", { name: "添加" }).click();
  await rules.getByRole("button", { name: "删除 [样例]." }).waitFor();
  await rules.getByLabel("匹配方式").selectOption("regex");
  await rules.getByLabel("群名正则").fill("[");
  await rules.getByRole("button", { name: "添加" }).click();
  await rules.getByRole("alert").filter({ hasText: "无效正则" }).waitFor();
  const pattern = "^演练群-[0-9]+$";
  await rules.getByLabel("群名正则").fill(pattern);
  await rules.getByRole("button", { name: "添加" }).click();
  const removeRegex = rules.getByRole("button", { name: "删除 " + pattern });
  await removeRegex.waitFor();
  if (output)
    await page.screenshot({
      path: join(output, "feishu-name-rules-" + name + ".png"),
    });
  await removeRegex.click();
  await rules.getByRole("button", { name: "删除 [样例]." }).click();
  await rules.getByText("尚未添加规则。").waitFor();
  await rules.getByRole("button", { name: "关闭" }).click();
  if (mobile && output)
    await page.screenshot({
      path: join(output, "feishu-server-mobile-list.png"),
    });
  await row.click();
  await page.goto(base + path + "&item=" + encodeURIComponent(id));
  const detail = page.getByRole("region", { name: "群看板" });
  await detail
    .getByRole("heading", { name: board.chat_name || chat, exact: true })
    .waitFor();
  const card = detail.getByRole("region", { name: item.title, exact: true });
  await card.getByRole("heading", { name: item.title, exact: true }).waitFor();
  if (item.todos.length)
    await card.getByText(item.todos[0].text, { exact: true }).waitFor();
  if (item.evidence.length) {
    await card.locator(".fs-item-sources > summary").click();
    assert.equal(
      await card.locator(".fs-message a").first().getAttribute("href"),
      item.evidence[0].href,
    );
  }
  if (output) {
    await page.screenshot({
      path: join(output, "feishu-server-" + name + "-board.png"),
    });
    await detail.locator(".fs-usage").scrollIntoViewIfNeeded();
    await page.screenshot({
      path: join(output, "feishu-server-" + name + "-board-bottom.png"),
    });
  }
  await page.goto(
    base +
      path +
      "&item=" +
      encodeURIComponent(id) +
      "&revision=" +
      item.history.at(-1).revision,
  );
  const prior = item.history.at(-1);
  await detail
    .getByRole("heading", { name: prior.body.title, exact: true })
    .waitFor();
  assert.equal(
    await detail
      .locator(".fs-snapshot")
      .getByText(prior.body.progress, { exact: true })
      .count(),
    1,
  );
  await page.goto(base + path + "&item=" + encodeURIComponent(id));
  if (!mobile) {
    await detail.getByRole("button", { name: "静音", exact: true }).click();
    const menu = page.getByRole("dialog", { name: "群静音时长" });
    assert.deepEqual(
      await menu.locator(".fs-mute-options button").allTextContents(),
      ["1 小时", "2 小时", "4 小时", "8 小时", "1 天", "3 天", "7 天", "永久"],
    );
    await menu.getByRole("button", { name: "永久", exact: true }).click();
    await row.getByText("已永久静音").waitFor();
    await page.reload();
    await detail.getByRole("button", { name: "解除静音" }).click();
    await detail.getByRole("button", { name: "静音", exact: true }).waitFor();
  }
  const target = mobile ? "验收设备额度" : "等同事发来验收包";
  await card
    .getByRole("button", { name: "移出跟踪 " + target, exact: true })
    .click();
  const removed = card
    .locator("li")
    .filter({ has: page.getByText(target, { exact: true }) })
    .getByText("已手动移出跟踪");
  await removed.waitFor();
  await page.goto(base + "/feishu-suggestions");
  if (mobile) await row.waitFor({ state: "hidden" });
  else await row.waitFor();
  await page.goto(base + path + "&item=" + encodeURIComponent(id));
  await removed.waitFor();
  if (!mobile)
    await card.getByRole("button", { name: "移出跟踪 验收设备额度" }).waitFor();
}
