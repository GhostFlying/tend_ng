import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { URL } from "node:url";
import { chromium } from "playwright";

const base = process.env.TEND_URL;
const baseline = process.env.TEND_BASELINE_URL;
const screenshots = process.env.TEND_SCREENSHOTS;
const phone = { width: 390, height: 844 };
const desktop = { width: 1440, height: 1000 };
const latestPath = "/api/v1/chats/main/messages";
const network = {
  offline: false,
  latency: 250,
  downloadThroughput: 125_000,
  uploadThroughput: 62_500,
};
const browser = await chromium.launch();

async function login(context, url) {
  const response = await context.request.post(`${url}/api/v1/web/session`, {
    headers: {
      Authorization: `Bearer ${process.env.TEND_TOKEN}`,
      "X-Tend-Web": "1",
      Origin: url,
    },
    data: { remember: false },
  });
  assert.equal(response.status(), 204);
}

async function ready(page, base, errors) {
  page.on("pageerror", (error) => errors.push(error.message));
  page.on("console", (message) => {
    // Full Chromium probes this URL even though neither build has a favicon.
    const favicon =
      message.location().url === `${base}/favicon.ico` &&
      /\b401\b/.test(message.text());
    if (["error", "warning"].includes(message.type()) && !favicon)
      errors.push(message.text());
  });
  await page.goto(base);
  await page.locator("#message-fixture-60").waitFor();
  assert.equal(await page.title(), "Tend");
  assert.equal(new URL(page.url()).pathname, "/");
  assert.deepEqual(errors, []);
}

async function watch(context, page, slow = false) {
  const cdp = await context.newCDPSession(page);
  const requests = new Map();
  await cdp.send("Network.enable");
  if (slow) await cdp.send("Network.emulateNetworkConditions", network);
  cdp.on("Network.requestWillBeSent", (event) => {
    requests.set(event.requestId, {
      path:
        new URL(event.request.url).pathname + new URL(event.request.url).search,
      method: event.request.method,
      start: event.timestamp,
      receivedLength: 0,
    });
  });
  cdp.on("Network.requestServedFromCache", (event) => {
    const request = requests.get(event.requestId);
    if (request) request.cached = true;
  });
  cdp.on("Network.responseReceived", (event) => {
    const request = requests.get(event.requestId);
    if (!request) return;
    const { headers, status } = event.response;
    const header = (name) =>
      Object.entries(headers).find(([key]) => key.toLowerCase() === name)?.[1];
    request.status = status;
    request.cached ||= event.response.fromDiskCache;
    request.encoding = header("content-encoding") ?? "identity";
    request.cacheControl = header("cache-control") ?? null;
    request.validator = Boolean(header("etag"));
    request.bodyBytes = status === 304 ? 0 : Number(header("content-length"));
    if (status === 304) {
      request.finished = event.timestamp;
      request.wireBytes = event.response.encodedDataLength;
    }
  });
  cdp.on("Network.dataReceived", (event) => {
    const request = requests.get(event.requestId);
    if (request) request.receivedLength += event.dataLength;
  });
  cdp.on("Network.loadingFinished", (event) => {
    const request = requests.get(event.requestId);
    if (!request) return;
    request.finished = event.timestamp;
    request.wireBytes = event.encodedDataLength;
    if (request.cached || request.wireBytes === 0) {
      request.cached = true;
      request.bodyBytes = 0;
    } else if (
      Number.isNaN(request.bodyBytes) &&
      request.encoding === "identity"
    ) {
      request.bodyBytes = request.receivedLength;
    }
  });
  cdp.on("Network.loadingFailed", (event) => {
    const request = requests.get(event.requestId);
    // Chromium closes its resource loader for an explicit 304 even when the
    // page's Fetch has already received the valid, bodyless response.
    if (request && request.status !== 304) request.failure = event.errorText;
  });
  const all = () => [...requests.values()];
  return {
    cdp,
    all,
    pages: () =>
      all().filter(
        (entry) => entry.path === latestPath && entry.method === "GET",
      ),
  };
}

async function until(condition, message) {
  const deadline = Date.now() + 10_000;
  while (Date.now() < deadline) {
    if (await condition()) return;
    await new Promise((resolve) => setTimeout(resolve, 30));
  }
  assert.fail(message);
}

async function setVisibility(page, hidden) {
  // Keep Chromium timers running in both builds to test the application's
  // visibility policy independently of the browser's background throttling.
  await page.evaluate((next) => {
    Object.defineProperty(document, "hidden", {
      configurable: true,
      value: next,
    });
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      value: next ? "hidden" : "visible",
    });
    document.dispatchEvent(new Event("visibilitychange"));
  }, hidden);
}

function summary(entry) {
  const {
    path,
    status,
    bodyBytes,
    wireBytes,
    cached,
    encoding,
    validator,
    cacheControl,
  } = entry;
  return {
    path,
    status,
    bodyBytes,
    wireBytes,
    cached: Boolean(cached),
    encoding,
    validator,
    cacheControl,
  };
}

function finishedAssets(tracked) {
  return tracked
    .all()
    .filter((entry) => entry.path.startsWith("/assets/") && entry.finished);
}

async function compare(url, candidate) {
  const context = await browser.newContext({
    viewport: phone,
    isMobile: true,
    hasTouch: true,
  });
  try {
    await login(context, url);
    const page = await context.newPage();
    await page.bringToFront();
    const tracked = await watch(context, page, true);
    const errors = [];
    await ready(page, url, errors);
    try {
      await until(
        () => tracked.pages().filter((entry) => entry.finished).length >= 3,
        "three foreground polls",
      );
    } catch (error) {
      console.error({ candidate, pages: tracked.pages(), errors });
      throw error;
    }
    const samples = tracked
      .pages()
      .filter((entry) => entry.finished)
      .slice(0, 3);
    assert.equal(samples[0].status, 200);
    for (const sample of samples.slice(1))
      assert.equal(sample.status, candidate ? 304 : 200);
    const assets = finishedAssets(tracked);
    const entry = assets.find((entry) => /\/index-[^/]+\.js$/.test(entry.path));
    assert.equal(entry.encoding, candidate ? "br" : "identity");
    assert.equal(entry.validator, candidate);
    assert.equal(assets.length, 3);

    await setVisibility(page, true);
    const hideStart = tracked.pages().length;
    await page.waitForTimeout(2400);
    const newWhileHidden = tracked.pages().length - hideStart;
    if (candidate) assert.equal(newWhileHidden, 0);
    const resumeAt = Date.now();
    await setVisibility(page, false);
    const prior = tracked.pages().length;
    // The visibility listener may enqueue the request before the probe returns.
    await until(
      () => tracked.pages().length > (candidate ? hideStart : prior),
      "request after foregrounding",
    );
    const resumeObservedMs = Date.now() - resumeAt;
    assert.deepEqual(errors, []);
    await page.close();

    const reopened = await context.newPage();
    const warm = await watch(context, reopened, true);
    await ready(reopened, url, errors);
    const warmAssets = finishedAssets(warm);
    assert.equal(warmAssets.length, 3);
    assert.equal(
      warmAssets.every((request) => request.cached),
      candidate,
    );
    await reopened.close();

    return {
      coldAssets: assets.map(summary),
      warmAssets: warmAssets.map(summary),
      foregroundSamples: samples.map(summary),
      gapsAfterResponseMs: samples
        .slice(1)
        .map((sample, index) =>
          Math.round(1000 * (sample.start - samples[index].finished)),
        ),
      hiddenWindowMs: 2400,
      newWhileHidden,
      resumeObservedMs,
    };
  } finally {
    await context.close();
  }
}

async function inspectPhone() {
  const context = await browser.newContext({
    viewport: phone,
    isMobile: true,
    hasTouch: true,
  });
  const fixture = new DatabaseSync(
    join(process.env.TEND_FIXTURE_ROOT, "server.sqlite"),
  );
  try {
    await login(context, base);
    const page = await context.newPage();
    await page.bringToFront();
    const tracked = await watch(context, page);
    const errors = [];
    await ready(page, base, errors);
    const editor = page.getByRole("textbox", { name: "发消息给 Tend" });
    const expand = page.getByRole("button", { name: "发消息…", exact: true });
    const timeline = page.locator(".timeline");
    const measure = () =>
      timeline.evaluate((view) => ({
        top: view.scrollTop,
        height: view.clientHeight,
        end: view.scrollHeight - view.clientHeight - view.scrollTop,
      }));
    const position = async (relative) => {
      await timeline.evaluate((view, relative) => {
        view.scrollTop = (view.scrollHeight - view.clientHeight) * relative;
      }, relative);
      await page.waitForTimeout(80);
    };
    const wheel = async (delta) => {
      await page.mouse.move(200, 270);
      await page.mouse.wheel(0, delta);
    };
    const swipe = async (direction) => {
      const start = direction > 0 ? 530 : 320;
      const step = direction * -17;
      await tracked.cdp.send("Input.dispatchTouchEvent", {
        type: "touchStart",
        touchPoints: [{ x: 200, y: start }],
      });
      for (let i = 1; i <= 8; i += 1) {
        await tracked.cdp.send("Input.dispatchTouchEvent", {
          type: "touchMove",
          touchPoints: [{ x: 200, y: start + step * i }],
        });
        await page.waitForTimeout(28);
      }
      await page.waitForTimeout(160);
      await tracked.cdp.send("Input.dispatchTouchEvent", {
        type: "touchEnd",
        touchPoints: [],
      });
    };
    const collapsed = () => expand.waitFor({ state: "visible" });
    const expanded = () => editor.waitFor({ state: "visible" });

    await expanded();
    await position(1);
    await page.screenshot({
      path: join(screenshots, "main-chat-mobile-expanded.png"),
    });
    await wheel(-8);
    await page.waitForTimeout(80);
    assert.equal(
      await expand.isVisible(),
      false,
      "short upward motion inside the latest zone stays expanded",
    );
    await swipe(-1);
    await collapsed();
    await position(0.7);
    await page.screenshot({
      path: join(screenshots, "main-chat-mobile-collapsed.png"),
    });
    await page.waitForTimeout(400);
    await timeline.evaluate((view) => {
      view.scrollTop = view.scrollHeight - view.clientHeight - 40;
    });
    await swipe(1);
    await until(
      async () => (await measure()).end < 2,
      "touch returned to the latest messages",
    );
    await expanded();
    assert.equal(
      await editor.evaluate((node) => document.activeElement === node),
      false,
    );

    const older = page.getByRole("button", { name: "读取更早的消息" });
    const focusTimeline = () =>
      timeline.evaluate((view) => view.focus({ preventScroll: true }));
    await focusTimeline();
    await position(0.65);
    await page.keyboard.press("PageDown");
    await collapsed();
    await wheel(120);
    await page.waitForTimeout(100);
    assert.equal(
      await expand.isVisible(),
      true,
      "scrolling down inside history stays collapsed",
    );
    await page.waitForTimeout(400);
    for (const moveFocus of [
      () => page.keyboard.press("Tab"),
      () => older.evaluate((button) => button.focus()),
    ]) {
      await focusTimeline();
      await position(0.65);
      const start = (await measure()).top;
      await wheel(-8);
      await until(
        async () => (await measure()).top < start,
        "short upward wheel moved the timeline",
      );
      assert.equal(await expand.isVisible(), true);
      await moveFocus();
      await until(
        async () => (await measure()).top <= 1,
        "the browser scrolled the focused history button into view",
      );
      assert.equal(
        await older.evaluate((button) => document.activeElement === button),
        true,
      );
      assert.equal(await expand.isVisible(), true, "auto-focus is not reading");
    }
    await focusTimeline();
    await position(0.65);
    await page.keyboard.press("PageUp");
    await page.waitForTimeout(100);
    assert.equal(
      await expand.isVisible(),
      true,
      "paging up inside history stays collapsed",
    );
    await page.keyboard.press("End");
    await expanded();

    await position(1);
    const initialHeight = (await measure()).height;
    const bottom = (await measure()).top;
    await wheel(-40);
    await collapsed();
    assert.ok(
      Math.abs((await measure()).top - (bottom - 40)) < 4,
      "collapse preserves top even near the end",
    );
    assert.ok((await measure()).height - initialHeight >= 80);
    const beforeTap = (await measure()).top;
    await expand.tap();
    await expanded();
    assert.ok(Math.abs((await measure()).top - beforeTap) < 2);
    assert.equal(
      await editor.evaluate((node) => document.activeElement === node),
      true,
    );

    await editor.fill("保留草稿与选区");
    await editor.evaluate((node) => node.setSelectionRange(2, 5, "backward"));
    await position(0.6);
    await wheel(150);
    await page.waitForTimeout(100);
    assert.equal(await expand.isVisible(), false, "focused editor stays open");
    await tracked.cdp.send("Input.imeSetComposition", {
      text: "拼音",
      selectionStart: 2,
      selectionEnd: 2,
    });
    await wheel(100);
    await page.waitForTimeout(100);
    assert.equal(await expand.isVisible(), false, "composition stays open");
    await tracked.cdp.send("Input.insertText", { text: "拼音" });
    assert.match(await editor.inputValue(), /拼音/);
    await editor.evaluate((node) => {
      node.setSelectionRange(1, 4, "backward");
      node.blur();
    });
    const draft = await editor.inputValue();
    await wheel(130);
    await collapsed();
    await expand.tap();
    assert.equal(await editor.inputValue(), draft);
    assert.deepEqual(
      await editor.evaluate((node) => [
        node.selectionStart,
        node.selectionEnd,
        node.selectionDirection,
      ]),
      [1, 4, "backward"],
    );
    await editor.evaluate((node) => node.blur());

    await position(0.94);
    await wheel(128);
    await collapsed();
    await page.locator("#message-fixture-60 .reference").click();
    await page.waitForFunction(
      () => document.location.hash === "#message-fixture-58",
    );
    await page.waitForTimeout(150);
    assert.equal(
      await expand.isVisible(),
      true,
      "reference jump is not a reading gesture",
    );
    await position(0);
    const retained = page.locator("#message-fixture-11");
    const previousY = (await retained.boundingBox()).y;
    await older.click();
    await page.locator("#message-fixture-1").waitFor();
    assert.ok(
      Math.abs((await retained.boundingBox()).y - previousY) < 3,
      "history keeps visible rows anchored",
    );
    assert.equal(
      await expand.isVisible(),
      true,
      "history positioning does not reveal the composer",
    );

    const question = page.locator("#message-fixture-58");
    await question.getByRole("button", { name: "回复", exact: true }).tap();
    await expanded();
    assert.equal(
      await editor.evaluate((node) => document.activeElement === node),
      true,
    );
    const quote = page.locator(".composer-reply");
    const reference = await quote.textContent();
    assert.match(reference, /回复：/);
    await editor.evaluate((node) => node.blur());
    await position(0.8);
    await wheel(150);
    await collapsed();
    await expand.tap();
    assert.equal(await quote.textContent(), reference);
    assert.equal(await editor.inputValue(), draft);
    await quote.getByRole("button", { name: "取消引用" }).tap();
    await editor.evaluate((node) => node.blur());
    await position(0.8);
    await wheel(150);
    await collapsed();

    assert.deepEqual(
      await page.evaluate(async () => {
        const path = "/api/v1/chats/main/messages";
        const current = await fetch(path, { cache: "no-store" });
        const conditional = await fetch(path, {
          cache: "no-store",
          headers: { "If-None-Match": current.headers.get("ETag") },
        });
        return [conditional.status, await conditional.text()];
      }),
      [304, ""],
    );
    await setVisibility(page, true);
    const hiddenCount = tracked.pages().length;
    fixture.exec(
      "UPDATE router_inputs SET outcome='completed', error=NULL WHERE message_seq=59",
    );
    await page.waitForTimeout(2100);
    assert.equal(tracked.pages().length, hiddenCount);
    assert.equal(
      await page.locator("#message-fixture-59 .message-state.error").count(),
      1,
    );
    await setVisibility(page, false);
    await page
      .locator("#message-fixture-59 .message-state.error")
      .waitFor({ state: "detached" });
    assert.equal(
      tracked.pages().at(-1).status,
      200,
      "receipt alone invalidates the page",
    );

    await position(0.985);
    await expand.tap();
    await expanded();
    await editor.evaluate((node) => node.blur());
    await position(1);
    fixture
      .prepare(
        "INSERT INTO chat_messages(id,chat_id,text,reply_to) VALUES(?,'main',?,?)",
      )
      .run("fixture-new-reply", "后台到达的新回复", "fixture-59");
    await page.getByText("后台到达的新回复", { exact: true }).waitFor();
    assert.ok((await measure()).end < 2);
    assert.equal(
      await expand.isVisible(),
      false,
      "following a new reply cannot collapse the composer",
    );

    // Hold the POST response, then scroll as a reader before the send confirms.
    const post = Promise.withResolvers();
    const release = Promise.withResolvers();
    await page.route(`**${latestPath}`, async (route) => {
      if (route.request().method() === "POST") {
        post.resolve(route.request().postDataJSON());
        await release.promise;
      }
      await route.continue();
    });
    await editor.fill("Hello, Tend.");
    await editor.press("Enter");
    assert.equal((await post.promise).text, "Hello, Tend.");
    await editor.evaluate((node) => node.blur());
    await position(0.62);
    await wheel(150);
    await collapsed();
    release.resolve();
    await page.getByText("Hello from the Router.", { exact: true }).waitFor();
    await until(
      async () => (await measure()).end < 2,
      "confirmed send returns to latest",
    );
    assert.equal(
      await expand.isVisible(),
      true,
      "send and reply scrolling keep the composer state",
    );
    assert.deepEqual(errors, []);
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      phone.width,
    );
  } finally {
    fixture.close();
    await context.close();
  }
}

try {
  await mkdir(screenshots, { recursive: true });
  if (baseline) {
    const old = await compare(baseline, false);
    const current = await compare(base, true);
    await writeFile(
      join(screenshots, "main-chat-weak-network.json"),
      JSON.stringify(
        {
          browser: browser.version(),
          viewport: phone,
          network,
          visibility:
            "document.hidden, visibilityState and visibilitychange fixture",
          baseline: old,
          candidate: current,
        },
        null,
        2,
      ) + "\n",
    );
  }
  const context = await browser.newContext({ viewport: desktop });
  const errors = [];
  await login(context, base);
  const page = await context.newPage();
  await ready(page, base, errors);
  await page.screenshot({ path: join(screenshots, "main-chat-desktop.png") });
  await page.locator(".timeline").evaluate((view) => {
    view.scrollTop *= 0.9;
  });
  await page.mouse.move(700, 420);
  await page.mouse.wheel(0, 180);
  assert.equal(
    await page.getByRole("textbox", { name: "发消息给 Tend" }).isVisible(),
    true,
  );
  assert.deepEqual(errors, []);
  await context.close();
  await inspectPhone();
  console.log(
    "PASS main Chat with real Server in Chromium: mobile reading, editing/IME, history, reference, visibility, receipts, reply and send",
  );
} finally {
  await browser.close();
}
