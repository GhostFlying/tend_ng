import assert from "node:assert/strict";
import { createReadStream } from "node:fs";
import { mkdir, stat } from "node:fs/promises";
import { createServer } from "node:http";
import { dirname, extname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const dist = join(here, "..", "dist");
const screenshots = process.env.TEND_SCREENSHOTS;
const fixedNow = Date.parse("2026-11-30T15:59:59Z");
const at = (value) => Math.floor(Date.parse(value) / 1000);
const baseIssueTitle = "核对长消息时间和投递收件证据及";
let currentIssueTitle = baseIssueTitle;
let awaitingStart = false;
let mainChatNotModified = 0;
let mainChatOk = 0;
const longText = Array.from(
  { length: 60 },
  (_, index) =>
    `第 ${index + 1} 段长消息正文，用于验证滚动到中段后时间仍在当前可见范围内。`,
).join("\n\n");

const mainMessages = [
  {
    id: "main-today",
    text: "今天的用户发言。",
    author: "user",
    created_at: at("2026-11-30T01:09:00Z"),
    reply_to: null,
    router_state: "completed",
    router_error: null,
  },
  {
    id: "main-yesterday",
    text: "昨天的 Router 回复。",
    author: "router",
    created_at: at("2026-11-29T02:15:30Z"),
    reply_to: "main-today",
    router_state: null,
    router_error: null,
  },
  {
    id: "main-week",
    text: "一周内的 Router 回复。",
    author: "router",
    created_at: at("2026-11-27T01:30:00Z"),
    reply_to: "main-today",
    router_state: null,
    router_error: null,
    issue_ids: ["issue-217"],
    issue_numbers: [217],
  },
  {
    id: "main-old",
    text: `更早的交付。\n\n${longText}`,
    author: "router",
    created_at: at("2026-11-23T01:30:00Z"),
    reply_to: "main-today",
    router_state: null,
    router_error: null,
    artifacts: [
      {
        id: "artifact-guide",
        name: "guide.txt",
        bytes: 18,
        available: true,
      },
    ],
  },
  {
    id: "main-missing",
    text: "没有历史时间的旧消息。",
    author: "router",
    created_at: null,
    reply_to: "main-today",
    router_state: null,
    router_error: null,
  },
];

const issueMessages = [
  {
    id: "issue-dispatch",
    issue_id: "issue-217",
    short_number: 217,
    issue_title: "示例 Issue",
    kind: "dispatch",
    author: "router",
    text: "整理示例仓库的快速上手指南。",
    reply_to: null,
    run_id: null,
    source_message_id: "main-today",
    created_at: at("2026-11-30T01:10:00Z"),
    dispatch_provenance: { origin: "main_chat", agent_name: "Tend" },
  },
  {
    id: "issue-takeover",
    issue_id: "issue-217",
    short_number: 217,
    issue_title: "示例 Issue",
    kind: "takeover",
    author: "Birch",
    text: "",
    reply_to: null,
    run_id: null,
    source_message_id: null,
    created_at: at("2026-11-29T02:20:00Z"),
  },
  {
    id: "issue-run",
    issue_id: "issue-217",
    short_number: 217,
    issue_title: "示例 Issue",
    kind: "run",
    author: "Birch",
    text: "",
    reply_to: null,
    run_id: "run-1",
    source_message_id: null,
    created_at: at("2026-11-23T01:30:00Z"),
    review_comment_receipts: [
      {
        mr_number: 73,
        mr_url: "https://code.byted.org/example/guide/merge_requests/73",
        comments: [
          {
            input_id: "review-comment",
            body: "这段需要补上首次启动步骤。",
            display_name: "示例评审者",
            created_at: "2026-11-20T01:00:00Z",
            comment_url:
              "https://code.byted.org/example/guide/merge_requests/73#note",
          },
        ],
      },
    ],
  },
  {
    id: "issue-user",
    issue_id: "issue-217",
    short_number: 217,
    issue_title: "示例 Issue",
    kind: "user",
    author: "user",
    text: "请补上离线启动说明。",
    reply_to: null,
    run_id: null,
    source_message_id: "main-today",
    created_at: at("2026-11-22T00:00:00Z"),
  },
  {
    id: "issue-native",
    issue_id: "issue-217",
    short_number: 217,
    issue_title: "示例 Issue",
    kind: "agent",
    author: "Birch",
    text: "已补上首次启动和离线提示。",
    reply_to: "issue-user",
    run_id: "run-1",
    source_message_id: null,
    created_at: at("2026-11-27T03:00:00Z"),
    native_reply: { primary: "native", user_message_ids: ["issue-user"] },
  },
  {
    id: "issue-long-owner",
    issue_id: "issue-217",
    short_number: 217,
    issue_title: "示例 Issue",
    kind: "agent",
    author:
      "PlatformReleaseCompatibilityReviewOwnerForOfflineStartupAndNativeRuntimeIntegrationOnDesktopAndMobile",
    text: "长 Owner 名称的普通答复。",
    reply_to: null,
    run_id: "run-1",
    source_message_id: null,
    created_at: at("2026-11-22T01:00:00Z"),
    native_reply: { primary: "native", user_message_ids: [] },
  },
  {
    id: "issue-long",
    issue_id: "issue-217",
    short_number: 217,
    issue_title: "示例 Issue",
    kind: "agent",
    author: "Birch",
    text: `长消息中段。\n\n${longText}`,
    reply_to: null,
    run_id: "run-1",
    source_message_id: null,
    created_at: at("2026-11-23T01:30:00Z"),
  },
  {
    id: "issue-child",
    issue_id: "child-187",
    short_number: 187,
    issue_title: "子 Issue",
    kind: "agent",
    author: "Cedar",
    text: "子 Issue 的折叠摘要。",
    reply_to: null,
    run_id: "child-run",
    source_message_id: null,
    created_at: at("2026-11-30T02:00:00Z"),
    native_reply: { primary: "report", user_message_ids: [] },
  },
  {
    id: "issue-report",
    issue_id: "issue-217",
    short_number: 217,
    issue_title: "示例 Issue",
    kind: "agent",
    author: "Birch",
    text: "交付报告正文。",
    reply_to: null,
    run_id: "run-1",
    source_message_id: null,
    created_at: at("2026-11-29T04:00:00Z"),
    native_reply: { primary: "report", user_message_ids: [] },
  },
  {
    id: "issue-missing",
    issue_id: "issue-217",
    short_number: 217,
    issue_title: "示例 Issue",
    kind: "agent",
    author: "Birch",
    text: "没有历史时间的旧答复。",
    reply_to: null,
    run_id: "run-1",
    source_message_id: null,
    created_at: null,
    native_reply: { primary: "native", user_message_ids: [] },
  },
];

const issueOverview = {
  id: "issue-217",
  short_number: 217,
  title: baseIssueTitle,
  stage: "in_progress",
  owner_agent_id: "Birch",
  objective: "验证主 Chat 与 Issue 对话的按行时间。",
  repo_ids: ["tend_ng"],
  chat_id: "main",
  source_message_id: "main-today",
  children: [],
  pulls: [],
  artifacts: [],
  reports: [
    {
      report_id: "report-1",
      message_id: "report-message",
      created_at: at("2026-11-30T02:00:00Z"),
      text: "交付报告正文。",
      artifacts: [],
      history: [
        {
          report_id: "report-0",
          message_id: "issue-report-old",
          created_at: at("2026-11-19T02:00:00Z"),
          text: `旧版交付报告。\n\n${longText}`,
          artifacts: [],
        },
        {
          report_id: "report-missing",
          message_id: "issue-report-missing",
          created_at: null,
          text: "没有历史时间的旧版报告。",
          artifacts: [],
        },
      ],
    },
  ],
  decisions: [
    {
      message_id: "issue-user",
      text: "是否继续补充？",
      answered_at: at("2026-11-28T03:00:00Z"),
      reply: { attention_id: "attention-1", answer: "继续。" },
    },
    {
      message_id: "decision-pending",
      text: "是否发布？",
      reply: { attention_id: "attention-2", answer: null },
    },
  ],
  proposals: [],
};

const deliveryEntries = issueMessages.map((message, index) => ({
  seq: index + 1,
  recorded_ms: null,
  message_id: message.id,
  message_in_scope: true,
  aliases: [],
  event: null,
  approval: null,
  receipts: { receipts: [], next_after: null },
}));
deliveryEntries.push(
  {
    seq: 20,
    recorded_ms: null,
    message_id: null,
    message_in_scope: true,
    aliases: [],
    event: null,
    approval: {
      report_title: "历史报告",
      decision: {
        id: "approval-1",
        version: 1,
        decided_at: at("2026-11-25T03:00:00Z"),
      },
      issue_id: "issue-217",
      before_message_id: null,
    },
    receipts: { receipts: [], next_after: null },
  },
  {
    seq: 21,
    recorded_ms: at("2026-11-26T04:00:00Z") * 1000,
    message_id: null,
    message_in_scope: true,
    aliases: [],
    event: {
      kind: "attention_requested",
      source_issue: { id: "issue-217", number: 217, title: "示例 Issue" },
      source_task: "task-1",
      source_run: "run-1",
      fact: { question: "是否发布？" },
    },
    approval: null,
    receipts: { receipts: [], next_after: null },
  },
);

const pageFixture = {
  title: "Tend",
  issue_id: "issue-217",
  short_number: 217,
  chat_id: "main",
  awaiting_start: false,
  next_before: null,
  messages: issueMessages,
  delivery_entries: deliveryEntries,
};
const unstartedFixture = {
  title: "Tend",
  issue_id: "issue-217",
  short_number: 217,
  chat_id: "main",
  awaiting_start: true,
  next_before: null,
  messages: [
    {
      id: "unstarted-dispatch",
      issue_id: "issue-217",
      short_number: 217,
      issue_title: baseIssueTitle,
      kind: "dispatch",
      author: "router",
      text: `整理示例仓库的长说明。\n\n${longText}`,
      reply_to: null,
      run_id: null,
      source_message_id: "main-today",
      created_at: at("2026-11-23T01:30:00Z"),
      dispatch_provenance: { origin: "main_chat", agent_name: "Tend" },
    },
  ],
};

const mime = {
  ".css": "text/css; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".woff2": "font/woff2",
};

function serve(port) {
  return new Promise((resolve, reject) => {
    const server = createServer(async (request, response) => {
      const path = decodeURIComponent(
        new URL(request.url ?? "/", "http://127.0.0.1").pathname,
      );
      let file = join(dist, path);
      try {
        if (!(await stat(file)).isFile()) file = join(dist, "index.html");
      } catch {
        file = join(dist, "index.html");
      }
      response.setHeader(
        "Content-Type",
        mime[extname(file)] ?? "application/octet-stream",
      );
      createReadStream(file).on("error", reject).pipe(response);
    });
    server.listen(port, "127.0.0.1", () => resolve(server));
  });
}

async function opacity(locator) {
  return Number(
    await locator.evaluate(
      (element) =>
        element.ownerDocument.defaultView?.getComputedStyle(element).opacity,
    ),
  );
}

async function waitForOpacity(locator, expected) {
  const deadline = Date.now() + 2_000;
  while (Date.now() < deadline) {
    if ((await opacity(locator)) === expected) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  assert.equal(await opacity(locator), expected);
}

const OWN_TIME_SELECTOR =
  ":scope > .message-heading > .chat-time-slot > .chat-line-time, " +
  ":scope > .child-agent-reply > .child-agent-heading > .chat-time-slot > .chat-line-time, " +
  ":scope > .run-heading > .chat-time-slot > .chat-line-time, " +
  ":scope > .delivery-report-heading > .chat-time-slot > .chat-line-time, " +
  ":scope > .attention-recorded > .chat-time-slot > .chat-line-time, " +
  ":scope > .chat-time-slot > .chat-line-time";

async function ownTimeCount(locator) {
  return locator.evaluate(
    (element, selector) => element.querySelectorAll(selector).length,
    OWN_TIME_SELECTOR,
  );
}

async function assertNoOverlap(time, label) {
  const timeBox = await time.boundingBox();
  const labelBox = await label.boundingBox();
  assert(timeBox && labelBox);
  assert(
    timeBox.x + timeBox.width <= labelBox.x ||
      labelBox.x + labelBox.width <= timeBox.x ||
      timeBox.y + timeBox.height <= labelBox.y ||
      labelBox.y + labelBox.height <= timeBox.y,
  );
}

function overlaps(a, b) {
  return !(
    a.x + a.width <= b.x ||
    b.x + b.width <= a.x ||
    a.y + a.height <= b.y ||
    b.y + b.height <= a.y
  );
}

async function assertTrackClear(row) {
  const time = row.locator(OWN_TIME_SELECTOR).first();
  if ((await time.count()) === 0) return;
  if (!(await time.isVisible())) return;
  const slot = row.locator(".chat-time-slot").first();
  if (await slot.isVisible()) {
    const slotBox = await slot.boundingBox();
    assert(slotBox);
    assert(slotBox.height >= 17 && slotBox.height <= 19);
    assert(slotBox.width >= 120 && slotBox.width <= 150);
  }
  const timeBox = await time.boundingBox();
  const rowBox = await row.boundingBox();
  assert(timeBox && rowBox);
  assert(
    timeBox.x >= rowBox.x - 1 &&
      timeBox.x + timeBox.width <= rowBox.x + rowBox.width + 1,
  );
  assert(
    timeBox.y >= rowBox.y - 1 &&
      timeBox.y + timeBox.height <= rowBox.y + rowBox.height + 1,
  );
  const previous = row.locator("xpath=preceding-sibling::*[1]");
  if ((await previous.count()) && (await previous.isVisible())) {
    const previousBox = await previous.boundingBox();
    assert(previousBox);
    assert(rowBox.y >= previousBox.y + previousBox.height);
  }
  const candidates = row.locator(
    "a, button, summary, .author, .run-author, .message-state, " +
      ".child-agent-preview, .delivery-report-heading > span:not(.chat-time-slot), " +
      ".attention-recorded > span:not(.chat-time-slot), p, .issue-review-receipts, .issue-delivery-body",
  );
  for (const candidate of await candidates.all()) {
    if (!(await candidate.isVisible())) continue;
    await assertNoOverlap(time, candidate);
  }
}

async function scrollRowMiddle(page, messageId) {
  await page.locator("main.timeline").evaluate((timeline, id) => {
    const row = document.getElementById(`message-${id}`);
    const rowBox = row.getBoundingClientRect();
    const timelineBox = timeline.getBoundingClientRect();
    timeline.scrollTop +=
      rowBox.top -
      timelineBox.top +
      rowBox.height / 2 -
      timeline.clientHeight / 2;
  }, messageId);
  await page.evaluate(() => new Promise((resolve) => setTimeout(resolve, 50)));
}

async function assertLiftedTimeVisible(page, row) {
  const timeBox = await row.locator(".chat-line-time").boundingBox();
  const size = page.viewportSize();
  assert(timeBox && size);
  assert(timeBox.y >= 0);
  assert(timeBox.y + timeBox.height <= size.height);
  const timelineBox = await page.locator("main.timeline").boundingBox();
  assert(timelineBox);
  if (overlaps(timeBox, timelineBox)) {
    for (const paragraph of await row.locator(".markdown p").all()) {
      if (!(await paragraph.isVisible())) continue;
      const paragraphBox = await paragraph.boundingBox();
      if (!paragraphBox) continue;
      const left = Math.max(paragraphBox.x, timelineBox.x);
      const top = Math.max(paragraphBox.y, timelineBox.y);
      const right = Math.min(
        paragraphBox.x + paragraphBox.width,
        timelineBox.x + timelineBox.width,
      );
      const bottom = Math.min(
        paragraphBox.y + paragraphBox.height,
        timelineBox.y + timelineBox.height,
      );
      if (left < right && top < bottom) {
        assert(
          !overlaps(timeBox, {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
          }),
        );
      }
    }
  }
  const headerItems = page.locator(
    ".content > .header h1, .content > .header .issue-crumb, .content > .header .header-actions",
  );
  for (const item of await headerItems.all()) {
    if (!(await item.isVisible())) continue;
    const box = await item.evaluate((element) => {
      const rect = element.matches(".issue-crumb, h1")
        ? (() => {
            const range = document.createRange();
            range.selectNodeContents(element);
            return range.getBoundingClientRect();
          })()
        : element.getBoundingClientRect();
      return {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
      };
    });
    assert(!overlaps(timeBox, box));
  }
  const composerItems = page.locator(
    ".dock .compose-actions > span, .dock .compose-actions button, .dock textarea, .phone-nav",
  );
  for (const item of await composerItems.all()) {
    if (!(await item.isVisible())) continue;
    const box = await item.boundingBox();
    if (box) assert(!overlaps(timeBox, box));
  }
}

async function verifyMain(page, size) {
  const times = page.locator(".chat-line-time");
  await times.first().waitFor();
  assert.equal(await times.count(), 4);
  assert.deepEqual(await times.allTextContents(), [
    "09:09:00",
    "昨天 10:15:30",
    "周五 09:30:00",
    "周一 09:30:00",
  ]);
  for (const time of await times.all()) await waitForOpacity(time, 0);
  assert.equal(await page.locator("[data-time-row]").count(), 5);
  for (const row of await page.locator("[data-time-row]").all()) {
    assert((await ownTimeCount(row)) <= 1);
    await assertTrackClear(row);
  }
  assert.equal(
    await page.locator("#message-main-missing .chat-line-time").count(),
    0,
  );
  assert.equal(
    await page.locator("#message-main-missing").getAttribute("data-time-row"),
    "message:main-missing",
  );
  const routerMessage = page.locator("#message-main-yesterday");
  await assertNoOverlap(
    routerMessage.locator(".chat-line-time"),
    routerMessage.locator(".author"),
  );

  const row = page.locator("#message-main-today");
  const body = row.locator("p");
  await page.locator("main.timeline").evaluate((timeline) => {
    timeline.scrollTop = 0;
  });
  await page.waitForTimeout(100);
  const before = await body.boundingBox();
  const author = row.locator(".author");
  const authorBefore = await author.boundingBox();
  if (size === "desktop") {
    await row.hover();
    await waitForOpacity(row.locator(".chat-line-time"), 1);
    assert.deepEqual(await body.boundingBox(), before);
    assert.deepEqual(await author.boundingBox(), authorBefore);
    await page.mouse.move(2, 2);
    await waitForOpacity(row.locator(".chat-line-time"), 0);
    await row.locator(".chat-line-time").focus();
    await waitForOpacity(row.locator(".chat-line-time"), 1);
    await page.locator("#message-main-yesterday").hover();
    await waitForOpacity(
      page.locator("#message-main-yesterday .chat-line-time"),
      1,
    );
    await waitForOpacity(row.locator(".chat-line-time"), 1);
    await page.mouse.move(2, 2);
    await waitForOpacity(
      page.locator("#message-main-yesterday .chat-line-time"),
      0,
    );
    await page.evaluate(() => document.activeElement?.blur());
    await waitForOpacity(row.locator(".chat-line-time"), 0);
    const weekTime = page.locator("#message-main-week .chat-line-time");
    await weekTime.focus();
    await page.keyboard.press("Tab");
    await waitForOpacity(weekTime, 1);
    await page.evaluate(() => document.activeElement?.blur());
    await waitForOpacity(weekTime, 0);
  } else {
    await body.tap();
    await waitForOpacity(row.locator(".chat-line-time"), 1);
    assert.deepEqual(await body.boundingBox(), before);
    assert.deepEqual(await author.boundingBox(), authorBefore);
    await body.tap();
    await waitForOpacity(row.locator(".chat-line-time"), 0);
    await page.locator("#message-main-yesterday p").tap();
    await waitForOpacity(
      page.locator("#message-main-yesterday .chat-line-time"),
      1,
    );
    await page.locator("#message-main-today p").tap();
    await waitForOpacity(
      page.locator("#message-main-yesterday .chat-line-time"),
      0,
    );
    await waitForOpacity(row.locator(".chat-line-time"), 1);
    await page.locator(".header h1").tap();
    await waitForOpacity(row.locator(".chat-line-time"), 0);

    const scrollTarget = page.locator("#message-main-week p");
    await scrollTarget.evaluate((element) => {
      const Pointer = element.ownerDocument.defaultView?.PointerEvent;
      if (!Pointer) return;
      element.dispatchEvent(
        new Pointer("pointerdown", {
          bubbles: true,
          pointerType: "touch",
          pointerId: 91,
          clientX: 20,
          clientY: 20,
        }),
      );
      element.dispatchEvent(
        new Pointer("pointermove", {
          bubbles: true,
          pointerType: "touch",
          pointerId: 91,
          clientX: 20,
          clientY: 90,
        }),
      );
      element.dispatchEvent(
        new Pointer("pointerup", {
          bubbles: true,
          pointerType: "touch",
          pointerId: 91,
          clientX: 20,
          clientY: 90,
        }),
      );
    });
    await waitForOpacity(page.locator("#message-main-week .chat-line-time"), 0);

    await body.evaluate((element) => {
      const Pointer = element.ownerDocument.defaultView?.PointerEvent;
      if (!Pointer) return;
      const range = document.createRange();
      range.selectNodeContents(element);
      const selection = element.ownerDocument.getSelection();
      selection?.removeAllRanges();
      selection?.addRange(range);
      element.dispatchEvent(
        new Pointer("pointerdown", {
          bubbles: true,
          pointerType: "touch",
          pointerId: 92,
          clientX: 20,
          clientY: 20,
        }),
      );
      element.dispatchEvent(
        new Pointer("pointerup", {
          bubbles: true,
          pointerType: "touch",
          pointerId: 92,
          clientX: 20,
          clientY: 20,
        }),
      );
      selection?.removeAllRanges();
    });
    await waitForOpacity(row.locator(".chat-line-time"), 0);
    await page.locator("#message-main-week .issue-link").tap();
    await page.waitForURL(/\/issues\/217$/);
    await page.locator("#issue-discussion").waitFor();
    await page.goBack();
    await page.locator("#message-main-week").waitFor();
  }

  const longRow = page.locator("#message-main-old");
  if (size === "desktop") {
    await page.keyboard.press("Tab");
    await row
      .locator(".chat-line-time")
      .evaluate((element) => element.focus({ preventScroll: true }));
  }
  await scrollRowMiddle(page, "main-old");
  const headingBox = await longRow.locator(".message-heading").boundingBox();
  const timelineBox = await page.locator("main.timeline").boundingBox();
  assert(headingBox && timelineBox);
  assert(headingBox.y < timelineBox.y);
  const longBody = longRow.locator(".markdown p").nth(30);
  const longBodyBox = await longBody.boundingBox();
  const longSlotBox = await longRow.locator(".chat-time-slot").boundingBox();
  if (size === "desktop") await longBody.hover();
  else await longBody.tap();
  await waitForOpacity(longRow.locator(".chat-line-time"), 1);
  await assertLiftedTimeVisible(page, longRow);
  assert.deepEqual(await longBody.boundingBox(), longBodyBox);
  assert.deepEqual(
    await longRow.locator(".chat-time-slot").boundingBox(),
    longSlotBox,
  );
  await page.evaluate(() => {
    const heading = document.querySelector(".content > .header h1");
    if (heading) {
      heading.dataset.originalText = heading.textContent ?? "";
      heading.textContent = "核对长消息时间和投递收件证据及".repeat(2);
    }
  });
  await page.waitForTimeout(100);
  await assertLiftedTimeVisible(page, longRow);
  await page.evaluate(() => {
    const heading = document.querySelector(".content > .header h1");
    if (heading?.dataset.originalText !== undefined) {
      heading.textContent = heading.dataset.originalText;
      delete heading.dataset.originalText;
    }
  });
  await page.waitForTimeout(50);
  if (size === "mobile") {
    await page.locator("main.timeline").evaluate((timeline) => {
      timeline.scrollTop += 160;
    });
    await page.waitForTimeout(50);
    await assertLiftedTimeVisible(page, longRow);
  }
  if (screenshots) {
    await page.screenshot({
      path: join(screenshots, `main-chat-times-long-${size}.png`),
    });
  }
  const clockBodyBox = await longBody.boundingBox();
  const clockSlotBox = await longRow.locator(".chat-time-slot").boundingBox();
  const notModified = mainChatNotModified;
  const ok = mainChatOk;
  await page.evaluate(() =>
    globalThis.__setTendNow(Date.parse("2026-12-01T00:00:01+08:00")),
  );
  await page.waitForFunction(
    () =>
      document.querySelector("#message-main-old .chat-line-time")
        ?.textContent === "2026-11-23 09:30:00",
    undefined,
    { timeout: 5000 },
  );
  for (
    let waited = 0;
    mainChatNotModified === notModified && waited < 4000;
    waited += 100
  ) {
    await page.waitForTimeout(100);
  }
  assert(mainChatNotModified > notModified);
  assert.equal(mainChatOk, ok);
  await assertLiftedTimeVisible(page, longRow);
  assert.deepEqual(await longBody.boundingBox(), clockBodyBox);
  assert.deepEqual(
    await longRow.locator(".chat-time-slot").boundingBox(),
    clockSlotBox,
  );
  await page.evaluate((now) => {
    globalThis.__setTendNow(now);
    document.defaultView?.dispatchEvent(new Event("focus"));
  }, fixedNow);
  await page.waitForFunction(
    () =>
      document.querySelector("#message-main-old .chat-line-time")
        ?.textContent === "周一 09:30:00",
  );
  if (size === "desktop") await page.mouse.move(2, 2);
  else await page.locator(".header h1").tap();
  await waitForOpacity(longRow.locator(".chat-line-time"), 0);
  if (size === "desktop") {
    await page.evaluate(() => document.activeElement?.blur());
  }
  await page.locator("main.timeline").evaluate((timeline) => {
    timeline.scrollTop = 0;
  });

  if (screenshots) {
    if (size === "desktop") await row.hover();
    else await page.locator("#message-main-today p").tap();
    await waitForOpacity(row.locator(".chat-line-time"), 1);
    await page.evaluate(() => document.fonts.ready.then(() => undefined));
    await page.screenshot({
      path: join(screenshots, `main-chat-times-${size}.png`),
    });
  }
  assert(mainChatNotModified > 0);
}

async function verifyIssue(page, size) {
  await page.locator("#issue-discussion").waitFor();
  await page.locator("#message-issue-dispatch").waitFor();
  const discussionTimes = page.locator(
    ".issue-discussion .chat-line-time, .delivery-report .chat-line-time, .issue-decisions .chat-line-time",
  );
  await discussionTimes.first().waitFor();
  assert.equal(await discussionTimes.count(), 12);
  for (const time of await discussionTimes.all()) await waitForOpacity(time, 0);
  assert.equal(await page.locator("[data-time-row]").count(), 15);
  for (const row of await page.locator("[data-time-row]").all()) {
    assert((await ownTimeCount(row)) <= 1);
    await assertTrackClear(row);
  }
  const business = page
    .locator(".issue-delivery-row")
    .filter({ hasText: "Attention 请求转交" });
  assert.equal(await business.locator(".chat-line-time").count(), 0);
  assert.equal(
    await business.locator(".issue-delivery-heading time").count(),
    1,
  );
  assert.equal(
    await page.locator("#message-issue-missing .chat-line-time").count(),
    0,
  );
  assert.equal(
    await page.locator("#message-issue-missing").getAttribute("data-time-row"),
    "reply:issue-missing",
  );
  assert.equal(
    await page.locator(".issue-decisions .chat-line-time").textContent(),
    "周六 11:00:00",
  );
  assert.equal(
    await page
      .locator(
        ".delivery-report > .delivery-report-heading > .chat-time-slot > .chat-line-time",
      )
      .first()
      .textContent(),
    "10:00:00",
  );
  assert.equal(
    await page.locator("#message-issue-run .chat-line-time").textContent(),
    "周一 09:30:00",
  );
  assert.equal(
    await page.locator("#message-issue-user .chat-line-time").textContent(),
    "2026-11-22 08:00:00",
  );
  const userMessage = page.locator("#message-issue-user");
  await assertNoOverlap(
    userMessage.locator(".chat-line-time"),
    userMessage.locator(".author"),
  );
  const ownerMessage = page.locator("#message-issue-native");
  await assertNoOverlap(
    ownerMessage.locator(".chat-line-time"),
    ownerMessage.locator(".author"),
  );
  const longOwner = page.locator("#message-issue-long-owner");
  assert.equal(
    await longOwner.locator(".chat-line-time").textContent(),
    "2026-11-22 09:00:00",
  );
  await assertNoOverlap(
    longOwner.locator(".chat-line-time"),
    longOwner.locator(".author"),
  );
  assert.equal(
    await page.locator(".approval-event .chat-line-time").count(),
    0,
  );
  assert.equal(await page.locator(".approval-event time").count(), 1);

  const longIssue = page.locator("#message-issue-long");
  await scrollRowMiddle(page, "issue-long");
  const longHeading = await longIssue.locator(".message-heading").boundingBox();
  const longTimeline = await page.locator("main.timeline").boundingBox();
  assert(longHeading && longTimeline);
  assert(longHeading.y < longTimeline.y);
  const longIssueBody = longIssue.locator(".markdown p").nth(30);
  const longIssueBodyBox = await longIssueBody.boundingBox();
  const longIssueSlotBox = await longIssue
    .locator(".chat-time-slot")
    .boundingBox();
  if (size === "desktop") await longIssueBody.hover();
  else await longIssueBody.tap();
  await waitForOpacity(longIssue.locator(".chat-line-time"), 1);
  await assertLiftedTimeVisible(page, longIssue);
  assert.deepEqual(await longIssueBody.boundingBox(), longIssueBodyBox);
  assert.deepEqual(
    await longIssue.locator(".chat-time-slot").boundingBox(),
    longIssueSlotBox,
  );
  if (size === "mobile") {
    await page.locator("main.timeline").evaluate((timeline) => {
      timeline.scrollTop += 160;
    });
    await page.waitForTimeout(50);
    await assertLiftedTimeVisible(page, longIssue);
  }
  if (screenshots) {
    await page.screenshot({
      path: join(screenshots, `issue-chat-times-long-${size}.png`),
    });
  }
  currentIssueTitle = `${baseIssueTitle}A`;
  await page.waitForFunction(
    (text) =>
      document.querySelector(".issue-crumb")?.textContent?.includes(text),
    "证据及A",
    { timeout: 10_000 },
  );
  await page.waitForTimeout(100);
  await assertLiftedTimeVisible(page, longIssue);
  if (size === "desktop") await page.mouse.move(2, 2);
  else await page.locator(".detail-heading h1").tap();
  await waitForOpacity(longIssue.locator(".chat-line-time"), 0);
  await page.locator("main.timeline").evaluate((timeline) => {
    timeline.scrollTop = 0;
  });

  const currentReport = page.locator(".delivery-report").first();
  const reportLink = currentReport.locator(
    ":scope > .delivery-report-heading > a",
  );
  const reportLinkBox = await reportLink.boundingBox();
  const historySummary = currentReport.getByText("版本历史 (2)", {
    exact: false,
  });
  await historySummary.click();
  const oldReport = page.locator(".delivery-history .delivery-report").first();
  const missingReport = page
    .locator(".delivery-history .delivery-report")
    .last();
  const oldTime = oldReport.locator(".delivery-report-heading .chat-line-time");
  if (size === "desktop")
    await currentReport.locator(":scope > .markdown p").first().hover();
  else await currentReport.locator(":scope > .markdown p").first().tap();
  await waitForOpacity(
    currentReport.locator(
      ":scope > .delivery-report-heading > .chat-time-slot > .chat-line-time",
    ),
    1,
  );
  await waitForOpacity(oldTime, 0);
  assert.deepEqual(await reportLink.boundingBox(), reportLinkBox);
  if (size === "desktop") await oldReport.hover();
  else await oldReport.locator("p").first().tap();
  await waitForOpacity(
    currentReport.locator(
      ":scope > .delivery-report-heading > .chat-time-slot > .chat-line-time",
    ),
    0,
  );
  await waitForOpacity(oldTime, 1);
  const currentTime = currentReport.locator(
    ":scope > .delivery-report-heading > .chat-time-slot > .chat-line-time",
  );
  if (size === "desktop") {
    await oldReport.locator(".markdown p").nth(30).scrollIntoViewIfNeeded();
    await page.keyboard.press("Tab");
    await currentTime.evaluate((element) =>
      element.focus({ preventScroll: true }),
    );
    await oldReport.locator(".markdown p").nth(30).hover();
    await waitForOpacity(currentTime, 1);
    await waitForOpacity(oldTime, 0);
    assert.equal(
      await page
        .locator(".chat-line-time")
        .evaluateAll(
          (elements) =>
            elements.filter(
              (element) =>
                element.ownerDocument.defaultView?.getComputedStyle(element)
                  .position === "fixed",
            ).length,
        ),
      1,
    );
    await page.evaluate(() => document.activeElement?.blur());
    await page.mouse.move(2, 2);

    await currentReport
      .locator(":scope > .markdown p")
      .first()
      .evaluate((element) => {
        const Pointer = element.ownerDocument.defaultView?.PointerEvent;
        if (!Pointer) return;
        for (const type of ["pointerdown", "pointerup"]) {
          element.dispatchEvent(
            new Pointer(type, {
              bubbles: true,
              pointerType: "touch",
              pointerId: 501,
              clientX: 20,
              clientY: 20,
            }),
          );
        }
      });
    await oldReport.locator(".markdown p").nth(30).hover();
    await waitForOpacity(currentTime, 1);
    await waitForOpacity(oldTime, 0);
    assert.equal(
      await page
        .locator(".chat-line-time")
        .evaluateAll(
          (elements) =>
            elements.filter(
              (element) =>
                element.ownerDocument.defaultView?.getComputedStyle(element)
                  .position === "fixed",
            ).length,
        ),
      1,
    );
    await page.evaluate(() => {
      const Pointer = document.defaultView?.PointerEvent;
      if (!Pointer) return;
      for (const type of ["pointerdown", "pointerup"]) {
        document.body.dispatchEvent(
          new Pointer(type, {
            bubbles: true,
            pointerType: "touch",
            pointerId: 502,
            clientX: 2,
            clientY: 2,
          }),
        );
      }
    });
    await page.mouse.move(2, 2);

    await currentReport
      .locator(":scope > .markdown p")
      .first()
      .evaluate((element) => {
        const Pointer = element.ownerDocument.defaultView?.PointerEvent;
        if (!Pointer) return;
        for (const type of ["pointerdown", "pointerup"]) {
          element.dispatchEvent(
            new Pointer(type, {
              bubbles: true,
              pointerType: "touch",
              pointerId: 503,
              clientX: 20,
              clientY: 20,
            }),
          );
        }
      });
    await page.keyboard.press("Tab");
    await oldTime.evaluate((element) => element.focus({ preventScroll: true }));
    await oldReport.locator(".markdown p").nth(30).scrollIntoViewIfNeeded();
    await waitForOpacity(oldTime, 1);
    await waitForOpacity(currentTime, 0);
    assert.equal(
      await page
        .locator(".chat-line-time")
        .evaluateAll(
          (elements) =>
            elements.filter(
              (element) =>
                element.ownerDocument.defaultView?.getComputedStyle(element)
                  .position === "fixed",
            ).length,
        ),
      1,
    );
    await page.evaluate(() => document.activeElement?.blur());
    await page.evaluate(() => {
      const Pointer = document.defaultView?.PointerEvent;
      if (!Pointer) return;
      for (const type of ["pointerdown", "pointerup"]) {
        document.body.dispatchEvent(
          new Pointer(type, {
            bubbles: true,
            pointerType: "touch",
            pointerId: 504,
            clientX: 2,
            clientY: 2,
          }),
        );
      }
    });
    await page.mouse.move(2, 2);
  }
  assert.equal(await missingReport.locator(".chat-line-time").count(), 0);
  if (size === "desktop") await missingReport.hover();
  else await missingReport.locator("p").first().tap();
  await waitForOpacity(
    currentReport.locator(
      ":scope > .delivery-report-heading > .chat-time-slot > .chat-line-time",
    ),
    0,
  );
  await historySummary.click();

  const run = page.locator("#message-issue-run");
  if (size === "desktop") {
    await run.hover();
    await waitForOpacity(run.locator(".chat-line-time"), 1);
    await page.mouse.move(2, 2);
    await waitForOpacity(run.locator(".chat-line-time"), 0);
    await page.locator(".issue-review-receipt > summary").focus();
    await page.keyboard.press("Tab");
    assert.equal(
      await page.evaluate(() =>
        document.activeElement?.getAttribute("aria-controls"),
      ),
      "run-run-1",
    );
    await waitForOpacity(run.locator(".chat-line-time"), 1);
    await page.evaluate(() => document.activeElement?.blur());
    await waitForOpacity(run.locator(".chat-line-time"), 0);
    await page.locator("#issue-attention-issue-user").hover();
    await waitForOpacity(page.locator(".issue-decisions .chat-line-time"), 1);
    await run.getByRole("button", { name: "查看执行过程" }).click();
    await page.mouse.move(2, 2);
    await waitForOpacity(run.locator(".chat-line-time"), 0);
    assert.equal(
      await run
        .getByRole("button", { name: "收起执行过程" })
        .getAttribute("aria-expanded"),
      "true",
    );
    await page.locator(".issue-review-receipt > summary").click();
    assert.equal(
      await page
        .locator(".issue-review-comments > li .issue-review-receipt-meta time")
        .first()
        .getAttribute("datetime"),
      "2026-11-20T01:00:00.000Z",
    );
    assert.equal(await page.getByText("确认收件", { exact: false }).count(), 1);
  } else {
    await page.locator("#message-issue-child .child-agent-preview").tap();
    await waitForOpacity(
      page.locator("#message-issue-child .chat-line-time"),
      1,
    );
    await page.locator("#message-issue-child .child-agent-preview").tap();
    await waitForOpacity(
      page.locator("#message-issue-child .chat-line-time"),
      0,
    );
    await page.locator(".delivery-report").first().locator("p").first().tap();
    await waitForOpacity(
      page
        .locator(
          ".delivery-report > .delivery-report-heading > .chat-time-slot > .chat-line-time",
        )
        .first(),
      1,
    );
    await page.locator("#issue-attention-issue-user").tap();
    await waitForOpacity(page.locator(".issue-decisions .chat-line-time"), 1);
    await run.getByRole("button", { name: "查看执行过程" }).tap();
    assert.equal(
      await run
        .getByRole("button", { name: "收起执行过程" })
        .getAttribute("aria-expanded"),
      "true",
    );
    await waitForOpacity(run.locator(".chat-line-time"), 0);
    await page.locator(".issue-review-receipt > summary").tap();
    assert.equal(
      await page
        .locator(".issue-review-comments > li .issue-review-receipt-meta time")
        .first()
        .getAttribute("datetime"),
      "2026-11-20T01:00:00.000Z",
    );
  }

  if (screenshots) {
    if (size === "desktop") await run.hover();
    else await run.locator(".run-author").tap();
    await waitForOpacity(run.locator(".chat-line-time"), 1);
    await page.evaluate(() => document.fonts.ready.then(() => undefined));
    await page.locator("#issue-discussion").scrollIntoViewIfNeeded();
    await page.screenshot({
      path: join(screenshots, `issue-chat-times-conversation-${size}.png`),
    });
    const report = page.locator(".delivery-report").first();
    await report.scrollIntoViewIfNeeded();
    if (size === "desktop") await report.hover();
    else await report.locator("p").first().tap();
    await waitForOpacity(
      report.locator(
        ":scope > .delivery-report-heading > .chat-time-slot > .chat-line-time",
      ),
      1,
    );
    await page.screenshot({
      path: join(screenshots, `issue-chat-times-report-${size}.png`),
    });
    const answer = page.locator("#issue-attention-issue-user");
    await answer.scrollIntoViewIfNeeded();
    if (size === "desktop") await answer.hover();
    else await answer.tap();
    await waitForOpacity(answer.locator(".chat-line-time"), 1);
    await page.screenshot({
      path: join(screenshots, `issue-chat-times-answer-${size}.png`),
    });
    const child = page.locator("#message-issue-child");
    await child.scrollIntoViewIfNeeded();
    if (size === "desktop") await child.hover();
    else await child.locator(".child-agent-preview").tap();
    await waitForOpacity(child.locator(".chat-line-time"), 1);
    await page.screenshot({
      path: join(screenshots, `issue-chat-times-child-${size}.png`),
    });
    const longOwner = page.locator("#message-issue-long-owner");
    await longOwner.scrollIntoViewIfNeeded();
    if (size === "desktop") await longOwner.hover();
    else await longOwner.locator(".markdown p").first().tap();
    await waitForOpacity(longOwner.locator(".chat-line-time"), 1);
    await page.screenshot({
      path: join(screenshots, `issue-chat-times-long-owner-${size}.png`),
    });
  }

  await page.getByText("回答此问题", { exact: true }).click();
  await page.getByLabel("你的答复").fill("批准发布。");
  const answered = page.waitForResponse(
    (response) =>
      response.request().method() === "POST" &&
      response.url().endsWith("/attentions/attention-2/answer"),
  );
  await page.getByRole("button", { name: "提交答复" }).click();
  assert.equal((await answered).status(), 200);
  const pending = page.locator("#issue-attention-decision-pending");
  await pending.locator(".chat-line-time").waitFor();
  assert.equal(
    await pending.getAttribute("data-time-row"),
    "decision:decision-pending",
  );
  assert.equal(
    await pending.locator(".chat-line-time").textContent(),
    "周六 11:30:00",
  );
  await waitForOpacity(pending.locator(".chat-line-time"), 0);
  if (size === "desktop") await pending.hover();
  else await pending.locator(".attention-recorded p").tap();
  await waitForOpacity(pending.locator(".chat-line-time"), 1);

  const midnightReport = page.locator(".delivery-report").first();
  await midnightReport.scrollIntoViewIfNeeded();
  const midnightBody = midnightReport.locator(":scope > .markdown").first();
  const midnightLink = midnightReport.locator(
    ":scope > .delivery-report-heading > a",
  );
  const midnightTime = midnightReport.locator(
    ":scope > .delivery-report-heading > .chat-time-slot > .chat-line-time",
  );
  const linkBefore = await midnightLink.boundingBox();
  const bodyBefore = await midnightBody.boundingBox();
  const widthBefore = (await midnightTime.boundingBox())?.width;
  assert.equal(await midnightTime.textContent(), "10:00:00");
  await page.evaluate(() => {
    globalThis.__setTendNow(Date.parse("2026-12-01T00:00:01+08:00"));
    document.defaultView?.dispatchEvent(new Event("focus"));
  });
  await page.waitForFunction(
    () =>
      document.querySelector(
        ".delivery-report > .delivery-report-heading > .chat-time-slot > .chat-line-time",
      )?.textContent === "昨天 10:00:00",
  );
  assert.deepEqual(await midnightLink.boundingBox(), linkBefore);
  assert.deepEqual(await midnightBody.boundingBox(), bodyBefore);
  assert.equal((await midnightTime.boundingBox())?.width, widthBefore);
  if (size === "desktop") await midnightBody.hover();
  else await midnightBody.tap();
  await waitForOpacity(midnightTime, 1);
  assert.deepEqual(await midnightLink.boundingBox(), linkBefore);
  assert.deepEqual(await midnightBody.boundingBox(), bodyBefore);
  assert.equal((await midnightTime.boundingBox())?.width, widthBefore);

  await page.evaluate((now) => {
    globalThis.__setTendNow(now);
    document.defaultView?.dispatchEvent(new Event("focus"));
  }, fixedNow);
  await page.waitForFunction(
    () =>
      document.querySelector("#message-issue-long .chat-line-time")
        ?.textContent === "周一 09:30:00",
  );
  await scrollRowMiddle(page, "issue-long");
  const midnightLongBody = page
    .locator("#message-issue-long .markdown p")
    .nth(30);
  const midnightLongBox = await midnightLongBody.boundingBox();
  const midnightLongSlot = await page
    .locator("#message-issue-long .chat-time-slot")
    .boundingBox();
  if (size === "desktop") await midnightLongBody.hover();
  else await midnightLongBody.tap();
  await waitForOpacity(page.locator("#message-issue-long .chat-line-time"), 1);
  await assertLiftedTimeVisible(page, page.locator("#message-issue-long"));
  await page.evaluate(() => {
    globalThis.__setTendNow(Date.parse("2026-12-01T00:00:01+08:00"));
    document.defaultView?.dispatchEvent(new Event("focus"));
  });
  await page.waitForFunction(
    () =>
      document.querySelector("#message-issue-long .chat-line-time")
        ?.textContent === "2026-11-23 09:30:00",
  );
  await page.waitForTimeout(100);
  await assertLiftedTimeVisible(page, page.locator("#message-issue-long"));
  assert.deepEqual(await midnightLongBody.boundingBox(), midnightLongBox);
  assert.deepEqual(
    await page.locator("#message-issue-long .chat-time-slot").boundingBox(),
    midnightLongSlot,
  );
}

async function verifyDiscussion(page) {
  await page.goto(`${url}/discussions?chat=layout-fixture`);
  const user = page.locator(".chat .message-user").first();
  await user.waitFor();
  assert.equal(await page.locator(".chat-line-time").count(), 0);
  assert.equal(await page.locator("main.timeline[data-line-times]").count(), 0);
  const author = await user.locator(".author").boundingBox();
  const bubble = await user.locator(".markdown").boundingBox();
  assert(author && bubble);
  assert(author.x > bubble.x + bubble.width / 2);
}

async function verifyUnstartedIssue(page, size) {
  awaitingStart = true;
  await page.goto(`${url}/issues/217`);
  const row = page.locator("#message-unstarted-dispatch");
  await row.waitFor();
  assert.equal(await page.locator(".composer").count(), 0);
  await scrollRowMiddle(page, "unstarted-dispatch");
  const body = row.locator(".markdown p").nth(30);
  if (size === "desktop") await body.hover();
  else await body.tap();
  await waitForOpacity(row.locator(".chat-line-time"), 1);
  await assertLiftedTimeVisible(page, row);
  if (screenshots) {
    await page.screenshot({
      path: join(screenshots, `issue-chat-times-unstarted-${size}.png`),
    });
  }
}

const server = await serve(0);
const port = server.address().port;
const url = `http://127.0.0.1:${port}`;
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
const errors = [];

try {
  if (screenshots) await mkdir(screenshots, { recursive: true });
  for (const [size, width, height, mobile] of [
    ["desktop", 1440, 1000, false],
    ["mobile", 390, 844, true],
  ]) {
    currentIssueTitle = baseIssueTitle;
    awaitingStart = false;
    mainChatNotModified = 0;
    mainChatOk = 0;
    const context = await browser.newContext({
      viewport: { width, height },
      locale: "zh-CN",
      timezoneId: "Asia/Shanghai",
      isMobile: mobile,
      hasTouch: mobile,
    });
    const page = await context.newPage();
    collectPageErrors(page, errors);
    page.on("console", (message) => {
      if (message.type() === "warning") errors.push(message.text());
    });
    await page.addInitScript((now) => {
      let current = now;
      globalThis.__setTendNow = (value) => {
        current = value;
      };
      Date.now = () => current;
    }, fixedNow);
    await page.route("**/api/v1/**", async (route) => {
      const request = route.request();
      const target = new URL(request.url());
      const path = target.pathname;
      const method = request.method();
      if (path === "/api/v1/web/session") {
        return route.fulfill({ status: 204 });
      }
      if (path === "/api/v1/chats/main/messages") {
        const etag = '"chat-line-times-fixture"';
        if (request.headers()["if-none-match"] === etag) {
          mainChatNotModified++;
          return route.fulfill({
            status: 304,
            headers: { ETag: etag },
          });
        }
        mainChatOk++;
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          headers: { ETag: etag },
          body: JSON.stringify({
            title: "Tend",
            chat_id: "main",
            chat_kind: "main",
            next_before: null,
            messages: mainMessages,
          }),
        });
      }
      if (path === "/api/v1/chats/main/notifications") {
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({ activities: [], next_before: null }),
        });
      }
      if (path === "/api/v1/issues/217/overview") {
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            ...issueOverview,
            title: currentIssueTitle,
          }),
        });
      }
      if (path === "/api/v1/issues/217/messages") {
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify(awaitingStart ? unstartedFixture : pageFixture),
        });
      }
      if (path === "/api/v1/runs/run-1/rollout") {
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({ turn: { items: [] } }),
        });
      }
      if (
        method === "POST" &&
        path.endsWith("/attentions/attention-2/answer")
      ) {
        const body = request.postDataJSON();
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            operation_id: body.operation_id,
            attention_id: "attention-2",
            answer: body.text,
            answered_at: at("2026-11-28T03:30:00Z"),
          }),
        });
      }
      if (path === "/api/v1/discussions/layout-fixture") {
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            chat_id: "layout-fixture",
            title: "独立讨论布局",
            updated_at: at("2026-11-30T03:00:00Z"),
            archived: false,
            origin: null,
            references: [],
            handoffs: [],
            execution_configured: true,
          }),
        });
      }
      if (path === "/api/v1/discussions") {
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({ discussions: [] }),
        });
      }
      if (path === "/api/v1/chats/layout-fixture/messages") {
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            chat_id: "layout-fixture",
            chat_kind: "discussion",
            next_before: null,
            messages: [
              {
                id: "discussion-question",
                text: "保留讨论里的用户署名位置。",
                author: "user",
                reply_to: null,
                router_state: "completed",
                router_error: null,
              },
              {
                id: "discussion-answer",
                text: "讨论助手回复。",
                author: "discussion",
                reply_to: "discussion-question",
                router_state: null,
                router_error: null,
              },
            ],
          }),
        });
      }
      if (
        path.endsWith("/discussions/layout-fixture/handoff") ||
        path.endsWith("/discussions/layout-fixture/draft")
      ) {
        return route.fulfill({
          status: 200,
          contentType: "application/json",
          body: path.endsWith("/handoff")
            ? JSON.stringify({ operation_id: null, request: null })
            : JSON.stringify({ draft_request: null }),
        });
      }
      if (method === "GET" && path === "/api/v1/issues/217") {
        return route.fulfill({
          status: 404,
          contentType: "application/json",
          body: "{}",
        });
      }
      return route.fulfill({
        status: 404,
        contentType: "application/json",
        body: "{}",
      });
    });

    await page.goto(url);
    await page.locator(".messages").waitFor();
    await verifyMain(page, size);
    await page.goto(`${url}/issues/217`);
    await verifyIssue(page, size);
    await verifyUnstartedIssue(page, size);
    await verifyDiscussion(page);
    await context.close();
  }
  assert.deepEqual(errors, []);
  console.log(
    "PASS hidden local line times in main Chat and Issue at 1440 and 390",
  );
} finally {
  await browser.close();
  server.close();
}
