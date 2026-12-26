// Check of the pure functions of the sql.js adapter and of the derivations that must compute the same
// as the server (query.rs, time.rs, relations.rs, flown6_case::record_key). Without browser
// and without case file; `npm run compare` compares whole responses.
// Usage: npm run check
import { ALL, artifactWhere, assertExportQuery, Catalog, csvComposed, csvDataText, ExportUnsupportedError, ftsQuery, isFileOnce, isoFromMs, KEEP_WITHOUT_SOURCE, paging, parseFloat64, parseInt64, parseRange, rawTextSuperset, sortKey, sourcesFromMeta, sqlOf, exportForms } from "../src/adapter/sql.ts";
import { readFileSync } from "node:fs";
import initSqlJs from "sql.js";
import { foldedMatches, wordForms } from "../src/fold.ts";
import { parseJson } from "../src/adapter/json.ts";
import { decodeGeoColumns } from "../src/adapter/geocolumns.ts";
import { recordKey, recordKeyNth } from "../src/adapter/recordkey.ts";
import { buildGraph, Builder, defOf, evidence, party, view, type Def } from "../src/relations.ts";
import { buildGpx, buildKml, findMeetings } from "../src/geo.ts";
import { chatSummary, summary } from "../src/summary.ts";
import { contentUnknown, sourceUnknown, legacyDupOrigin, legacyDupSuffix, origin } from "../src/versions.ts";

let failed = 0;
const eq = (a: unknown, b: unknown, m: string) => {
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    failed += 1;
    console.error("FAIL", m, JSON.stringify(a), JSON.stringify(b));
  }
};

// Like `catalog::summary` (test `summary_takes_one_key_and_three_parts`): only the first
// meaningful key, then string fields up to three parts in total.
{
  const fields = [
    ...["k1", "k2", "k3"].map((name) => ({ name, type: "string", key: true })),
    ...["a", "b", "c"].map((name) => ({ name, type: "string", key: false })),
  ];
  const desc = { fields } as unknown as Parameters<typeof summary>[0];
  eq(summary(desc, { k1: "1234", k2: "Home WiFi", k3: "Office", a: "x", b: "y", c: "z" }), "Home WiFi · x · y", "summary one key");
  eq(summary(desc, { k1: "Name", k2: "Other", k3: "Third", a: "x" }), "Name · x", "summary first key");
}

// Messages show their text first (display only): the plain summary of many chat collections is
// direction, chat and IDs.
{
  const fields = ["direction", "thread", "chat_jid", "sender", "body"].map((name) => ({ name, type: "string", key: false }));
  const desc = { fields, views: { chat: { thread: "thread", sender: "sender", body: "body", time: "ts" } } } as unknown as Parameters<typeof summary>[0];
  const raw = { direction: "Incoming", thread: "123@s.example", chat_jid: "123@s.example", sender: "Ann", body: "Grüße vom Hafen" };
  const base = summary(desc, raw);
  eq(base, "Incoming · 123@s.example · 123@s.example", "chat plain summary");
  eq(chatSummary(desc, raw, base), "Grüße vom Hafen · Ann · Incoming", "chat summary body first");
  eq(chatSummary(desc, { ...raw, body: " " }, base), null, "chat summary without text");
  eq(chatSummary({ fields } as unknown as Parameters<typeof summary>[0], raw, base), null, "no chat view");
}

// Numbers like `str::parse` in Rust: `Number()` would read "" as 0, " 5" as 5 and "0x10" as 16.
eq(parseInt64(""), null, "int empty");
eq(parseInt64("1.0"), null, "int 1.0");
eq(parseInt64("+7"), 7, "int +7");
eq(parseInt64("1e21"), null, "int 1e21");
eq(parseFloat64("0x10"), null, "float hex");
eq(parseFloat64(" 5"), null, "float spaces");
eq(parseFloat64("1."), 1, "float 1.");
eq(parseFloat64(".5"), 0.5, "float .5");
eq(parseFloat64("Infinity"), null, "float inf");
eq(parseRange("@10..20"), [10, 20], "range");
eq(parseRange("10..20"), null, "range without @");
eq(parseRange("@x..20"), null, "range x");
eq(parseRange("@..20"), null, "range empty");
eq(paging({ offset: "1e21", limit: "0" }, 200), [0, 1], "paging 1e21/0");
eq(paging({ offset: "2.0", limit: "x" }, 200), [0, 200], "paging 2.0/x");
eq(paging({ limit: "999999" }, 200), [0, 5000], "paging large");

// Like `query::fts_query`: control characters separate words (a NUL would break the phrase).
eq(ftsQuery("a\0b"), '"a*" "b*"', "fts NUL separates");
eq(ftsQuery(" - "), null, "fts without words");

// Folding of German spellings (tokenizer `flown6_fold`, crates/flown6-case/src/fold.rs): the
// export searches both forms of a word in both forms of the record, the highlighting compares
// the same forms.
eq(ftsQuery("Grüße Hafen", true), '("Grüsse*" OR "Gruesse*") "Hafen*"', "fts fold query");
eq(ftsQuery("Grüße", false), '"Grüße*"', "fts without fold unchanged");
eq(exportForms("Schöne Grüße, STRAẞE, Gru\u0308sse"), ["Schöne Grüsse, STRAssE, Gru\u0308sse", "Schoene Gruesse, STRAssE, Gruesse"], "export forms");
eq(wordForms("Grüße", true), ["grusse", "gruesse"], "word forms fold");
eq(wordForms("Grüße", false), ["gruße"], "word forms plain");
{
  const text = "Schöne Grüße, liebe Grüsse und Gruesse aus Zürich";
  const marks = (w: string, fold: boolean) => foldedMatches(text, [w], fold, 100).map(([a, b]) => text.slice(a, b));
  eq(marks("Grüße", true), ["Grüße", "Grüsse", "Gruesse"], "highlight fold ß/ss/ue");
  eq(marks("gruesse", true), ["Grüße", "Grüsse", "Gruesse"], "highlight fold from transliteration");
  eq(marks("Grüße", false), ["Grüße"], "highlight plain");
  eq(marks("grusse", false), ["Grüsse"], "highlight plain removes diacritics");
  eq(marks("zuerich", true), ["Zürich"], "highlight fold umlaut word");
  eq(foldedMatches("Gruesse", ["Grüße"], true, 100), [[0, 7]], "highlight ascii text");
  eq(foldedMatches("Gru\u0308ße", ["gruesse"], true, 100), [[0, 6]], "highlight combining diaeresis");
}
{
  // The export's FTS4 table of a folding case, built and queried like src/adapter/sqljs.ts.
  const SQL = await initSqlJs();
  const db = new SQL.Database();
  db.create_function("wb_fold", (text: unknown, n: unknown) => (typeof text === "string" ? exportForms(text)[n === 1 ? 1 : 0] : text));
  db.run("CREATE TABLE artifacts (id INTEGER PRIMARY KEY, data TEXT)");
  db.run("INSERT INTO artifacts VALUES (1, 'Schöne Grüße vom Hafen'), (2, 'Liebe Grüsse aus Zürich'), (3, 'Viele Gruesse, Muenchen'), (4, 'Grusse ohne Umlaut'), (5, 'Gross')");
  db.run('CREATE VIRTUAL TABLE wb_fts USING fts4(data, folded, tokenize=unicode61 "remove_diacritics=1")');
  db.run("INSERT INTO wb_fts(docid, data, folded) SELECT id, wb_fold(data, 0), wb_fold(data, 1) FROM artifacts");
  const hits = (q: string) => (db.exec("SELECT docid FROM wb_fts WHERE wb_fts MATCH ? ORDER BY docid", [ftsQuery(q, true)])[0]?.values ?? []).map((r) => Number(r[0]));
  eq(hits("Grüße"), [1, 2, 3, 4], "export fold Grüße");
  eq(hits("Grüsse"), [1, 2, 3, 4], "export fold Grüsse");
  eq(hits("Gruesse"), [1, 2, 3], "export fold Gruesse");
  eq(hits("zuerich"), [2], "export fold zuerich");
  eq(hits("München"), [3], "export fold München");
  eq(hits("Grüße hafen"), [1], "export fold two words");
  db.close();
}
// Like `data_field`: a field name with a backslash cannot exist, so the filter matches nothing.
eq(sqlOf(artifactWhere({ "f.d.a\\b": "x" }, new Catalog([]), ALL)), "0", "d. field with backslash");
eq(isFileOnce("NOT EXISTS (SELECT 1 FROM artifacts fo WHERE fo.source_ref = a.source_ref)"), true, "file once clause");
eq(isFileOnce("a.ts IS NOT NULL"), false, "not file once");

// `tagMode=with` without tags does not filter (like the server); formerly this produced `tag_id IN (0)`.
const cat = new Catalog([]);
eq(sqlOf(artifactWhere({ tagMode: "with" }, cat, ALL)), "1=1", "tagMode without tags");
eq(sqlOf(artifactWhere({ tagMode: "with", tags: "," }, cat, ALL)), "1=1", "tagMode tags=,");

// Filter "Carving" (ADR 0028), the same expressions as `query::CARVED`/`CARVED_FRAGMENT`; independent of `deleted`.
const CARVED_SQL = "(substr(a.source_ref, 1, 22) = 'recovered:file-carved:' OR substr(a.source_ref, 1, 31) = 'recovered:file-carved-fragment:')";
const FRAGMENT_SQL = "(substr(a.source_ref, 1, 31) = 'recovered:file-carved-fragment:')";
eq("recovered:file-carved:".length, 22, "length of carved prefix");
eq("recovered:file-carved-fragment:".length, 31, "length of fragment prefix");
eq(sqlOf(artifactWhere({ carved: "only" }, cat, ALL)), CARVED_SQL, "carved=only");
eq(sqlOf(artifactWhere({ carved: "exclude" }, cat, ALL)), `NOT ${CARVED_SQL}`, "carved=exclude");
eq(sqlOf(artifactWhere({ carved: "nofragments" }, cat, ALL)), `NOT ${FRAGMENT_SQL}`, "carved=nofragments");
eq(sqlOf(artifactWhere({ carved: "x" }, cat, ALL)), "1=1", "carved unknown");
eq(sqlOf(artifactWhere({ deleted: "only", carved: "exclude" }, cat, ALL)), `(substr(a.source_ref, 1, 10) = 'recovered:') AND NOT ${CARVED_SQL}`, "deleted + carved");
eq(artifactWhere({ tagMode: "with", tags: "1,,x,2" }, cat, ALL).values, [1, 2], "tags 1,,x,2");
eq(artifactWhere({ lists: "+1, 3,1.0" }, cat, ALL).values, [1, 3], "lists +1,3,1.0");

// Frozen HTML export (ADR 0081): a server-only filter is refused, an empty one is no filter.
const refused = (p: Record<string, string>) => {
  try {
    assertExportQuery(p);
    return null;
  } catch (e) {
    return e instanceof ExportUnsupportedError ? e.key : String(e);
  }
};
eq(refused({ enriched: "transcript" }), "enriched", "server-only filter refused");
eq(refused({ enriched: " " }), null, "empty server-only filter is no filter");
eq(refused({ q: "x", deleted: "only" }), null, "core filters pass");

// Like `time::iso_from_ms`; the expected values are in the test `roundtrip` there.
eq(isoFromMs(1_781_704_821_123), "2026-06-17T14:00:21.123Z", "iso");
eq(isoFromMs(-1), "1969-12-31T23:59:59.999Z", "iso -1");
for (const ms of [0, 951_782_400_000, 951_868_800_000, -62_135_596_800_000, 253_402_300_799_999]) eq(isoFromMs(ms), new Date(ms).toISOString(), `iso ${ms}`);
eq(isoFromMs(1e17).startsWith("3170843-"), true, "iso outside Date range does not throw");

// Large integers stay exact (raw values of time fields, 64-bit identifiers).
if ((JSON.parse("1", ((_k: string, _v: unknown, c?: { source?: string }) => c?.source) as (k: string, v: unknown) => unknown) as unknown) === "1") {
  eq(parseJson('{"a":13350000000000001,"b":-9223372036854775808,"c":1.5,"d":1e30,"e":[123456789012345678],"f":12,"g":"9007199254740993"}'), { a: "13350000000000001", b: "-9223372036854775808", c: 1.5, d: 1e30, e: ["123456789012345678"], f: 12, g: "9007199254740993" }, "parseJson");
} else console.warn("parseJson: this Node version does not provide `context.source` – skipped");

// Same check value as the Rust test `record_key_is_fixed`.
eq(recordKey("android/com.example.notes/notes", "data/data/ä/n1.db", "rowid:1"), "569010ddde5c5cf9144618bcf66e20ce", "recordKey");
eq([recordKeyNth("ab", 1), recordKeyNth("ab", 3)], ["ab", "ab.3"], "recordKeyNth");

// Identifiers like `relations::party`: U+FEFF is not whitespace there.
eq(party("  Orla  Quill ", "app")?.key, "name:app:orla quill", "party whitespace");
eq(party("Or﻿la", "app")?.key, "name:app:or﻿la", "party U+FEFF");
eq(party("+41 79 555 01 42", "app")?.key, "tel:+41795550142", "party tel");
eq(party("Me <x@example.org>", "app")?.key, "@self", "party self");

// Relations (ADR 0030): the same made-up case and the same expectations as the tests in relations.rs.
{
  const chat = { thread: "chat", sender: "sender", body: "body", time: "ts", direction: "outgoing" };
  const defs = new Map<string, Def>([
    ["chat", defOf(chat, "org.example.chat", "messaging")!],
    ["calls", defOf(null, "org.example.dialer", "calls")!],
    ["mail", defOf(null, "org.example.mail", "email")!],
    ["contacts", defOf(null, "org.example.contacts", "contacts")!]
  ]);
  const b = new Builder(defs, []);
  let id = 0;
  const row = (did: string, v: unknown, ts: number) => {
    id += 1;
    b.addRow(id, did, JSON.stringify(v), ts, "data/x.db", `rk${id}`);
  };
  row("contacts", { display_name: "Zephyrine Moss", phones: "+999 555 0107; +999 555 0108", email: "zeph@example.org" }, 0);
  row("contacts", { name: "Haus Nordtor", phone: "+999 555 0190" }, 0);
  row("contacts", { name: "Thane Okoro", phone: "+999 555 0190" }, 0);
  for (let n = 0; n < 6; n++) row("chat", { chat: "Zephyrine", sender: "+9995550107", outgoing: n % 2 === 0, body: "x" }, 1000 + n);
  row("chat", { chat: "Werkstatt", sender: "Werkstatt", outgoing: false }, 2000);
  row("calls", { number: "+999 555 0108", direction: "Outgoing" }, 3000);
  row("calls", { number: "+999 555 0190", call_type: "Missed" }, 3500);
  row("mail", { from: "Zephyrine <zeph@example.org>", to: "orla@example.org, Thane <thane@example.org>" }, 4000);
  b.addLocation(100, 47.0001, 8.0001, 5000, "data/loc.db");
  b.addLocation(101, 47.0021, 8.0001, 5001, "data/loc.db");
  b.addLocation(102, 46.5, 7.5, 5002, "data/loc.db");
  const base = b.finish();
  const ZEPH = "person:mail:zeph@example.org";
  const g = buildGraph(base, null, true, null, null, new Set());
  const top = view(g, { mode: "top" });
  const ids = (v: { nodes: Array<{ id: string }> }) => v.nodes.map((n) => n.id);
  eq(ids(top).includes(ZEPH) && ids(top).includes("person:nutzer") && !ids(top).includes("tel:+9995550107"), true, "rel person folded");
  eq(ids(top).includes("tel:+9995550190"), true, "rel ambiguous number stays identifier");
  const e = top.edges.find((x) => x.a === ZEPH && x.b === "person:nutzer")!;
  eq([e.kinds, e.forward, e.backward], [{ message: 6, call: 1 }, 3, 4], "rel edge person ↔ user");
  const k = view(buildGraph(base, null, false, null, null, new Set()), { mode: "neighbors", ids: [ZEPH], limit: 50 });
  eq([k.more, k.edges.every((x) => x.kinds.uses === 1)], [3, true], "rel level identifiers");
  const focus = view(g, {});
  const places = focus.nodes.filter((n) => n.type === "place");
  eq([places.length, places.some((p) => p.weight === 2 && p.lat === 47.0011), ids(focus).slice(0, 2)], [2, true, ["geraet", "person:nutzer"]], "rel places and focus");
  const cur = {
    entities: [{ id: "name:org.example.chat:werkstatt", label: null, focus: "exclude" as const, note: "" }],
    merges: [
      { member: "tel:+9995550190", target: ZEPH },
      { member: "tel:+9995550108", target: null }
    ],
    hidden: [{ a: "mail:orla@example.org", b: ZEPH }]
  };
  const c = view(buildGraph(base, cur, true, null, null, new Set()), { mode: "top" });
  eq(
    [ids(c).some((i) => i.includes("werkstatt")), ids(c).includes("tel:+9995550190"), ids(c).includes("tel:+9995550108"), ids(c).includes("mail:orla@example.org"), c.nodes.find((n) => n.id === ZEPH)!.members.length],
    [false, false, true, false, 3],
    "rel curation"
  );
  eq(ids(view(g, { mode: "path", ids: ["mail:thane@example.org", "geraet"] })), ["mail:thane@example.org", ZEPH, "person:nutzer", "geraet"], "rel path");
  eq(ids(view(g, { mode: "common", ids: ["mail:thane@example.org", "person:nutzer"] })).slice(2), [ZEPH], "rel common");
  eq(ids(view(g, { mode: "search", q: "ZEPH" })), [ZEPH], "rel search");
  const tv = view(buildGraph(base, null, true, 2500, 3200, new Set()), { mode: "top" });
  eq(tv.edges.filter((x) => !x.kinds.uses && x.total).map((x) => x.kinds), [{ call: 1 }], "rel time range");
  const ev = evidence(g, base, "person:nutzer", ZEPH, null, 0, 3);
  eq([ev.total, ev.rows.length, ev.rows[0]!.kind, ev.rows[0]!.dir, ev.kinds, ev.threads[0]], [7, 3, "call", 1, { message: 6, call: 1 }, { thread: "chat|Zephyrine", count: 6 }], "rel evidence");
  eq(evidence(g, base, "person:nutzer", ZEPH, "call", 0, 10).total, 1, "rel evidence by kind");
}

// Incoming group messages go to all members (`incoming_group_messages_connect_the_members`).
{
  const chat = { thread: "chat", sender: "sender", body: "body", time: "ts", direction: "outgoing" };
  const b = new Builder(new Map<string, Def>([["chat", defOf(chat, "org.example.chat", "messaging")!]]), []);
  const rows = [
    { chat: "Club", sender: "+9995550301", outgoing: false },
    { chat: "Club", sender: "+9995550302", outgoing: false },
    { chat: "Club", sender: "+9995550303", outgoing: false },
    { chat: "Solo", sender: "+9995550304", outgoing: false },
    { sender: "+9995550305", outgoing: false },
    { sender: "+9995550306", outgoing: false }
  ];
  rows.forEach((v, i) => b.addRow(i + 1, "chat", JSON.stringify(v), 1001 + i, "data/x.db", `rk${i + 1}`));
  const base = b.finish();
  const g = buildGraph(base, null, false, null, null, new Set());
  eq(view(g, { mode: "path", ids: ["tel:+9995550301", "tel:+9995550302"] }).nodes.map((n) => n.id), ["tel:+9995550301", "tel:+9995550302"], "rel group members connected");
  const total = (a: string, x: string) => evidence(g, base, a, x, null, 0, 10).total;
  eq(
    [total("tel:+9995550303", "person:nutzer"), total("tel:+9995550304", "person:nutzer"), total("tel:+9995550305", "tel:+9995550306"), total("tel:+9995550305", "person:nutzer")],
    [1, 1, 0, 1],
    "rel group: device user member, one-to-one, no conversation"
  );
}

// Geo: meeting point at the date line, invalid XML characters, element order in GPX.
const pt = (id: number, lon: number, source: string) => ({ id, lat: -16.8, lon, time: 1000 * id, label: null, descriptionId: "d", source });
const m = findMeetings([pt(1, 179.9999, "a"), pt(2, -179.9999, "b")], { radius: 100, minutes: 5 }).meetings;
eq(m.length === 1 && Math.abs(Math.abs(m[0]!.lon) - 180) < 0.001, true, "meeting at the date line: longitude ±180, not 0");
const ex = { name: "n", note: "", points: [{ id: 1, lat: 1, lon: 2, time: 0, label: "A\u0001B<&\ud800", descriptionId: "d" }], title: () => "T" };
eq(buildKml(ex).includes("<name>AB&lt;&amp;</name>"), true, "KML without invalid characters");
eq(/<wpt [^>]*><time>[^<]*<\/time><name>AB&lt;&amp;<\/name><desc>/.test(buildGpx(ex)), true, "GPX: time before name before desc");
// A corrupt time (beyond what `Date` holds) is no time: no `null` in the files, not in a track.
{
  const bad = { ...ex, points: [ex.points[0]!, { id: 2, lat: 1, lon: 3, time: 9e15, label: null, descriptionId: "d" }, { id: 3, lat: 1, lon: 4, time: 5000, label: null, descriptionId: "d" }] };
  const kml = buildKml(bad);
  const gpx = buildGpx(bad);
  eq([kml.includes("null"), gpx.includes("null"), (kml.match(/<when>/g) ?? []).length, (gpx.match(/<trkpt /g) ?? []).length], [false, false, 4, 2], "geo export without invalid times");
  eq(/[äöü]|abgeleitet|Stopp|Unterbruch/.test(kml + gpx), false, "geo export texts in English");
}
// Meetings: a cut-off comparison says so.
{
  const many = Array.from({ length: 1000 }, (_, i) => ({ ...pt(i + 1, 8, i % 2 ? "a" : "b"), time: 1000 }));
  eq(findMeetings(many, { radius: 100, minutes: 5 }).capped, true, "meetings capped");
  eq(findMeetings(many.slice(0, 20), { radius: 100, minutes: 5 }).capped, false, "meetings complete");
}

// Map points column-wise (`GeoColumns`, the same sample as the Rust test in api/locations.rs).
eq(
  decodeGeoColumns({ id: [10, -3, 5, 1], lat: [1, 2, 3, 4], lon: [5, 6, 7, 8], time: [1000, 500, 0, null], label: [0, null, 0, 1], labels: ["a", "b"], descriptionId: [0, 1, 0, 0], descriptionIds: ["x", "y"], totalIsLowerBound: false }),
  {
    points: [
      { id: 10, lat: 1, lon: 5, time: 1000, label: "a", descriptionId: "x" },
      { id: 7, lat: 2, lon: 6, time: 1500, label: null, descriptionId: "y" },
      { id: 12, lat: 3, lon: 7, time: 1500, label: "a", descriptionId: "x" },
      { id: 13, lat: 4, lon: 8, time: null, label: "b", descriptionId: "x" }
    ],
    totalIsLowerBound: false
  },
  "geo columns decoded"
);
eq(decodeGeoColumns({ id: [1, 1], lat: [0, 0], lon: [0, 0], time: [null, null], label: [null, null], labels: [], descriptionId: [0, 0], descriptionIds: ["x"], source: [0, null], sources: ["s"] }).points.map((p) => p.source ?? null), ["s", null], "geo columns with sources");

// Duplicate deleted names (ADR 0064 addendum, like `duplicate_names_keep_their_path` in Rust):
// new runs put the discriminator into the state, older case files carry it in the name and stack
// only where the path without it exists in the same state.
{
  eq(origin("p2/[deleted]/mft#81/docs/twice.txt", 15), { kind: "deleted", state: "mft#81", orig: "p2/docs/twice.txt" }, "discriminator in the state");
  eq(origin("[deleted]/usn#83-41/a.txt", 0).kind, "name-only", "discriminator keeps the kind");
  eq(legacyDupSuffix("twice.txt.81:ads"), "twice.txt:ads", "legacy suffix with stream");
  eq(legacyDupSuffix("report.txt.83-41"), "report.txt", "legacy suffix record-sequence");
  eq(legacyDupSuffix("a.txt.4711.2"), "a.txt", "legacy suffix cluster and counter");
  eq(legacyDupSuffix("notes.txt"), null, "no legacy suffix");
  const paths = new Set(["[deleted]/mft/docs/twice.txt", "[deleted]/mft/docs/twice.txt.81", "[deleted]/mft/v.2024", "[deleted]/i30/x.txt"]);
  const has = (p: string) => paths.has(p);
  eq(legacyDupOrigin("[deleted]/mft/docs/twice.txt.81", has), "docs/twice.txt", "legacy stacks at the true path");
  eq(legacyDupOrigin("[deleted]/mft/v.2024", has), null, "a real name ending in digits stays");
  eq(legacyDupOrigin("[deleted]/usn/x.txt.5", has), null, "only within the same state");
  eq(legacyDupOrigin("docs/twice.txt.81", has), null, "current files stay");
}
// Content column (decision R2): filter on values only, not field names; not sortable. The same
// rows and expectations as `query::tests::content_filter_matches_values_not_keys`, run in sql.js.
{
  eq(sortKey({ sort: "summary.asc" }), null, "summary not sortable");
  eq(sortKey({ sort: "d.body.desc" }), ["d.body", true], "data field sortable");
  eq(rawTextSuperset("Hafen"), true, "raw superset plain");
  eq(rawTextSuperset('a"b'), false, "raw superset quote");
  eq(rawTextSuperset("a\u0001b"), false, "raw superset control");
  const SQL = await initSqlJs();
  const db = new SQL.Database();
  db.run(`CREATE TABLE artifacts (id INTEGER PRIMARY KEY, data TEXT);
    INSERT INTO artifacts VALUES
      (1, '{"message_type":"text","body":"Kaffee am Hafen"}'),
      (2, '{"url":"https://example.org/x","title":"Start"}'),
      (3, '{"note":"a message_type field"}'),
      (4, '{"nested":{"list":["Hafenrundfahrt", 3]},"flag":true}'),
      (5, '{"quote":"say \\"hi\\" \\\\ there"}');`);
  const ids = (value: string) => {
    const w = artifactWhere({ "f.summary": value }, new Catalog([]), ALL);
    const st = db.prepare(`SELECT a.id FROM artifacts a WHERE ${w.clauses.join(" AND ") || "1=1"} ORDER BY a.id`);
    st.bind(w.values as never);
    const out: number[] = [];
    while (st.step()) out.push(st.get()[0] as number);
    st.free();
    return out;
  };
  eq(ids("message_type"), [3], "content: key is not content");
  eq(ids("url"), [], "content: url key");
  eq(ids("example.org"), [2], "content: value");
  eq(ids("hafen"), [1, 4], "content: nested, case-insensitive");
  eq(ids("true"), [4], "content: boolean");
  eq(ids('"hi"'), [5], "content: escaped quote");
  eq(ids("\\ th"), [5], "content: backslash");
  eq(ids("%"), [], "content: literal wildcard");
  db.close();
}

// CSV columns of the data (as `cell_text` in the server's api/csv.rs).
{
  const d = { a: "", b: null, c: "x", n: 5, o: { k: 1 } };
  eq(csvDataText(d, "c.a|b|c"), "x", "csv: first non-empty of several fields");
  eq(csvDataText(d, "c.a|n|c"), "5", "csv: number");
  eq(csvDataText(d, "c.a|b"), "", "csv: none");
  eq(csvDataText(d, "d.c"), "x", "csv: field");
  eq(csvDataText(d, "d.o"), '{"k":1}', "csv: nested value");
  eq(csvDataText(d, "p.device"), "", "csv: other column");
  // Capture data of the picture table (`c.camera_model` …): the HTML export's CSV had them empty.
  const photo = { name: "a.jpg", camera_model: "X100", software: "1.2", lens: "23mm" };
  eq(["c.name", "c.camera_model", "c.software", "c.lens"].map((k) => csvDataText(photo, k)), ["a.jpg", "X100", "1.2", "23mm"], "csv: capture data");
  // Composed columns: the same cases as the server's test.
  const cases = JSON.parse(readFileSync(new URL("../../crates/flown6-view/src/api/csv_composed.json", import.meta.url), "utf8"));
  for (const c of cases) eq(csvComposed(c.key, { data: c.data, path: c.path ?? "", media: c.media ?? [] }), c.want, `csv: ${c.about}`);
}
// Records whose source file row is lost (ADR 0065), like `placeholder_of_an_older_case_file` in fall.rs.
{
  const SQL = await initSqlJs();
  const db = new SQL.Database();
  db.run(`CREATE TABLE source_files (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, size INTEGER NOT NULL, sha256 TEXT NOT NULL, md5 TEXT NOT NULL, hash_note TEXT);
    CREATE TABLE artifacts (id INTEGER PRIMARY KEY, source_file_id INTEGER NOT NULL);
    CREATE TABLE media (sha256 TEXT PRIMARY KEY, source_file_id INTEGER);
    INSERT INTO source_files VALUES (1, '[source file unknown]/7', 3, 'h', '', NULL);
    INSERT INTO artifacts VALUES (1, 7), (2, 7), (3, 1), (4, 9);
    INSERT INTO media VALUES ('m', 9), ('n', 1);`);
  db.run(KEEP_WITHOUT_SOURCE);
  db.run(KEEP_WITHOUT_SOURCE);
  eq(db.exec("SELECT id, path, size, sha256 FROM source_files ORDER BY id")[0].values, [[1, "[source file unknown]/7", 3, "h"], [7, "[source file unknown]/7.2", 0, ""], [9, "[source file unknown]/9", 0, ""]], "lost source files: placeholders");
  eq(db.exec("SELECT source_file_id FROM media ORDER BY sha256")[0].values, [[null], [1]], "lost source files: media");
  db.close();
  const cases: Array<[string, string, boolean]> = [["[source file unknown]/7", "", true], ["A/[source file unknown]/7", "", true], ["[source file unknown]/7", "h", false], ["x[source file unknown]/7", "", false], ["[source file unknown]", "", false]];
  for (const [path, sha, want] of cases) eq(sourceUnknown(path, sha), want, `source unknown: ${path} ${sha}`);
  eq(contentUnknown("A/[source file unknown]/7", 0), true, "source unknown: no content");
}
// Sources of a merged case, from the meta table.
{
  const src = [{ name: "phone", prefix: "A1", caseSha256: "00", imageKind: "folder", createdAt: 1 }];
  eq(sourcesFromMeta({ sources: JSON.stringify(src) }), src, "sources of a merged case");
  eq(sourcesFromMeta({}), [], "one image: no sources");
  eq(sourcesFromMeta({ sources: "{" }), [], "damaged sources");
}

console.log(failed ? `${failed} failed` : "ok");
process.exit(failed ? 1 : 0);
