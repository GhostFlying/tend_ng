import assert from "node:assert/strict";
import { join } from "node:path";
import { chromium } from "playwright";
import { isAnonymousSessionProbe } from "./console-errors.mjs";

const {
  TEND_URL: base,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: output,
  TEND_FEISHU_CARD: id,
  TEND_FEISHU_ALIAS: alias,
  TEND_FEISHU_PRIOR_CHAT: priorChat,
  TEND_FEISHU_PRIOR_MESSAGE: priorMessage,
  TEND_FEISHU_CACHED_DETAIL: cachedDetail,
  TEND_FEISHU_RELATIONSHIP: relationship,
  TEND_FEISHU_ROLES: roles,
  TEND_FEISHU_TOPIC: topic,
  TEND_FEISHU_EXPANDED: expanded,
  TEND_FEISHU_CHAT_RULE: chatRule,
  TEND_FEISHU_DESIGN: design,
  TEND_FEISHU_CLOCK: fixtureTime,
} = process.env;
const errors = [];
const browser = await chromium.launch({ channel: "chromium" });
try {
  for (const [name, viewport] of Object.entries({
    desktop: { width: 1440, height: 900 },
    mobile: { width: 390, height: 844 },
  })) {
    const mobile = name === "mobile";
    const context = await browser.newContext({
      viewport,
      isMobile: mobile,
      hasTouch: mobile,
      locale: "zh-CN",
      colorScheme: "light",
      timezoneId: "Asia/Shanghai",
    });
    const page = await context.newPage();
    if (fixtureTime) await page.clock.setFixedTime(Number(fixtureTime));
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("console", (message) => {
      if (
        message.type() === "error" &&
        !isAnonymousSessionProbe(message) &&
        !message.location().url.endsWith("/favicon.ico")
      ) {
        errors.push(message.text());
      }
    });
    await page.goto(base);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    await page
      .getByRole("navigation", { name: mobile ? "手机导航" : "主导航" })
      .getByRole("link", { name: "飞书建议" })
      .click();
    await page.waitForURL(`${base}/feishu-suggestions`);
    assert.equal(await page.title(), "Tend");
    await page
      .getByRole("heading", { name: "飞书建议", exact: true })
      .waitFor();
    const list = page.getByRole("region", { name: "建议列表" });
    const detail = page.getByRole("region", { name: "建议详情" });
    const sources = detail.locator(".fs-sources");
    const openSources = async () => {
      if ((await sources.getAttribute("open")) === null)
        await sources.locator("summary").click();
    };
    const action = async (label) => {
      await detail.getByRole("button", { name: "更多建议操作" }).click();
      await detail.getByRole("button", { name: label, exact: true }).click();
    };
    const back = page.getByRole("link", { name: "返回建议列表" });
    const header = await page.locator(".fs-intro").boundingBox();
    assert.equal(header.height, mobile ? 53 : 68);
    assert.equal(await page.locator(".content > .header").count(), 0);
    assert.equal(await detail.isVisible(), !mobile);
    if (design) {
      const link = list.getByRole("link", {
        name: /确认 Android 灰度是否扩大到 20%/,
      });
      await link.waitFor();
      assert.equal(await link.locator("time").innerText(), "11:42");
      const at = Number(fixtureTime) - 18 * 60_000;
      assert.equal(
        await link.locator("time").getAttribute("datetime"),
        new Date(at).toISOString(),
      );
      assert.equal(await list.locator(".fs-row").count(), 5);
      assert.deepEqual(await list.locator(".fs-group").allTextContents(), [
        "今天",
        "昨天",
      ]);
      if (mobile) {
        assert.equal(await page.locator(".phone-nav .phone-item").count(), 5);
        await shot(page, "approved-fixture-mobile-list");
        await link.click();
        await page.waitForURL(`${base}/feishu-suggestions?id=${design}`);
      } else {
        const left = await list.boundingBox();
        const right = await detail.boundingBox();
        assert.equal(Math.round(left.x), 204);
        assert.equal(Math.round(right.x), 624);
        assert.equal(Math.round(left.x + left.width), Math.round(right.x));
      }
      await detail
        .getByRole("heading", { name: "确认 Android 灰度是否扩大到 20%" })
        .waitFor();
      assert.equal(
        await detail.locator(".fs-byline time").getAttribute("datetime"),
        new Date(at).toISOString(),
      );
      const usage = detail.locator(".fs-usage");
      await usage
        .locator("summary")
        .getByText(/输入 8\.2k.*缓存 6\.1k.*输出 420/)
        .waitFor();
      assert.equal(await list.isVisible(), !mobile);
      assert.equal(await sources.getAttribute("open"), null);
      await shot(
        page,
        mobile ? "approved-fixture-mobile-detail" : "approved-fixture-desktop",
      );
      await openSources();
      assert.equal(await sources.locator(".fs-message").count(), 3);
      assert.ok(
        await sources
          .getByText("对比结果已补齐。你确认后我们再调比例。")
          .isVisible(),
      );
      await sources.locator("summary").click();
      await usage.locator("summary").click();
      assert.equal(await usage.locator("li").count(), 2);
      await shot(
        page,
        mobile
          ? "approved-fixture-mobile-rounds"
          : "approved-fixture-desktop-rounds",
      );
      if (mobile) {
        await back.click();
        await link.waitFor();
        assert.equal(await detail.isVisible(), false);
      }
      await context.close();
      continue;
    }
    if (chatRule) {
      const link = list.locator(`a[href="/feishu-suggestions?id=${chatRule}"]`);
      await link.click();
      await page.waitForURL(`${base}/feishu-suggestions?id=${chatRule}`);
      await action("忽略此会话");
      const confirm = detail.getByRole("button", { name: "确认忽略会话" });
      await confirm.waitFor();
      await shot(page, `feishu-ignore-chat-${name}`);
      await detail.getByRole("button", { name: "取消", exact: true }).click();
      await confirm.waitFor({ state: "hidden" });
      await action("忽略此会话");
      await confirm.click();
      await detail.getByText("会话已忽略", { exact: true }).waitFor();
      await detail.getByRole("link", { name: /查看.*主 Chat 转交/ }).waitFor();
      if (mobile) await back.click();
      else await page.goto(`${base}/feishu-suggestions`);
      await page.waitForURL(`${base}/feishu-suggestions`);
      await list.getByRole("link", { name: /请看正式包的新检查项/ }).waitFor();
      await link.waitFor({ state: "detached" });
      await page.getByRole("button", { name: "更多扫描设置" }).click();
      await page.getByRole("button", { name: "已忽略会话 (1)" }).click();
      const rules = page.getByRole("region", { name: "已忽略的会话" });
      await rules.getByText("oc_rule_muted", { exact: true }).waitFor();
      await shot(page, `feishu-ignored-chats-${name}`);
      await rules
        .getByRole("button", { name: /恢复会话.*oc_rule_muted/ })
        .click();
      await rules.getByText("没有已忽略的会话。").waitFor();
      await page
        .getByRole("dialog")
        .getByRole("button", { name: "关闭", exact: true })
        .click();
      await link.waitFor();
      await context.close();
      continue;
    }
    if (expanded) {
      await list.getByRole("button", { name: "已解决" }).click();
      await list
        .locator(`a[href="/feishu-suggestions?id=${expanded}"]`)
        .click();
      await page.waitForURL(`${base}/feishu-suggestions?id=${expanded}`);
      await detail
        .getByText("展开同秒的回复后，签字项齐全，已通过验收。", {
          exact: false,
        })
        .waitFor();
      await detail.getByRole("button", { name: "进展依据 1" }).click();
      const source = detail.locator(".fs-message:focus");
      assert.match(await source.innerText(), /验收凭据：签字项齐全。/);
      const jump = source.getByRole("link", { name: /飞书原文/ });
      const href = new URL(await jump.getAttribute("href"));
      assert.equal(href.pathname, "/client/thread/open");
      assert.equal(href.searchParams.get("openthreadid"), "omt_expandpos");
      assert.equal(href.searchParams.get("thread_position"), "9");
      await jump.scrollIntoViewIfNeeded();
      await shot(page, `feishu-expanded-source-${name}`);
      await context.close();
      continue;
    }
    if (topic) {
      await list.locator(`a[href="/feishu-suggestions?id=${topic}"]`).click();
      await page.waitForURL(`${base}/feishu-suggestions?id=${topic}`);
      await detail
        .getByText("此话题还未看到验收回复。", { exact: false })
        .waitFor();
      await openSources();
      await detail.getByText("在已查范围内未看到相关回复。").waitFor();
      assert.doesNotMatch(await detail.innerText(), /旧群聊验收/);
      await detail.getByRole("button", { name: "请求依据 2" }).click();
      await detail
        .locator(".fs-message:focus")
        .getByText("验收前先核对本次灰度版本。")
        .waitFor();
      await shot(page, `feishu-topic-scope-${name}`);
      await context.close();
      continue;
    }
    if (roles) {
      await list.locator(`a[href="/feishu-suggestions?id=${roles}"]`).click();
      await page.waitForURL(`${base}/feishu-suggestions?id=${roles}`);
      await detail.getByText("当前轮到你审批。", { exact: false }).waitFor();
      await detail.getByRole("button", { name: "请求依据 1" }).click();
      const source = detail.locator(".fs-message:focus");
      await source
        .getByText("@林星 负责发版，@林星 负责审批。", { exact: true })
        .waitFor();
      assert.doesNotMatch(
        await source.innerText(),
        /ou_fixture_owner|ou_same_name/,
      );
      await shot(page, `feishu-role-binding-${name}`);
      await context.close();
      continue;
    }
    if (relationship) {
      await list.getByRole("link", { name: /周二演示时间/ }).waitFor();
      assert.doesNotMatch(await list.innerText(), /新手册已发/);
      if (mobile) await shot(page, "feishu-relationship-mobile-list");
      await list.getByRole("button", { name: "仅知会" }).click();
      await list.getByRole("link", { name: /新手册已发/ }).waitFor();
      assert.doesNotMatch(await list.innerText(), /当前未见需要你操作/);
      await list.getByRole("button", { name: "已忽略" }).click();
      await list.getByRole("link", { name: /周四版对照表/ }).click();
      await page.waitForURL(`${base}/feishu-suggestions?id=${relationship}`);
      await detail
        .getByText("你已确认用毫秒，王文负责改表。", { exact: false })
        .waitFor();
      await openSources();
      await detail
        .getByText("未能核实 2 条直接回复对象或引用的原文。")
        .waitFor();
      await detail.getByRole("button", { name: "进展依据 1" }).click();
      const selectedSource = detail.locator(".fs-message:focus");
      assert.match(await selectedSource.innerText(), /小林（你）.*单位用毫秒/s);
      assert.match(
        await selectedSource
          .getByRole("link", { name: /飞书原文/ })
          .getAttribute("href"),
        /^https:\/\/applink\.feishu\.cn\//,
      );
      await page.locator(".fs-page").evaluate((pane) => pane.scrollTo(0, 0));
      await shot(page, `feishu-relationship-${name}`);
      await context.close();
      continue;
    }
    await list.getByRole("link", { name: /确认 Android 灰度窗口/ }).waitFor();
    if (mobile) await shot(page, "feishu-mobile-list");
    await list.getByRole("button", { name: "已解决" }).click();
    assert.match(await list.innerText(), /本地启动文档已补齐/);
    assert.doesNotMatch(await list.innerText(), /确认 Android 灰度窗口/);
    await list.getByRole("button", { name: "待查看" }).click();
    await list.getByRole("link", { name: /确认 Android 灰度窗口/ }).click();
    await page.waitForURL(`${base}/feishu-suggestions?id=${id}`);
    await detail
      .getByRole("heading", { name: "确认 Android 灰度窗口与回滚阈值" })
      .waitFor();
    assert.match(await detail.innerText(), /Android 12 和 15/);
    assert.match(await detail.innerText(), /来源消息/);
    assert.equal(await sources.getAttribute("open"), null);
    assert.equal(await list.isVisible(), !mobile);
    assert.equal(await back.isVisible(), mobile);
    const usage = detail.locator(".fs-usage");
    await usage
      .locator("summary")
      .getByText(/输入 8\.2k.*缓存 6\.1k.*输出 420/)
      .waitFor();
    await usage.locator("summary").click();
    const rounds = usage.locator("li");
    assert.equal(await rounds.count(), 2);
    for (const value of [
      /输入 3,100.*缓存 2,000.*输出 170/,
      /输入 5,100.*缓存 4,100.*输出 250/,
    ])
      await rounds.filter({ hasText: value }).waitFor();
    assert.doesNotMatch(await usage.innerText(), /\$|价格/);
    await shot(page, `feishu-usage-rounds-${name}`);
    await usage.locator("summary").click();
    await detail.getByRole("button", { name: "请求依据 1" }).click();
    await detail
      .locator(".fs-message:focus")
      .getByText(/今天能确认 Android 灰度窗口吗/)
      .waitFor();
    await detail.getByRole("button", { name: "请求依据 2" }).click();
    await detail
      .locator(".fs-message:focus")
      .getByText(/Android 发布排期/)
      .waitFor();
    assert.match(
      await detail.locator(".fs-message:focus").innerText(),
      /回复对象/,
    );
    assert.doesNotMatch(await detail.innerText(), /未能核实 .*直接回复对象/);
    await shot(page, `feishu-reference-${name}`);
    await page.locator(".fs-page").evaluate((pane) => pane.scrollTo(0, 0));
    assert.match(
      await detail
        .getByRole("link", { name: /飞书原文/ })
        .first()
        .getAttribute("href"),
      /^https:\/\/applink\.feishu\.cn\/client\/(chat|thread)\/open/,
    );
    assert.equal(
      await detail.getByRole("button", { name: "转交主 Chat" }).count(),
      1,
    );
    assert.equal(
      await detail.getByRole("button", { name: "带入讨论" }).count(),
      1,
    );
    await sources.locator("summary").click();
    await detail.evaluate((pane) => pane.scrollTo(0, 0));
    await shot(page, mobile ? "feishu-mobile-detail" : "feishu-desktop");
    await checkScanAndAssessment(page, detail, mobile);
    await detail.getByRole("button", { name: "带入讨论" }).click();
    await detail
      .getByLabel("选择已有讨论")
      .selectOption({ label: "已有的验收讨论" });
    await detail.getByRole("button", { name: "附到所选讨论" }).click();
    await page.waitForURL(/\/discussions\?chat=/);
    await page.getByRole("heading", { name: "已有的验收讨论" }).waitFor();
    await page.goBack();
    await action("忽略这条建议");
    await detail.getByText("已忽略", { exact: true }).waitFor();
    await action("恢复这条建议");
    await detail.getByText("需要你行动", { exact: true }).waitFor();
    if (mobile) {
      await back.click();
      await list.getByRole("link", { name: /确认 Android 灰度窗口/ }).waitFor();
      assert.ok(!(await detail.isVisible()));
      await list.getByRole("button", { name: "已解决" }).click();
      await list.getByRole("link", { name: /本地启动文档已补齐/ }).click();
      await detail
        .locator(".fs-usage summary")
        .getByText(/缓存 未知/)
        .waitFor();
      await detail.getByRole("button", { name: "转交主 Chat" }).click();
      const receipt = detail.getByRole("link", { name: /查看主 Chat 转交/ });
      await receipt.waitFor();
      const href = await receipt.getAttribute("href");
      assert.match(href, /^\/#message-[a-zA-Z0-9_-]+$/);
      await receipt.click();
      await page.waitForURL(base + href);
      await page.getByText(/飞书文档项已关闭，仅供主 Chat 参考/).waitFor();
      if (alias) {
        await page.goto(`${base}/feishu-suggestions?id=${alias}`);
        await detail
          .getByRole("heading", { name: "确认周五发布负责人" })
          .waitFor();
        assert.equal(
          await detail
            .getByRole("link", { name: /合并前材料.*主 Chat/ })
            .getAttribute("href"),
          `/#message-${priorMessage}`,
        );
        assert.equal(
          await detail
            .getByRole("link", { name: /继续讨论.*合并前材料/ })
            .getAttribute("href"),
          `/discussions?chat=${priorChat}`,
        );
        if (cachedDetail) {
          const stale = JSON.parse(cachedDetail);
          stale.evidence.assessment.headline = "分页已缓存的临时建议";
          if (stale.evidence.assessment.card)
            stale.evidence.assessment.card.request = "分页已缓存的临时建议";
          // Replay only the stale page. The detail request still goes to the
          // real Server and resolves its old ID to the current suggestion.
          await page.route(
            /\/api\/v1\/feishu-suggestions(?:\?.*)?$/,
            async (route) => {
              if (new URL(route.request().url()).searchParams.has("before")) {
                await route.fulfill({
                  json: { suggestions: [stale], next_before: null },
                });
                return;
              }
              const response = await route.fetch();
              const first = await response.json();
              first.suggestions = first.suggestions.filter(
                (item) => !item.aliases.includes(alias),
              );
              first.next_before = "cached-fixture";
              await route.fulfill({ json: first });
            },
          );
          await page.goto(`${base}/feishu-suggestions`);
          await list.getByRole("button", { name: "更多建议" }).click();
          await list
            .getByRole("link", { name: /分页已缓存的临时建议/ })
            .click();
          await detail
            .getByRole("heading", { name: "确认周五发布负责人" })
            .waitFor();
          assert.equal(
            await detail
              .getByRole("heading", { name: "分页已缓存的临时建议" })
              .count(),
            0,
          );
          await back.click();
          await list
            .getByRole("link", { name: /确认周五发布负责人/ })
            .waitFor();
          assert.equal(
            await list
              .getByRole("link", { name: /分页已缓存的临时建议/ })
              .count(),
            0,
          );
        }
      }
    }
    await page.unrouteAll({ behavior: "wait" });
    await context.close();
  }
} finally {
  await browser.close();
}
assert.deepEqual(errors, []);
console.log(
  "PASS Chromium desktop and 390px inbox, source/usage disclosures, scan and assessment states, attach, handoff, and ignore restoration",
);

async function checkScanAndAssessment(page, detail, mobile) {
  const scan = page.locator(".fs-scan");
  const button = scan.getByRole("button", { name: "扫描新消息" });
  if (mobile) await page.getByRole("link", { name: "返回建议列表" }).click();
  const before = await button.boundingBox();
  assert.ok(before);
  if (mobile)
    assert.equal(await scan.locator(".fs-scan-stamp").isVisible(), false);
  else await scan.getByText(/^上次扫描 /).waitFor();
  const feedUrl = "**/api/v1/feishu-suggestions";
  const detailUrl = `**/api/v1/feishu-suggestions/${id}`;
  let state;
  const modifyCard = (card) => {
    card.evidence.assessment = null;
    card.assessment_status = state === "failed" ? "failed" : "pending";
  };
  // Status branches are isolated from the fixture assessor's queue timing.
  await page.route(feedUrl, async (route) => {
    const response = await route.fetch();
    const feed = await response.json();
    modifyCard(feed.suggestions.find((item) => item.evidence.id === id));
    if (state === "pending") {
      feed.scan.phase = "failed";
      feed.scan.gap = "identity";
    }
    if (state === "unconfigured") feed.assessor = null;
    await route.fulfill({ response, json: feed });
  });
  await page.route(detailUrl, async (route) => {
    const response = await route.fetch();
    const card = await response.json();
    modifyCard(card);
    await route.fulfill({ response, json: card });
  });
  try {
    for (const [variant, copy] of [
      ["pending", "已收录，等待 Agent 分析。现在可以查看飞书原文。"],
      ["failed", "分析未成功，仍可查看飞书原文。"],
      ["unconfigured", "未配置分析 Agent，可查看飞书原文。"],
    ]) {
      state = variant;
      if (state === "pending") {
        await page.goto(`${base}/feishu-suggestions`);
        await page.getByText(/本机飞书身份不可用/).waitFor();
        assert.equal((await button.boundingBox()).width, before.width);
        await button.click({ trial: true });
        await shot(page, mobile ? "feishu-scan-390px" : "feishu-scan-desktop");
      }
      await page.goto(`${base}/feishu-suggestions?id=${id}`);
      await detail.getByText(copy, { exact: true }).waitFor();
      await detail.locator(".fs-sources summary").click();
      await detail
        .getByRole("link", { name: /飞书原文/ })
        .first()
        .waitFor();
    }
  } finally {
    await page.unroute(feedUrl);
    await page.unroute(detailUrl);
  }
  await page.reload();
  await detail
    .getByRole("heading", { name: "确认 Android 灰度窗口与回滚阈值" })
    .waitFor();
}

async function shot(page, name) {
  assert.ok(
    await page.evaluate(
      () =>
        document.documentElement.scrollWidth <=
        document.documentElement.clientWidth,
    ),
    `${name} horizontal overflow`,
  );
  assert.ok(
    await page
      .locator(".fs-page")
      .evaluate((pane) => pane.scrollWidth <= pane.clientWidth),
    `${name} horizontal overflow inside the Feishu page`,
  );
  await page.screenshot({ path: join(output, `${name}.png`), scale: "css" });
}
