// Highlighting of search terms (full-text search) in table and viewer. Same meaning as the search:
// each word on its own, folded like the full-text index (case, diacritics, optionally German
// spellings; src/fold.ts). Purely a usability aid.
//
// Security: never innerHTML. Text is split into pieces; foreign-rendered documents (DOCX, text)
// are highlighted via their text nodes, new nodes only via createElement/textContent.

import { memo, useCallback, useEffect, useMemo, useState, type ReactNode, type RefObject } from "react";
import { useSearch } from "../state";
import { t } from "../i18n";
import { foldedMatches, germanFolding } from "../fold";

/** Shorter words are not highlighted. */
export const MIN_TERM = 2;
/** Upper limit per text, so a frequent word in a long text does not freeze rendering. */
const MAX_MATCHES = 500;
export const HIT_CLASS = "search-hit";
const ACTIVE = "data-search-hit-active";

/** Words of the search (like `fts_query`: spaces separate, quotes and `*` are dropped). */
export function searchTerms(q: string | null | undefined): string[] {
  return [
    ...new Set(
      (q ?? "")
        .split(/\s+/)
        .map((w) => w.replace(/^["']+|["'*]+$/g, ""))
        .filter((w) => w.length >= MIN_TERM && /[\p{L}\p{N}]/u.test(w))
    )
  ];
}

/** Match positions [from, to) in the text. Compared like the full-text index: case and
 *  diacritics do not count ("fahre" marks "Fähre"), and in a case whose index folds German
 *  spellings ß/ss and ä/ae, ö/oe, ü/ue do not either (src/fold.ts). */
export function findMatches(text: string, terms: string[]): Array<[number, number]> {
  return foldedMatches(text, terms, germanFolding(), MAX_MATCHES);
}

/** Text with highlighted matches. */
export function highlight(text: string, terms: string[], className = HIT_CLASS): ReactNode {
  const matches = findMatches(text, terms);
  if (!matches.length) return text;
  const parts: ReactNode[] = [];
  let cursor = 0;
  matches.forEach(([a, b], i) => {
    if (a > cursor) parts.push(text.slice(cursor, a));
    parts.push(
      <mark key={i} className={className} data-search-hit="">
        {text.slice(a, b)}
      </mark>
    );
    cursor = b;
  });
  if (cursor < text.length) parts.push(text.slice(cursor));
  return <>{parts}</>;
}

/** Search words of the current search. */
export function useSearchTerms(): string[] {
  // Only the search text: every table cell calls this and should not depend on the whole app state.
  const search = useSearch();
  return useMemo(() => searchTerms(search), [search]);
}

/** Highlights the hits in an HTML document (text as `srcdoc`) without running scripts. */
export function highlightHtml(html: string, terms: string[]): string {
  if (!terms.length) return html;
  const doc = new DOMParser().parseFromString(html, "text/html");
  if (!highlightDom(doc.body, terms)) return html;
  doc.querySelectorAll<HTMLElement>(`mark.${HIT_CLASS}`).forEach((m) => m.setAttribute("style", "background:#ffe066;color:#1f1a00"));
  return `<!doctype html>${doc.documentElement.outerHTML}`;
}

/** Text with the hits of the current search. `memo`: when scrolling the table, the cells of
 *  rows that remain visible stay unchanged (props are plain values). */
export const Hl = memo(function Hl({ text, cell }: { text: string | null | undefined; cell?: boolean }) {
  const terms = useSearchTerms();
  if (text === null || text === undefined) return null;
  return <>{terms.length ? highlight(text, terms, cell ? `${HIT_CLASS} cell-highlight` : HIT_CLASS) : text}</>;
});

/** Highlights hits in the text nodes of a foreign-rendered document; returns the count. */
export function highlightDom(root: Node, terms: string[]): number {
  if (!terms.length) return 0;
  const doc = root.ownerDocument ?? document;
  const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: (n) => {
      const p = n.parentElement;
      if (!p || p.closest(`mark.${HIT_CLASS}`) || ["SCRIPT", "STYLE", "TEXTAREA"].includes(p.tagName)) return NodeFilter.FILTER_REJECT;
      return n.nodeValue && n.nodeValue.trim() ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT;
    }
  });
  const nodes: Text[] = [];
  for (let n = walker.nextNode(); n; n = walker.nextNode()) nodes.push(n as Text);
  let count = 0;
  for (const node of nodes) {
    const text = node.nodeValue ?? "";
    const matches = findMatches(text, terms);
    if (!matches.length) continue;
    const frag = doc.createDocumentFragment();
    let cursor = 0;
    for (const [a, b] of matches) {
      if (a > cursor) frag.appendChild(doc.createTextNode(text.slice(cursor, a)));
      const mark = doc.createElement("mark");
      mark.className = HIT_CLASS;
      mark.setAttribute("data-search-hit", "");
      mark.textContent = text.slice(a, b);
      frag.appendChild(mark);
      cursor = b;
      count += 1;
    }
    if (cursor < text.length) frag.appendChild(doc.createTextNode(text.slice(cursor)));
    node.parentNode?.replaceChild(frag, node);
  }
  return count;
}

/** Count hits in the `root` area and jump to them (Enter / Shift+Enter). */
export function useHitNavigation(root: RefObject<HTMLElement | null>, deps: unknown[]) {
  const [count, setCount] = useState(0);
  const [index, setIndex] = useState(0);
  const marks = useCallback(() => [...(root.current?.querySelectorAll<HTMLElement>("mark[data-search-hit]") ?? [])], [root]);
  useEffect(() => {
    // Count after rendering (documents loaded later also report via deps).
    const id = window.setTimeout(() => {
      const m = marks();
      setCount(m.length);
      setIndex(0);
      if (m.length) go(m, 0);
    }, 50);
    return () => window.clearTimeout(id);
  }, deps);
  const go = (m: HTMLElement[], i: number) => {
    m.forEach((x) => x.removeAttribute(ACTIVE));
    const el = m[i];
    if (!el) return;
    el.setAttribute(ACTIVE, "");
    for (let d = el.closest("details"); d; d = d.parentElement?.closest("details") ?? null) d.open = true;
    el.scrollIntoView({ block: "center", behavior: "smooth" });
  };
  const step = (dir: 1 | -1) => {
    const m = marks();
    if (!m.length) return;
    const i = (index + dir + m.length) % m.length;
    setIndex(i);
    setCount(m.length);
    go(m, i);
  };
  return { count, index, step };
}

export function HitNavigator({ nav }: { nav: { count: number; index: number; step: (d: 1 | -1) => void } }) {
  const search = useSearch();
  if (!nav.count) return null;
  return (
    <span className="search-hit-nav" role="group" aria-label={t("Hits for “{term}”", { term: search })} title={t("Hits for “{term}”", { term: search })}>
      <button type="button" className="search-hit-nav__button" aria-label={t("Previous hit")} title={t("Previous hit")} onClick={() => nav.step(-1)}>
        ‹
      </button>
      <span className="search-hit-nav__count">{t("Hit {current}/{total}", { current: nav.index + 1, total: nav.count })}</span>
      <button type="button" className="search-hit-nav__button" aria-label={t("Next hit")} title={t("Next hit")} onClick={() => nav.step(1)}>
        ›
      </button>
    </span>
  );
}
