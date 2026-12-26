import { useEffect, useMemo, useRef, useState } from "react";
import type { Page, Query } from "./adapter";
import { useApp } from "./state";
import { isAbort } from "./hooks";
import { t } from "./i18n";

/** Rows per request: the server's page size (its page cache and seek anchors are keyed by it). */
export const VIRTUAL_PAGE = 200;
/** Pages kept in memory; pages far from the view are dropped first (least recently in view). */
const CACHE_PAGES = 30;
/** Rest after a jump (scrollbar drag, "go to row") before pages are fetched. */
const JUMP_DEBOUNCE_MS = 80;
/** A page that failed is asked for again after this time, this many times in a row. */
const RETRY_MS = 5000;
const RETRIES = 5;
/** Server cap of `limit` (query::paging): chunk size when a selection range is loaded. */
const MAX_LIMIT = 5000;

/**
 * A list that is only partly in memory: the scrollbar stands for `count` rows, `at(i)` gives the
 * row at position `i` when its page is loaded (otherwise `undefined`: draw a placeholder).
 */
export type VirtualRows<R> = {
  /** Rows the list stands for: the exact total, or while it is unknown the rows known so far
   *  plus one page when there are more. */
  count: number;
  /** Exact total, -1 while unknown. */
  total: number;
  at(index: number): R | undefined;
  /** Rows of page `p` (positions p·VIRTUAL_PAGE …) when loaded. */
  page(p: number): R[] | undefined;
  /** Position of the first loaded row matching `pred`, -1 if none is loaded. */
  find(pred: (row: R) => boolean): number;
  /** Does a loaded row match? */
  some(pred: (row: R) => boolean): boolean;
  /** Rows `first`..`last` (exclusive) are in view: fetch their pages, drop requests for others. */
  setRange(first: number, last: number): void;
  /** The row at `index`, fetching its page if needed; undefined when the query changed meanwhile. */
  load(index: number): Promise<R | undefined>;
  /** Rows `from`..`to` (inclusive) in larger requests, not kept in the cache (a selection range);
   *  null when the query changed meanwhile. */
  loadRange(from: number, to: number): Promise<R[] | null>;
  /** The first page of a new query is loading. */
  loading: boolean;
  /** The first page of the query failed: no rows and no total are known (views show the error
   *  with "Try again", never "0 objects" – an empty result and a failed one must not look alike). */
  error: string | null;
  /** Fetch the current query again after `error`. */
  retry(): void;
  /** Changes whenever loaded rows change (memo key). */
  version: number;
  /** Changes with every new query: views scroll back to the top. */
  queryKey: string;
  /** The rows shown belong to the previous query (`keepStale`) while the new one loads. */
  stale: boolean;
  /** Key of the query whose first page has arrived; equals `queryKey` once the current query's
   *  rows are there (also in the render in which the query changed, unlike `loading`, which only
   *  turns true after it). Follow-up requests (counts, folded rows) wait for it. */
  loadedKey: string | null;
};

export type VirtualRowsOptions = {
  /** Keep the previous query's rows on screen until the first page of a new query arrives
   *  (a filter or sort click must not flash an empty table, ADR 0087); views dim them. */
  keepStale?: boolean;
  /** Layout (columns) of the rows: stale rows are kept only under the same layout. */
  layout?: string;
};

type Inflight = { ac: AbortController; promise: Promise<void>; keep: boolean; counts: boolean };

/**
 * Windowed paging (a spreadsheet-like list of millions of rows): only the pages in view are in
 * memory, in a small LRU; requests for pages scrolled away are aborted (the server then cancels
 * the query). The first request of a query counts the total; the others do not
 * (`includeTotal=0`). A reload of the same query after a tag or comment change refetches only
 * the pages in view, and only counts again when `countVersion` says the count can change.
 */
export function useVirtualRows<R>(fetchPage: (q: Query, signal?: AbortSignal) => Promise<Page<R>>, query: Query, version: number, opts: VirtualRowsOptions = {}, pageSize = VIRTUAL_PAGE): VirtualRows<R> {
  const { toast, countVersion } = useApp();
  const key = JSON.stringify(query);
  const [tick, setTick] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  /** Bumped by `retry()`: runs the query effect again. */
  const [attempt, setAttempt] = useState(0);

  // Mutable store: pages arrive out of order and many times per second while scrolling; one
  // `tick` state triggers the redraw.
  const s = useRef({
    key: "",
    gen: 0,
    /** Loaded pages in LRU order (oldest first). */
    cache: new Map<number, R[]>(),
    /** Pages fetched for the current generation (others in `cache` are stale: shown until replaced). */
    fresh: new Set<number>(),
    inflight: new Map<number, Inflight>(),
    /** Exact total; -1 unknown. */
    total: -1,
    /** The first page failed: the list stands for no rows (and no count) until a retry. */
    failed: false,
    /** End of the list known without a total: first row after the last page (hasMore=false). */
    end: -1,
    /** Rows known to exist (highest loaded row + 1) while the total is unknown. */
    known: 0,
    /** A count is wanted (new query or count-relevant change) and none is under way. */
    needCount: true,
    counting: false,
    countedFor: null as { key: string; version: number } | null,
    range: { first: 0, last: 0 },
    /** The cache still holds the previous query's pages (`keepStale`): dropped with the first answer. */
    stale: false,
    /** Query whose first answer has arrived (`loadedKey`). */
    loadedKey: null as string | null,
    layout: undefined as string | undefined,
    timer: 0,
    /** Pages failed in a row (empty rows in the middle of the list), and the timer that retries. */
    misses: 0,
    retryTimer: 0,
    /** Aborts `loadRange` requests of the generation. */
    rangeAc: new AbortController()
  }).current;

  const bump = () => setTick((n) => n + 1);
  // Without a total: the rows seen so far plus one page, until the last page has been seen.
  const count = () => (s.failed ? 0 : s.total >= 0 ? s.total : s.end >= 0 ? s.end : s.known + pageSize);
  const queryRef = useRef(query);
  queryRef.current = query;
  const fetchRef = useRef(fetchPage);
  fetchRef.current = fetchPage;
  const countVersionRef = useRef(countVersion);
  countVersionRef.current = countVersion;

  const touch = (p: number) => {
    const rows = s.cache.get(p);
    if (rows) {
      s.cache.delete(p);
      s.cache.set(p, rows);
    }
  };
  const evict = (keep: Set<number>) => {
    for (const p of s.cache.keys()) {
      if (s.cache.size <= CACHE_PAGES) break;
      if (!keep.has(p)) {
        s.cache.delete(p);
        s.fresh.delete(p);
      }
    }
  };
  /** Pages for rows first..last with half a page of reserve on both sides (smooth wheel scrolling). */
  const pagesFor = (first: number, last: number) => {
    const n = count();
    const margin = pageSize >> 1;
    const a = Math.max(0, Math.floor((first - margin) / pageSize));
    const b = Math.max(a, Math.floor((Math.min(n, last + margin) - 1) / pageSize));
    const out = new Set<number>();
    for (let p = a; p <= b; p++) out.add(p);
    return out;
  };

  const fetchOne = (p: number, keep = false): Promise<void> => {
    const running = s.inflight.get(p);
    if (running) {
      running.keep ||= keep;
      return running.promise;
    }
    const gen = s.gen;
    const ac = new AbortController();
    const withCount = s.needCount && !s.counting;
    if (withCount) s.counting = true;
    const forKey = s.key;
    const promise = fetchRef
      .current({ ...queryRef.current, offset: p * pageSize, limit: pageSize, ...(withCount ? {} : { includeTotal: 0 }) }, ac.signal)
      .then((r) => {
        if (gen !== s.gen) return;
        if (s.stale) {
          // First answer of the new query: the previous query's rows and counts go.
          s.stale = false;
          s.cache.clear();
          s.total = -1;
          s.end = -1;
          s.known = 0;
        }
        s.failed = false;
        s.misses = 0;
        s.cache.delete(p);
        s.cache.set(p, r.rows);
        s.fresh.add(p);
        s.loadedKey = forKey;
        if (withCount) s.counting = false;
        if (r.total >= 0) {
          s.total = r.total;
          s.needCount = false;
          s.countedFor = { key: forKey, version: countVersionRef.current };
        }
        const end = p * pageSize + r.rows.length;
        if (r.hasMore === false || (r.rows.length < pageSize && r.hasMore !== true)) s.end = s.end >= 0 ? Math.min(s.end, end) : end;
        if (end > s.known) s.known = end;
        evict(pagesFor(s.range.first, s.range.last));
        setLoading(false);
        setError(null);
        bump();
      })
      .catch((e: Error) => {
        if (gen !== s.gen) return;
        if (withCount) s.counting = false;
        if (isAbort(e)) return;
        if (!s.cache.size || s.stale) {
          s.stale = false;
          s.cache.clear();
          setError(e.message);
          setLoading(false);
          s.countedFor = null;
          // Unknown, not zero: the view shows the error instead of an empty result.
          s.total = -1;
          s.end = -1;
          s.known = 0;
          s.failed = true;
          bump();
          toast(e.message);
          return;
        }
        // Other pages are shown: the empty rows of this one fill by themselves once the server
        // answers again, not only after the next scrolling. Said once at the start and once when it
        // is given up; "Try again" starts over.
        if (s.misses === 0 || s.misses === RETRIES)
          toast(e.message, {
            label: t("Try again"),
            run: () => {
              s.misses = 0;
              sync();
            }
          });
        s.misses++;
        window.clearTimeout(s.retryTimer);
        if (s.misses <= RETRIES) s.retryTimer = window.setTimeout(sync, RETRY_MS);
      })
      .finally(() => {
        if (s.inflight.get(p)?.ac === ac) s.inflight.delete(p);
      });
    s.inflight.set(p, { ac, promise, keep, counts: withCount });
    return promise;
  };
  /** Abort requests for pages outside `need` (not those a caller waits for). */
  const abortOutside = (need: Set<number>) => {
    for (const [p, f] of s.inflight) {
      if (need.has(p) || f.keep) continue;
      f.ac.abort();
      s.inflight.delete(p);
      // The next request counts instead.
      if (f.counts) s.counting = false;
    }
  };

  /** Fetch what the range needs, abort what it no longer needs. */
  const sync = () => {
    const need = pagesFor(s.range.first, s.range.last);
    abortOutside(need);
    need.forEach(touch);
    // Pages next to the view first: they are the ones the user looks at.
    const mid = (s.range.first + s.range.last) / 2 / pageSize;
    [...need].filter((p) => !s.fresh.has(p)).sort((a, b) => Math.abs(a - mid) - Math.abs(b - mid)).forEach((p) => void fetchOne(p));
  };

  // New query or reload of the same one.
  useEffect(() => {
    s.gen++;
    s.misses = 0;
    window.clearTimeout(s.timer);
    window.clearTimeout(s.retryTimer);
    for (const f of s.inflight.values()) f.ac.abort();
    s.inflight.clear();
    s.rangeAc.abort();
    s.rangeAc = new AbortController();
    s.counting = false;
    s.fresh.clear();
    if (s.failed) {
      // A retry (or a new query) after a failed first page: start over and show the spinner.
      s.failed = false;
      s.needCount = true;
      setLoading(true);
      setError(null);
    }
    if (s.key !== key) {
      s.key = key;
      // Most answers take a few milliseconds: emptying the list at once would flash an empty
      // table for every click. With `keepStale` the previous rows stay until the first answer.
      s.stale = !!opts.keepStale && s.cache.size > 0 && s.layout === opts.layout;
      if (!s.stale) {
        s.cache.clear();
        s.total = -1;
        s.end = -1;
        s.known = 0;
      }
      s.needCount = true;
      // Back to the top (the view resets its scroll position on `queryKey`).
      s.range = { first: 0, last: Math.max(1, s.range.last - s.range.first) };
      setLoading(true);
      setError(null);
      bump();
    } else {
      // Same query after a tag/comment change: keep the rows on screen (stale) until their
      // pages are back; drop the others, they are fetched again when scrolled to.
      const need = pagesFor(s.range.first, s.range.last);
      for (const p of [...s.cache.keys()]) if (!need.has(p)) s.cache.delete(p);
      // The old total stays shown until the new count arrives.
      s.needCount = s.countedFor?.key !== key || s.countedFor.version !== countVersion;
    }
    s.layout = opts.layout;
    sync();
    if (!s.inflight.size) void fetchOne(0);
    return () => {
      window.clearTimeout(s.timer);
    };
  }, [key, version, countVersion, pageSize, attempt]);

  useEffect(
    () => () => {
      s.gen++;
      window.clearTimeout(s.timer);
      window.clearTimeout(s.retryTimer);
      for (const f of s.inflight.values()) f.ac.abort();
      s.rangeAc.abort();
    },
    []
  );

  const n = count();
  return useMemo<VirtualRows<R>>(
    () => ({
      count: n,
      total: s.total,
      at: (i) => {
        const p = Math.floor(i / pageSize);
        return s.cache.get(p)?.[i - p * pageSize];
      },
      page: (p) => s.cache.get(p),
      find: (pred) => {
        for (const [p, rows] of s.cache) {
          const i = rows.findIndex(pred);
          if (i >= 0) return p * pageSize + i;
        }
        return -1;
      },
      some: (pred) => {
        for (const rows of s.cache.values()) if (rows.some(pred)) return true;
        return false;
      },
      setRange: (first, last) => {
        const prev = s.range;
        if (prev.first === first && prev.last === last) return;
        s.range = { first, last };
        // Scrolling (the new range overlaps the old one or adjoins loaded pages): at once. A jump
        // (scrollbar drag, "go to row"): only after a short rest, so that a drag across the
        // whole list does not fire a request per scroll event.
        const near = first < prev.last + pageSize && last > prev.first - pageSize;
        window.clearTimeout(s.timer);
        if (near) sync();
        else {
          // Running requests for pages no longer in view are of no use any more.
          abortOutside(pagesFor(first, last));
          s.timer = window.setTimeout(sync, JUMP_DEBOUNCE_MS);
        }
      },
      load: async (i) => {
        const gen = s.gen;
        const p = Math.floor(i / pageSize);
        if (!s.fresh.has(p)) await fetchOne(p, true);
        if (gen !== s.gen) return undefined;
        const rows = s.cache.get(p);
        return rows?.[i - p * pageSize];
      },
      loadRange: async (from, to) => {
        const gen = s.gen;
        const signal = s.rangeAc.signal;
        const out: R[] = [];
        for (let off = from; off <= to; off += MAX_LIMIT) {
          const limit = Math.min(MAX_LIMIT, to + 1 - off);
          // Rows already in memory need no request (a range within the view).
          const cached: R[] = [];
          for (let i = off; i < off + limit; i++) {
            const p = Math.floor(i / pageSize);
            const r = s.cache.get(p)?.[i - p * pageSize];
            if (r === undefined) break;
            cached.push(r);
          }
          if (cached.length === limit) {
            out.push(...cached);
            continue;
          }
          try {
            const r = await fetchRef.current({ ...queryRef.current, offset: off, limit, includeTotal: 0 }, signal);
            if (gen !== s.gen) return null;
            out.push(...r.rows);
            if (r.rows.length < limit) break;
          } catch (e) {
            if (gen !== s.gen || isAbort(e)) return null;
            throw e;
          }
        }
        return gen === s.gen ? out : null;
      },
      loading,
      error,
      retry: () => setAttempt((n) => n + 1),
      version: tick,
      queryKey: key,
      stale: s.stale,
      loadedKey: s.loadedKey
    }),
    [tick, n, loading, error, key, pageSize, s.stale]
  );
}
