import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_BOARD_NUMBERS,
  TEND_BOARD_FIXTURE_DB,
  TEND_BOARD_BROWSE_SCREENSHOTS: screenshots,
} = process.env;
assert(url && token && TEND_BOARD_NUMBERS && TEND_BOARD_FIXTURE_DB);
const numbers = JSON.parse(TEND_BOARD_NUMBERS);
if (screenshots) await mkdir(screenshots, { recursive: true });

const stages = [
  "backlog",
  "todo",
  "in_progress",
  "waiting",
  "done",
  "cancelled",
];
const labels = ["待安排", "待推进", "进行中", "等待中", "已完成", "已取消"];
const countValues = [221, 3, 3, 1, 62, 1];

function setFixtureRepository(repo) {
  execFileSync("python3", [
    "-c",
    `import json, sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    db.execute("UPDATE tasks SET repo_ids = ? WHERE id = 'task-waiting'",
               (json.dumps([sys.argv[2]]),))`,
    TEND_BOARD_FIXTURE_DB,
    repo,
  ]);
}

function boardParams(request) {
  const target = new URL(request.url());
  return target.pathname === "/api/v1/issue-board/view"
    ? target.searchParams
    : null;
}
function column(stage) {
  return `[aria-labelledby="board-${stage}"]`;
}

async function exactLength(page, selector, expected) {
  await page.waitForFunction(
    ({ selector, expected }) =>
      document.querySelectorAll(selector).length === expected,
    { selector, expected },
  );
}

async function headers(page, mobile, expected) {
  const selector = mobile
    ? ".board-tabs button small"
    : ".board-column h2 small";
  await page.waitForFunction(
    ({ selector, expected }) => {
      const actual = [...document.querySelectorAll(selector)]
        .filter(
          (node) =>
            globalThis.getComputedStyle(node.parentNode).display !== "none",
        )
        .map((node) => Number(node.textContent));
      return JSON.stringify(actual) === JSON.stringify(expected);
    },
    { selector, expected },
  );
}

async function readNetwork(page, when, action) {
  const response = page.waitForResponse((res) => {
    const params = boardParams(res.request());
    return params !== null && when(params);
  });
  if (action) await action();
  const result = await response;
  assert.equal(result.status(), 200, result.url());
  return result;
}

async function scrollPosition(page, selector) {
  return page
    .locator(selector)
    .evaluate((node) => [node.scrollLeft, node.scrollTop]);
}

async function capture(page, filename) {
  if (!screenshots) return;
  await page.evaluate(() => document.fonts.ready);
  await page.screenshot({ path: join(screenshots, filename) });
}

const browser = await chromium.launch({ args: ["--no-proxy-server"] });
try {
  for (const [width, height] of [
    [1440, 1000],
    [390, 844],
  ]) {
    const mobile = width === 390;
    const page = await browser.newPage({
      viewport: { width, height },
      colorScheme: "light",
    });
    const errors = [];
    collectPageErrors(page, errors);
    const requests = [];
    page.on("request", (request) => {
      const params = boardParams(request);
      if (params) requests.push(params);
    });
    const cards = (stage) => `${column(stage)} .board-card-title`;
    const scope = (stage) => page.locator(column(stage));
    const tab = (stage) =>
      page.getByRole("button", {
        name: new RegExp(`^${labels[stages.indexOf(stage)]}`),
      });
    const cols = (list = requests) =>
      list.filter((p) => p.get("view") === "column");
    const size = page.getByLabel("每页");
    const repo = page.getByLabel("仓库", { exact: true });
    const stageFilter = page.getByLabel("阶段", { exact: true });
    const decision = page.getByLabel("待我决定", { exact: true });
    const query = page.getByLabel("Issue 编号或标题");
    const searchCards = ".board-search-results .board-card-title";

    async function find(text) {
      await query.fill(text);
      await query.press("Enter");
    }

    await page.goto(`${url}/issues`);
    await page.getByLabel("访问令牌").fill(token);
    await page.getByRole("button", { name: "连接", exact: true }).click();
    await page.getByRole("heading", { name: "Issue 看板" }).waitFor();
    assert.equal(new URL(page.url()).pathname, "/issues");
    assert.equal(await page.title(), "Tend");
    assert.equal(await size.inputValue(), "50");
    await headers(page, mobile, countValues);
    if (mobile) {
      await exactLength(page, cards("in_progress"), 3);
      assert.deepEqual(
        cols().map((p) => p.get("stage")),
        ["in_progress"],
      );
      await exactLength(page, ".board-card-title", 3);
      const start = requests.length;
      await readNetwork(
        page,
        (p) => p.get("stage") === "backlog",
        () => tab("backlog").click(),
      );
      assert.deepEqual(
        cols(requests.slice(start)).map((p) => p.get("stage")),
        ["backlog"],
      );
    } else {
      await exactLength(page, cards("done"), 50);
    }
    await exactLength(page, cards("backlog"), 50);
    assert.match(
      await page.locator(cards("backlog")).first().textContent(),
      /核对发布清单/,
    );
    assert.match(
      await page.locator(cards("backlog")).nth(1).textContent(),
      /补充跨时区回归/,
    );
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    assert.equal(await page.locator("vite-error-overlay").count(), 0);
    if (mobile) {
      await capture(page, "issue-board-mobile-390.png");
    } else {
      // The desktop board scrolls horizontally at 1440. Capture the complete
      // six-column composition as well at a width where all columns fit.
      await page.setViewportSize({ width: 1920, height });
      await capture(page, "issue-board-desktop-1920.png");
      await page.setViewportSize({ width, height });
    }

    async function append(stage, cursor, want) {
      await readNetwork(
        page,
        (p) => p.get("stage") === stage && p.get("before") === cursor,
        () => scope(stage).getByRole("button", { name: "加载更早" }).click(),
      );
      await exactLength(page, cards(stage), want);
    }

    await append("backlog", "v1.3172.backlog-172", 100);
    assert.match(
      await page.locator(cards("backlog")).nth(49).textContent(),
      /172$/,
    );
    assert.match(
      await page.locator(cards("backlog")).nth(50).textContent(),
      /171$/,
    );
    if (mobile) await tab("done").click();
    await exactLength(page, cards("done"), 50);
    await append("done", "v1.5013.done-013", 62);
    if (mobile) {
      assert.equal(await page.locator(cards("backlog")).count(), 0);
      await tab("backlog").click();
    }
    await exactLength(page, cards("backlog"), 100);
    await headers(page, mobile, countValues);

    for (const [value, count] of [
      ["100", 100],
      ["200", 200],
      ["all", 221],
    ]) {
      await readNetwork(
        page,
        (p) =>
          p.get("view") === "column" &&
          p.get("stage") === "backlog" &&
          p.get("limit") === value,
        () => size.selectOption(value),
      );
      await exactLength(page, cards("backlog"), count);
    }
    assert.equal(
      await scope("backlog").getByRole("button", { name: "加载更早" }).count(),
      0,
    );
    assert.match(
      await page.locator(cards("backlog")).last().textContent(),
      /001$/,
    );

    // Wait for two real count polls, longer than the bounded first-page
    // refresh interval, and prove no unbounded card request was repeated.
    if (!mobile) await exactLength(page, cards("done"), 62);
    const initialAll = cols().filter((p) => p.get("limit") === "all");
    const firstCounts = await readNetwork(
      page,
      (p) => p.get("view") === "counts",
    );
    assert.deepEqual(
      (await firstCounts.json()).counts,
      Object.fromEntries(stages.map((stage, i) => [stage, countValues[i]])),
    );
    await readNetwork(page, (p) => p.get("view") === "counts");
    assert.deepEqual(
      cols().filter((p) => p.get("limit") === "all"),
      initialAll,
    );
    if (mobile) {
      assert.deepEqual(
        initialAll.map((p) => p.get("stage")),
        ["backlog"],
      );
      const start = requests.length;
      await readNetwork(
        page,
        (p) => p.get("stage") === "done" && p.get("limit") === "all",
        () => tab("done").click(),
      );
      await exactLength(page, cards("done"), 62);
      assert.deepEqual(
        cols(requests.slice(start)).map((p) => p.get("stage")),
        ["done"],
      );
      await tab("backlog").click();
    }

    await repo.selectOption("atlas");
    await headers(page, mobile, [221, 0, 0, 1, 12, 0]);
    await decision.check();
    await headers(page, mobile, [0, 0, 0, 1, 0, 0]);
    await scope("waiting")
      .getByRole("link", { name: "待你决定", exact: true })
      .waitFor();
    await stageFilter.selectOption("done");
    await headers(page, mobile, [0]);
    await scope("done").getByText("暂无 Issue").waitFor();
    await decision.uncheck();
    await headers(page, mobile, [12]);
    await stageFilter.selectOption("");
    await size.selectOption("50");
    if (mobile) await tab("backlog").click();
    await exactLength(page, cards("backlog"), 50);
    await append("backlog", "v1.3172.backlog-172", 100);
    const target = page.locator(cards("backlog")).nth(66);
    await target.scrollIntoViewIfNeeded();
    if (!mobile)
      await page.locator(".board-columns").evaluate((node) => {
        node.scrollLeft = 36;
      });
    const coords = await scrollPosition(page, ".board-columns");
    assert(
      coords[1] > 1500 && (mobile || coords[0] > 0),
      JSON.stringify(coords),
    );
    const detail = await target.getAttribute("href");
    await target.click();
    await page.waitForURL(`**${detail}`);
    const beforeBack = cols().filter(
      (p) => p.get("stage") === "backlog",
    ).length;
    if (mobile) await page.goBack();
    else
      await page.getByRole("link", { name: "返回看板", exact: true }).click();
    await exactLength(page, cards("backlog"), 100);
    assert.equal(await repo.inputValue(), "atlas");
    assert.equal(await size.inputValue(), "50");
    assert.deepEqual(await scrollPosition(page, ".board-columns"), coords);
    assert.equal(
      cols().filter((p) => p.get("stage") === "backlog").length,
      beforeBack,
    );

    await repo.selectOption("");
    await find("发布巡检");
    await exactLength(page, searchCards, 50);
    assert.match(
      await page.locator(searchCards).first().textContent(),
      /同级子项/,
    );
    await page
      .locator(".board-search-results")
      .getByRole("button", { name: "加载更早" })
      .click();
    await exactLength(page, searchCards, 100);
    for (const [value, count] of [
      ["100", 100],
      ["200", 200],
      ["all", 285],
    ]) {
      await readNetwork(
        page,
        (p) => p.get("view") === "search" && p.get("limit") === value,
        () => size.selectOption(value),
      );
      await exactLength(page, searchCards, count);
    }
    const searchTarget = page.locator(searchCards).nth(220);
    await searchTarget.scrollIntoViewIfNeeded();
    const searchCoords = await scrollPosition(page, ".board-search-scroll");
    await searchTarget.click();
    await page.getByRole("link", { name: "返回看板", exact: true }).click();
    await exactLength(page, searchCards, 285);
    assert.equal(await query.inputValue(), "发布巡检");
    assert.deepEqual(
      await scrollPosition(page, ".board-search-scroll"),
      searchCoords,
    );

    await find(`#${numbers.child}`);
    await exactLength(page, searchCards, 1);
    assert.match(await page.locator(searchCards).textContent(), /核对签名子项/);
    assert.equal(
      await page.locator(".board-card-parent a").getAttribute("href"),
      `/issues/${numbers.waiting}`,
    );
    if (mobile) await capture(page, "issue-board-search-mobile-390.png");
    await repo.selectOption("child-only");
    await stageFilter.selectOption("waiting");
    await decision.check();
    await exactLength(page, searchCards, 1);
    await find("100%_LITERAL");
    await exactLength(page, searchCards, 1);
    await repo.selectOption("atlas");
    await page.getByText("没有匹配的 Issue").waitFor();
    await find(String(numbers.waiting));
    await exactLength(page, searchCards, 1);
    assert.match(
      await page.locator(searchCards).textContent(),
      /等待发布流程确认/,
    );
    assert.equal(await page.locator(".board-card-parent").count(), 0);
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    assert.equal(await repo.locator('option[value="fresh-repo"]').count(), 0);
    setFixtureRepository("fresh-repo");
    try {
      await readNetwork(
        page,
        (p) => p.get("view") === "repositories",
        () => page.getByRole("button", { name: "刷新", exact: true }).click(),
      );
      await page.getByText("没有匹配的 Issue").waitFor();
      assert.equal(await repo.inputValue(), "atlas");
      assert.equal(await stageFilter.inputValue(), "waiting");
      assert.equal(await decision.isChecked(), true);
      await repo.selectOption("fresh-repo");
      await exactLength(page, searchCards, 1);
      assert.match(
        await page.locator(searchCards).textContent(),
        /等待发布流程确认/,
      );
    } finally {
      setFixtureRepository("atlas");
    }
    assert.deepEqual(errors, []);
    await page.close();
  }
} finally {
  await browser.close();
}
console.log(
  "PASS desktop and mobile counts, independent page order, four limits, mobile network scope, search, filters, detail return, and manual refresh",
);
