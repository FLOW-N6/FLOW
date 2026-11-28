// Texts the server delivers (API errors, log lines and notes of jobs, warnings) in the display
// language. They are translated through the same dictionaries as `t()`: first the whole text as a key,
// otherwise the entries with placeholders as patterns ("Image not found: {path}"). Unknown texts stay
// as delivered. Older servers and stored logs (errors.jsonl, run reports) still contain the former
// German texts; they are recognised through the German column of the dictionaries.
//
// Placeholders in patterns:
//   {e}, {e2}, {msg}, {why}, {reason}   embedded message, translated itself
//   {n}, {n2}, {total}, {i}, {k}        number
//   all others                          any text (path, name), taken over unchanged
//
// `npm run i18n` checks that every message of `crates/flown6-view/src` arrives here.

import { getLang, lookup, type Lang } from "./index";
import { DICT } from "./dict";

/** `key`: the English dictionary key the text belongs to. */
type Pattern = { re: RegExp; names: string[]; key: string; weight: number };
type Source = "en" | "de";

const NESTED = /^(e\d?|msg|why|reason)$/;
const NUMBER = /^(n\d?|total|i|k)$/;
const HOLE = /\{(\w+)\}/g;

const bucketsBy = new Map<Source, Map<string, Pattern[]>>();
/** Former German server texts → English key (exact matches). */
let legacy: Map<string, string> | null = null;

const escape = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

function legacyExact(msg: string): string | undefined {
  if (!legacy) {
    legacy = new Map();
    for (const [key, e] of Object.entries(DICT)) if (!legacy.has(e.de)) legacy.set(e.de, key);
  }
  return legacy.get(msg);
}

/** Patterns from all dictionary entries with placeholders (English keys, or their German column for
 *  legacy texts), grouped by first character. */
function patterns(source: Source): Map<string, Pattern[]> {
  const done = bucketsBy.get(source);
  if (done) return done;
  const map = new Map<string, Pattern[]>();
  for (const [key, entry] of Object.entries(DICT)) {
    const text = source === "en" ? key : entry.de;
    if (!text.includes("{")) continue;
    const names: string[] = [];
    let src = "";
    let last = 0;
    let literal = 0;
    for (const m of text.matchAll(HOLE)) {
      const lit = text.slice(last, m.index);
      literal += lit.length;
      src += escape(lit);
      // The same placeholder twice: the second place must carry the same text.
      const seen = names.indexOf(m[1]!);
      if (seen >= 0) src += `\\${seen + 1}`;
      else {
        names.push(m[1]!);
        src += NUMBER.test(m[1]!) ? "(-?\\d[\\d.,'’]*)" : "([\\s\\S]*?)";
      }
      last = m.index! + m[0].length;
    }
    if (!names.length) continue;
    const tail = text.slice(last);
    literal += tail.length;
    // Without fixed text (e.g. "{a}: {b}") the pattern would match everything.
    if (literal < 3) continue;
    const p: Pattern = { re: new RegExp(`^${src}${escape(tail)}$`), names, key, weight: literal };
    const first = text.startsWith("{") ? "" : text[0]!;
    const list = map.get(first);
    if (list) list.push(p);
    else map.set(first, [p]);
  }
  // The pattern with the most fixed text first: the most precise one wins.
  // On a tie, the pattern that also translates embedded messages.
  const nested = (p: Pattern) => (p.names.some((n) => NESTED.test(n)) ? 1 : 0);
  for (const list of map.values()) list.sort((a, b) => b.weight - a.weight || nested(b) - nested(a));
  bucketsBy.set(source, map);
  return map;
}

const cache = new Map<string, string>();
let cacheLang: Lang | null = null;
const CACHE_MAX = 20_000;
const MAX_LEN = 4000;

/** Text of a key in the display language (English: the key). */
const display = (key: string) => lookup(key) ?? key;

function translate(msg: string, depth: number): string {
  if (DICT[msg]) return display(msg);
  const old = legacyExact(msg);
  if (old) return display(old);
  if (depth > 4 || msg.length > MAX_LEN || msg.length < 4) return msg;
  // Surrounding whitespace (indented log lines) stays.
  const trimmed = msg.trim();
  if (trimmed !== msg) {
    const inner = translate(trimmed, depth);
    return inner === trimmed ? msg : msg.replace(trimmed, () => inner);
  }
  for (const source of ["en", "de"] as const) {
    const map = patterns(source);
    for (const list of [map.get(msg[0]!), map.get("")]) {
      if (!list) continue;
      for (const p of list) {
        const m = p.re.exec(msg);
        if (!m) continue;
        return display(p.key).replace(HOLE, (hole, name: string) => {
          const i = p.names.indexOf(name);
          if (i < 0) return hole;
          const value = m[i + 1]!;
          return NESTED.test(name) ? translate(value, depth + 1) : value;
        });
      }
    }
  }
  return msg;
}

/** Translates a text delivered by the server; unknown texts stay unchanged. */
export function ts(msg: string): string;
export function ts(msg: string | undefined): string | undefined;
export function ts(msg: string | null | undefined): string | null | undefined;
export function ts(msg: string | null | undefined): string | null | undefined {
  if (!msg) return msg;
  const lang = getLang();
  if (cacheLang !== lang) {
    cache.clear();
    cacheLang = lang;
  }
  const hit = cache.get(msg);
  if (hit !== undefined) return hit;
  const out = translate(msg, 0);
  if (cache.size >= CACHE_MAX) cache.clear();
  cache.set(msg, out);
  return out;
}

/** Multi-line server texts (logs): each line on its own. */
export function tsLines(lines: readonly string[]): string[] {
  return lines.map((l) => ts(l));
}
