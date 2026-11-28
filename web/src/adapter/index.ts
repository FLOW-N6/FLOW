import type { DataAdapter } from "./types";
import { t } from "../i18n";

export * from "./types";

let current: DataAdapter | null = null;

/** Set once at startup (HTTP or sql.js). */
export function setAdapter(a: DataAdapter) {
  current = a;
}

/** The active adapter; views only call this interface. */
export const api: DataAdapter = new Proxy({} as DataAdapter, {
  get(_, key) {
    if (!current) throw new Error(t("Data adapter not initialised"));
    const v = (current as unknown as Record<string | symbol, unknown>)[key];
    return typeof v === "function" ? (v as (...a: unknown[]) => unknown).bind(current) : v;
  }
});
