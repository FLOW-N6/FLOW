// Explore state in the address (decision R9, ADR 0079 addendum 2026-11-27): view, selection in the
// data tree (category or description), search text and the open record live in the hash,
// `#v=<view>&c=<group>/<category>/<description>/<app>&q=<search>&r=<record_key>`, so Back and
// Forward move through them and an address can be shared. Column filters and the other filters are
// not part of it (they are many and change often). The hash never reaches the server; the access
// token (ADR 0086, `?t=`) is never written into an address built here. In server mode such an
// address opens the same view for everyone who may open the case, with their own permissions.
//
// Back never leaves the case: the first entry of the page is a guard ("base"); reaching it adds
// the current state again on top.

import type { Nav } from "./model";

/** "All" in the data tree; same as `ALL_NAV` in `model.ts` (not imported: this module is also
 *  checked outside the browser, `scripts/ui-check.ts`). */
const ALL_NAV: Nav = { group: "all", category: null, description: null };

/** Views a hash may name; same list as `View` in `state.tsx`. */
export const URL_VIEWS = ["data", "timeline", "files", "relations", "lists", "reports", "verify", "agent"] as const;
export type UrlView = (typeof URL_VIEWS)[number];

export type UrlState = { view: UrlView; nav: Nav; q: string; r: string | null };

const enc = (s: string) => encodeURIComponent(s);
function dec(s: string): string | null {
  try {
    return decodeURIComponent(s);
  } catch {
    return null;
  }
}

/** `c=` of a tree selection: its parts URL-encoded, joined with `/` (a part's own `/` is
 *  `%2F`); trailing empty parts left out. "All" (the default) has none. */
export function navParam(nav: Nav): string | null {
  const parts = [nav.group, nav.category ?? "", nav.description ?? "", nav.app ?? ""];
  while (parts.length && !parts[parts.length - 1]) parts.pop();
  if (parts.length === 1 && parts[0] === ALL_NAV.group) return null;
  return parts.length ? parts.map(enc).join("/") : null;
}

/** Tree selection of a `c=` value; null if it does not decode. */
export function parseNav(value: string): Nav | null {
  const parts = value.split("/").map(dec);
  if (!parts.length || parts.some((p) => p === null) || !parts[0]) return null;
  const [group, category, description, app] = parts as string[];
  return { group: group!, category: category || null, description: description || null, ...(app ? { app } : {}) };
}

/** The state a hash names; parts it does not name keep their defaults (data view, "All", no
 *  search, no record). Unknown views and undecodable values are ignored. */
export function parseHash(hash: string): UrlState {
  const out: UrlState = { view: "data", nav: ALL_NAV, q: "", r: null };
  for (const pair of hash.replace(/^#/, "").split("&")) {
    const i = pair.indexOf("=");
    if (i <= 0) continue;
    const key = pair.slice(0, i);
    const raw = pair.slice(i + 1);
    if (key === "c") {
      out.nav = parseNav(raw) ?? ALL_NAV;
      continue;
    }
    const value = dec(raw);
    if (value === null) continue;
    if (key === "v" && (URL_VIEWS as readonly string[]).includes(value)) out.view = value as UrlView;
    else if (key === "q") out.q = value;
    else if (key === "r" && value) out.r = value;
  }
  return out;
}

/** Hash of a state; defaults are left out (the data view with nothing chosen is `""`). */
export function buildHash(s: UrlState): string {
  const parts: string[] = [];
  if (s.view !== "data") parts.push(`v=${enc(s.view)}`);
  const c = navParam(s.nav);
  if (c) parts.push(`c=${c}`);
  if (s.q) parts.push(`q=${enc(s.q)}`);
  if (s.r) parts.push(`r=${enc(s.r)}`);
  return parts.length ? `#${parts.join("&")}` : "";
}

/** Path and query of this page without the access token (`t`, ADR 0086). */
export function pageAddress(pathname: string, search: string): string {
  const params = new URLSearchParams(search);
  params.delete("t");
  const q = params.toString();
  return `${pathname}${q ? `?${q}` : ""}`;
}

/** Whether going from hash `from` to `to` is a step of its own in the history (view, tree
 *  selection or search changed) or only an update of the current entry (the open record). */
export function isNewStep(from: UrlState, to: UrlState): boolean {
  return from.view !== to.view || navParam(from.nav) !== navParam(to.nav) || from.q !== to.q;
}

// ---------------------------------------------------------------- open record

/** Record key a view has open (null: none). Starts with the record the address names. */
let record: string | null = typeof window === "undefined" ? null : parseHash(window.location.hash).r;
const listeners = new Set<(r: string | null) => void>();

/** A view opened (or closed: null) a record: its key goes into the address. */
export function setUrlRecord(key: string | null) {
  if (key === record) return;
  record = key;
  for (const l of listeners) l(key);
}

export function getUrlRecord(): string | null {
  return record;
}

/** Calls `listener` whenever a view opens another record; returns the unsubscribe function. */
export function subscribeUrlRecord(listener: (r: string | null) => void): () => void {
  listeners.add(listener);
  return () => void listeners.delete(listener);
}
