// Links to a record (ADR 0079): the address carries the stable `record_key`, not the row
// number, so a link still points to the same record after the case was processed again.
// Form: `<address of the case>#r=<record_key>`; the address of the page may name view,
// selection and search as well (`urlState.ts`).

import { buildHash, getUrlRecord, pageAddress, parseHash, setUrlRecord } from "./urlState";

/** Address that opens this record in the case of this page. */
export function recordLink(recordKey: string): string {
  const { origin, pathname, search } = window.location;
  // Never with the access token (ADR 0086).
  return `${origin}${pageAddress(pathname, search)}#r=${encodeURIComponent(recordKey)}`;
}

/** Record key in the address of this page, or null. */
export function linkedRecordKey(): string | null {
  const m = /(?:^#|&)r=([^&]+)/.exec(window.location.hash);
  if (!m) return null;
  try {
    return decodeURIComponent(m[1]!);
  } catch {
    return null;
  }
}

/** Event that asks `LinkedRecord` to show a record in its panel (detail: the record key). */
export const OPEN_RECORD_EVENT = "flown6:open-record";

/** Takes the record out of the address (the panel was closed); view, selection and search stay
 *  (decision R9, `urlState.ts`). Only if the address still names `key`: meanwhile a view may have
 *  put its own record there. */
export function clearLinkedRecord(key: string) {
  if (getUrlRecord() === key) setUrlRecord(null);
  if (linkedRecordKey() !== key) return;
  try {
    history.replaceState(history.state, "", pageAddress(window.location.pathname, window.location.search) + buildHash({ ...parseHash(window.location.hash), r: null }));
  } catch {
    // the address keeps the record
  }
}

/** Click on a link `#r=<key>`: the address alone would name no view, selection or search and reset
 *  them. A click with Ctrl, Shift or the middle button keeps the link (new tab). */
export function openRecordLink(e: MouseEvent, key: string) {
  if (e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
  e.preventDefault();
  openLinkedRecord(key);
}

/** Opens a record over the current view (panel of `LinkedRecord`), keeping view, selection and
 *  search in the address: a new history entry, so Back closes it again. */
export function openLinkedRecord(key: string) {
  try {
    history.pushState({ flown6: "step" }, "", pageAddress(window.location.pathname, window.location.search) + buildHash({ ...parseHash(window.location.hash), r: key }));
  } catch {
    // shown without an entry of its own
  }
  setUrlRecord(key);
  window.dispatchEvent(new CustomEvent(OPEN_RECORD_EVENT, { detail: key }));
}
