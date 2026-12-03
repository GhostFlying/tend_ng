import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { chromium } from "playwright";
import { collectPageErrors } from "./console-errors.mjs";

const [issue, dispatch, name, id, model, effort] = process.argv.slice(2);
const {
  TEND_URL: base,
  TEND_TOKEN: token,
  TEND_SCREENSHOTS: output,
} = process.env;
const runtime = `Codex · ${id}`;
const browser = await chromium.launch({ args: ["--no-proxy-server"] });
try {
  const page = await browser.newPage({
    viewport: { width: 1440, height: 900 },
  });
  const errors = [];
  collectPageErrors(page, errors);
  await page.goto(`${base}/issues/${issue}#message-${dispatch}`);
  await page.getByLabel("访问令牌").fill(token);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  const signature = page
    .locator(`#message-${dispatch}`)
    .getByRole("link", { name, exact: true });
  await signature.hover();
  const card = page.locator(".agent-name-preview");
  for (const value of [runtime, model, effort])
    await card.getByText(value, { exact: true }).waitFor();
  if (output) {
    await mkdir(output, { recursive: true });
    await page.screenshot({ path: join(output, `router-${id}-preview.png`) });
  }

  await signature.click();
  await page.waitForURL((url) => url.pathname === "/agents");
  const row = page
    .getByRole("button")
    .filter({ has: page.getByText(name, { exact: true }) });
  await row.getByText(runtime, { exact: true }).waitFor();
  await row.getByText(`${model} · ${effort}`, { exact: true }).waitFor();
  assert.equal(await page.title(), "Tend");
  assert.equal(await page.locator("vite-error-overlay").count(), 0);
  assert.deepEqual(errors, []);
  if (output)
    await page.screenshot({ path: join(output, `router-${id}-directory.png`) });
} finally {
  await browser.close();
}
