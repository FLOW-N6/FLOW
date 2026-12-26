// End-to-end test of FLOW Explore against the real program: builds a small case from the
// synthetic catalog fixtures, starts `flowN6 view` on it and walks through the main views
// in a browser (navigation, detail, search, chats, tags, timeline, file system, relations,
// export, language, colour mode, narrow window), then starts the other programs (FLOW, Process,
// Acquire, Identify) once each. Every test runs even when an earlier one failed;
// on a failure a screenshot lands in the output folder.
//
//   npm run e2e -- [--bin ../target/release/flowN6] [--out e2e-out] [--keep] [--only regex]
//
// The viewer gets its own configuration folder (FLOWN6_CONFIG_DIR), so the user's settings and
// list of recent cases stay untouched. Needs playwright-core and Chromium (CHROME=…; default:
// Playwright cache, else google-chrome). Exit code 1 when a test failed.
import { chromium } from "playwright-core";
import { spawn, execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { randomBytes } from "node:crypto";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { exe, findChrome } from "./browser.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const args = process.argv.slice(2);
const opt = (k, d) => (args.includes(k) ? args[args.indexOf(k) + 1] : d);
const BIN = exe(resolve(opt("--bin", join(ROOT, "target/release/flowN6"))));
const OUT = resolve(opt("--out", join(ROOT, "web/e2e-out")));
const ONLY = opt("--only", null) ? new RegExp(opt("--only")) : null;
const KEEP = args.includes("--keep");
if (!existsSync(BIN)) {
  console.error(`Program not found: ${BIN} (cargo build --release -p flown6-cli, or --bin)`);
  process.exit(2);
}
const CHROME = findChrome();
if (!CHROME) {
  console.error("No Chromium found (set CHROME=…)");
  process.exit(2);
}

// --- Case from fixtures -------------------------------------------------------------------
// iOS apps with chats (SMS, WhatsApp), mail, browser, locations, a photo and a document:
// enough for every view, small enough for a few seconds of processing.
const FIXTURES = [
  "com.apple.MobileSMS/seed",
  "net.whatsapp.WhatsApp/seed",
  "com.apple.mobilesafari/seed",
  "com.apple.mobilemail/18.0",
  "com.apple.milod/18.0",
  "com.apple.routined/18.0",
  "filesystem/seed/private/var/mobile/Media",
];
const WORK = mkdtempSync(join(tmpdir(), "flown6-e2e-"));
const IMG = join(WORK, "img");
const CASE = join(WORK, "case.db");
const CONFIG = join(WORK, "config");
mkdirSync(CONFIG);
mkdirSync(OUT, { recursive: true });
for (const f of FIXTURES) {
  const src = join(ROOT, "catalog/fixtures", f);
  const dst = f.startsWith("filesystem/seed/") ? join(IMG, f.slice("filesystem/seed/".length)) : IMG;
  cpSync(src, dst, { recursive: true, force: false, errorOnExist: false });
}
// Fixed access token of the started servers (ADR 0086): API calls send it as `Bearer`, the
// browser gets it once in the URL (`?t=`) and keeps the cookie.
const TOKEN = randomBytes(32).toString("hex");
const AUTH = { Authorization: `Bearer ${TOKEN}` };
const env = { ...process.env, FLOWN6_CONFIG_DIR: CONFIG, FLOWN6_NO_RUN_STATUS: "1", SOURCE_DATE_EPOCH: "1792504992", FLOWN6_LOCAL_TOKEN: TOKEN };
let t0 = Date.now();
execFileSync(BIN, ["run", "--image", IMG, "--catalog", join(ROOT, "catalog"), "--out", CASE], { env, stdio: ["ignore", "ignore", "pipe"] });
console.log(`Case built in ${((Date.now() - t0) / 1000).toFixed(1)} s`);

// --- Viewer ----------------------------------------------------------------------------------
const freePort = () =>
  new Promise((ok) => {
    const s = createServer().listen(0, "127.0.0.1", () => {
      const p = s.address().port;
      s.close(() => ok(p));
    });
  });
async function waitFor(base, what) {
  for (let i = 0; ; i++) {
    try {
      if ((await fetch(base + what, { headers: AUTH })).ok) return;
    } catch {
      // not ready yet
    }
    if (i > 100) throw new Error(`${base} does not answer`);
    await new Promise((r) => setTimeout(r, 100));
  }
}
const port = await freePort();
const BASE = `http://127.0.0.1:${port}`;
const viewer = spawn(BIN, ["view", CASE, "--image", IMG, "--port", String(port), "--no-open"], { env, stdio: ["ignore", "ignore", "pipe"] });
let viewerLog = "";
viewer.stderr.on("data", (d) => (viewerLog += d));
const cleanup = () => {
  viewer.kill();
  if (KEEP) return;
  try {
    // Windows releases the files of a killed process only a moment later.
    rmSync(WORK, { recursive: true, force: true, maxRetries: 20, retryDelay: 100 });
  } catch (e) {
    console.error(`temporary folder ${WORK} not removed: ${e.message}`);
  }
};
process.on("exit", cleanup);
await waitFor(BASE, "/api/meta").catch((e) => {
  throw new Error(`${e.message}: ${viewerLog.slice(-500)}`);
});
const api = async (path) => {
  const r = await fetch(BASE + path, { headers: AUTH });
  if (!r.ok) throw new Error(`${path}: HTTP ${r.status} ${(await r.text()).slice(0, 200)}`);
  return r.json();
};
const meta = await api("/api/meta");

// --- Runner ----------------------------------------------------------------------------------
const browser = await chromium.launch({ executablePath: CHROME, headless: true });
const ctx = await browser.newContext({ viewport: { width: 1400, height: 900 }, acceptDownloads: true });
const page = await ctx.newPage();
const problems = [];
page.on("console", (m) => m.type() === "error" && problems.push(`console: ${m.text().slice(0, 300)}`));
page.on("pageerror", (e) => problems.push(`pageerror: ${String(e).slice(0, 300)}`));
page.on("response", (r) => r.status() >= 500 && problems.push(`HTTP ${r.status()} ${r.url().slice(0, 200)}`));

const BAD_TEXT = /\bundefined\b|\bNaN\b|Invalid Date|\[object Object\]|Ã[¤¶¼ŸŒ©]|�/;
function check(cond, msg) {
  if (!cond) throw new Error(msg);
}
const rows = () => page.locator(".data-table__viewport tbody tr");
async function noBadText(where) {
  const text = await page.locator("body").innerText();
  const m = text.match(BAD_TEXT);
  check(!m, `${where}: placeholder visible: ${JSON.stringify(text.slice(Math.max(0, (m?.index ?? 0) - 60), (m?.index ?? 0) + 60))}`);
}
async function home() {
  await page.goto(`${BASE}/?t=${TOKEN}`);
  await rows().first().waitFor({ timeout: 15000 });
}
async function view(label) {
  await page.getByRole("button", { name: label, exact: true }).click();
}
async function palette(text, pick) {
  await page.keyboard.press("Escape");
  await page.keyboard.press("Control+k");
  await page.locator(".wb-palette__input").fill(text);
  await page.locator(".wb-palette [role=option] button").filter({ hasText: pick }).first().click();
}
async function search(term) {
  const box = page.locator(".topbar__search");
  await box.fill(term);
  await box.press("Enter");
}

const results = [];
async function test(name, fn) {
  if (ONLY && !ONLY.test(name)) return;
  const before = problems.length;
  const t = Date.now();
  try {
    await fn();
    const fresh = problems.slice(before);
    check(fresh.length === 0, `browser reported: ${fresh.join(" | ")}`);
    results.push({ name, ok: true });
    console.log(`ok   ${name} (${Date.now() - t} ms)`);
  } catch (e) {
    const shot = join(OUT, `${name.replace(/[^\w-]+/g, "_")}.png`);
    await page.screenshot({ path: shot }).catch(() => undefined);
    results.push({ name, ok: false, error: String(e.message ?? e) });
    console.log(`FAIL ${name}: ${String(e.message ?? e).split("\n")[0]}\n     screenshot: ${shot}`);
  }
}

// --- Tests -----------------------------------------------------------------------------------
await test("api: case totals agree", async () => {
  const tree = await api("/api/tree");
  const sum = tree.items.reduce((s, i) => s + i.count, 0);
  check(meta.totals.artifacts > 50, `too few records: ${meta.totals.artifacts}`);
  check(sum === meta.totals.artifacts, `tree ${sum} vs. meta ${meta.totals.artifacts}`);
  const all = await api("/api/artifacts?limit=1");
  check(all.total === meta.totals.artifacts, `list total ${all.total} vs. meta ${meta.totals.artifacts}`);
  const empty = await api("/api/artifacts?limit=5&q=zzqqxxnothing");
  check(empty.total === 0 && empty.rows.length === 0, "search without hits returns rows");
  const bad = await fetch(`${BASE}/api/artifacts/999999999`, { headers: AUTH });
  check(bad.status === 404, `unknown record: HTTP ${bad.status}`);
  const err = await bad.json().catch(() => null);
  check(err && typeof err.error === "string", "error body is not uniform JSON");
});

await test("start: data view, counter matches records", async () => {
  await home();
  const all = page.locator(".rail__artifact-button").filter({ hasText: /^All/ }).first();
  const label = await all.getAttribute("aria-label");
  check(label?.includes(String(meta.totals.artifacts)), `“All” shows ${label}, case has ${meta.totals.artifacts}`);
  // The windowed list counts all records of the query ("110 objects"), not the loaded ones.
  const footer = await page.getByText(/^[\d,.'’ ]+ objects$/).first().innerText();
  check(footer.includes(`${meta.totals.artifacts} objects`), `footer: ${footer}`);
  await noBadText("data view");
});

await test("every view opens without errors", async () => {
  await home();
  for (const v of ["Timeline", "File system", "Relations", "List matching", "Reports", "Agent search", "Data"]) {
    await view(v);
    await page.waitForTimeout(800);
    await noBadText(v);
  }
});

await test("detail: record opens with fields and origin", async () => {
  await home();
  // By type, not by position: records of the same time stand in no fixed order, and a picture opens
  // with its preview instead of the fields.
  await rows().filter({ hasText: "File system timestamps" }).nth(3).click();
  const frame = page.locator(".viewer-frame");
  await frame.waitFor();
  await frame.locator(".st-rows__row").first().waitFor();
  // Provenance: the short section in the details (the full table opens from it).
  await frame.locator(".st-sec--provenance").first().waitFor();
  await noBadText("detail");
});

await test("detail: a click on a row still loading opens it", async () => {
  let hold = true;
  const slow = async (route) => {
    while (hold) await new Promise((ok) => setTimeout(ok, 50));
    await route.continue().catch(() => {});
  };
  await page.route("**/api/artifacts?*", slow);
  try {
    await page.goto(`${BASE}/?t=${TOKEN}`);
    await page.locator(".data-table__row--placeholder").nth(3).click();
    hold = false;
    await page.locator(".viewer-frame .st-rows__row").first().waitFor({ timeout: 15000 });
    const open = await page.locator(".data-table__viewport tbody tr[aria-selected=true]").getAttribute("data-index");
    check(open === "3", `row ${open} is open instead of 3`);
  } finally {
    hold = false;
    await page.unroute("**/api/artifacts?*", slow);
  }
});

await test("search: hit and no hit", async () => {
  const sms = await api("/api/artifacts?description=ios/com.apple.MobileSMS/messages&limit=50");
  const body = sms.rows.map((r) => r.data?.body).find((b) => typeof b === "string" && /[A-Za-z]{6,}/.test(b));
  check(body, "no SMS text in the case");
  const word = body.match(/[A-Za-z]{6,}/)[0];
  await home();
  await search(word);
  await page.waitForFunction((w) => [...document.querySelectorAll(".data-table__viewport tbody tr")].some((tr) => tr.innerText.toLowerCase().includes(w.toLowerCase())), word, { timeout: 10000 });
  await search("zzqqxxnothing");
  await page.waitForFunction(() => document.querySelectorAll(".data-table__viewport tbody tr").length === 0, null, { timeout: 10000 });
  await noBadText("empty search");
  await search("");
  await rows().first().waitFor();
});

await test("chats: conversation list and messages", async () => {
  await home();
  await palette("WhatsApp", "WhatsApp messages");
  await page.getByText("Conversation view").first().waitFor();
  await rows().first().waitFor();
  const n = await rows().count();
  const api2 = await api("/api/threads?description=ios/net.whatsapp.WhatsApp/messages&limit=50");
  check(n === api2.total, `${n} conversations shown, API ${api2.total}`);
  await rows().first().click();
  const msgs = await api(`/api/thread/messages?key=${encodeURIComponent(api2.rows[0].key)}`);
  const text = (msgs.rows ?? msgs.messages ?? []).map((m) => m.body ?? m.data?.body).find((b) => typeof b === "string" && b.length > 3);
  check(text, "API returns no message text");
  await page.getByText(text.slice(0, 20)).first().waitFor({ timeout: 10000 });
  await noBadText("chat");
});

await test("tags: create, saved in the notes, survive reload", async () => {
  await home();
  await rows().first().locator(".annotation-trigger").click();
  await page.getByPlaceholder("New tag …").fill("E2E-check");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await page.waitForTimeout(500);
  const tags = await api("/api/tags");
  const list = tags.tags ?? tags.rows ?? tags;
  check(JSON.stringify(list).includes("E2E-check"), `tag not stored: ${JSON.stringify(tags).slice(0, 200)}`);
  await page.keyboard.press("Escape");
  await home();
  await page.locator(".annotation-trigger__icon--filled").first().waitFor({ timeout: 5000 });
  check(existsSync(join(dirname(CASE), "case.notes.db")), "notes not written to case.notes.db");
});

/** Tag by name with its position (the keys 1-9 set the first nine); created on the row if missing. */
async function tagOn(row, name) {
  const find = async () => {
    const r = await api("/api/tags");
    const list = r.tags ?? r.rows ?? r;
    const i = list.findIndex((x) => x.name === name);
    return i < 0 ? null : { id: list[i].id, key: String(i + 1) };
  };
  await row.locator(".annotation-trigger").click();
  await page.getByPlaceholder("New tag …").fill(name);
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await page.waitForTimeout(500);
  await page.keyboard.press("Escape");
  const tag = await find();
  check(tag && Number(tag.key) <= 9, `tag ${name}: ${JSON.stringify(tag)}`);
  return tag;
}
const tagged = async (id) => (await api(`/api/artifacts?limit=1&tagMode=with&tags=${id}`)).total;

await test("tags: undo takes back only what the change altered", async () => {
  await home();
  const tag = await tagOn(rows().nth(0), "E2E-undo");
  const before = await tagged(tag.id);
  check(before > 0, "first record not tagged");
  // The tagged record and another one together: both ticked, the tag set by key, then undone.
  await rows().nth(0).click();
  await rows().nth(0).click({ modifiers: ["Control"] });
  await rows().nth(6).click({ modifiers: ["Control"] });
  // At once after the click: the key must already act on the new selection.
  await page.keyboard.press(tag.key);
  await page.waitForTimeout(500);
  check((await tagged(tag.id)) > before, "second record not tagged");
  await page.locator(".ui-toast__action").last().click();
  await page.waitForTimeout(500);
  check((await tagged(tag.id)) === before, `after undo ${await tagged(tag.id)} records, before ${before}`);
});

await test("triage: tagging under “Has no tag” goes on with the next record", async () => {
  await home();
  const tag = await tagOn(rows().nth(0), "E2E-triage");
  const section = page.locator('.filter-section[data-filter-id="tags"]');
  if ((await section.locator(".filter-section-header").getAttribute("aria-expanded")) !== "true") await section.locator(".filter-section-header").click();
  await section.getByRole("radio", { name: "Has no tag", exact: true }).check();
  await section.getByRole("button", { name: "Apply", exact: true }).first().click();
  await page.waitForTimeout(800);
  await rows().nth(3).click();
  const next = await rows().nth(4).getAttribute("data-row-id");
  await page.keyboard.press(tag.key);
  await page.waitForFunction((id) => document.querySelectorAll(".data-table__viewport tbody tr")[3]?.dataset.rowId === id, next, { timeout: 5000 });
  await page.keyboard.press("ArrowDown");
  await page.waitForTimeout(300);
  const now = await page.locator(".data-table__viewport tbody tr.is-selected").first().getAttribute("data-row-id");
  check(now === next, `arrow down selected ${now}, expected ${next}`);
  await page.locator('.filter-section[data-filter-id="active"] .filter-section-header').click();
  await page.getByRole("button", { name: "Remove all filters", exact: true }).click();
  await page.getByText(new RegExp(`^${meta.totals.artifacts} objects$`)).first().waitFor({ timeout: 5000 });
});

await test("filters: an empty result names them and removes all at once", async () => {
  await home();
  // Two folders and a search: every one of them must be gone afterwards.
  const folders = page.locator('.filter-section[data-filter-id="folders"]');
  await folders.locator(".filter-section-header").click();
  const box = folders.locator(".folder-filter__check").first();
  await box.waitFor();
  await box.check();
  await folders.locator(".dir-tree__caret").first().click();
  await folders.locator(".folder-filter__check").nth(1).check();
  await search("zzqqxxnothing");
  const none = page.locator(".no-hits");
  await none.waitFor({ timeout: 10000 });
  const text = await none.innerText();
  check(text.includes("No records match.") && text.includes("zzqqxxnothing") && text.includes("Folder"), text);
  await none.getByRole("button", { name: "Remove search and filters" }).click();
  await page.getByText(new RegExp(`^${meta.totals.artifacts} objects$`)).first().waitFor({ timeout: 5000 });
  check((await page.locator(".topbar__search").inputValue()) === "", "search text left");
  check((await folders.locator(".folder-filter__check:checked").count()) === 0, "folder filter left");
});

await test("skip link: focus goes to the content, the search stays", async () => {
  await home();
  await search("zzqqxxnothing");
  await page.locator(".no-hits").waitFor({ timeout: 10000 });
  await page.locator(".skip-link").focus();
  await page.keyboard.press("Enter");
  check((await page.evaluate(() => document.activeElement?.id)) === "workspace-main", "focus not in the content");
  await page.waitForTimeout(300);
  check((await page.locator(".topbar__search").inputValue()) === "zzqqxxnothing", "search lost");
  await search("");
  await rows().first().waitFor();
});

await test("timeline: events and tracks", async () => {
  await home();
  await view("Timeline");
  await rows().first().waitFor();
  const ev = await api("/api/timeline/events?limit=1");
  check(ev.total > 0, "API: no events");
  await page.getByText(new RegExp(`${ev.total} of ${ev.total} events`)).first().waitFor();
  await page.getByText("Tracks per category").first().waitFor();
});

await test("file system: open folder and file", async () => {
  await home();
  await view("File system");
  await rows().filter({ hasText: "private" }).first().dblclick();
  await page.getByText(/\d+ folders? · \d+ files?/).first().waitFor();
  // Walk down to the first folder with files.
  for (let i = 0; i < 12; i++) {
    const crumb = await page.getByText(/\d+ folders? · \d+ files?/).first().innerText();
    if (!/· 0 files/.test(crumb)) break;
    await rows().first().dblclick();
    await page.waitForTimeout(300);
  }
  const crumb = await page.getByText(/\d+ folders? · \d+ files?/).first().innerText();
  check(!/· 0 files/.test(crumb), `no folder with files reached: ${crumb}`);
  await noBadText("file system");
});

await test("relations: graph with entities", async () => {
  await home();
  await view("Relations");
  await page.getByText(/\d+ entities · \d+ connections/).first().waitFor();
  const head = await page.getByText(/\d+ entities · \d+ connections/).first().innerText();
  check(!/^0 entities/.test(head), head);
  check((await page.locator("svg circle, svg path, svg rect").count()) > 5, "graph not drawn");
});

await test("export: CSV of the table", async () => {
  await home();
  await page.getByRole("button", { name: "Export table" }).click();
  const [dl] = await Promise.all([page.waitForEvent("download", { timeout: 15000 }), page.getByRole("menuitem", { name: "As CSV", exact: true }).first().click()]);
  const file = join(WORK, "export.csv");
  await dl.saveAs(file);
  const lines = readFileSync(file, "utf8").trim().split(/\r?\n/);
  check(lines.length === meta.totals.artifacts + 1, `CSV has ${lines.length - 1} rows, case ${meta.totals.artifacts}`);
});

// A kind with its own columns exports what it shows, as stored values (`csvColumnsOf`).
await test("export: CSV of the mail table has its columns", async () => {
  await home();
  const mail = meta.descriptions.find((d) => d.category === "email" && d.count > 0);
  await page.goto(`${BASE}/#c=${mail.group}/email`);
  await page.locator(".data-table__viewport thead, .data-table__viewport [role=columnheader]").filter({ hasText: "Subject" }).first().waitFor();
  await rows().first().waitFor();
  await page.getByRole("button", { name: "Export table" }).click();
  const [dl] = await Promise.all([page.waitForEvent("download", { timeout: 15000 }), page.getByRole("menuitem", { name: "As CSV", exact: true }).first().click()]);
  const file = join(WORK, "export-mail.csv");
  await dl.saveAs(file);
  const [head, ...lines] = readFileSync(file, "utf8").replace(/^\uFEFF/, "").trim().split(/\r?\n/);
  const cols = head.split(";");
  for (const c of ["Time", "Type", "From", "Subject", "Content"]) check(cols.filter((x) => x === c).length === 1, `column ${c}: ${head}`);
  check(lines.some((l) => l.split(";")[cols.indexOf("Subject")]), "no subject in the CSV");
});

await test("settings: language and colour mode", async () => {
  await home();
  // The menu closes after a choice; it is reopened for each one.
  const choose = async (menu, label, value) => {
    await page.getByRole("button", { name: menu, exact: true }).click();
    await page.getByRole("dialog", { name: menu }).getByLabel(label).selectOption(value);
    await page.keyboard.press("Escape");
  };
  await choose("Settings", "Language", "de");
  await page.getByRole("button", { name: "Daten", exact: true }).waitFor();
  await choose("Einstellungen", "Farbmodus", "dark");
  check((await page.evaluate(() => document.documentElement.dataset.theme)) === "dark", "dark mode not applied");
  await noBadText("German");
  await page.reload();
  await page.getByRole("button", { name: "Daten", exact: true }).waitFor();
  await choose("Einstellungen", "Sprache", "en");
  await choose("Settings", "Color mode", "light");
  await page.getByRole("button", { name: "Data", exact: true }).waitFor();
  const saved = JSON.parse(readFileSync(join(CONFIG, "settings.json"), "utf8"));
  check(saved.lang === "en", `settings.json: ${JSON.stringify(saved)}`);
});

await test("failed load: error with retry, never an empty result", async () => {
  await home();
  const before = problems.length;
  // Every API call fails (e.g. "database is locked"): the list must say so and keep saying so,
  // not show "0 objects" once the toast is gone.
  await page.route("**/api/**", (r) => r.fulfill({ status: 500, contentType: "application/json", body: JSON.stringify({ error: "database is locked" }) }));
  try {
    await search("hello");
    await page.locator(".load-error").first().waitFor({ timeout: 10000 });
    await page.waitForTimeout(5000);
    const text = await page.locator("body").innerText();
    check(text.includes("database is locked"), "error not on screen any more");
    check(!/\b0 objects\b/.test(text), "failed load shown as “0 objects”");
    await view("Timeline");
    await page.locator(".load-error").first().waitFor({ timeout: 10000 });
    check(!/\b0 of 0 events\b|\b0 events in view\b/.test(await page.locator("body").innerText()), "timeline shows the failure as 0 events");
  } finally {
    await page.unroute("**/api/**");
    // The forced 500 answers and their console errors are the point of this test.
    problems.splice(before);
  }
  // One at a time: a retry re-renders its view, so element handles taken before go stale.
  for (let i = 0; i < 5 && (await page.locator(".load-error button").count()) > 0; i++) {
    await page.locator(".load-error button").first().click();
    await page.waitForTimeout(500);
  }
  await page.locator(".tl-lanes__svg").waitFor({ timeout: 10000 });
  check((await page.locator(".load-error").count()) === 0, "error still shown after “Try again”");
  await view("Data");
});

await test("narrow window: no page-wide horizontal scroll, rail reachable", async () => {
  await page.setViewportSize({ width: 1024, height: 700 });
  await home();
  const over = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  check(over <= 1, `page ${over} px wider than the window`);
  // Below 981 px the rail is a horizontal bar: every view, verification, help and settings must
  // stay reachable (scrolled into view inside the bar, then really the topmost element there).
  for (const width of [900, 390]) {
    await page.setViewportSize({ width, height: 700 });
    await page.waitForTimeout(200);
    const items = page.locator(".rail__nav-item, .rail__verify, .rail__tools button");
    const n = await items.count();
    check(n >= 7, `${width} px: only ${n} rail buttons`);
    for (let i = 0; i < n; i++) {
      const item = items.nth(i);
      await item.scrollIntoViewIfNeeded();
      const hit = await item.evaluate((e) => {
        const r = e.getBoundingClientRect();
        const x = r.x + r.width / 2;
        const y = r.y + r.height / 2;
        if (x < 0 || y < 0 || x >= innerWidth || y >= innerHeight) return false;
        const top = document.elementFromPoint(x, y);
        return !!top && (top === e || e.contains(top));
      });
      check(hit, `${width} px: rail button "${await item.getAttribute("aria-label")}" not clickable`);
    }
  }
  await page.setViewportSize({ width: 1400, height: 900 });
});

const activeView = () => page.locator(".rail__nav-item--active").first().getAttribute("aria-label");
const searchWord = async () => {
  const sms = await api("/api/artifacts?description=ios/com.apple.MobileSMS/messages&limit=50");
  const body = sms.rows.map((r) => r.data?.body).find((b) => typeof b === "string" && /[A-Za-z]{6,}/.test(b));
  return body.match(/[A-Za-z]{6,}/)[0];
};

await test("address: view, search and record in the hash; Back stays in the case", async () => {
  const word = await searchWord();
  await home();
  await rows().nth(2).click();
  await page.locator(".viewer-frame").waitFor();
  await page.waitForFunction(() => /(^#|&)r=/.test(location.hash), null, { timeout: 5000 });
  check(!/[?&]t=/.test(page.url()), `token in the address: ${page.url()}`);
  await search(word);
  await page.waitForFunction(() => /(^#|&)q=/.test(location.hash), null, { timeout: 5000 });
  await view("Timeline");
  await page.waitForFunction(() => location.hash.includes("v=timeline"), null, { timeout: 5000 });
  // Back: the search again in the data view, then without search, then the case stays open.
  await page.goBack();
  await page.waitForFunction(() => !location.hash.includes("v=timeline"), null, { timeout: 5000 });
  check((await page.locator(".topbar__search").inputValue()) === word, "search not restored by Back");
  await page.goBack();
  await page.waitForFunction(() => !/(^#|&)q=/.test(location.hash), null, { timeout: 5000 });
  check((await page.locator(".topbar__search").inputValue()) === "", "search not cleared by Back");
  for (let i = 0; i < 3; i++) {
    await page.goBack();
    await page.waitForTimeout(300);
    check(page.url().startsWith(BASE), `Back left the case: ${page.url()}`);
    await rows().first().waitFor({ timeout: 5000 });
  }
  // An address with view and search opens them (shared link, bookmark).
  await page.goto(`${BASE}/#v=timeline&q=${encodeURIComponent(word)}`);
  await page.locator(".topbar__search").waitFor();
  check((await page.locator(".topbar__search").inputValue()) === word, "search from the address not applied");
  check((await activeView()) === "Timeline", `view from the address: ${await activeView()}`);
  // A record link opens the record over the view; closing it takes it out of the address only.
  const key = (await api("/api/artifacts?limit=1")).rows[0].recordKey;
  await page.goto(`${BASE}/#q=${encodeURIComponent(word)}&r=${encodeURIComponent(key)}`);
  await page.locator(".wb-linked-record .viewer-frame").waitFor({ timeout: 10000 });
  await page.locator(".wb-linked-record").getByRole("button", { name: "Collapse viewer" }).first().click();
  await page.waitForFunction(() => !/(^#|&)r=/.test(location.hash) && location.hash.includes("q="), null, { timeout: 5000 });
  await noBadText("address");
});

await test("search of emoji only: notice, no filter, all records", async () => {
  await home();
  await search("👍 !!");
  const note = page.locator(".topbar__search-note");
  await note.waitFor({ timeout: 5000 });
  check((await note.innerText()).includes("Nothing searchable"), await note.innerText());
  const footer = await page.getByText(/^[\d,.'’ ]+ objects$/).first().innerText();
  check(footer.includes(`${meta.totals.artifacts} objects`), `footer: ${footer}`);
  check((await page.locator(".topbar__active-filters-item").filter({ hasText: "Search" }).count()) === 0, "counted as an active filter");
  await search("");
  await note.waitFor({ state: "detached", timeout: 5000 });
});

await test("content column: filter only, values not field names", async () => {
  await home();
  const head = page.locator("th").filter({ hasText: /^Content/ }).first();
  check((await head.locator("button.table-sort-button").count()) === 0, "Content header is a sort button");
  // A field name is not content: a field every SMS has, whose name is in none of their values.
  const sms = await api("/api/artifacts?description=ios/com.apple.MobileSMS/messages&limit=500");
  check(sms.total > 0 && sms.rows.length === sms.total, "SMS not all loaded");
  const values = JSON.stringify(sms.rows.map((r) => Object.values(r.data))).toLowerCase();
  const keyName = Object.keys(sms.rows[0].data).find((k) => k.length > 4 && sms.rows.every((r) => k in r.data) && !values.includes(k.toLowerCase()));
  check(keyName, "no field name to test with");
  const byKey = await api(`/api/artifacts?limit=1&description=ios/com.apple.MobileSMS/messages&f.summary=${encodeURIComponent(keyName)}`);
  check(byKey.total === 0, `field name ${keyName} matched ${byKey.total} SMS`);
  const word = await searchWord();
  const byValue = await api(`/api/artifacts?limit=1&description=ios/com.apple.MobileSMS/messages&f.summary=${encodeURIComponent(word)}`);
  check(byValue.total > 0, `value ${word} not found`);
  const sorted = await api("/api/artifacts?limit=3&sort=summary.asc");
  const plain = await api("/api/artifacts?limit=3");
  check(JSON.stringify(sorted.rows.map((r) => r.id)) === JSON.stringify(plain.rows.map((r) => r.id)), "sort=summary changed the order");
});

await test("time zone: any IANA zone, named in the header and kept in the settings", async () => {
  await home();
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const field = page.getByRole("dialog", { name: "Settings" }).getByLabel("Time zone");
  await field.fill("Asia/Tokyo");
  await field.press("Enter");
  await page.keyboard.press("Escape");
  await page.locator("th .table-header-zone").filter({ hasText: "Asia/Tokyo" }).first().waitFor({ timeout: 5000 });
  check((await page.getByText("All times in Asia/Tokyo").count()) > 0, "status line does not name the zone");
  await page.waitForTimeout(500);
  const saved = JSON.parse(readFileSync(join(CONFIG, "settings.json"), "utf8"));
  check(saved.zone === "Asia/Tokyo", `settings.json: ${JSON.stringify(saved)}`);
  // Times carry the short zone name of Intl (JST), never the old hard-coded CET/CEST.
  const cell = await rows().first().innerText();
  check(/\d{2}:\d{2}:\d{2} (GMT\+9|JST)/.test(cell) && !/\bCES?T\b/.test(cell), `time cell: ${cell}`);
  // Back to UTC.
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const f2 = page.getByRole("dialog", { name: "Settings" }).getByLabel("Time zone");
  await f2.fill("UTC");
  await f2.press("Enter");
  await page.keyboard.press("Escape");
  await page.locator("th .table-header-zone").filter({ hasText: "UTC" }).first().waitFor({ timeout: 5000 });
});

await test("narrow window: opening a record closes the filter panel once", async () => {
  await page.setViewportSize({ width: 1280, height: 720 });
  await page.evaluate(() => sessionStorage.removeItem("flown6.filterKeepOpen"));
  await home();
  await page.locator(".search-filter-panel, aside.filter-panel, [class*=search-filter-panel]").first().waitFor({ timeout: 5000 });
  await rows().nth(1).click();
  await page.locator(".viewer-frame").waitFor();
  await page.getByRole("button", { name: "Filters", exact: true }).waitFor({ timeout: 5000 });
  // Reopened by the user: it stays open when the next record opens.
  await page.getByRole("button", { name: "Filters", exact: true }).click();
  await rows().nth(3).click();
  await page.waitForTimeout(500);
  check((await page.getByRole("button", { name: "Filters", exact: true }).count()) === 0, "filter panel closed again after reopening");
  await page.setViewportSize({ width: 1400, height: 900 });
});

await test("other programs start: FLOW, Process, Acquire, Identify", async () => {
  const expect = { flow: "Dashboard", processing: "New case from an image", imager: "Create disk images", agent: "FLOW Identify" };
  for (const [app, text] of Object.entries(expect)) {
    const p = await freePort();
    const dir = join(WORK, `config-${app}`);
    mkdirSync(dir);
    const child = spawn(BIN, ["view", "--app", app, "--port", String(p), "--no-open"], { env: { ...env, FLOWN6_CONFIG_DIR: dir }, stdio: "ignore" });
    try {
      await waitFor(`http://127.0.0.1:${p}`, "/");
      await page.goto(`http://127.0.0.1:${p}/?t=${TOKEN}`);
      await page.getByText(text).first().waitFor({ timeout: 10000 });
      await page.waitForTimeout(500);
      await noBadText(app);
      // Leaves the page before its server ends: a poll in between would be reported as an error.
      await page.goto("about:blank");
    } finally {
      child.kill();
    }
  }
});

await browser.close();
const failed = results.filter((r) => !r.ok);
console.log(`\n${results.length - failed.length} of ${results.length} passed${failed.length ? `; failed: ${failed.map((f) => f.name).join(", ")}` : ""}`);
if (KEEP) console.log(`Case kept: ${WORK}`);
// Windows deletes the folder only once the viewer is really gone, and in the `exit` handler
// nothing can be waited for any more.
if (viewer.exitCode === null && viewer.signalCode === null) {
  const gone = new Promise((ok) => viewer.once("exit", ok));
  viewer.kill();
  await Promise.race([gone, new Promise((ok) => setTimeout(ok, 5000))]);
}
process.exit(failed.length ? 1 : 0);
