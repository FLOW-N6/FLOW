// Polling of running jobs (index build, matching, embeddings, agent searches, …).
//
// In server mode (ADR 0079) many users keep the viewer open, often in background tabs. A tab
// nobody looks at needs no sub-second progress: it asks far less often and catches up as soon as
// it becomes visible again.

/** Delay in a background tab: at least this long (ms). */
export const HIDDEN_POLL_MS = 10_000;

/** Delay before the next poll: `ms` while the page is visible, at least `HIDDEN_POLL_MS` otherwise. */
export function pollDelay(ms: number): number {
  return typeof document !== "undefined" && document.visibilityState === "hidden" ? Math.max(ms, HIDDEN_POLL_MS) : ms;
}

/** Whether the page is visible (polling intervals skip their tick otherwise). */
export function pageVisible(): boolean {
  return typeof document === "undefined" || document.visibilityState !== "hidden";
}

/** Waits `pollDelay(ms)`; a background tab that becomes visible again wakes up at once. An aborted
 *  `signal` ends the wait early (the caller checks the signal). */
export function pollWait(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((done) => {
    const finish = () => {
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", wake);
      signal?.removeEventListener("abort", finish);
      done();
    };
    const wake = () => {
      if (pageVisible()) finish();
    };
    const timer = window.setTimeout(finish, pollDelay(ms));
    if (!pageVisible()) document.addEventListener("visibilitychange", wake);
    signal?.addEventListener("abort", finish);
  });
}
