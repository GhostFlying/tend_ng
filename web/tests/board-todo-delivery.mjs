// Invoked by feishu_board_router.py --web-dir against its isolated Server.
import assert from "node:assert/strict";
import { join } from "node:path";
import { chromium } from "playwright";

const browser = await chromium.launch({ channel: "chromium" });
try {
  const page = await browser.newPage({
    viewport: { width: 1280, height: 960 },
  });
  const posts = [];
  page.on("request", (r) => {
    if (r.method() === "POST" && r.url().includes("/todos/"))
      posts.push(r.postDataJSON());
  });
  await page.goto(
    process.env.TEND_URL + "/feishu-suggestions?chat=oc_board&item=frame",
  );
  await page.getByLabel("访问令牌").fill(process.env.TEND_TOKEN);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const card = page.getByRole("region", { name: "合成验收记录" });
  const dialog = page.getByRole("dialog", { name: "预览待办" });
  async function preview(text) {
    const row = card.locator(".fs-todos li").filter({ hasText: text });
    await row.getByRole("button", { name: "预览与转交" }).click();
    await dialog.getByText(text, { exact: true }).waitFor();
  }
  await preview("核对样例数据的来源并交付调查报告");
  if (process.env.TEND_SCREENSHOTS)
    await page.screenshot({
      path: join(process.env.TEND_SCREENSHOTS, "todo-preview.png"),
    });
  await dialog.getByRole("button", { name: "关闭" }).click();
  assert.deepEqual(posts, []);
  for (const [text, mode] of [
    ["把三个阶段整理为 Markdown 列表", "sync"],
    ["核对样例数据的来源并交付调查报告", "work"],
    ["Add an export button in example. Compare against fixture.ext.", "work"],
    ["把三个阶段整理为 Markdown 列表", "work"],
  ]) {
    await preview(text);
    await dialog
      .getByRole("button", {
        name: mode === "work" ? "转交主 Chat 并开始工作" : "仅同步这条待办",
      })
      .click();
    await dialog.waitFor({ state: "hidden" });
    assert.deepEqual(posts.at(-1), { revision: 4, mode });
  }
  await card.getByRole("link", { name: /查看答复/ }).waitFor();
  assert.equal(
    await card.getByRole("link", { name: /已受理 · Issue/ }).count(),
    2,
  );
  await card.getByRole("link", { name: /已同步/ }).waitFor();
  if (process.env.TEND_SCREENSHOTS)
    await page.screenshot({
      path: join(process.env.TEND_SCREENSHOTS, "todo-results.png"),
    });
  for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: width === 390 ? 844 : 960 });
    const button = card.getByRole("button", { name: "仅同步整项到主 Chat" });
    // The fixture also exercises an older whole-item handoff on the card.
    const action = (await button.count())
      ? button
      : card.getByRole("button", { name: "带入讨论" });
    await action.scrollIntoViewIfNeeded();
    assert.ok(
      await action.evaluate((el) => {
        const rect = el.getBoundingClientRect();
        return el.contains(
          document.elementFromPoint(rect.x + rect.width / 2, rect.bottom - 2),
        );
      }),
      `results obscure the action at ${width}px`,
    );
    const toolbar = await card.locator(".fs-actions").first().boundingBox();
    const links = await card.locator(".fs-links").boundingBox();
    assert.ok(links.y >= toolbar.y + toolbar.height, `overlap at ${width}px`);
  }
} finally {
  await browser.close();
}
