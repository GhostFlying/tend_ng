import assert from "node:assert/strict";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { chromium } from "playwright";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: output,
  TEND_RESOURCES_DB: fixtureDb,
  TEND_RESOURCES_CATEGORY_CONFIG: categoryConfig,
} = process.env;
async function capture(page, name) {
  if (output) {
    await mkdir(output, { recursive: true });
    await page.screenshot({ path: join(output, name) });
  }
}
assert(url && token);
const custom = "implementation-specialized-fixture";
const label = "Specialized build";

async function exerciseCategories(page, width) {
  const categoryTab = page.getByRole("tab", {
    name: "任务类别",
    exact: true,
  });
  const agentsTab = page.getByRole("tab", { name: "Agent 列表", exact: true });
  const category = page.getByLabel("类别筛选");
  const runnerFilter = page.getByLabel("运行位置或方式筛选");
  const selectedOption = category.locator(`option[value="${custom}"]`);
  const categoryRow = (id) =>
    page.locator(".agent-category-row").filter({
      has: page.getByText(id, { exact: true }),
    });
  const visibleAgents = page.locator(".agent-row .agent-identity strong");
  const refresh = page.getByRole("button", { name: "重新读取", exact: true });
  const rows = page.locator("button.agent-row");
  const agentRow = (id) =>
    rows.filter({
      has: page.locator(".agent-identity").getByText(id, { exact: true }),
    });
  const disabledText = "分类已停用 · 不接新任务";
  const disabledMark = (row) => row.getByText(disabledText, { exact: true });
  const cedar = agentRow("Cedar");
  const rowan = agentRow("Rowan");

  await agentsTab.click();
  await runnerFilter.selectOption("");
  assert.equal(await selectedOption.textContent(), label);
  assert.equal(
    await category.locator('option[value="retired-category-fixture"]').count(),
    0,
  );
  assert.equal(
    await category.locator('option[value="catalogue-lag-fixture"]').count(),
    1,
  );
  await category.selectOption({ label });
  assert.equal(await category.inputValue(), custom);
  assert.deepEqual((await visibleAgents.allTextContents()).sort(), [
    "Cedar",
    "Rowan",
  ]);
  assert.equal(await disabledMark(rows).count(), 0);
  await capture(page, `agents-runtime-filter-${width}.png`);

  await categoryTab.click();
  await page.getByRole("searchbox", { name: "搜索类别" }).fill(label);
  const published = categoryRow(custom);
  await published.getByText(label, { exact: true }).waitFor();
  await published.getByText("仅子 Issue", { exact: true }).waitFor();
  await published.getByText("启用", { exact: true }).waitFor();
  assert.equal(await published.getByRole("link").count(), 2);
  await capture(page, `agents-runtime-categories-${width}.png`);

  if (!categoryConfig || !fixtureDb) return;
  const directoryRoute = "**/api/v1/agents";
  await agentsTab.click();
  await category.selectOption("review");
  await page.route(directoryRoute, async (route) => {
    const response = await route.fetch();
    const json = await response.json();
    delete json.categories;
    await route.fulfill({ response, json });
  });
  await refresh.click();
  await page.waitForFunction(
    (id) => document.querySelector(`option[value="${id}"]`)?.textContent === id,
    custom,
  );
  assert.equal(await category.inputValue(), "");
  assert.equal(new URL(page.url()).searchParams.get("category"), "review");
  await category.selectOption(custom);
  assert.equal(await category.inputValue(), custom);
  assert.deepEqual((await visibleAgents.allTextContents()).sort(), [
    "Cedar",
    "Rowan",
  ]);
  assert.equal(await disabledMark(rows).count(), 0);
  assert.equal(await category.locator('option[value="review"]').count(), 0);
  await categoryTab.click();
  await published.getByText("目录未确认", { exact: true }).waitFor();
  assert.equal(
    await published.getByText("范围未知", { exact: true }).count(),
    1,
  );
  await page.unroute(directoryRoute);

  const original = JSON.parse(await readFile(categoryConfig, "utf8"));
  const [declaration] = original;
  const next = {
    ...declaration,
    id: "unallocated-work-fixture",
    display_name: "Review-ready build",
    top_level: true,
    delegated: false,
  };
  async function publish(categories) {
    const pending = `${categoryConfig}.pending`;
    await writeFile(pending, JSON.stringify(categories));
    await rename(pending, categoryConfig);
  }
  const db = new DatabaseSync(fixtureDb);
  const profiles = db
    .prepare(
      "SELECT id, profile FROM runners WHERE id IN ('current-runner','idle-runner')",
    )
    .all();
  try {
    db.exec(`
      UPDATE runners SET last_seen=unixepoch() WHERE id IN ('current-runner','previous-runner');
      UPDATE runners SET last_seen=unixepoch() - 60 WHERE id='idle-runner';
    `);
    await publish([
      { ...declaration, display_name: "Specialized delivery", enabled: false },
      next,
    ]);
    await refresh.click();
    await published
      .getByText("Specialized delivery", { exact: true })
      .waitFor();
    await published.getByText("已停用", { exact: true }).waitFor();
    await categoryRow(next.id)
      .getByText("仅顶层 Issue", { exact: true })
      .waitFor();
    await agentsTab.click();
    assert.equal(await category.inputValue(), custom);
    assert.equal(
      await selectedOption.textContent(),
      "Specialized delivery（已停用）",
    );
    assert.deepEqual((await visibleAgents.allTextContents()).sort(), [
      "Cedar",
      "Rowan",
    ]);
    await disabledMark(cedar).waitFor();
    await disabledMark(rowan).waitFor();
    await cedar.getByText("在线", { exact: true }).waitFor();
    await cedar.getByText("1 个任务运行中", { exact: true }).waitFor();
    await rowan.getByText("离线", { exact: true }).waitFor();
    assert.equal(await disabledMark(rows).count(), 2);
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    await capture(page, `agent-category-disabled-${width}.png`);

    await category.selectOption("");
    const online = agentRow("worker").filter({ hasText: "current-runner" });
    const offline = agentRow("worker").filter({ hasText: "idle-runner" });
    await online.getByText("在线", { exact: true }).waitFor();
    await offline.getByText("离线", { exact: true }).waitFor();
    await agentRow("Juniper").waitFor();
    assert.equal(await disabledMark(rows).count(), 2);
    assert.equal(await disabledMark(online).count(), 0);
    assert.equal(await disabledMark(offline).count(), 0);
    assert.equal(await disabledMark(agentRow("Juniper")).count(), 0);

    if (width === 1440) {
      // Keep serving the disabled catalogue, but simulate a legacy/partial
      // response or an unreadable enabled value for the linked category.
      for (const variant of ["missing", "unreadable"]) {
        const partial = async (route) => {
          const response = await route.fetch();
          const json = await response.json();
          if (variant === "missing") delete json.categories;
          else
            json.categories.find(({ id }) => id === custom).enabled = "false";
          await route.fulfill({ response, json });
        };
        await page.route(directoryRoute, partial);
        await refresh.click();
        await disabledMark(cedar).waitFor({ state: "hidden" });
        assert.equal(await disabledMark(rows).count(), 0);
        await cedar.getByText("在线", { exact: true }).waitFor();
        await cedar.getByText("1 个任务运行中", { exact: true }).waitFor();
        await page.unroute(directoryRoute, partial);
        await refresh.click();
        await disabledMark(cedar).waitFor();
      }
    }

    await category.selectOption(custom);
    await publish([declaration, next]);
    await refresh.click();
    await disabledMark(cedar).waitFor({ state: "hidden" });
    assert.equal(await disabledMark(rows).count(), 0);
    assert.equal(await selectedOption.textContent(), label);
    await cedar.getByText("在线", { exact: true }).waitFor();
    await cedar.getByText("1 个任务运行中", { exact: true }).waitFor();
    await rowan.getByText("离线", { exact: true }).waitFor();
    await capture(page, `agent-category-reenabled-${width}.png`);

    if (width !== 1440) return;
    await category.selectOption(next.id);
    assert.equal(await visibleAgents.count(), 0);
    await category.selectOption(custom);

    // A removed declaration keeps its disabled catalogue record. Once the
    // Runner profiles stop advertising it, there is no filterable option.
    await publish([next]);
    const update = db.prepare("UPDATE runners SET profile=? WHERE id=?");
    for (const { id, profile } of profiles) {
      const current = JSON.parse(profile);
      current.agents = current.agents.filter(
        (agent) => agent.category !== custom,
      );
      update.run(JSON.stringify(current), id);
    }
    await refresh.click();
    await selectedOption.waitFor({ state: "detached" });
    await page.waitForURL((current) => !current.searchParams.has("category"));
    assert.equal(await category.inputValue(), "");
    assert.ok(!(await visibleAgents.allTextContents()).includes("Cedar"));
    await categoryTab.click();
    await published.getByText("已停用", { exact: true }).waitFor();
    assert.equal(await published.getByRole("link").count(), 0);
  } finally {
    const restore = db.prepare("UPDATE runners SET profile=? WHERE id=?");
    for (const { id, profile } of profiles) restore.run(profile, id);
    db.exec("UPDATE runners SET last_seen=unixepoch() WHERE id='idle-runner'");
    db.close();
    await publish(original);
  }
  await refresh.click();
  await published.getByText(label, { exact: true }).waitFor();
}

const browser = await chromium.launch({ args: ["--no-proxy-server"] });

async function verifyHistoricalConfigCopy() {
  const page = await browser.newPage({
    viewport: { width: 1440, height: 844 },
  });
  const assignment = "copy-review-fixture";
  const target = `${url}/agents?selected=retired-runner%3Aworker&assignment=${assignment}`;
  const removed = "该 Agent 已从当前配置中移除";
  const unknown = "暂无法确认当前配置";
  let variant = "retired";
  await page.route(
    `**/api/v1/agents?assignment=${assignment}`,
    async (route) => {
      if (variant === "failed") return route.fulfill({ status: 503, json: {} });
      const response = await route.fetch();
      const json = await response.json();
      const runner = json.runners.find(
        ({ profile }) => profile.runner_id === "retired-runner",
      );
      const agent = runner.profile.agents.find(({ id }) => id === "worker");
      assert.ok(agent && runner.retired_at != null);
      json.source_assignment = {
        assignment_id: assignment,
        runner_id: runner.profile.runner_id,
        host_id: runner.profile.host_id,
        agent,
      };
      if (variant === "mismatched") runner.profile.host_id = "other-host";
      if (variant === "ambiguous") {
        runner.retired_at = null;
        json.runners.push({ ...runner });
      }
      if (["removed", "offline"].includes(variant)) {
        runner.profile.agents = runner.profile.agents.filter(
          ({ id }) => id !== "worker",
        );
        runner.retired_at = null;
        runner.online = variant === "removed";
      }
      await route.fulfill({ response, json });
    },
  );
  try {
    await page.goto(target);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    const detail = page.getByRole("complementary", { name: "worker 详情" });
    await detail.getByText(removed, { exact: true }).waitFor();
    const refresh = page.getByRole("button", { name: "重新读取", exact: true });
    for (const [next, expected] of [
      ["failed", unknown],
      ["removed", removed],
      ["offline", unknown],
      ["retired", removed],
      ["mismatched", unknown],
      ["retired", removed],
      ["ambiguous", unknown],
    ]) {
      variant = next;
      await refresh.click();
      await detail.getByText(expected, { exact: true }).waitFor();
      assert.equal(
        await detail
          .getByText(expected === removed ? unknown : removed, { exact: true })
          .count(),
        0,
      );
      await detail.getByRole("heading", { name: "当时分配的配置" }).waitFor();
      assert.equal(page.url(), target);
      if (next === "failed")
        await capture(page, "agent-historical-config-unconfirmed-1440.png");
    }
  } finally {
    await page.close();
  }
}

try {
  await verifyHistoricalConfigCopy();
  for (const width of [1440, 390]) {
    const page = await browser.newPage({
      viewport: { width, height: 844 },
      hasTouch: width === 390,
      isMobile: width === 390,
    });
    const errors = [];
    const documents = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("request", (request) => {
      if (request.resourceType() === "document") documents.push(request.url());
    });
    await page.goto(url);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    if (width === 390) {
      await page.getByRole("button", { name: "通知", exact: true }).click();
      const notifications = page.getByRole("region", { name: "工作通知" });
      await notifications.getByRole("button", { name: "关闭" }).click();
      await page.getByRole("link", { name: "更多" }).click();
    }
    await page.getByRole("link", { name: "Agent 列表", exact: true }).click();
    await page
      .getByRole("heading", { name: "Agent 列表", exact: true })
      .waitFor();
    page.on("console", (message) => {
      if (message.type() === "error") errors.push(message.text());
    });
    const workers = page
      .locator("button.agent-row")
      .filter({ hasText: "fixture-worker" });
    await workers.first().waitFor();
    assert.equal(await workers.count(), 3);
    assert.equal(
      await workers.filter({ hasText: "retired-runner" }).count(),
      0,
    );
    await workers.filter({ hasText: "previous-runner" }).waitFor();
    await capture(page, `resource-agents-${width}.png`);
    const search = page.getByRole("searchbox", { name: "搜索名称或 ID" });
    if (width === 1440) {
      await search.fill("synthetic-filter");
      await page.waitForURL(`${url}/agents?q=synthetic-filter`);
      assert.equal(await workers.count(), 0);
      await page.getByRole("link", { name: "Agent 列表", exact: true }).click();
      await page.waitForURL(`${url}/agents`);
      assert.equal(await search.inputValue(), "");
      assert.equal(await workers.count(), 3);
      await page.goBack({ waitUntil: "commit" });
      await page.waitForURL(`${url}/agents?q=synthetic-filter`);
      assert.equal(await search.inputValue(), "synthetic-filter");
      await page.goForward({ waitUntil: "commit" });
      await page.waitForURL(`${url}/agents`);
      assert.equal(await search.inputValue(), "");
    }
    const category = page.getByLabel("类别筛选");
    assert.equal(
      await category.locator('option[value="implementation"]').textContent(),
      "Implementation",
    );
    await category.selectOption("implementation");
    await search.fill("worker");
    assert.equal(await page.locator("button.agent-row").count(), 3);
    await page.getByLabel("运行位置或方式筛选").selectOption("host:devbox");
    assert.equal(await workers.count(), 2);
    const chosen = workers.filter({ hasText: "current-runner" });
    await chosen
      .getByText(width === 390 ? /^implementation ·/ : /^implementation$/)
      .waitFor();
    await chosen.click();
    const inspector = page.locator(
      ".agent-inspector:visible, .agent-standalone:visible",
    );
    await inspector
      .getByRole("heading", { name: "worker", exact: true })
      .waitFor();
    await inspector.getByText("image_gen", { exact: true }).waitFor();
    await inspector.getByText("implementation", { exact: true }).waitFor();
    if (width === 390) {
      await page.getByRole("button", { name: /返回列表/ }).click();
      assert.equal(await search.inputValue(), "worker");
      assert.ok(await chosen.evaluate((row) => row === document.activeElement));
    }
    await page.getByRole("tab", { name: "任务类别", exact: true }).click();
    await page
      .getByRole("tabpanel", { name: "任务类别" })
      .getByText("implementation-economy", { exact: true })
      .waitFor();
    assert.equal(
      await page.getByRole("link", { name: /retired-runner/ }).count(),
      0,
    );
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );

    await exerciseCategories(page, width);

    if (fixtureDb) {
      // The controlled category reload above can outlast the fixture's
      // one-shot heartbeats and move the sample into the next elapsed minute.
      // Anchor both observations immediately before testing host activity.
      const db = new DatabaseSync(fixtureDb);
      try {
        db.exec(`
          UPDATE runners SET last_seen=unixepoch()
            WHERE id IN ('current-runner','previous-runner','idle-runner');
          UPDATE task_runs SET observation=json_set(observation, '$.started_at', unixepoch() - 258)
            WHERE id='run-87';
        `);
      } finally {
        db.close();
      }
    }
    if (width === 390) await page.getByRole("link", { name: "更多" }).click();
    await page.getByRole("link", { name: "主机", exact: true }).click();
    await page.waitForURL(`${url}/hosts`);
    await page.getByText(/执行主机 · 2 台 · 2 台在线/).waitFor();
    const host = page.getByRole("region", { name: "主机 devbox" });
    const idle = page.getByRole("region", { name: "主机 smallbox" });
    assert.match(
      await host.locator(".execution-host-count").innerText(),
      /3.*6.*槽位/,
    );
    assert.match(
      await idle.locator(".execution-host-count").innerText(),
      /0.*12.*槽位/,
    );
    const current = host
      .locator("details")
      .filter({ hasText: "current-runner" });
    const draining = host
      .locator("details")
      .filter({ hasText: "previous-runner" });
    const idleRunner = idle.locator("details");
    assert.equal(await host.locator("details").count(), 2);
    assert.equal(
      await page.getByText("retired-runner", { exact: true }).count(),
      0,
    );
    await current.getByText("Cedar", { exact: true }).waitFor();
    await current.getByText("Laurel", { exact: true }).waitFor();
    assert.equal(
      await current
        .getByRole("link", { name: /#86 展示派发来源/ })
        .getAttribute("href"),
      "/issues/86",
    );
    assert.equal(
      await current
        .getByRole("link", { name: "实现派发与接手条目" })
        .getAttribute("href"),
      "/issues/87",
    );
    assert.match(
      await current.locator(".host-run-time").first().innerText(),
      /^4 分/,
    );
    await draining.getByText("收尾中", { exact: true }).waitFor();
    await draining.getByText("Maple", { exact: true }).waitFor();
    assert.equal(await draining.getByLabel("启动时间未知").innerText(), "—");
    assert.equal(await host.getByText(/不展示/).count(), 0);
    assert.equal(await idleRunner.evaluate((details) => details.open), false);
    await capture(page, `execution-hosts-render-${width}.png`);
    const toggle = current.locator("summary");
    await toggle.focus();
    await page.keyboard.press("Enter");
    assert.equal(await current.evaluate((details) => details.open), false);
    assert.equal(await draining.evaluate((details) => details.open), true);
    assert.ok(
      await toggle.evaluate((summary) => summary === document.activeElement),
    );
    await page.keyboard.press("Space");
    assert.equal(await current.evaluate((details) => details.open), true);
    if (width === 390) await idleRunner.locator("summary").tap();
    else await idleRunner.locator("summary").click();
    await idleRunner.getByText("当前没有运行中的 Task。").waitFor();
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    assert.equal(await page.locator("vite-error-overlay").count(), 0);
    if (fixtureDb) {
      const db = new DatabaseSync(fixtureDb);
      try {
        db.exec(`
          UPDATE runner_replacements SET drained_at=unixepoch() WHERE predecessor='previous-runner';
          UPDATE runners SET last_seen=unixepoch() - 60 WHERE id IN ('previous-runner','idle-runner');
          UPDATE runners SET last_seen=unixepoch() WHERE id='current-runner';
        `);
        await draining.getByText("已排空 · 待退役", { exact: true }).waitFor();
        await idleRunner.getByText("离线", { exact: true }).waitFor();
        await page.getByText(/执行主机 · 2 台 · 1 台在线/).waitFor();
        assert.match(
          await draining.locator("summary").ariaSnapshot(),
          /已排空 · 待退役/,
        );
        assert.match(
          await host.locator(".execution-host-count").innerText(),
          /2.*6.*槽位/,
        );
        await toggle.click();
        await draining.locator("summary").click();
        await draining.getByText("连接已离线，Server 已确认排空。").waitFor();
        await idleRunner.getByText("离线，无法确认正在运行的 Task。").waitFor();
        assert.equal(
          await page.evaluate(() => document.documentElement.scrollWidth),
          width,
        );
        await capture(page, `execution-hosts-pending-retirement-${width}.png`);

        db.exec(
          "UPDATE runners SET last_seen=unixepoch() WHERE id IN ('current-runner','previous-runner','idle-runner')",
        );
        await draining.getByText("当前没有运行中的 Task。").waitFor();
        await draining.getByText("已排空 · 待退役", { exact: true }).waitFor();
        await toggle.click();
        if (width === 1440) {
          db.exec(
            "UPDATE runner_replacements SET drained_at=NULL WHERE predecessor='previous-runner'",
          );
        } else {
          db.exec(
            "UPDATE runner_replacements SET retired_at=unixepoch() WHERE predecessor='previous-runner'",
          );
        }
      } finally {
        db.close();
      }
    }
    if (width === 390 && fixtureDb) {
      await draining.waitFor({ state: "detached" });
      assert.equal(await host.locator("details").count(), 1);
      assert.match(
        await host.locator(".execution-host-count").innerText(),
        /2.*6.*槽位/,
      );
      assert.equal(await current.evaluate((details) => details.open), true);
      assert.equal(await idleRunner.evaluate((details) => details.open), true);
    }
    assert.deepEqual(errors, []);
    assert.deepEqual(documents, [`${url}/`]);
    await page.close();
  }
} finally {
  await browser.close();
}
console.log(
  "PASS desktop and mobile category filters and row status, live catalogue updates and keyboard/touch Runner activity",
);
