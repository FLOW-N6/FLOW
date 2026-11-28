// Relations for the HTML export (ADR 0030): the same logic as crates/flown6-query/src/relations.rs –
// facts from the records (`Builder`), assembly per level and time range (`buildGraph`), excerpt
// (`view`) and evidence (`evidence`). Any deviation from the server shows up in `scripts/compare.mjs`;
// orderings therefore always follow `cmp` (code points) and never the order of the rows.

import type { ChatViewDef, RelCuration, RelEdge, RelEntity, RelGraph, RelKind, RelRequest } from "./adapter/types";

const FOCUS_SEEDS = 40;
const FOCUS_EXPAND = 6;
const FOCUS_PLACES = 3;
const FOCUS_NODES = 80;
const TOP_DEFAULT = 40;
const TOP_MAX = 200;
const NEIGHBOR_MAX = 500;
const COMMON_MAX = 50;
const SEARCH_MAX = 30;
const PATH_DEPTH = 6;
export const EVIDENCE_MAX = 200;

export type Party = { key: string; kind: "tel" | "mail" | "self" | "name"; raw: string };

const SELF = new Set(["me", "ich", "owner", "self", "local user", "lokaler benutzer", "device owner", "gerätenutzer", "you", "du"]);
const PLACEHOLDER = new Set(["unknown", "unbekannt", "n/a", "null", "none", "-", "?", "private number", "unbekannte nummer", "anonymous", "no caller id"]);

/** Comparison by Unicode code points (= byte order of UTF-8, like `String::cmp` in Rust). */
export function cmp(a: string, b: string): number {
  if (a === b) return 0;
  // No intermediate arrays: the comparison runs per fact (millions of calls when building the export).
  // Up to the first difference the code points are equal, so are the positions in both texts.
  const n = Math.min(a.length, b.length);
  for (let i = 0; i < n; ) {
    const x = a.codePointAt(i)!;
    const y = b.codePointAt(i)!;
    if (x !== y) return x - y;
    i += x > 0xffff ? 2 : 1;
  }
  return a.length - b.length;
}

const me = (raw: string): Party => ({ key: "@self", kind: "self", raw });

/** Whitespace like `split_whitespace` in Rust (Unicode `White_Space`). `\s` additionally counts U+FEFF;
 *  a name with that character would get a different key in the export than in the viewer. */
const WHITESPACE = /[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+/u;

/** Phone number from digits and separators; `+`/`00` = international, otherwise as in the source. */
export function phone(value: string): string | null {
  const v = value.trim();
  if (!v || ![...v].every((c) => (c >= "0" && c <= "9") || " -./()+".includes(c)) || !(v[0] === "+" || (v[0]! >= "0" && v[0]! <= "9"))) return null;
  const compact = [...v].filter((c) => (c >= "0" && c <= "9") || c === "+").join("");
  const [intl, digits] = compact.startsWith("+") ? [true, compact.slice(1)] : compact.startsWith("00") ? [true, compact.slice(2)] : [false, compact];
  if (digits.includes("+") || digits.length < 3 || digits.length > 15) return null;
  return intl ? `tel:+${digits}` : `tel:${digits}`;
}

/** Matches as soon as `clean` would change something: control characters (incl. tab/line end), direction marks,
 *  whitespace other than U+0020, spaces at the edges or doubled. */
const NEEDS_CLEAN = /[\p{Cc}\u{200b}-\u{200f}\u{202a}-\u{202e}\u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}]|^ | $| {2}/u;

/** Remove control and direction characters, collapse whitespace. */
export function clean(value: string): string {
  // The common case needs none of this: no control/direction character, whitespace only as single
  // spaces inside. (Runs per field value of every row.)
  if (!NEEDS_CLEAN.test(value)) return value;
  return [...value]
    .filter((c) => !/\p{Cc}/u.test(c) && !(c >= "\u200b" && c <= "\u200f") && !(c >= "\u202a" && c <= "\u202e"))
    .join("")
    .split(WHITESPACE)
    .filter(Boolean)
    .join(" ");
}

/** Normalised identifier of a field value; `null` for empty values, placeholders and groups. */
export function party(value: string, app: string): Party | null {
  const raw = clean(value);
  if (!raw || PLACEHOLDER.has(raw.toLowerCase())) return null;
  const open = raw.lastIndexOf("<");
  if (open >= 0 && raw.endsWith(">")) {
    const inner = raw.slice(open + 1, raw.length - 1);
    const outer = raw.slice(0, open).trim().replace(/^"+|"+$/g, "");
    if (SELF.has(outer.toLowerCase())) return me(raw);
    const p = party(inner, app);
    if (p) return { ...p, raw };
  }
  if (SELF.has(raw.toLowerCase())) return me(raw);
  let v = raw;
  for (const prefix of ["mailto:", "tel:", "sms:"]) while (v.startsWith(prefix)) v = v.slice(prefix.length);
  const lower = v.toLowerCase();
  if (lower.endsWith("@g.us") || lower.endsWith("@broadcast") || lower.endsWith("@newsletter")) return null;
  const at = lower.indexOf("@");
  if (at >= 0) {
    const whole = lower.slice(0, at);
    const dom = lower.slice(at + 1);
    const num = whole.split(":")[0]!;
    if (["s.whatsapp.net", "c.us", "whatsapp.net"].includes(dom) && num.length >= 6 && num.length <= 15 && /^[0-9]+$/.test(num)) return { key: `tel:+${num}`, kind: "tel", raw };
    if (num && dom.includes(".") && !lower.includes(" ")) return { key: `mail:${lower}`, kind: "mail", raw };
  }
  const tel = phone(v);
  if (tel) return { key: tel, kind: "tel", raw };
  return { key: `name:${app}:${raw.toLowerCase()}`, kind: "name", raw };
}

const text = (v: unknown): string | null => (typeof v === "string" ? v : typeof v === "number" ? String(v) : null);

function outgoing(v: unknown): boolean {
  if (typeof v === "boolean") return v;
  if (typeof v === "number") return v === 1;
  if (typeof v === "string") return ["outgoing", "out", "sent", "ausgehend", "1", "true", "from_me"].includes(v.trim().toLowerCase());
  return false;
}

/** Split a list field („a, b; c“, lines, JSON array) into single values; commas inside „<…>“ do not split. */
function listValues(v: unknown, out: string[]): void {
  if (Array.isArray(v)) {
    for (const x of v) {
      if (typeof x === "string") out.push(x);
      else if (typeof x === "number") out.push(String(x));
      else if (x && typeof x === "object") {
        for (const k of ["address", "email", "value", "number"]) {
          const s = (x as Record<string, unknown>)[k];
          if (typeof s === "string") {
            out.push(s);
            break;
          }
        }
      }
    }
  } else if (typeof v === "string") {
    if (v.replace(/^[ \t\n\r]+/, "").startsWith("[")) {
      try {
        const list = JSON.parse(v) as unknown;
        if (Array.isArray(list)) return listValues(list, out);
      } catch {
        // not JSON: read as a list
      }
    }
    let depth = 0;
    let current = "";
    for (const c of v) {
      if (c === "<") depth += 1;
      else if (c === ">") depth = Math.max(0, depth - 1);
      if ((c === "," || c === ";" || c === "\n") && depth === 0) {
        if (current) out.push(current);
        current = "";
        continue;
      }
      current += c;
    }
    if (current) out.push(current);
  } else if (typeof v === "number") out.push(String(v));
}

// Field names as in relations.rs (same order).
const CALL_PARTNER = ["number", "phone", "phone_number", "address", "e164_number", "raw_number", "original_number", "formatted_number", "remote_user", "partner_jid", "target", "contact", "party_name", "contact_name", "target_name"];
const CALL_DIRECTION = ["outgoing", "direction", "call_type"];
const EMAIL_FROM = ["from_address", "sender_address", "from", "sender"];
const EMAIL_TO = ["to", "recipient_address", "recipient", "receiver", "cc", "bcc"];
const CONTACT_NAME = ["display_name", "name", "real_name", "nickname"];
const CONTACT_IDS = ["phone", "phone_number", "number", "phones", "canonized_phone", "e164_number", "email", "emails", "jid", "whatsapp_id", "identifier", "addresses"];
const CONTACT_SELF = ["is_me", "is_owner"];

/** Direction of a call: 1 = outgoing, 2 = incoming, 0 = unknown. */
function callDirection(v: Record<string, unknown>): 0 | 1 | 2 {
  for (const f of CALL_DIRECTION) {
    const flag = f === "outgoing";
    const x = v[f];
    if (typeof x === "boolean" && flag) return x ? 1 : 2;
    if (typeof x === "number" && flag) {
      if (x === 1) return 1;
      if (x === 0) return 2;
    } else if (typeof x === "string") {
      const s = clean(x).toLowerCase();
      if (flag && (s === "1" || s === "true")) return 1;
      if (flag && (s === "0" || s === "false")) return 2;
      if (s.includes("out") || s.includes("ausgehend") || s === "sent" || s === "dialed" || s === "dialled") return 1;
      if (s === "in" || ["incoming", "eingehend", "missed", "verpasst", "received", "rejected"].some((w) => s.includes(w))) return 2;
    }
  }
  return 0;
}

/** A name that names a human – not a number and not an address. */
const meaningfulName = (s: string): boolean => !!s && !s.includes("@") && ![...s].every((c) => (c >= "0" && c <= "9") || " +().-/".includes(c));

/** Most frequent key; on a tie the smallest. */
function topKey(counts: Iterable<[string, number]>, keep: (k: string) => boolean = () => true): string | null {
  let best: string | null = null;
  let bestN = 0;
  for (const [k, n] of counts) {
    if (!keep(k)) continue;
    if (best === null || n > bestN || (n === bestN && cmp(k, best) < 0)) (best = k), (bestN = n);
  }
  return best;
}

const K_TEL = 0;
const K_MAIL = 1;
const K_NAME = 2;
const K_SELF = 3;
const K_CONTACT = 4;
const K_DEVICE = 5;
const K_CELL = 6;

const F_MSG = 0;
const F_CALL = 1;
const F_MAIL = 2;
const F_PLACE = 3;
const F_CONTACT = 4;
const F_LOCAL = 5;

const KINDS: RelKind[] = ["message", "call", "email", "place", "uses", "owns"];
const KIND_ORDER = [0, 1, 2, 4, 3, 5];
const E_USES = 4;
const E_OWNS = 5;
const edgeKind = (fact: number): number => (fact <= F_PLACE ? fact : E_USES);

type Fact = { a: number; b: number; kind: number; directed: boolean; ts: number | null; art: number; thread: number };

/** What a description contributes: `category` = calls | email | contacts | "" (only `views.chat`). */
export type Def = { chat: ChatViewDef | null; app: string; category: string };

export function defOf(chat: ChatViewDef | null | undefined, app: string, category: string): Def | null {
  const c = category === "calls" || category === "email" || category === "contacts" ? category : chat ? "" : null;
  return c === null ? null : { chat: chat ?? null, app, category: c };
}

export type Base = {
  keys: string[];
  kinds: number[];
  index: Map<string, number>;
  raws: Array<Map<string, number>>;
  apps: Array<Set<string>>;
  nodeDev: number[];
  devices: string[];
  facts: Fact[];
  threads: string[];
  cells: Map<number, [number, number, number]>;
  messages: number;
};

const selfKey = (dev: string) => (dev ? `@self:${dev}` : "@self");
const deviceKey = (dev: string) => (dev ? `geraet:${dev}` : "geraet");

/** Builds `Base` from rows; the order of the rows does not change the result. */
export class Builder {
  private b: Base = { keys: [], kinds: [], index: new Map(), raws: [], apps: [], nodeDev: [], devices: [], facts: [], threads: [], cells: new Map(), messages: 0 };
  private threadIx = new Map<string, number>();
  private devIx = new Map<string, number>();
  private pending: Array<{ from: number; to: number; thread: number; ts: number | null; art: number; kind: number }> = [];
  private members = new Map<number, Set<number>>();
  private defs: Map<string, Def>;
  private prefixes: string[];

  constructor(defs: Map<string, Def>, prefixes: string[]) {
    this.defs = defs;
    this.prefixes = prefixes;
  }

  private node(key: string, kind: number): number {
    const known = this.b.index.get(key);
    if (known !== undefined) return known;
    const i = this.b.keys.length;
    this.b.keys.push(key);
    this.b.kinds.push(kind);
    this.b.raws.push(new Map());
    this.b.apps.push(new Set());
    this.b.nodeDev.push(-1);
    this.b.index.set(key, i);
    return i;
  }

  private dev(dev: string): number {
    const known = this.devIx.get(dev);
    if (known !== undefined) return known;
    const i = this.b.devices.length;
    this.b.devices.push(dev);
    this.devIx.set(dev, i);
    this.node(deviceKey(dev), K_DEVICE);
    this.node(selfKey(dev), K_SELF);
    return i;
  }

  private deviceOf(path: string): string {
    return this.prefixes.find((p) => path.length > p.length && path.startsWith(`${p}/`)) ?? "";
  }

  private resolve(p: Party, dev: string, app: string): number {
    if (p.kind === "self") {
      this.dev(dev);
      return this.node(selfKey(dev), K_SELF);
    }
    const n = this.node(p.key, p.kind === "tel" ? K_TEL : p.kind === "mail" ? K_MAIL : K_NAME);
    const raws = this.b.raws[n]!;
    raws.set(p.raw, (raws.get(p.raw) ?? 0) + 1);
    this.b.apps[n]!.add(app);
    return n;
  }

  private fact(kind: number, a: number, b: number, directed: boolean, ts: number | null, art: number, thread: number) {
    if (a !== b) this.b.facts.push({ a, b, kind, directed, ts, art, thread });
  }

  /** A row from `artifacts`: description, `data` (JSON), time (ms), path, `record_key`. */
  addRow(id: number, did: string, data: string, ts: number | null, path: string, recordKey: string) {
    const def = this.defs.get(did);
    if (!def) return;
    let v: Record<string, unknown>;
    try {
      v = JSON.parse(data) as Record<string, unknown>;
    } catch {
      return;
    }
    if (!v || typeof v !== "object" || Array.isArray(v)) return;
    const dev = this.deviceOf(path);
    if (def.category === "contacts") this.contact(v, def, dev, id, recordKey);
    else if (def.category === "calls") this.call(v, def, dev, id, ts);
    else if (def.category === "email") {
      if (!this.email(v, def, dev, id, ts)) this.chat(v, def, did, dev, id, ts, F_MAIL);
    } else this.chat(v, def, did, dev, id, ts, F_MSG);
  }

  private chat(v: Record<string, unknown>, def: Def, did: string, dev: string, id: number, ts: number | null, kind: number) {
    const chat = def.chat;
    if (!chat) return;
    const app = def.app;
    const out = !!chat.direction && chat.direction in v && outgoing(v[chat.direction]);
    const senderText = text(v[chat.sender]);
    const from = out ? me("ausgehend") : senderText === null ? null : party(senderText, app);
    const recipientText = chat.recipient ? text(v[chat.recipient]) : null;
    const name = text(v[chat.thread]) ?? "";
    // Incoming: the device user received it and takes part in the conversation. Without a stated
    // recipient the message goes to the other participants (in a group all members, not the device
    // user alone); without a conversation only the device user is left (like `LogWriter::chat`).
    const incoming = !out && !!chat.direction;
    const to = (recipientText === null ? null : party(recipientText, app)) ?? (incoming && name === "" ? me("eingehend") : null);
    if (!from) return;
    const threadKey = dev ? `${did}|${dev} · ${name}` : `${did}|${name}`;
    let thread = this.threadIx.get(threadKey);
    if (thread === undefined) {
      thread = this.b.threads.length;
      this.b.threads.push(threadKey);
      this.threadIx.set(threadKey, thread);
    }
    const f = this.resolve(from, dev, app);
    const t = to ? this.resolve(to, dev, app) : -1;
    const m = this.members.get(thread) ?? new Set<number>();
    m.add(f);
    if (t >= 0) m.add(t);
    if (incoming) m.add(this.resolve(me("eingehend"), dev, app));
    this.members.set(thread, m);
    this.b.messages += 1;
    this.pending.push({ from: f, to: t, thread, ts, art: id, kind });
  }

  private call(v: Record<string, unknown>, def: Def, dev: string, id: number, ts: number | null) {
    const app = def.app;
    let partner: Party | null = null;
    for (const f of CALL_PARTNER) {
      const s = text(v[f]);
      const p = s === null ? null : party(s, app);
      if (p && p.kind !== "self") {
        partner = p;
        break;
      }
    }
    if (!partner) return;
    const other = this.resolve(partner, dev, app);
    const own = this.resolve(me(""), dev, app);
    const dir = callDirection(v);
    if (dir === 1) this.fact(F_CALL, own, other, true, ts, id, -1);
    else if (dir === 2) this.fact(F_CALL, other, own, true, ts, id, -1);
    else this.fact(F_CALL, own, other, false, ts, id, -1);
  }

  /** `false`: the row does not name sender and recipient; then `views.chat` counts. */
  private email(v: Record<string, unknown>, def: Def, dev: string, id: number, ts: number | null): boolean {
    const app = def.app;
    let from: Party | null = null;
    for (const f of EMAIL_FROM) {
      const s = text(v[f]);
      from = s === null ? null : party(s, app);
      if (from) break;
    }
    if (!from) return false;
    const to: Party[] = [];
    for (const f of EMAIL_TO) {
      const values: string[] = [];
      if (f in v) listValues(v[f], values);
      for (const value of values) {
        const p = party(value, app);
        if (p && p.kind !== "name" && p.key !== from.key && !to.some((x) => x.key === p.key)) to.push(p);
      }
    }
    if (!to.length) return false;
    const a = this.resolve(from, dev, app);
    for (const p of to) this.fact(F_MAIL, a, this.resolve(p, dev, app), true, ts, id, -1);
    this.b.messages += 1;
    return true;
  }

  private contact(v: Record<string, unknown>, def: Def, dev: string, id: number, recordKey: string) {
    const app = def.app;
    const ids: Party[] = [];
    for (const f of CONTACT_IDS) {
      const values: string[] = [];
      if (f in v) listValues(v[f], values);
      for (const value of values) {
        const p = party(value, app);
        if (p && (p.kind === "tel" || p.kind === "mail") && !ids.some((x) => x.key === p.key)) ids.push(p);
      }
    }
    if (!ids.length) return;
    const field = (f: string): string | null => {
      const s = text(v[f]);
      return s === null ? null : clean(s) || null;
    };
    let name: string | null = null;
    for (const f of CONTACT_NAME) {
      name = field(f);
      if (name) break;
    }
    if (!name) name = [field("first_name") ?? field("given_name"), field("last_name")].filter((x): x is string => !!x).join(" ");
    const own = CONTACT_SELF.some((f) => f in v && outgoing(v[f]));
    const d = this.dev(dev);
    let holder: number;
    if (own) holder = this.node(selfKey(dev), K_SELF);
    else {
      holder = this.node(`kontakt:${recordKey}`, K_CONTACT);
      this.b.nodeDev[holder] = d;
    }
    if (name) {
      const raws = this.b.raws[holder]!;
      raws.set(name, (raws.get(name) ?? 0) + 1);
    }
    for (const p of ids) this.fact(own ? F_LOCAL : F_CONTACT, holder, this.resolve(p, dev, app), false, null, id, -1);
  }

  /** A map point from `locations`: device ↔ grid cell. */
  addLocation(id: number, lat: number, lon: number, ts: number | null, path: string) {
    if (!Number.isFinite(lat) || !Number.isFinite(lon)) return;
    const dev = this.deviceOf(path);
    this.dev(dev);
    const device = this.node(deviceKey(dev), K_DEVICE);
    const cell = this.node(`ort:${Math.floor(lat * 500)}_${Math.floor(lon * 500)}`, K_CELL);
    const c = this.b.cells.get(cell) ?? [0, 0, 0];
    c[0] += 1;
    c[1] += Math.floor(lat * 1e6 + 0.5);
    c[2] += Math.floor(lon * 1e6 + 0.5);
    this.b.cells.set(cell, c);
    this.fact(F_PLACE, device, cell, false, ts, id, -1);
  }

  finish(): Base {
    for (const m of this.pending) {
      if (m.to >= 0) this.fact(m.kind, m.from, m.to, true, m.ts, m.art, m.thread);
      else for (const o of this.members.get(m.thread) ?? []) this.fact(m.kind, m.from, o, true, m.ts, m.art, m.thread);
    }
    this.pending = [];
    if (!this.prefixes.length) this.dev("");
    else for (const p of this.prefixes) this.dev(p);
    return this.b;
  }
}

const personId = (key: string) => (key.startsWith("@self") ? `person:nutzer${key.slice(5)}` : `person:${key}`);
const keyOfEntity = (id: string) => (id === "person:nutzer" || id.startsWith("person:nutzer:") ? `@self${id.slice("person:nutzer".length)}` : id.startsWith("person:") ? id.slice(7) : id);

type Ent = Omit<RelEntity, "degree">;
type Edge = { a: number; b: number; kinds: number[]; total: number; forward: number; backward: number; first: number | null; last: number | null; threads: Set<number>; enriched: boolean };

export type Graph = {
  personLevel: boolean;
  ents: Ent[];
  byId: Map<string, number>;
  nodeEnt: number[];
  factEdge: number[];
  edges: Edge[];
  adj: Array<Array<[number, number]>>;
  messages: number;
};

const round5 = (v: number) => Math.floor(v * 1e5 + 0.5) / 1e5;
const EMPTY: RelCuration = { entities: [], merges: [], hidden: [] };

/** Assembly like `Graph::build`; `annotated` = artifacts with a tag or comment. */
export function buildGraph(base: Base, cur: RelCuration | null, personLevel: boolean, from: number | null, to: number | null, annotated: Set<number>): Graph {
  const curation = cur ?? EMPTY;
  const n = base.keys.length;
  const key = (i: number) => base.keys[i]!;
  const ident = (i: number) => base.kinds[i]! <= K_NAME;

  // Persons: union-find over contact entries, device users and their identifiers.
  const detached = new Set<number>();
  const merges: Array<[number, number]> = [];
  const preferred = new Set(curation.entities.map((e) => e.id));
  for (const m of curation.merges) {
    const member = base.index.get(keyOfEntity(m.member));
    if (member === undefined) continue;
    if (m.target === null) detached.add(member);
    else {
      const targetKey = keyOfEntity(m.target);
      const target = base.index.get(targetKey);
      if (target !== undefined) {
        merges.push([member, target]);
        preferred.add(m.target);
        preferred.add(personId(targetKey));
      }
    }
  }
  const contactName = (c: number) => topKey(base.raws[c]!, meaningfulName)?.toLowerCase() ?? null;
  const holders = new Map<string, number[]>();
  for (const f of base.facts) {
    if (f.kind !== F_CONTACT) continue;
    const k = `${f.b},${base.nodeDev[f.a]}`;
    const list = holders.get(k) ?? [];
    list.push(f.a);
    holders.set(k, list);
  }
  const ambiguous = new Set<number>();
  for (const [k, contacts] of holders) {
    const names = new Set(contacts.map(contactName).filter((x): x is string => x !== null));
    if (names.size > 1) ambiguous.add(Number(k.slice(0, k.indexOf(","))));
  }
  const parent = Array.from({ length: n }, (_, i) => i);
  const find = (x: number): number => {
    let root = x;
    while (parent[root] !== root) root = parent[root]!;
    let c = x;
    while (c !== root) {
      const next = parent[c]!;
      parent[c] = root;
      c = next;
    }
    return root;
  };
  const union = (a: number, b: number) => {
    const [x, y] = [find(a), find(b)];
    if (x !== y) parent[Math.max(x, y)] = Math.min(x, y);
  };
  const inUf = new Array<boolean>(n).fill(false);
  const merged = new Array<boolean>(n).fill(false);
  for (const f of base.facts) {
    if (f.kind !== F_CONTACT && f.kind !== F_LOCAL) continue;
    inUf[f.a] = true;
    if (!detached.has(f.b) && (f.kind === F_LOCAL || !ambiguous.has(f.b))) {
      inUf[f.b] = true;
      union(f.a, f.b);
    }
  }
  for (let i = 0; i < n; i++) if (base.kinds[i] === K_SELF) inUf[i] = true;
  for (const [member, target] of merges) {
    for (const x of [member, target]) {
      inUf[x] = true;
      merged[x] = true;
    }
    union(member, target);
  }
  const components = new Map<number, number[]>();
  for (let i = 0; i < n; i++) {
    if (!inUf[i]) continue;
    const root = find(i);
    const list = components.get(root) ?? [];
    list.push(i);
    components.set(root, list);
  }
  const persons: Array<{ id: string; members: number[] }> = [];
  const personOf = new Array<number>(n).fill(-1);
  for (const members of components.values()) {
    if (!members.some((m) => base.kinds[m] === K_SELF || base.kinds[m] === K_CONTACT || merged[m])) continue;
    members.sort((a, b) => cmp(key(a), key(b)));
    const own = members.find((m) => base.kinds[m] === K_SELF);
    const id = own !== undefined ? personId(key(own)) : (members.map((m) => personId(key(m))).find((c) => preferred.has(c)) ?? personId(key(members.find(ident) ?? members[0]!)));
    for (const m of members) personOf[m] = persons.length;
    persons.push({ id, members });
  }

  // Places: adjacent grid cells, strongest first (leader algorithm).
  const cells = [...base.cells].map(([c, v]) => [c, v[0]] as [number, number]).sort((x, y) => y[1] - x[1] || cmp(key(x[0]), key(y[0])));
  const coords = (c: number): [number, number] => {
    const parts = key(c).slice(4).split("_");
    return [Number(parts[0] ?? 0) || 0, Number(parts[1] ?? 0) || 0];
  };
  const leaders = new Map<string, [number, number]>();
  const placeOf = new Map<number, number>();
  const places = new Map<number, [number, number, number]>();
  cells.forEach(([cell], order) => {
    const [y, x] = coords(cell);
    let best: [number, number] | null = null;
    for (let dy = -1; dy <= 1; dy++)
      for (let dx = -1; dx <= 1; dx++) {
        const l = leaders.get(`${y + dy}_${x + dx}`);
        if (l && (!best || l[0] < best[0])) best = l;
      }
    let leader: number;
    if (best) leader = best[1];
    else {
      leaders.set(`${y}_${x}`, [order, cell]);
      leader = cell;
    }
    placeOf.set(cell, leader);
    const sum = places.get(leader) ?? [0, 0, 0];
    const c = base.cells.get(cell)!;
    sum[0] += c[0];
    sum[1] += c[1];
    sum[2] += c[2];
    places.set(leader, sum);
  });

  // Entity per base node on both levels (for excluding and hiding).
  const ids: string[] = [];
  const idIx = new Map<string, number>();
  const intern = (s: string): number => {
    const known = idIx.get(s);
    if (known !== undefined) return known;
    ids.push(s);
    idIx.set(s, ids.length - 1);
    return ids.length - 1;
  };
  const kid = new Array<number>(n).fill(-1);
  const pid = new Array<number>(n).fill(-1);
  for (let i = 0; i < n; i++) {
    const person = personOf[i]!;
    const kind = base.kinds[i]!;
    if (kind === K_SELF || kind === K_CONTACT) {
      if (person >= 0) kid[i] = pid[i] = intern(persons[person]!.id);
    } else if (kind === K_CELL) kid[i] = pid[i] = intern(key(placeOf.get(i) ?? i));
    else if (kind === K_DEVICE) kid[i] = pid[i] = intern(key(i));
    else {
      kid[i] = intern(key(i));
      pid[i] = person >= 0 ? intern(persons[person]!.id) : kid[i]!;
    }
  }
  const personIds = persons.map((p) => intern(p.id));
  const curated = new Map(curation.entities.map((e) => [e.id, e]));
  const excluded = ids.map((id) => curated.get(id)?.focus === "exclude");
  const pair = (a: number, b: number): [number, number] => (cmp(ids[a]!, ids[b]!) <= 0 ? [a, b] : [b, a]);
  const pairKey = (a: number, b: number) => pair(a, b).join(",");
  const hidden = new Set<string>();
  for (const h of curation.hidden) {
    const [a, b] = [idIx.get(h.a), idIx.get(h.b)];
    if (a !== undefined && b !== undefined) hidden.add(pairKey(a, b));
  }
  const level = personLevel ? pid : kid;

  // Edges
  const edges: Edge[] = [];
  const edgeIx = new Map<string, number>();
  const edgeOf = (a: number, b: number): number => {
    const [lo, hi] = pair(a, b);
    const k = `${lo},${hi}`;
    let e = edgeIx.get(k);
    if (e === undefined) {
      e = edges.length;
      edges.push({ a: lo, b: hi, kinds: [0, 0, 0, 0, 0, 0], total: 0, forward: 0, backward: 0, first: null, last: null, threads: new Set(), enriched: false });
      edgeIx.set(k, e);
    }
    return e;
  };
  const factEdge = new Array<number>(base.facts.length).fill(-1);
  const marked = new Set<number>();
  base.facts.forEach((f, i) => {
    if (f.kind <= F_PLACE && (from !== null || to !== null) && (f.ts === null || (from !== null && f.ts < from) || (to !== null && f.ts > to))) return;
    const [ka, kb, pa, pb] = [kid[f.a]!, kid[f.b]!, pid[f.a]!, pid[f.b]!];
    if (ka < 0 || kb < 0 || [ka, kb, pa, pb].some((x) => excluded[x])) return;
    if (hidden.size && (hidden.has(pairKey(ka, kb)) || hidden.has(pairKey(pa, pb)))) return;
    const [a, b] = [level[f.a]!, level[f.b]!];
    if (a === b) return;
    const e = edgeOf(a, b);
    factEdge[i] = e;
    const edge = edges[e]!;
    edge.kinds[edgeKind(f.kind)]! += 1;
    edge.total += 1;
    if (f.directed) {
      if (a === edge.a) edge.forward += 1;
      else edge.backward += 1;
    }
    if (f.ts !== null) {
      edge.first = edge.first === null ? f.ts : Math.min(edge.first, f.ts);
      edge.last = edge.last === null ? f.ts : Math.max(edge.last, f.ts);
    }
    if (f.thread >= 0) edge.threads.add(f.thread);
    if (annotated.has(f.art)) {
      marked.add(a);
      marked.add(b);
    }
  });
  // Device ↔ device user: derived, without evidence.
  for (const dev of base.devices) {
    const [d, s] = [base.index.get(deviceKey(dev)), base.index.get(selfKey(dev))];
    if (d === undefined || s === undefined) continue;
    const [a, b] = [level[d]!, level[s]!];
    if (a < 0 || b < 0 || excluded[a] || excluded[b] || hidden.has(pairKey(a, b))) continue;
    const e = edges[edgeOf(a, b)]!;
    e.kinds[E_OWNS]! += 1;
    e.enriched = true;
  }

  // Entities: persons, devices and all endpoints.
  const entOf = new Array<number>(ids.length).fill(-1);
  const ents: Ent[] = [];
  const ensure = (i: number) => {
    if (entOf[i]! >= 0 || excluded[i]) return;
    entOf[i] = ents.length;
    ents.push({ id: ids[i]!, type: "identifier", subtype: "", label: "", customLabel: null, secondary: null, enriched: false, focus: [], pinned: false, note: "", weight: 0, first: null, last: null, members: [], variants: [], names: [], apps: [], lat: null, lon: null, contacts: 0 });
  };
  const typed = new Set<number>();
  for (const p of personIds) ensure(p);
  for (const dev of base.devices) {
    const d = base.index.get(deviceKey(dev));
    if (d !== undefined) ensure(level[d]!);
  }
  for (const e of edges) {
    ensure(e.a);
    ensure(e.b);
  }
  const labelOf = (node: number) => topKey(base.raws[node]!) ?? "";
  const personNames = (p: { members: number[] }) => {
    const names = new Map<string, number>();
    for (const m of p.members) if (base.kinds[m] === K_SELF || base.kinds[m] === K_CONTACT) for (const [k, c] of base.raws[m]!) names.set(k, (names.get(k) ?? 0) + c);
    return names;
  };
  persons.forEach((p, pi) => {
    const e = entOf[personIds[pi]!]!;
    if (e < 0) return;
    const ent = ents[e]!;
    const names = personNames(p);
    const own = p.members.find((m) => base.kinds[m] === K_SELF);
    ent.type = "person";
    typed.add(e);
    ent.contacts = p.members.filter((m) => base.kinds[m] === K_CONTACT).length;
    ent.subtype = own !== undefined ? "user" : ent.contacts > 0 ? "contact" : "manual";
    ent.label = topKey(names, meaningfulName) ?? "";
    ent.names = [...names]
      .sort((x, y) => y[1] - x[1] || cmp(x[0], y[0]))
      .slice(0, 8)
      .map((x) => x[0]);
    ent.members = p.members.filter(ident).map((m) => ({ id: key(m), label: labelOf(m) }));
    ent.secondary = own !== undefined ? key(own).slice(5).replace(/^:+/, "") : null;
    ent.enriched = true;
    if (own !== undefined) ent.focus.push("user");
  });
  for (let i = 0; i < n; i++) {
    const l = level[i]!;
    if (l < 0 || entOf[l]! < 0) continue;
    const e = entOf[l]!;
    const ent = ents[e]!;
    const kind = base.kinds[i]!;
    if (kind === K_DEVICE) {
      ent.type = "device";
      typed.add(e);
      ent.label = key(i).startsWith("geraet:") ? key(i).slice(7) : "";
      ent.focus.push("device");
    } else if (kind === K_CELL) {
      if (!typed.has(e)) {
        ent.type = "place";
        typed.add(e);
        ent.enriched = true;
        const [count, lat, lon] = places.get(base.index.get(ent.id)!) ?? [1, 0, 0];
        ent.lat = round5(lat / count / 1e6);
        ent.lon = round5(lon / count / 1e6);
      }
    } else if (kind <= K_NAME && (!personLevel || personOf[i]! < 0)) {
      ent.type = "identifier";
      typed.add(e);
      ent.subtype = ["tel", "mail", "name"][kind]!;
      ent.label = labelOf(i);
      ent.variants = [...base.raws[i]!.keys()].sort(cmp).slice(0, 20);
      ent.apps = [...base.apps[i]!].sort(cmp);
      if (personOf[i]! >= 0) ent.secondary = topKey(personNames(persons[personOf[i]!]!), meaningfulName) ?? "";
    }
  }
  for (const ent of ents) {
    const c = curated.get(ent.id);
    if (!c) continue;
    ent.customLabel = c.label;
    ent.note = c.note;
    ent.pinned = c.focus === "pin";
    if (ent.pinned) ent.focus.push("pinned");
  }
  for (const m of marked) if (entOf[m]! >= 0) ents[entOf[m]!]!.focus.push("marked");
  const adj: Array<Array<[number, number]>> = ents.map(() => []);
  edges.forEach((e, i) => {
    e.a = entOf[e.a]!;
    e.b = entOf[e.b]!;
    adj[e.a]!.push([e.b, i]);
    adj[e.b]!.push([e.a, i]);
    for (const x of [e.a, e.b]) {
      const ent = ents[x]!;
      ent.weight += e.total;
      if (e.first !== null) ent.first = ent.first === null ? e.first : Math.min(ent.first, e.first);
      if (e.last !== null) ent.last = ent.last === null ? e.last : Math.max(ent.last, e.last);
    }
  });
  for (const list of adj) list.sort((x, y) => edges[y[1]]!.total - edges[x[1]]!.total || cmp(ents[x[0]]!.id, ents[y[0]]!.id));
  return { personLevel, ents, byId: new Map(ents.map((e, i) => [e.id, i])), nodeEnt: level.map((l) => (l < 0 ? -1 : entOf[l]!)), factEdge, edges, adj, messages: base.messages };
}

function entJson(g: Graph, i: number): RelEntity {
  const e = g.ents[i]!;
  return { id: e.id, type: e.type, subtype: e.subtype, label: e.label, customLabel: e.customLabel, secondary: e.secondary, enriched: e.enriched, focus: e.focus, pinned: e.pinned, note: e.note, weight: e.weight, degree: g.adj[i]!.length, first: e.first, last: e.last, members: e.members, variants: e.variants, names: e.names, apps: e.apps, lat: e.lat, lon: e.lon, contacts: e.contacts };
}

function kindsJson(e: Edge): Partial<Record<RelKind, number>> {
  const kinds: Partial<Record<RelKind, number>> = {};
  for (const k of KIND_ORDER) if (e.kinds[k]! > 0) kinds[KINDS[k]!] = e.kinds[k]!;
  return kinds;
}

function edgeJson(g: Graph, i: number): RelEdge {
  const e = g.edges[i]!;
  return { a: g.ents[e.a]!.id, b: g.ents[e.b]!.id, kinds: kindsJson(e), total: e.total, forward: e.forward, backward: e.backward, first: e.first, last: e.last, threads: e.threads.size, enriched: e.enriched };
}

const rank = (g: Graph, list: number[]) => list.sort((a, b) => g.ents[b]!.weight - g.ents[a]!.weight || cmp(g.ents[a]!.id, g.ents[b]!.id));

function focus(g: Graph): number[] {
  const order = (i: number) => (g.ents[i]!.focus[0] === "device" ? 0 : g.ents[i]!.focus[0] === "user" ? 1 : 2);
  const seeds = g.ents
    .map((_, i) => i)
    .filter((i) => g.ents[i]!.focus.length > 0)
    .sort((a, b) => order(a) - order(b) || g.ents[b]!.weight - g.ents[a]!.weight || cmp(g.ents[a]!.id, g.ents[b]!.id))
    .slice(0, FOCUS_SEEDS);
  const seen = new Set(seeds);
  const out = [...seeds];
  for (const s of seeds) {
    let taken = 0;
    let places = 0;
    for (const [o] of g.adj[s]!) {
      if (taken >= FOCUS_EXPAND || out.length >= FOCUS_NODES) break;
      if (g.ents[o]!.type === "place") {
        if (places >= FOCUS_PLACES) continue;
        places += 1;
      }
      taken += 1;
      if (!seen.has(o)) {
        seen.add(o);
        out.push(o);
      }
    }
  }
  return out;
}

function path(g: Graph, a: number, b: number): number[] | null {
  const prev = new Map<number, number>([[a, a]]);
  const queue: Array<[number, number]> = [[a, 0]];
  for (let at = 0; at < queue.length; at++) {
    const [x, depth] = queue[at]!;
    if (x === b) {
      const out = [b];
      let c = b;
      while (c !== a) {
        c = prev.get(c)!;
        out.push(c);
      }
      return out.reverse();
    }
    if (depth >= PATH_DEPTH) continue;
    for (const [o] of g.adj[x]!) {
      if (prev.has(o)) continue;
      prev.set(o, x);
      queue.push([o, depth + 1]);
    }
  }
  return null;
}

function matches(g: Graph, i: number, q: string): boolean {
  const e = g.ents[i]!;
  const hit = (s: string | null) => s !== null && s.toLowerCase().includes(q);
  return hit(e.id) || hit(e.label) || hit(e.customLabel) || hit(e.secondary) || e.variants.some(hit) || e.names.some(hit) || e.members.some((m) => hit(m.id) || hit(m.label));
}

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));
const whole = (v: unknown): number | null => (typeof v === "number" && Number.isInteger(v) && v >= 0 ? v : null);

/** Excerpt by `r.mode` like `Graph::view`. */
export function view(g: Graph, r: RelRequest): RelGraph {
  const mode = r.mode ?? "focus";
  const requested = r.ids ?? [];
  const ids = requested.map((id) => g.byId.get(id)).filter((x): x is number => x !== undefined);
  const limit = whole(r.limit);
  let more: number | null = null;
  let found: boolean | null = null;
  let nodes: number[];
  if (mode === "top") {
    nodes = rank(
      g,
      g.ents.map((_, i) => i).filter((i) => g.adj[i]!.length > 0)
    ).slice(0, clamp(limit ?? TOP_DEFAULT, 1, TOP_MAX));
  } else if (mode === "neighbors") {
    if (ids.length) {
      const list = g.adj[ids[0]!]!;
      more = list.length;
      const offset = whole(r.offset) ?? 0;
      nodes = [ids[0]!, ...list.slice(offset, offset + clamp(limit ?? 15, 1, NEIGHBOR_MAX)).map((x) => x[0])];
    } else nodes = [];
  } else if (mode === "path") {
    const p = ids.length === 2 && requested.length === 2 ? path(g, ids[0]!, ids[1]!) : null;
    found = p !== null;
    nodes = p ?? [];
  } else if (mode === "common") {
    nodes = [...ids];
    if (ids.length >= 2 && ids.length === requested.length) {
      const score = new Map<number, [number, number]>();
      for (const id of ids)
        for (const [o, e] of g.adj[id]!) {
          const s = score.get(o) ?? [0, 0];
          s[0] += 1;
          s[1] += g.edges[e]!.total;
          score.set(o, s);
        }
      const common = [...score].filter(([o, s]) => s[0] === ids.length && !ids.includes(o)).sort((x, y) => y[1][1] - x[1][1] || cmp(g.ents[x[0]]!.id, g.ents[y[0]]!.id));
      found = common.length > 0;
      nodes.push(...common.slice(0, COMMON_MAX).map((x) => x[0]));
    }
  } else if (mode === "nodes") nodes = ids;
  else if (mode === "search") {
    const q = (r.q ?? "").toLowerCase();
    const all = q
      ? rank(
          g,
          g.ents.map((_, i) => i).filter((i) => matches(g, i, q))
        )
      : [];
    more = all.length;
    nodes = all.slice(0, SEARCH_MAX);
  } else nodes = focus(g);
  nodes = [...new Set(nodes)];
  const edges: number[] = [];
  if (mode !== "search") {
    const set = new Set(nodes);
    for (const id of r.have ?? []) {
      const i = g.byId.get(id);
      if (i !== undefined) set.add(i);
    }
    for (const x of set) for (const [o, e] of g.adj[x]!) if (g.edges[e]!.a === x && set.has(o)) edges.push(e);
    edges.sort((x, y) => {
      const [p, q] = [g.edges[x]!, g.edges[y]!];
      return q.total - p.total || cmp(g.ents[p.a]!.id, g.ents[q.a]!.id) || cmp(g.ents[p.b]!.id, g.ents[q.b]!.id);
    });
  }
  return { level: g.personLevel ? "person" : "identifier", nodes: nodes.map((i) => entJson(g, i)), edges: edges.map((i) => edgeJson(g, i)), entities: g.ents.length, connections: g.edges.length, messages: g.messages, more, found };
}

export type EvidencePage = {
  total: number;
  rows: Array<{ id: number; ts: number | null; kind: RelKind; dir: 0 | 1 | 2; thread: string | null }>;
  kinds: Partial<Record<RelKind, number>>;
  threads: Array<{ thread: string; count: number }>;
};

/** Evidence of a connection like `Graph::evidence` (without the records themselves). */
export function evidence(g: Graph, base: Base, a: string, b: string, kind: string | null, offset: number, limit: number): EvidencePage {
  const [ea, eb] = [g.byId.get(a), g.byId.get(b)];
  const edge = ea === undefined || eb === undefined ? undefined : g.adj[ea]!.find((x) => x[0] === eb)?.[1];
  if (ea === undefined || edge === undefined) return { total: 0, rows: [], kinds: {}, threads: [] };
  let rows: Fact[] = [];
  const threads = new Map<number, number>();
  base.facts.forEach((f, i) => {
    if (g.factEdge[i] !== edge) return;
    if (kind === null || KINDS[edgeKind(f.kind)] === kind) {
      rows.push(f);
      if (f.thread >= 0) threads.set(f.thread, (threads.get(f.thread) ?? 0) + 1);
    }
  });
  // Newest first, without time last; the same record only once.
  const t = (f: Fact) => f.ts ?? -Infinity;
  rows.sort((x, y) => (t(y) === t(x) ? 0 : t(y) > t(x) ? 1 : -1) || y.art - x.art);
  rows = rows.filter((f, i) => i === 0 || rows[i - 1]!.art !== f.art);
  const page = rows.slice(offset, offset + clamp(limit, 1, EVIDENCE_MAX)).map((f) => ({
    id: f.art,
    ts: f.ts,
    kind: KINDS[edgeKind(f.kind)]!,
    dir: (!f.directed ? 0 : g.nodeEnt[f.a] === ea ? 1 : 2) as 0 | 1 | 2,
    thread: f.thread >= 0 ? base.threads[f.thread]! : null
  }));
  const list = [...threads]
    .map(([i, count]) => ({ thread: base.threads[i]!, count }))
    .sort((x, y) => y.count - x.count || cmp(x.thread, y.thread))
    .slice(0, 20);
  return { total: rows.length, rows: page, kinds: kindsJson(g.edges[edge]!), threads: list };
}
