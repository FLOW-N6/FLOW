// Folding of text and search words like the full-text index, for the highlighting of hits (no
// JSX and no imports: also checked by scripts/adapter-check.ts). The sql.js export folds with
// `exportForms` in src/adapter/sql.ts.
//
// Every full-text index lower-cases and removes diacritics (`unicode61`, `remove_diacritics=1`):
// "fahre" finds "Fähre". An index built with folding of German spellings (tokenizer
// `flown6_fold`, crates/flown6-case/src/fold.rs; `ftsFold` in /api/meta) also writes ß as ss
// and knows each word with an umlaut in two forms: "Grüße" = "grusse" and "gruesse". A search
// word matches when one of its forms equals one of the text's forms; the highlighting compares
// the same forms.

let german = false;

/** Highlighting folds German spellings like the case's full-text index (from `ftsFold`). */
export function setGermanFolding(on: boolean): void {
  german = on;
}

export function germanFolding(): boolean {
  return german;
}

const UMLAUT: Record<string, string> = { ä: "ae", ö: "oe", ü: "ue" };
const DIAERESIS = "̈";
const charCache = new Map<string, string>();
const ASCII = /^[\x00-\x7f]*$/;

/** One character lower-cased without diacritics; `sharpS`: ß → ss. */
function foldChar(ch: string, sharpS: boolean): string {
  const code = ch.charCodeAt(0);
  if (code < 0x80) return code >= 65 && code <= 90 ? String.fromCharCode(code + 32) : ch;
  const key = sharpS ? `s${ch}` : `p${ch}`;
  let r = charCache.get(key);
  if (r === undefined) {
    r = ch.toLowerCase().normalize("NFD").replace(/\p{M}/gu, "");
    if (sharpS) r = r.replace(/ß/g, "ss");
    if (charCache.size < 4096) charCache.set(key, r);
  }
  return r;
}

/** Text folded, with where each folded character came from: `text.slice(from[i], to[i])`. */
export type Folded = { s: string; from: number[]; to: number[] };

/** Folds `text`: lower case, diacritics removed; with `germanForms` ß → ss, and with `expand`
 *  the umlauts written out (ä → ae, also as u + combining diaeresis). */
export function foldText(text: string, germanForms: boolean, expand: boolean): Folded {
  const parts: string[] = [];
  const from: number[] = [];
  const to: number[] = [];
  let i = 0;
  while (i < text.length) {
    const cp = text.codePointAt(i) ?? 0;
    const ch = String.fromCodePoint(cp);
    let end = i + ch.length;
    let out: string;
    const lower = ch.toLowerCase();
    if (germanForms && expand && UMLAUT[lower]) out = UMLAUT[lower];
    else if (germanForms && expand && (lower === "a" || lower === "o" || lower === "u") && text[end] === DIAERESIS) {
      out = `${lower}e`;
      end += 1;
    } else out = foldChar(ch, germanForms);
    for (const c of out) {
      parts.push(c);
      from.push(i);
      to.push(end);
    }
    i = end;
  }
  return { s: parts.join(""), from, to };
}

/** Forms of a search word to look for in the folded forms of a text. */
export function wordForms(word: string, germanForms: boolean): string[] {
  const forms = germanForms ? [foldText(word, true, false).s, foldText(word, true, true).s] : [foldText(word, false, false).s];
  return [...new Set(forms.filter((f) => f.length > 0))];
}

/** Match positions [from, to) in `text` of any of the words, as the full-text index compares
 *  them (case, diacritics and, with `germanForms`, German spellings folded); sorted, overlapping
 *  matches merged, at most `max`. */
export function foldedMatches(text: string, words: string[], germanForms: boolean, max: number): Array<[number, number]> {
  if (!text || !words.length) return [];
  const forms = [...new Set(words.flatMap((w) => wordForms(w, germanForms)))];
  if (!forms.length) return [];
  const found: Array<[number, number]> = [];
  if (ASCII.test(text)) {
    // Most cells: folding is lower-casing, positions stay.
    const lower = text.toLowerCase();
    for (const f of forms)
      for (let at = lower.indexOf(f); at >= 0 && found.length < max * 4; at = lower.indexOf(f, at + 1)) found.push([at, at + f.length]);
  } else {
    const texts = germanForms ? [foldText(text, true, false), foldText(text, true, true)] : [foldText(text, false, false)];
    for (const t of texts)
      for (const f of forms)
        for (let at = t.s.indexOf(f); at >= 0 && found.length < max * 4; at = t.s.indexOf(f, at + 1)) found.push([t.from[at], t.to[at + f.length - 1]]);
  }
  found.sort((a, b) => a[0] - b[0] || b[1] - a[1]);
  const out: Array<[number, number]> = [];
  for (const [a, b] of found) {
    const last = out[out.length - 1];
    if (last && a < last[1]) last[1] = Math.max(last[1], b);
    else {
      if (out.length >= max) break;
      out.push([a, b]);
    }
  }
  return out;
}
