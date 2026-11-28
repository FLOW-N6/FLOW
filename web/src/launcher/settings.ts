// Language and design apply to all three programs. Each has its own `localStorage` (own
// webview folder, ADR 0009), so the values are additionally stored in a file at the local server.

import { ts } from "../i18n/server";
import { url as caseUrl } from "../base";

let enabled = false;

/** Only with a local server; the HTML export (`file://`) stays with `localStorage`. */
export function enableSharedSettings() {
  enabled = true;
}

export function saveSetting(patch: SharedSettings) {
  if (!enabled) return;
  void fetch(caseUrl("/api/launcher/settings"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch)
  }).catch(() => {
    // without server or file the setting applies only to this program
  });
}

/** `zone`: display time zone (IANA name, default UTC; ADR 0062 addendum). */
export type SharedSettings = { lang?: string; theme?: string; design?: string; density?: string; view?: string; style?: string; seeds?: string; zone?: string };

/** Whether a local server stores the settings (not in the HTML export). */
export function sharedSettingsEnabled() {
  return enabled;
}

/**
 * „Override default settings“ (ADR 0062): the values become the defaults in
 * `flown6-defaults.json` next to the program. Returns the path of the file.
 */
export async function saveAsDefaults(values: SharedSettings): Promise<string> {
  const r = await fetch(caseUrl("/api/launcher/settings/defaults"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(values)
  });
  const body = (await r.json().catch(() => ({}))) as { path?: string; error?: string };
  if (!r.ok) throw new Error(body.error ? ts(body.error) : `HTTP ${r.status}`);
  return body.path ?? "";
}
