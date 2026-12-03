import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const [message, source, current, model, effort] = process.argv.slice(2);
const {
  TEND_URL: base,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: output,
} = process.env;
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
try {
  const page = await browser.newPage({
    viewport: { width: 1440, height: 900 },
  });
  const errors = [];
  collectPageErrors(page, errors);
  await page.goto(base);
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const signature = page
    .locator(`#message-${message}`)
    .getByRole("link", { name: "Tend", exact: true });
  await signature.hover();
  const card = page.locator(".agent-name-preview");
  for (const value of ["本轮配置", `Codex · ${source}`, model, effort])
    await card.getByText(value, { exact: true }).waitFor();
  if (output) {
    await mkdir(output, { recursive: true });
    await page.screenshot({
      path: join(output, `chat-${source}-current-${current}.png`),
    });
  }
  await signature.click();
  await page.waitForURL((url) => url.pathname === "/agents");
  const row = page
    .getByRole("button")
    .filter({ has: page.getByText("Tend", { exact: true }) });
  await row.getByText(`Codex · ${current}`, { exact: true }).waitFor();
  await row.getByText(`${model} · ${effort}`, { exact: true }).waitFor();
  assert.equal(await page.title(), "Tend");
  assert.equal(await page.locator("vite-error-overlay").count(), 0);
  assert.deepEqual(errors, []);
  if (output)
    await page.screenshot({ path: join(output, `agents-${current}.png`) });
} finally {
  await browser.close();
}
