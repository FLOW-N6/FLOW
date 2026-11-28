import { useCallback, useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";

/**
 * Highest scroll height used. Browsers cap element heights (Firefox ~17.9 M px, Chrome ~33 M px)
 * and lose precision near the cap; 600 000 rows of 24 px already need 14.4 M px.
 */
export const SAFE_HEIGHT = 10_000_000;

export type VirtualScroll = {
  /** Virtual scroll position: pixels of content above the view, as if nothing were scaled. */
  vtop: number;
  /** Height of the scroll area (the element's client height). */
  height: number;
  /** Height to give the content element (capped at SAFE_HEIGHT). */
  spacer: number;
  /** Content position `y` (virtual px) as a position inside the content element. */
  place: (y: number) => number;
  /** Scroll so that virtual position `v` is at the top of the view. */
  scrollTo: (v: number) => void;
  /** Exact virtual position now (`vtop` lags behind by up to `step`). */
  now: () => number;
};

/**
 * Vertical scrolling over `content` virtual pixels in `ref`. Up to SAFE_HEIGHT this is plain
 * native scrolling. Beyond it the content element stays SAFE_HEIGHT tall and the scrollbar
 * position maps linearly onto the whole list (a drag to the middle shows the middle row); the
 * wheel and keys then move the virtual position by their real distance, so scrolling stays
 * row-precise at any list length.
 *
 * `step`: the state only changes after a scroll of at least this many pixels (the caller draws
 * that much reserve), so that not every scroll event redraws the visible rows. Scaled mode
 * redraws on every event (rows are placed relative to the scroll position).
 * `tail`: scrollable pixels besides the content (a sticky table header, bottom padding), so that
 * the last rows can be scrolled fully into view in scaled mode too.
 */
export function useVirtualScroll(ref: RefObject<HTMLElement | null>, content: number, step: number, resetKey?: unknown, tail = 0): VirtualScroll {
  const [state, setState] = useState({ top: 0, vtop: 0 });
  const [height, setHeight] = useState(600);
  const spacer = Math.min(content, SAFE_HEIGHT);
  const scaled = content > SAFE_HEIGHT;
  const geo = useRef({ content, spacer, scaled, height, step, tail });
  geo.current = { content, spacer, scaled, height, step, tail };
  /** Scroll position set by us (scaled mode): its scroll event keeps the virtual position. */
  const expected = useRef<{ top: number; vtop: number } | null>(null);
  const stateRef = useRef(state);
  stateRef.current = state;

  const ratio = () => {
    const g = geo.current;
    return g.scaled ? Math.max(1, (g.content + g.tail - g.height) / Math.max(1, g.spacer + g.tail - g.height)) : 1;
  };
  const maxV = () => Math.max(0, geo.current.content + geo.current.tail - geo.current.height);

  const scrollTo = useCallback((v: number) => {
    const el = ref.current;
    if (!el) return;
    const vtop = Math.max(0, Math.min(maxV(), v));
    if (!geo.current.scaled) {
      el.scrollTop = vtop;
      setState({ top: el.scrollTop, vtop: el.scrollTop });
      return;
    }
    el.scrollTop = vtop / ratio();
    // The browser rounds the position; remember what it made of it.
    expected.current = { top: el.scrollTop, vtop };
    setState({ top: el.scrollTop, vtop });
  }, []);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setHeight(el.clientHeight));
    ro.observe(el);
    setHeight(el.clientHeight);
    const onScroll = () => {
      const top = el.scrollTop;
      const g = geo.current;
      if (g.scaled) {
        const e = expected.current;
        // Our own scrollTo, or the scroll after it: keep the exact virtual position.
        if (e && Math.abs(top - e.top) <= 2) {
          if (stateRef.current.top !== top || stateRef.current.vtop !== e.vtop) setState({ top, vtop: e.vtop });
          return;
        }
        expected.current = null;
        setState({ top, vtop: Math.min(maxV(), top * ratio()) });
        return;
      }
      setState((prev) => (Math.abs(top - prev.top) >= g.step || top === 0 || top + el.clientHeight >= el.scrollHeight - 1 ? { top, vtop: top } : prev));
    };
    // Scaled mode: the wheel moves by its real distance (native scrolling would move `ratio`
    // times as many rows per notch).
    const onWheel = (e: WheelEvent) => {
      const g = geo.current;
      if (!g.scaled || e.shiftKey || Math.abs(e.deltaY) < Math.abs(e.deltaX)) return;
      e.preventDefault();
      const unit = e.deltaMode === WheelEvent.DOM_DELTA_LINE ? 24 : e.deltaMode === WheelEvent.DOM_DELTA_PAGE ? el.clientHeight : 1;
      const base = expected.current?.vtop ?? stateRef.current.vtop;
      scrollTo(base + e.deltaY * unit);
    };
    el.addEventListener("scroll", onScroll, { passive: true });
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      ro.disconnect();
      el.removeEventListener("scroll", onScroll);
      el.removeEventListener("wheel", onWheel);
    };
  }, [scrollTo]);

  // The list grows or shrinks (count arrives, row height measured): in scaled mode the same
  // virtual position sits at another scrollbar position.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (scaled) scrollTo(Math.min(stateRef.current.vtop, maxV()));
    else if (stateRef.current.vtop !== el.scrollTop) setState({ top: el.scrollTop, vtop: el.scrollTop });
  }, [content, scaled, height]);

  // A new query starts at the top.
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    expected.current = null;
    scrollTo(0);
  }, [resetKey]);

  const offset = state.vtop - state.top;
  const now = useCallback(() => {
    const el = ref.current;
    if (!el) return stateRef.current.vtop;
    return geo.current.scaled ? (expected.current?.vtop ?? stateRef.current.vtop) : el.scrollTop;
  }, []);
  return { vtop: state.vtop, height, spacer, place: (y: number) => y - offset, scrollTo, now };
}
