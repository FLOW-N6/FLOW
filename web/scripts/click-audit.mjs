// Click audit of a case in FLOW Explore: clicks every collection in the navigation, opens the first
// record, takes screenshots and collects anomalies (console errors, visible placeholders
// like "undefined"/"NaN"/"Invalid Date"/"[object Object]", mojibake). Plus a data check per
// collection via the read API: fields never filled in the sample, missing timestamps,
// category "other".
//
//   flowN6 view <case.db> --image <image> --port 7811 --no-open &
//   node scripts/click-audit.mjs 'http://127.0.0.1:7811/?t=<token>' <output-folder> [max-collections]
// (the address the viewer printed, with its access token, ADR 0086)
//
// Needs playwright-core and Chromium (CHROME=…; default: Playwright cache, else google-chrome).
import { chromium } from "playwright-core";
import { mkdirSync, writeFileSync, existsSync } from "node:fs";
import { join } from "node:path";
import { homedir } from "node:os";

const [base = "http://127.0.0.1:7811/", out = "audit", maxArg] = process.argv.slice(2);
const MAX = Number(maxArg ?? 400);
mkdirSync(out, { recursive: true });

const candidates = [
  process.env.CHROME,
  join(homedir(), ".cache/ms-playwright/chromium-1248/chrome-linux64/chrome"),
  "/usr/bin/google-chrome",
].filter(Boolean);
const executablePath = candidates.find((p) => existsSync(p));

// Access token of the viewer (ADR 0086): `Bearer` for the API, `?t=` for the browser.
const token = new URL(base).searchParams.get("t");
const api = async (path) => {
  const r = await fetch(new URL(path, base), { headers: token ? { Authorization: `Bearer ${token}` } : {} });
  if (!r.ok) throw new Error(`${path}: HTTP ${r.status}`);
  return r.json();
};

const BAD_TEXT = /\bundefined\b|\bNaN\b|Invalid Date|\[object Object\]|Ã[¤¶¼ŸŒ©]|�/;

function dataChecks(desc, rows) {
  const issues = [];
  if (rows.length === 0) return issues;
  const fields = desc.fields ?? [];
  for (const f of fields) {
    const filled = rows.filter((r) => r.data?.[f.name] !== null && r.data?.[f.name] !== undefined && r.data?.[f.name] !== "").length;
    if (filled === 0 && !f.key) issues.push(`field \`${f.name}\` never filled in ${rows.length} rows`);
  }
  if ((desc.timelineFields ?? []).length && rows.every((r) => r.ts == null)) issues.push("no timestamp (timeline empty)");
  for (const r of rows.slice(0, 50)) {
    for (const [k, v] of Object.entries(r.data ?? {})) {
      if (typeof v === "string" && BAD_TEXT.test(v)) {
        issues.push(`value \`${k}\` suspicious: ${JSON.stringify(v.slice(0, 80))}`);
        break;
      }
    }
  }
  for (const f of fields.filter((f) => f.type === "datetime")) {
    const epoch = rows.filter((r) => typeof r.data?.[f.name] === "string" && r.data[f.name].startsWith("1970-01-01T00:00:0")).length;
    if (epoch) issues.push(`field \`${f.name}\`: ${epoch}× 1970-01-01 (null value as date?)`);
  }
  // Speaking value only in the key field: missing from the list summary (summary.ts leaves keys out).
  for (const f of fields.filter((f) => f.key && f.type === "string")) {
    const vals = rows.map((r) => r.data?.[f.name]).filter((v) => typeof v === "string");
    // Same rule as summary.ts/speakingKey: speaking keys now come first; reported only
    // when a path key (not in the summary) has no name next to it.
    const pathLike = vals.filter((v) => !v.includes("://") && /[\/\\]/.test(v)).length;
    const hasName = fields.some((g) => !g.key && g.type === "string" && /name|title|file/.test(g.name));
    if (vals.length && pathLike / vals.length > 0.5 && !hasName) issues.push(`key \`${f.name}\` is a path and is missing from the summary`);
  }
  const errs = rows.filter((r) => r.error).length;
  if (errs) issues.push(`${errs} rows with conversion error`);
  if (desc.category === "other") issues.push("category \"Other\"");
  return [...new Set(issues)];
}

const meta = await api("api/meta");
const tree = await api("api/tree");
const counts = new Map(tree.items.map((i) => [i.descriptionId, i.count]));
// Hidden descriptions (e.g. file system timestamps, shown through the File system view) are not
// in the navigation and the command palette on purpose: not a finding.
const descs = meta.descriptions.filter((d) => !d.hidden && (counts.get(d.id) ?? 0) > 0).slice(0, MAX);

const report = { case: meta.path, totals: meta.totals, collections: [], ui: [], console: [] };

const t0 = Date.now();
const log = (m) => console.error(`[${((Date.now() - t0) / 1000).toFixed(1)}s] ${m}`);
log(`${descs.length} collections`);
for (const d of descs) {
  log(`API ${d.id}`);
  const page = await api(`api/artifacts?description=${encodeURIComponent(d.id)}&limit=200`);
  report.collections.push({
    id: d.id,
    title: d.title,
    category: d.category,
    group: d.group,
    count: counts.get(d.id),
    issues: dataChecks(d, page.rows ?? []),
  });
}

const browser = await chromium.launch({ executablePath, headless: true });
const ctx = await browser.newContext({ viewport: { width: 1600, height: 1000 } });
const pg = await ctx.newPage();
pg.on("console", (m) => {
  if (m.type() === "error") report.console.push(m.text().slice(0, 300));
});
pg.on("pageerror", (e) => report.console.push(`pageerror: ${String(e).slice(0, 300)}`));
pg.on("response", (r) => {
  if (r.status() >= 400) report.console.push(`HTTP ${r.status()} ${r.url().slice(0, 200)}`);
});
await pg.goto(base, { waitUntil: "load" });
await pg.locator(".rail__artifact-button").first().waitFor({ timeout: 20000 });
await pg.waitForTimeout(800);
await pg.screenshot({ path: join(out, "00-start.png") });



let n = 0;
for (const d of descs) {
  n += 1;
  const tag = String(n).padStart(3, "0");
  const entry = { id: d.id, title: d.title, clicked: false, rows: 0, problems: [] };
  log(`UI ${d.id}`);
  if (d.group === "media" || d.group === "documents") {
    // The viewer shows these groups by file type (images, PDF …), not per collection.
    entry.problems = [];
    report.ui.push({ ...entry, skipped: "file-type view" });
    continue;
  }
  try {
    // Jump via the command palette (Ctrl+K): type the title, pick the entry "… › <title>".
    await pg.keyboard.press("Escape");
    await pg.keyboard.press("Control+k");
    const input = pg.locator(".wb-palette__input");
    await input.waitFor({ timeout: 3000 });
    await input.fill(d.title);
    await pg.waitForTimeout(250);
    const target = pg.locator(".wb-palette [role=option] button").filter({ hasText: d.title }).first();
    if (await target.isVisible().catch(() => false)) {
      await target.click({ timeout: 5000 });
      entry.clicked = true;
      const rows = pg.locator(".data-table__viewport tbody tr");
      await rows.first().waitFor({ timeout: 6000 }).catch(() => {});
      await pg.waitForTimeout(300);
      entry.rows = await rows.count();
      if (entry.rows === 0) {
        // Collections with media open in the tile view (gallery) instead of as a table.
        const tiles = pg.locator(".media-gallery__tile");
        await tiles.first().waitFor({ timeout: 3000 }).catch(() => {});
        entry.rows = await tiles.count();
        entry.view = entry.rows > 0 ? "gallery" : undefined;
      }
      await pg.screenshot({ path: join(out, `${tag}-list.png`) });
      if (entry.rows > 0 && entry.view !== "gallery") {
        await rows.first().click({ timeout: 5000 });
        await pg.waitForTimeout(700);
        await pg.screenshot({ path: join(out, `${tag}-detail.png`) });
      }
      const text = await pg.locator("body").innerText();
      const m = text.match(BAD_TEXT);
      if (m) entry.problems.push(`visible: ${JSON.stringify(text.slice(Math.max(0, m.index - 60), m.index + 60))}`);
      if (entry.rows === 0 && (counts.get(d.id) ?? 0) > 0) entry.problems.push("list empty although records exist");
    } else {
      entry.problems.push("not found in the navigation");
    }
  } catch (e) {
    entry.problems.push(`Error: ${String(e).slice(0, 200)}`);
  }
  report.ui.push(entry);
}

// Remaining views: timeline, file system, chats.
for (const label of ["Timeline", "File system", "Chats", "Map"]) {
  const b = pg.getByText(label, { exact: true }).first();
  if (await b.isVisible().catch(() => false)) {
    await b.click();
    await pg.waitForTimeout(2500);
    await pg.screenshot({ path: join(out, `view-${label}.png`) });
  }
}
await browser.close();

writeFileSync(join(out, "report.json"), JSON.stringify(report, null, 2));
const flagged = report.collections.filter((c) => c.issues.length);
const uiFlag = report.ui.filter((u) => u.problems.length);
console.log(`Collections: ${report.collections.length}, with data notes: ${flagged.length}, UI problems: ${uiFlag.length}, console errors: ${report.console.length}`);
for (const c of flagged) console.log(`DATA ${c.id} (${c.count}): ${c.issues.join("; ")}`);
for (const u of uiFlag) console.log(`UI   ${u.id}: ${u.problems.join("; ")}`);
for (const c of [...new Set(report.console)].slice(0, 20)) console.log(`CONSOLE ${c}`);
process.exit(0);
