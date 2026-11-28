// Windowed rendering of a long chat history: only the bubbles near the viewport are in the DOM,
// two spacers stand for the rest. Bubble heights vary (text, attachments, day separators), so
// they are measured once rendered (ResizeObserver) and estimated until then.
//
// Stability: the view is pinned to one message (`pin`: its key and the distance of the viewport
// top from it). Whenever heights become known, messages are prepended or a thumbnail loads, the
// scroll position is set again from the pin, so what the user looks at stays in place. A user
// scroll moves the pin; a jump (`reveal`) pins the target message until the next user scroll.
//
// Layout model: slot i spans from the top of entry i minus its top margin to the same point of
// entry i + 1, so the sum of the slots is exactly the height of the conversation element
// (which is a block formatting context in this mode, see `.message-viewer__conversation--virtual`).

import { useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";

/** From this many loaded messages on the history is windowed; below, all bubbles are rendered as before. */
export const VIRTUAL_MIN = 200;
/** Rendered beyond the viewport on each side (px). */
const OVERSCAN = 1000;

type Pin = { key: number; delta: number };
type Reveal = { key: number; block: "center" | "start" | "end" };

export type VirtualHistory = {
  /** Rendered items: [start, end). */
  start: number;
  end: number;
  padTop: number;
  padBottom: number;
  /** Call from the scroller's scroll handler. */
  onScroll: () => void;
  /** Brings item `i` into view (`nearest`: only if it is not fully visible) and keeps it there while heights settle. */
  reveal: (i: number, block: "center" | "nearest") => void;
  /** Pins the view to the message at the viewport top as the DOM shows it (before the items change). */
  pinFromDom: () => boolean;
};

/** First index whose slot ends below `y`. */
function slotAt(offsets: Float64Array, n: number, y: number): number {
  let lo = 0;
  let hi = n - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (offsets[mid + 1]! > y) hi = mid;
    else lo = mid + 1;
  }
  return Math.max(0, lo);
}

export function useVirtualHistory<T>(opts: {
  active: boolean;
  items: readonly T[];
  keyOf: (item: T) => number;
  /** Changes whenever the rendered form of item i changes height without changing the item (day separator, sender line). */
  variantOf: (i: number) => number;
  estimate: (i: number) => number;
  scroller: RefObject<HTMLElement | null>;
  content: RefObject<HTMLElement | null>;
  /** Changing it forgets all measured heights (e.g. translations shown or hidden). */
  resetKey: unknown;
}): VirtualHistory {
  const { active, items, keyOf, variantOf, estimate, scroller, content, resetKey } = opts;
  const [tick, setTick] = useState(0);
  const heights = useRef(new Map<number, { h: number; v: number }>());
  const lastReset = useRef(resetKey);
  if (lastReset.current !== resetKey) {
    lastReset.current = resetKey;
    heights.current.clear();
  }
  const pin = useRef<Pin | null>(null);
  const reveal = useRef<Reveal | null>(null);
  /** scrollTop set by this hook; its scroll event is not a user scroll. */
  const programmatic = useRef<number | null>(null);
  /** Top of the content within the scroller's scroll area, and the viewport height. */
  const geo = useRef({ top: 16, height: 0, width: 0 });
  const margin = useRef<number | null>(null);
  const rendered = useRef({ start: 0, end: 0, viewTop: 0 });

  const n = items.length;
  const { offsets, index } = useMemo(() => {
    const offsets = new Float64Array(n + 1);
    const index = new Map<number, number>();
    for (let i = 0; i < n; i++) {
      const key = keyOf(items[i]!);
      index.set(key, i);
      const m = heights.current.get(key);
      offsets[i + 1] = offsets[i]! + (m && m.v === variantOf(i) ? m.h : estimate(i));
    }
    return { offsets, index };
    // keyOf/variantOf/estimate derive from `items`; `tick` follows new measurements.
  }, [items, tick, resetKey, active]);

  // Latest values for callbacks that outlive the render (observer, scroll handler).
  const live = useRef({ items, keyOf, variantOf, offsets, index, n });
  live.current = { items, keyOf, variantOf, offsets, index, n };

  const viewportHeight = () => geo.current.height || scroller.current?.clientHeight || 800;
  /** Viewport top in content coordinates the window is computed for. */
  const wantedViewTop = (): number => {
    const r = reveal.current;
    if (r) {
      const i = index.get(r.key);
      if (i !== undefined) {
        const h = offsets[i + 1]! - offsets[i]!;
        const vh = viewportHeight();
        const delta = r.block === "start" ? 0 : r.block === "end" ? h - vh : h / 2 - vh / 2;
        pin.current = { key: r.key, delta };
        return offsets[i]! + delta;
      }
      reveal.current = null;
    }
    const p = pin.current;
    const i = p ? index.get(p.key) : undefined;
    if (p && i !== undefined) return offsets[i]! + p.delta;
    const sc = scroller.current;
    return sc ? sc.scrollTop - geo.current.top : 0;
  };

  let start = 0;
  let end = n;
  if (active && n) {
    const viewTop = wantedViewTop();
    start = slotAt(offsets, n, viewTop - OVERSCAN);
    end = Math.min(n, slotAt(offsets, n, viewTop + viewportHeight() + OVERSCAN) + 1);
    rendered.current = { start, end, viewTop };
  }

  const observer = useRef<ResizeObserver | null>(null);
  const observed = useRef(new Set<Element>());
  useLayoutEffect(() => {
    if (!active) return;
    const sc = scroller.current;
    const ct = content.current;
    if (!sc || !ct) return;
    if (!observer.current) {
      observer.current = new ResizeObserver((entries) => {
        const { items: its, keyOf: ko, variantOf: vo, n: count } = live.current;
        let changed = false;
        for (const e of entries) {
          const el = e.target as HTMLElement;
          if (el === scroller.current) {
            const w = Math.round(e.contentRect.width);
            const h = (el as HTMLElement).clientHeight;
            if (geo.current.width && w !== geo.current.width) heights.current.clear(); // new line breaks
            if (w !== geo.current.width || h !== geo.current.height) changed = true;
            geo.current.width = w;
            geo.current.height = h;
            continue;
          }
          if (!el.isConnected) continue;
          const i = Number(el.dataset.index);
          if (!(i >= 0 && i < count)) continue;
          if (margin.current === null) margin.current = parseFloat(getComputedStyle(el).marginTop) || 0;
          const h = (e.borderBoxSize?.[0]?.blockSize ?? el.getBoundingClientRect().height) + margin.current;
          const key = ko(its[i]!);
          const v = vo(i);
          const old = heights.current.get(key);
          if (!old || old.v !== v || Math.abs(old.h - h) > 0.5) {
            heights.current.set(key, { h, v });
            changed = true;
          }
        }
        if (changed) setTick((x) => x + 1);
      });
      observer.current.observe(sc);
    }
    // Observe the rendered entries, forget the removed ones.
    const now = new Set<Element>();
    for (const el of ct.children) if ((el as HTMLElement).dataset.index !== undefined) now.add(el);
    for (const el of observed.current) if (!now.has(el)) observer.current.unobserve(el);
    for (const el of now) if (!observed.current.has(el)) observer.current.observe(el);
    observed.current = now;

    // Scroll so the pinned message stands where it should.
    const ctTop = ct.getBoundingClientRect().top;
    geo.current.top = ctTop - sc.getBoundingClientRect().top + sc.scrollTop;
    if (!geo.current.height) geo.current.height = sc.clientHeight;
    let target = geo.current.top + rendered.current.viewTop;
    // The pinned message is rendered: place it by its real position, which already includes
    // bubbles rendered this time but not measured yet (no jump for one frame).
    const p = pin.current;
    const pi = p ? index.get(p.key) : undefined;
    if (p && pi !== undefined && pi >= start && pi < end) {
      const el = ct.querySelector<HTMLElement>(`:scope > [data-index="${pi}"]`);
      if (el) {
        if (margin.current === null) margin.current = parseFloat(getComputedStyle(el).marginTop) || 0;
        target = geo.current.top + (el.getBoundingClientRect().top - margin.current - ctTop) + p.delta;
      }
    }
    if (Math.abs(sc.scrollTop - target) > 1) {
      sc.scrollTop = target;
      programmatic.current = sc.scrollTop;
    }
    if (!pin.current && n) {
      const viewTop = sc.scrollTop - geo.current.top;
      const i = slotAt(offsets, n, viewTop);
      pin.current = { key: keyOf(items[i]!), delta: viewTop - offsets[i]! };
    }
  });
  // Off: the observer stops (entries are no longer rendered windowed).
  useLayoutEffect(() => {
    if (active) return;
    observer.current?.disconnect();
    observer.current = null;
    observed.current = new Set();
  }, [active]);
  useLayoutEffect(() => () => observer.current?.disconnect(), []);

  const onScroll = () => {
    const sc = scroller.current;
    if (!sc) return;
    const st = sc.scrollTop;
    if (programmatic.current !== null && Math.abs(st - programmatic.current) < 1) {
      programmatic.current = null;
      return;
    }
    programmatic.current = null;
    reveal.current = null;
    if (!active) {
      pin.current = null;
      return;
    }
    const { offsets: off, n: count, items: its, keyOf: ko } = live.current;
    if (!count) return;
    const viewTop = st - geo.current.top;
    // From the DOM when a rendered message is in view (exact even before all are measured), else from the model.
    if (!pinFromDom()) {
      const i = slotAt(off, count, viewTop);
      pin.current = { key: ko(its[i]!), delta: viewTop - off[i]! };
    }
    // New window only when the viewport nears the edge of the rendered one.
    const r = rendered.current;
    const vh = viewportHeight();
    if ((r.start > 0 && viewTop - OVERSCAN / 2 < off[r.start]!) || (r.end < count && viewTop + vh + OVERSCAN / 2 > off[r.end]!)) setTick((x) => x + 1);
    else r.viewTop = viewTop;
  };

  /** Pins the first rendered message that reaches into the viewport; false if none does. */
  const pinFromDom = (): boolean => {
    const sc = scroller.current;
    const ct = content.current;
    if (!sc || !ct) return false;
    const view = sc.getBoundingClientRect();
    const { items: its, keyOf: ko, n: count } = live.current;
    for (const el of ct.children) {
      const idx = (el as HTMLElement).dataset.index;
      if (idx === undefined) continue;
      const r = el.getBoundingClientRect();
      if (r.bottom <= view.top) continue;
      const i = Number(idx);
      if (r.top >= view.bottom || !(i >= 0 && i < count)) return false;
      const mt = margin.current ?? (parseFloat(getComputedStyle(el).marginTop) || 0);
      pin.current = { key: ko(its[i]!), delta: view.top - (r.top - mt) };
      return true;
    }
    return false;
  };

  // No smooth scrolling here: a restore of the pin (new heights, prepended messages) would stop
  // the animation half-way and leave the message outside the view.
  const doReveal = (i: number, block: "center" | "nearest") => {
    const { items: its, keyOf: ko, offsets: off, n: count } = live.current;
    if (!(i >= 0 && i < count)) return;
    let b: Reveal["block"] = "center";
    if (block === "nearest") {
      const el = content.current?.querySelector<HTMLElement>(`:scope > [data-index="${i}"]`);
      const sc = scroller.current;
      if (el && sc) {
        const r = el.getBoundingClientRect();
        const v = sc.getBoundingClientRect();
        if (r.top >= v.top && r.bottom <= v.bottom) return; // fully visible already
        b = r.top < v.top ? "start" : "end";
      } else b = off[i]! < rendered.current.viewTop ? "start" : "end";
    }
    reveal.current = { key: ko(its[i]!), block: b };
    setTick((x) => x + 1);
  };

  return {
    start,
    end,
    padTop: active ? offsets[start]! : 0,
    padBottom: active ? offsets[n]! - offsets[end]! : 0,
    onScroll,
    reveal: doReveal,
    pinFromDom
  };
}
