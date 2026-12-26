// One way to poll the server from the entry pages (job progress, runs, nodes, index build).
//
// A poll asks, hands the answer to `onData`, waits and asks again – until `onData` or `onError`
// ends it or the signal aborts it (view closed, newer poll). Requests are never sent twice at the
// same time: the next one starts only after the previous answer.
import { useEffect } from "react";
import { jobGone } from "./api";
import { usePaused } from "./area";
import { HIDDEN_POLL_MS } from "../poll";

export interface Poll<T> {
  /** One request; `signal` aborts with the poll. */
  fetch: (signal: AbortSignal) => Promise<T>;
  /** An answer. `false` ends polling; a number replaces the delay until the next request. */
  onData: (value: T) => false | number | void;
  /**
   * A failed request. Default policy: a job the server no longer knows (`jobGone`: 4xx) ends
   * polling, anything else (no connection, busy server) is asked again after `retry` ms.
   * `false` ends, `true` continues even for `gone`, a number continues after that many ms.
   */
  onError?: (e: unknown, gone: boolean) => boolean | number | void;
  /** Delay after an answer, in ms. */
  interval: number;
  /** Delay while the window is in the background (minimized, other tab); default `interval`, but
   *  at least `HIDDEN_POLL_MS` (10 s: many background tabs on a shared server, ADR 0079). With
   *  `skipHidden`: how often to check whether the window is visible again. A window that becomes
   *  visible again asks at once. */
  hiddenInterval?: number;
  /** In the background no request is sent at all; the poll checks again after `hiddenInterval`. */
  skipHidden?: boolean;
  /** Delay after a failed request, in ms (default 2000). */
  retry?: number;
  /** Polling ends silently once this returns false (checked before each request and callback),
   *  e.g. when a newer poll of the same view took over. */
  live?: () => boolean;
  /** While true no request is sent (the area is hidden, see `usePaused`); polling goes on after. */
  paused?: () => boolean;
}

/** How often a paused poll checks whether its area is in front again. */
const PAUSED_CHECK_MS = 300;

const hidden = () => typeof document !== "undefined" && document.visibilityState !== "visible";

/** Waits `ms`; ends early when `signal` aborts or a background window becomes visible again. */
function wait(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve();
    const wake = () => {
      if (!hidden()) done();
    };
    const done = () => {
      window.clearTimeout(timer);
      signal.removeEventListener("abort", done);
      if (typeof document !== "undefined") document.removeEventListener("visibilitychange", wake);
      resolve();
    };
    const timer = window.setTimeout(done, ms);
    signal.addEventListener("abort", done);
    if (hidden()) document.addEventListener("visibilitychange", wake);
  });
}

/** Polls until `onData`/`onError` ends it, `live` turns false or `signal` aborts; callbacks never
 *  run after that. Without a signal for a job followed from a button (ended via `live`). */
export async function poll<T>(p: Poll<T>, signal: AbortSignal = new AbortController().signal): Promise<void> {
  // With `skipHidden`, `hiddenInterval` is the pause between checks in the background instead.
  const pause = () => (!p.skipHidden && hidden() ? (p.hiddenInterval ?? Math.max(p.interval, HIDDEN_POLL_MS)) : p.interval);
  const ended = () => signal.aborted || (p.live !== undefined && !p.live());
  while (!ended()) {
    if (p.paused?.()) {
      await wait(PAUSED_CHECK_MS, signal);
      continue;
    }
    if (p.skipHidden && hidden()) {
      await wait(p.hiddenInterval ?? p.interval, signal);
      continue;
    }
    let next: number;
    try {
      const v = await p.fetch(signal);
      if (ended()) return;
      const r = p.onData(v);
      if (r === false) return;
      next = typeof r === "number" ? r : pause();
    } catch (e) {
      if (ended()) return;
      const gone = jobGone(e);
      const r = p.onError?.(e, gone);
      if (r === false || (gone && r !== true && typeof r !== "number")) return;
      next = typeof r === "number" ? r : (p.retry ?? 2000);
    }
    await wait(next, signal);
  }
}

/**
 * Polls while the component is shown. `make` is called once per change of `deps` and returns the
 * poll (its local variables live as long as that poll) or `null` for no polling. Changing `deps`
 * or closing the view aborts the running poll; in a hidden area it pauses.
 */
export function usePoll<T>(make: () => Poll<T> | null, deps: unknown[]): void {
  const paused = usePaused();
  useEffect(() => {
    const p = make();
    if (!p) return;
    const ac = new AbortController();
    void poll({ paused, ...p }, ac.signal);
    return () => ac.abort();
  }, deps);
}

/**
 * One poll shared by all views that need the same answer (e.g. the network overview in FLOW and
 * in the network dashboard): it asks at the shortest interval any view wants, and every view gets
 * each answer. Runs while at least one view subscribes.
 */
export function sharedPoll<T>(fetch: (signal: AbortSignal) => Promise<T>) {
  interface Sub {
    interval: number;
    onData: (v: T) => void;
    onError?: (e: unknown) => void;
  }
  const subs = new Set<Sub>();
  let ac: AbortController | null = null;
  const shortest = () => Math.min(...[...subs].map((s) => s.interval));
  /** (Re)start at once: a new view gets an answer without waiting a whole interval. */
  const restart = () => {
    ac?.abort();
    ac = null;
    if (!subs.size) return;
    const own = new AbortController();
    ac = own;
    void poll<T>(
      {
        fetch,
        skipHidden: true,
        interval: shortest(),
        onData: (v) => {
          subs.forEach((s) => s.onData(v));
          return shortest();
        },
        onError: (e) => {
          subs.forEach((s) => s.onError?.(e));
          return shortest();
        }
      },
      own.signal
    );
  };
  return {
    /** Ask now (after an action) instead of waiting for the next round. */
    refresh: restart,
    /** Subscribes while `enabled`; `deps` restart the subscription (and ask at once). */
    use(enabled: boolean, interval: number, onData: (v: T) => void, onError: ((e: unknown) => void) | undefined, deps: unknown[]) {
      useEffect(() => {
        if (!enabled) return;
        const sub: Sub = { interval, onData, onError };
        subs.add(sub);
        restart();
        return () => {
          subs.delete(sub);
          // The others keep their poll (its interval follows on the next round).
          if (!subs.size) restart();
        };
      }, [enabled, interval, ...deps]);
    }
  };
}
