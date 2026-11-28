// Opening the AI settings from anywhere in FLOW Explore (G14: "By meaning" without an embedding
// service links to them). One flag for the page; the shell renders the dialog.
import { useEffect, useState } from "react";
import { aiApi } from "./api";

let open = false;
const listeners = new Set<() => void>();

const closed = new Set<() => void>();

export function openAiSettings(on = true) {
  const was = open;
  open = on;
  for (const l of listeners) l();
  if (was && !on) for (const c of closed) c();
}

/** Called each time the dialog closes (a service may have been set up meanwhile). */
export function onAiSettingsClosed(c: () => void) {
  closed.add(c);
}

export function useAiSettingsOpen(): boolean {
  const [, force] = useState(0);
  useEffect(() => {
    const l = () => force((n) => n + 1);
    listeners.add(l);
    return () => {
      listeners.delete(l);
    };
  }, []);
  return open;
}

/** Whether this server offers the AI settings: FLOW and a case opened from it do, a case opened
 *  on its own (`flowN6 view`) does not; there the hint names FLOW instead of linking. Asked once. */
let reachable: Promise<boolean> | null = null;
export function aiSettingsReachable(): Promise<boolean> {
  reachable ??= aiApi
    .config()
    .then(() => true)
    .catch(() => false);
  return reachable;
}

/** `ask`: only then the server is asked (not on every page load). */
export function useAiSettingsReachable(ask: boolean): boolean | null {
  const [ok, setOk] = useState<boolean | null>(null);
  useEffect(() => {
    if (!ask) return;
    let alive = true;
    void aiSettingsReachable().then((v) => alive && setOk(v));
    return () => {
      alive = false;
    };
  }, [ask]);
  return ok;
}
