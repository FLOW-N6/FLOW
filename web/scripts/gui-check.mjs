// Regressions for pagination, virtualization, horizontal scrolling and bounded reading.
// Start npm run dev, then: npm run gui -- [http://127.0.0.1:5199]
import assert from "node:assert/strict";
import { chromium } from "playwright-core";
import { findChrome } from "./browser.mjs";

const base = process.argv[2] ?? "http://127.0.0.1:5199";
const browser = await chromium.launch({ executablePath: findChrome(), headless: true });
try {
  const page = await browser.newPage({ viewport: { width: 1000, height: 700 } });
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.route("**/__gui-check?*", (route) => route.fulfill({ contentType: "text/html", body: `<!doctype html>
    <html><head><style>html,body,#root{height:100%;margin:0}#root{display:flex;flex-direction:column}.data-table{height:450px;flex:1;min-height:0}</style></head>
    <body><div id="root"></div><script type="module" src="/scripts/gui-fixture.tsx"></script></body></html>` }));
  const open = (mode) => page.goto(`${base}/__gui-check?mode=${mode}`);
  await open("table");
  // The first visit compiles the fixture and its imports on demand in a just-started Vite:
  // that alone can take longer than the default 30 s.
  await page.locator("tbody tr").first().waitFor({ timeout: 120000 });
  assert.ok(await page.locator("tbody tr").count() < 100, "10 000 rows stay virtualized");
  const viewport = page.locator(".data-table__viewport");
  await viewport.hover();
  await page.mouse.wheel(120, 0);
  await page.waitForFunction(() => document.querySelector(".data-table__viewport").scrollLeft >= 100);
  const scroll = await viewport.evaluate((el) => el.scrollLeft);
  assert.ok(scroll >= 100 && scroll <= 140, `wheel delta must be applied once (${scroll})`);
  await page.waitForFunction(() => document.querySelector(".data-table__xthumb").style.transform !== "translateX(0px)");
  await viewport.evaluate((el) => { el.scrollTop = 100000; });
  await page.waitForFunction(() => Number(document.querySelector("tbody tr").dataset.index) > 1000);
  assert.ok(await page.locator("tbody tr").count() < 100, "deep scroll stays virtualized");
  console.log("ok table: virtualized rows, wheel movement, scrollbar synchronization");

  await open("files");
  await page.locator("tbody tr").first().waitFor();
  const heights = await page.locator(".analysis-layout").evaluate((el) => ({ layout: el.clientHeight, main: el.querySelector(".analysis-layout__main").clientHeight }));
  assert.ok(heights.main >= heights.layout - 50, `collapsed viewer must not reserve an empty panel: ${JSON.stringify(heights)}`);
  await page.locator(".data-table__viewport").evaluate((el) => { el.scrollTop = el.scrollHeight; });
  await page.waitForFunction(() => window.fileRequests.includes(200));
  await page.locator(".data-table__viewport").evaluate((el) => { el.scrollTop = el.scrollHeight; });
  await page.locator('[data-row-id="file:file-239"]').waitFor();
  assert.deepEqual(await page.evaluate(() => window.fileRequests), [0, 200]);
  console.log("ok files: direct directory pagination, collapsed viewer at narrow width");

  await open("files-error");
  await page.getByRole("alert").waitFor();
  await page.getByRole("alert").getByRole("button").click();
  await page.locator("tbody tr").first().waitFor();
  assert.deepEqual(await page.evaluate(() => window.fileRequests), [0, 0]);
  console.log("ok files: failed directory can be retried");

  await open("paged");
  await page.waitForFunction(() => window.paging?.requests.length === 1);
  await page.evaluate(() => window.paging.pending[0].resolve({ rows: [{ id: 1 }, { id: 2 }], total: 10, offset: 0, hasMore: true }));
  await page.waitForFunction(() => window.paging.rows.length === 2 && !window.paging.loading);
  await page.evaluate(() => window.paging.loadMore());
  await page.waitForFunction(() => window.paging.requests.length === 2);
  await page.evaluate(() => window.paging.pending[1].resolve({ rows: [], total: -1, offset: 2, hasMore: false }));
  await page.waitForTimeout(100);
  await page.evaluate(() => window.paging.loadMore());
  assert.equal(await page.evaluate(() => window.paging.requests.length), 2, "empty page stops repeated requests");
  await page.evaluate(() => window.paging.change("b"));
  await page.waitForFunction(() => window.paging.requests.length === 3);
  assert.equal(await page.locator("[data-id]").count(), 0, "new filter clears old rows while pending");
  await page.evaluate(() => window.paging.change("c"));
  await page.waitForFunction(() => window.paging.requests.length === 4);
  assert.equal(await page.evaluate(() => window.paging.pending[2].signal.aborted), true);
  await page.evaluate(() => {
    window.paging.pending[3].resolve({ rows: [{ id: 30 }], total: 1, offset: 0 });
    window.paging.pending[2].resolve({ rows: [{ id: 20 }], total: 1, offset: 0 });
  });
  await page.locator('[data-id="30"]').waitFor();
  assert.equal(await page.locator('[data-id="20"]').count(), 0);
  console.log("ok pagination: exhausted pages, stale results, cancellation");

  const streams = await page.evaluate(async () => {
    const { createHttpRangeReader, MAX_FULL_RESPONSE_BYTES } = await import("/src/components/viewers/sqlite/http-range.ts");
    const { fetchByteRange, readAtMost } = await import("/src/components/viewers/fetch-bytes.ts");
    const original = window.fetch;
    const check = (value, message) => { if (!value) throw new Error(message); };
    try {
      let pulls = 0, cancelled = false;
      window.fetch = async () => new Response(new ReadableStream({
        pull(controller) { pulls++; controller.enqueue(new Uint8Array(1024 * 1024)); },
        cancel() { cancelled = true; }
      }));
      let rejected = false;
      try { await createHttpRangeReader("/test").read(0, 100); } catch (e) { rejected = e.status === 200; }
      check(rejected && cancelled && pulls <= MAX_FULL_RESPONSE_BYTES / 1024 / 1024 + 2, "unbounded 200 response must stop at budget");
      pulls = 0; cancelled = false;
      window.fetch = async () => new Response(new ReadableStream({
        pull(controller) { pulls++; controller.enqueue(new Uint8Array(1024)); },
        cancel() { cancelled = true; }
      }), { status: 206, headers: { "Content-Range": "bytes 0-99/1000" } });
      const bytes = await createHttpRangeReader("/test").read(0, 100);
      check(bytes.length === 100 && cancelled && pulls <= 2, "oversized 206 response must stop at requested range");
      window.fetch = async () => new Response(null, { status: 416, headers: { "Content-Range": "bytes */17" } });
      const range = await fetchByteRange("/test", 100, 20, new AbortController().signal);
      check(range.total === 17 && range.bytes.length === 0, "416 must report actual size, not requested offset");
      window.fetch = async () => new Response(new Uint8Array([1, 2, 3, 4]));
      const cached = createHttpRangeReader("/test");
      check((await cached.read(1, 2)).join() === "2,3", "200 fallback slices bytes");
      const ac = new AbortController(); ac.abort();
      let aborted = false;
      try { await cached.read(0, 1, ac.signal); } catch (e) { aborted = e.name === "AbortError"; }
      check(aborted, "cached response respects cancellation");
      const sliced = await readAtMost(new Response(new Uint8Array([1, 2, 3, 4, 5])), 2, 2);
      check(sliced.join() === "3,4", "stream skip and limit preserve bytes");
      return "ok streams: bounded 200/206 responses, 416 size, cached abort, byte ranges";
    } finally { window.fetch = original; }
  });
  console.log(streams);
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
