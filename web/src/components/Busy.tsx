// One loading indicator for the whole UI (viewer, launcher, media viewers).
//
// - `useDelayed`: show only after a short delay, so fast answers do not flash a spinner.
// - `Spinner`: the bare ring, decorative (aria-hidden); for buttons and inline next to text.
// - `Busy`: spinner + label with role="status"; variants:
//     page    – full window, e.g. while a case opens (covers everything below it)
//     overlay – over a container with `position: relative` (table, panel); does not block clicks
//     block   – centered box in the flow (viewer pane, empty area)
//     inline  – small, inside a line of text (tree nodes, toolbar summary)
//     float   – small pill at the bottom right, for actions whose result appears elsewhere
// With prefers-reduced-motion the ring pulses instead of spinning (busy.css).
import { useEffect, useState } from "react";
import { t } from "../i18n";

/** Default delay before an indicator appears (ms). */
export const BUSY_DELAY = 250;

/** `active`, but only after it has been true for `ms` without interruption. */
export function useDelayed(active: boolean, ms = BUSY_DELAY): boolean {
  const [shown, setShown] = useState(active && ms <= 0);
  useEffect(() => {
    if (!active) {
      setShown(false);
      return;
    }
    if (ms <= 0) {
      setShown(true);
      return;
    }
    const timer = window.setTimeout(() => setShown(true), ms);
    return () => window.clearTimeout(timer);
  }, [active, ms]);
  return shown;
}

export type SpinnerSize = "sm" | "md" | "lg";

export function Spinner({ size = "sm" }: { size?: SpinnerSize }) {
  return <span className={`busy-spinner busy-spinner--${size}`} aria-hidden="true" />;
}

export type BusyVariant = "page" | "overlay" | "block" | "inline" | "float";

const SIZE: Record<BusyVariant, SpinnerSize> = { page: "lg", overlay: "md", block: "md", inline: "sm", float: "sm" };

export function Busy({ label, variant = "block", active = true, delay = BUSY_DELAY, detail }: { label?: string; variant?: BusyVariant; active?: boolean; delay?: number; detail?: string }) {
  const shown = useDelayed(active, delay);
  if (!shown) return null;
  const text = label ?? t("Loading …");
  return (
    // A span, so that it may also stand inside <p> or a button label (CSS sets the display).
    <span className={`busy busy--${variant}`} role="status" aria-live="polite" aria-busy="true">
      <span className="busy__box">
        <Spinner size={SIZE[variant]} />
        <span className="busy__label">{text}</span>
        {detail ? <span className="busy__detail">{detail}</span> : null}
      </span>
    </span>
  );
}

/**
 * A load that failed, in place of the rows/lanes/graph it should have shown: the message stays
 * on screen with "Try again" (a toast alone disappears, and an empty list would read like
 * "nothing found" – for evidence a failed query must never look like an empty result).
 * `overlay` covers a container with `position: relative`; `block` stands in the flow.
 */
export function LoadError({ message, onRetry, variant = "overlay" }: { message: string; onRetry?: () => void; variant?: "overlay" | "block" }) {
  return (
    <div className={`load-error load-error--${variant}`} role="alert">
      <div className="load-error__box">
        <strong>{t("Could not load the data.")}</strong>
        <span className="load-error__message">{message}</span>
        {onRetry ? (
          <button type="button" className="ui-button ui-button--tonal" onClick={onRetry}>
            {t("Try again")}
          </button>
        ) : null}
      </div>
    </div>
  );
}
