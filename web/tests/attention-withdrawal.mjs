import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { isAnonymousSessionProbe } from "./console-errors.mjs";

const {
  TEND_URL: url,
  TEND_TOKEN: token,
  TEND_FIXTURE_DIR: fixture,
  TEND_ISSUE: issue,
  TEND_QUESTION_MESSAGE: message,
  TEND_SCREENSHOTS: screenshots,
} = process.env;
assert(url && token && fixture && issue && message);
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
const errors = [];
const context = await browser.newContext({
  viewport: { width: 1440, height: 1000 },
});

function captureErrors(page) {
  page.on("pageerror", (error) => errors.push(error.message));
  page.on("console", (msg) => {
    if (msg.type() === "error" && !isAnonymousSessionProbe(msg))
      errors.push(msg.text());
  });
}

async function screenshot(page, name) {
  if (!screenshots) return;
  await mkdir(screenshots, { recursive: true });
  await page.screenshot({ path: join(screenshots, name) });
}

try {
  const chat = await context.newPage();
  captureErrors(chat);
  await chat.goto(`${url}/#message-${message}`);
  await chat.getByLabel("访问令牌").fill(token);
  await chat.getByRole("button", { name: "连接", exact: true }).click();
  assert.equal(await chat.title(), "Tend");
  const question = chat.locator(`#message-${message}`);
  await question.getByRole("button", { name: "回复", exact: true }).waitFor();
  assert.equal(await question.getByRole("status").textContent(), "待你决定");
  await question.scrollIntoViewIfNeeded();
  await screenshot(chat, "attention-before.png");

  const details = await context.newPage();
  captureErrors(details);
  await details.setViewportSize({ width: 390, height: 844 });
  await details.goto(`${url}/issues/${issue}`);
  assert.equal(await details.title(), "Tend");
  const choices = details.getByRole("region", { name: "待你决定" });
  const original = "旧指南要保留双栏格式吗？";
  await choices.getByText(original, { exact: true }).waitFor();
  await writeFile(join(fixture, "browser-ready"), "");

  await question.getByText("问题已撤回", { exact: true }).waitFor();
  assert.equal(await question.getByRole("button", { name: "回复" }).count(), 0);
  await question.getByText("新版统一指南不再使用双栏格式。").waitFor();
  await question.scrollIntoViewIfNeeded();
  await screenshot(chat, "attention-chat-withdrawn.png");

  await choices
    .getByText(original, { exact: true })
    .waitFor({ state: "hidden" });
  await choices.getByText("是否保留命令示例？", { exact: true }).waitFor();
  const ledger = details
    .getByRole("list", { name: "对话记录" })
    .getByRole("listitem")
    .filter({ hasText: "撤回了问题" });
  await ledger.getByText(original, { exact: true }).waitFor();
  await ledger.getByText("新版统一指南不再使用双栏格式。").waitFor();
  await ledger
    .getByRole("link", {
      name: "改用同一份统一指南，旧格式不用再确认。",
    })
    .waitFor();
  await ledger.scrollIntoViewIfNeeded();
  assert.equal(
    await details.evaluate(
      () => document.documentElement.scrollWidth > globalThis.innerWidth,
    ),
    false,
  );
  await screenshot(details, "attention-issue-history-mobile.png");
  assert.deepEqual(errors, []);
  console.log("Playwright 1440x1000 chat and 390x844 issue history verified.");
} finally {
  await browser.close();
}
