// Filter panel and record viewer on narrow windows (decision uiglobal F9): below
// `AUTO_COLLAPSE_BELOW` px the table would keep only a sliver once a record opens (at 1280 px the
// column "Content" is no longer visible), so opening a record closes the filter panel. "Filter" in
// the header opens it again with one click; after that it stays open for the rest of the browser
// session (sessionStorage), as it does when it is pinned.

/** Window width (CSS px) below which opening a record closes the filter panel. */
export const AUTO_COLLAPSE_BELOW = 1400;

const PIN_KEY = "flown6.filterPinned";
const KEEP_KEY = "flown6.filterKeepOpen";

/** Pinned filter panel: it stays when switching views (timeline, reports …) and when a record
 *  opens on a narrow window. */
export function filterPinned(): boolean {
  try {
    return localStorage.getItem(PIN_KEY) === "1";
  } catch {
    return false;
  }
}

export function setFilterPinned(on: boolean) {
  try {
    localStorage.setItem(PIN_KEY, on ? "1" : "0");
  } catch {
    // without storage it applies to this page only
  }
}

/** The user reopened the panel after it closed by itself: it stays open in this session. */
export function filterKeptOpen(): boolean {
  try {
    return sessionStorage.getItem(KEEP_KEY) === "1";
  } catch {
    return false;
  }
}

export function keepFilterOpen() {
  try {
    sessionStorage.setItem(KEEP_KEY, "1");
  } catch {
    // without storage: until the page is reloaded (the caller remembers it too)
  }
}

/** Whether opening a record closes the filter panel. */
export function autoCollapses(s: { width: number; open: boolean; pinned: boolean; keptOpen: boolean }): boolean {
  return s.open && !s.pinned && !s.keptOpen && s.width < AUTO_COLLAPSE_BELOW;
}
