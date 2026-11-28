// Case-scoped addresses: a page opened under `/c/<handle>/` talks to the case with that handle
// (several cases can be open in one server at the same time). Every request and every address the
// page hands to the browser (media, downloads, map tiles) goes through `url()`; the server answers
// everything it offers under the prefix too, so nothing has to know which routes belong to a case.
// Without a prefix (desktop program, `flowN6 view`) addresses stay as they are.

/** `/c/<handle>` of this page, or "" when the page is not case-scoped. */
export function prefixOf(pathname: string): string {
  return /^\/c\/[0-9a-zA-Z_-]+(?=\/|$)/.exec(pathname)?.[0] ?? "";
}

export const BASE = typeof location === "undefined" ? "" : prefixOf(location.pathname);

/** A server address (`/api/…`, `/media/…`) for this page's case. Other addresses pass unchanged. */
export function url(path: string): string {
  return BASE && path.startsWith("/") && !path.startsWith("//") && !path.startsWith(`${BASE}/`) ? BASE + path : path;
}
