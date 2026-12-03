import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const { TEND_URL: url, TEND_TOKEN: token, TEND_SCREENSHOTS: out } = process.env;
const width = Number(process.env.TEND_WIDTH);
const layout = width === 390 ? "mobile" : "desktop";
const browser = await chromium.launch();
const question = 1796309118;
const profile = {
  runner_id: "runner",
  host_id: "host",
  repos: [],
  agents: [],
  slot_limit: 2,
  running_slots: 2,
  available_for_assignment: 0,
};
async function post(path, body) {
  const res = await fetch(url + "/api/v1/" + path, {
    method: "POST",
    headers: {
      Authorization: "Bearer " + token,
      "Content-Type": "application/json",
    },
    body: JSON.stringify(body),
  });
  const data = await res.json();
  assert.equal(res.status, 200, JSON.stringify(data));
  return data;
}
try {
  await mkdir(out, { recursive: true });
  await post("runners/runner/sync", {
    protocol: 2,
    profile,
    receipts: [],
    records: [],
  });
  const page = await browser.newPage({
    viewport: { width, height: width === 390 ? 844 : 900 },
    locale: "zh-CN",
    timezoneId: "Asia/Shanghai",
  });
  const errors = [];
  collectPageErrors(page, errors);
  let toolArrived = false;
  await page.route("**/api/v1/runs/run-main/rollout", (route) =>
    route.fulfill({
      json: {
        turn: {
          status: "inProgress",
          items: toolArrived
            ? [
                {
                  type: "traceCall",
                  tool: "读取测试结果",
                  timestamp: "2026-12-03T14:51:00Z",
                  output: "两个样本的结果一致。",
                },
                {
                  type: "agentMessage",
                  text: "核对两个样本的结果。",
                  timestamp: "2026-12-03T14:50:00Z",
                },
              ]
            : [],
        },
      },
    }),
  );
  await page.goto(url + "/issues/302");
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const feed = page.locator('ol[aria-label="对话记录"]');
  const run = feed.locator("#message-run-main");
  const peer = feed.locator("#message-run-peer");
  const receipt = feed.locator('[data-activity="steer_received"]');
  await run.waitFor();
  const order = () =>
    feed
      .locator(":scope > li")
      .evaluateAll((rows) => rows.map((row) => row.id));
  assert.deepEqual((await order()).slice(-2), [
    "message-run-main",
    "message-run-peer",
  ]);
  await receipt.locator("summary").click();
  const source = receipt.getByRole("link", { name: "查看原消息" });
  const original = new URL(await source.getAttribute("href"), url).hash.slice(
    1,
  );
  const originalRow = feed.locator("#" + original);
  assert.match(await originalRow.innerText(), /刚才的核对结果/);
  assert.ok(
    (await order()).indexOf(original) <
      (await order()).indexOf(await receipt.getAttribute("id")),
  );
  assert.match(await receipt.innerText(), /22:46:09/);
  await receipt.locator("summary").click();
  await run.getByRole("button", { name: "查看执行过程" }).click();
  await run.getByText("这次执行暂无过程记录").waitFor();
  const before = await order();
  toolArrived = true;
  await page.evaluate(() =>
    document.dispatchEvent(new Event("visibilitychange")),
  );
  await run.getByText("核对两个样本的结果。", { exact: true }).waitFor();
  await run.getByText("查看记录 · 1 次调用").click();
  await run.locator(".trace-call summary").waitFor();
  assert.match(await run.innerText(), /22:51:00\s*读取测试结果/);
  assert.deepEqual(await order(), before);

  const capture = async (state) => {
    await page.evaluate(() => document.fonts.ready);
    await originalRow.evaluate((el) => el.scrollIntoView({ block: "start" }));
    await originalRow.locator(".message-heading").hover();
    await originalRow.getByText(/22:45:18$/).waitFor();
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    await page.screenshot({
      path: join(out, `issue-order-${layout}-${state}.png`),
    });
  };
  await capture("active");
  const sent = await post("issues/issue/messages", {
    operation_id: "later-message",
    text: "已收到，我再补充一条记录。",
  });
  const later = feed.locator("#message-" + sent.message_id);
  await later.waitFor();
  assert.deepEqual((await order()).slice(-2), [
    "message-run-main",
    "message-run-peer",
  ]);
  const stop = {
    event_id: "stop-main",
    run_id: "run-main",
    task_id: "task",
    assignment_id: "assign",
    thread_id: "thread-run-main",
    turn_id: "turn-run-main",
    stopped_ms: (question + 404) * 1000,
    phase: { state: "stopped", outcome: "completed" },
  };
  const ack = await post("runners/runner/sync", {
    protocol: 2,
    profile,
    receipts: [],
    records: [{ kind: "run", data: stop }],
  });
  assert.deepEqual(ack.confirmed_runs, ["stop-main"]);
  await run.getByText(/已完成/).waitFor();
  const result = await order();
  assert.ok(
    result.indexOf("message-run-main") <
      result.indexOf(await later.getAttribute("id")),
  );
  assert.equal(result.at(-1), "message-run-peer");
  assert.equal(await run.count(), 1);
  assert.equal(
    await run
      .getByRole("button", { name: "收起执行过程" })
      .getAttribute("aria-expanded"),
    "true",
  );
  await peer.getByText(/执行中/).waitFor();
  await capture("completed");
  const activity = async (scope, since) => {
    const suffix = since == null ? "" : `&since=${since}`;
    const res = await fetch(
      `${url}/api/v1/issues/${scope}/messages?timeline=activity${suffix}`,
      { headers: { Authorization: "Bearer " + token } },
    );
    assert.equal(res.status, 200);
    return res.json();
  };
  const childSnapshot = (await activity(303)).activity_version;
  const failed = {
    event_id: "prepare-failed",
    run_id: "run-before-start",
    task_id: "task3",
    assignment_id: "assign3",
    stopped_ms: (question + 500) * 1000,
    phase: {
      state: "stopped",
      outcome: "failed",
      error: "prepare Tend workspace",
    },
  };
  const stopped = await post("runners/runner/sync", {
    protocol: 2,
    profile,
    receipts: [],
    records: [{ kind: "run", data: failed }],
  });
  assert.deepEqual(stopped.confirmed_runs, [failed.event_id]);
  let bookmark;
  let failedOriginal;
  for (const scope of [302, 303]) {
    for (const since of [undefined, childSnapshot]) {
      const hits = (await activity(scope, since)).delivery_entries.filter(
        (row) => row.run_clock?.run === failed.run_id,
      );
      assert.equal(hits.length, 1);
      const row = hits[0];
      assert.equal(row.run_clock.start_ms, null);
      assert.equal(row.run_clock.stop_ms, failed.stopped_ms);
      assert.equal(row.run_clock.outcome, "failed");
      assert.notEqual(row.seq, row.activity_seq);
      bookmark ??= row.seq;
      failedOriginal ??= row.activity_seq;
      assert.deepEqual([row.seq, row.activity_seq], [bookmark, failedOriginal]);
    }
  }
  let historyRequests = 0;
  page.on("request", (request) => {
    const u = new URL(request.url());
    if (
      u.pathname.includes("/deliveries/message/") ||
      u.searchParams.has("before")
    )
      historyRequests++;
  });
  await page.goto(`${url}/issues/303#message-delivery-${bookmark}`);
  const failedCard = page.locator(`#message-delivery-${failedOriginal}`);
  const alias = failedCard.locator(`#message-delivery-${bookmark}`);
  await alias.waitFor({ state: "attached" });
  const toggle = failedCard.getByRole("button", { name: "查看执行过程" });
  assert.equal(await toggle.getAttribute("aria-expanded"), "false");
  await toggle.click();
  await failedCard.getByText("Run 启动失败").waitFor();
  assert.equal(await page.locator(`#message-delivery-${bookmark}`).count(), 1);
  assert.ok(
    historyRequests <= 2,
    `cold bookmark issued ${historyRequests} history requests`,
  );
  assert.deepEqual(errors, []);
  console.log(
    layout,
    "validated send, receipt link, 22:51 inline trace, late input, concurrent Run and completed card",
  );
} finally {
  await browser.close();
}
