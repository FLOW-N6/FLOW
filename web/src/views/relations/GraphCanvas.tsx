// Canvas of the relations view (ADR 0030): own SVG renderer with a deterministic force layout.
// Click selects, Shift+click selects several, double-click shows more connections; dragging
// moves a node or the viewport, the mouse wheel zooms. Colours come from the
// design tokens (relations.css), so every design and light/dark is right.

import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { RelEdge, RelEntity, RelKind } from "../../adapter";
import { formatCount } from "../../format";
import { t } from "../../i18n";
import { edgeKey, edgeSummary, ICONS, iconOf } from "./shared";

export type Pos = { x: number; y: number };
export type LayoutMode = "organic" | "circle" | "grid";
export type SizeMode = "weight" | "degree" | "uniform";

type Transform = { k: number; x: number; y: number };

/** Small, fixed scatter value from an identifier (for start positions without randomness). */
function hash(s: string): number {
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 16777619);
  return (h >>> 0) / 4294967296;
}

/**
 * Positions for `nodes`: existing ones remain the starting point (the diagram does not jump when
 * expanding), new ones start next to an already shown neighbour; `fixed` is never moved.
 */
export function layout(nodes: RelEntity[], edges: RelEdge[], prev: Map<string, Pos>, fixed: Set<string>, mode: LayoutMode): Map<string, Pos> {
  const n = nodes.length;
  const out = new Map<string, Pos>();
  if (!n) return out;
  const span = Math.max(520, Math.sqrt(n) * 190);
  if (mode !== "organic") {
    const order = [...nodes].sort((a, b) => (a.type === b.type ? b.weight - a.weight || (a.id < b.id ? -1 : 1) : a.type < b.type ? -1 : 1));
    const cols = Math.ceil(Math.sqrt(n));
    order.forEach((e, i) => {
      const p = fixed.has(e.id) ? prev.get(e.id) : undefined;
      if (p) out.set(e.id, p);
      else if (mode === "circle") out.set(e.id, { x: (Math.cos((2 * Math.PI * i) / n) * span) / 2, y: (Math.sin((2 * Math.PI * i) / n) * span) / 2 });
      else out.set(e.id, { x: (i % cols) * 150, y: Math.floor(i / cols) * 130 });
    });
    return out;
  }
  const idx = new Map(nodes.map((e, i) => [e.id, i]));
  const links = edges.map((e) => [idx.get(e.a), idx.get(e.b)] as const).filter((l): l is readonly [number, number] => l[0] !== undefined && l[1] !== undefined);
  const neighbours: number[][] = nodes.map(() => []);
  for (const [a, b] of links) {
    neighbours[a]!.push(b);
    neighbours[b]!.push(a);
  }
  const known = nodes.filter((e) => prev.has(e.id)).length;
  const pos: Pos[] = nodes.map((e, i) => {
    const p = prev.get(e.id);
    if (p) return { ...p };
    const anchor = neighbours[i]!.map((j) => prev.get(nodes[j]!.id)).find((x) => x);
    const angle = 2 * Math.PI * hash(e.id);
    if (anchor) return { x: anchor.x + Math.cos(angle) * 120, y: anchor.y + Math.sin(angle) * 120 };
    return { x: (Math.cos((2 * Math.PI * i) / n) * span) / 3, y: (Math.sin((2 * Math.PI * i) / n) * span) / 3 };
  });
  const k = 118;
  const still = nodes.map((e) => fixed.has(e.id) && prev.has(e.id));
  const was = nodes.map((e) => known > 0 && prev.has(e.id));
  // Fresh diagram: full movement; addition: little, so that known nodes stay in place.
  const rounds = n > 350 ? 90 : known ? 90 : 300;
  let temp = known ? 14 : span / 7;
  // Flat number arrays and `sqrt` instead of objects and `Math.hypot` (which is slow in V8): the
  // O(n²) repulsion runs on the main thread, ~10× faster this way (600 entities: ~3 s → ~0.3 s).
  const px = Float64Array.from(pos, (p) => p.x);
  const py = Float64Array.from(pos, (p) => p.y);
  const dxs = new Float64Array(n);
  const dys = new Float64Array(n);
  const degree = Int32Array.from(neighbours, (l) => l.length);
  const kk = k * k;
  for (let it = 0; it < rounds; it++) {
    dxs.fill(0);
    dys.fill(0);
    for (let i = 0; i < n; i++) {
      const xi = px[i]!;
      const yi = py[i]!;
      let ax = 0;
      let ay = 0;
      for (let j = i + 1; j < n; j++) {
        const dx = xi - px[j]!;
        const dy = yi - py[j]!;
        const d = Math.max(1, Math.sqrt(dx * dx + dy * dy));
        const f = kk / d / d;
        ax += dx * f;
        ay += dy * f;
        dxs[j]! -= dx * f;
        dys[j]! -= dy * f;
      }
      dxs[i]! += ax;
      dys[i]! += ay;
    }
    for (const [a, b] of links) {
      const dx = px[a]! - px[b]!;
      const dy = py[a]! - py[b]!;
      const d = Math.max(1, Math.sqrt(dx * dx + dy * dy));
      const f = (d * d) / k / Math.max(1, Math.sqrt(Math.sqrt(Math.min(degree[a]!, degree[b]!))));
      dxs[a]! -= (dx / d) * f;
      dys[a]! -= (dy / d) * f;
      dxs[b]! += (dx / d) * f;
      dys[b]! += (dy / d) * f;
    }
    for (let i = 0; i < n; i++) {
      if (still[i]) continue;
      // A slight pull towards the centre keeps unconnected parts together.
      const ddx = dxs[i]! - px[i]! * 0.09;
      const ddy = dys[i]! - py[i]! * 0.09;
      const d = Math.max(0.01, Math.sqrt(ddx * ddx + ddy * ddy));
      // Nodes already shown barely move when adding.
      const step = Math.min(d, was[i] ? temp * 0.3 : temp);
      px[i]! += (ddx / d) * step;
      py[i]! += (ddy / d) * step;
    }
    temp *= 0.975;
  }
  for (let i = 0; i < n; i++) pos[i] = { x: px[i]!, y: py[i]! };
  nodes.forEach((e, i) => out.set(e.id, pos[i]!));
  return out;
}

const DOMINANT: RelKind[] = ["message", "call", "email", "place", "uses", "owns"];

export function GraphCanvas({ nodes, edges, selected, selectedEdge, fixed, layoutMode, sizeMode, fitSignal, resetSignal, titleOf, subtitleOf, onSelect, onSelectEdge, onExpand, onClear }: {
  nodes: RelEntity[];
  edges: RelEdge[];
  selected: string[];
  selectedEdge: string | null;
  fixed: Set<string>;
  layoutMode: LayoutMode;
  sizeMode: SizeMode;
  /** Increases on „Fit“. */
  fitSignal: number;
  /** Increases when the diagram starts over (discard positions). */
  resetSignal: number;
  titleOf: (e: RelEntity) => string;
  subtitleOf: (e: RelEntity) => string | null;
  onSelect: (id: string, additive: boolean) => void;
  onSelectEdge: (a: string, b: string) => void;
  onExpand: (id: string) => void;
  onClear: () => void;
}) {
  const svg = useRef<SVGSVGElement>(null);
  const positions = useRef(new Map<string, Pos>());
  const lastReset = useRef(resetSignal);
  const lastMode = useRef(layoutMode);
  const [pos, setPos] = useState(new Map<string, Pos>());
  const [view, setView] = useState<Transform>({ k: 1, x: 0, y: 0 });
  const [hover, setHover] = useState<string | null>(null);
  const moved = useRef(false);
  const userView = useRef(false);

  const ids = useMemo(() => nodes.map((e) => e.id).join("\u0000"), [nodes]);
  const edgeIds = useMemo(() => edges.map((e) => `${e.a}\u0000${e.b}`).join("\u0001"), [edges]);

  const fit = (p: Map<string, Pos>) => {
    const el = svg.current;
    if (!el || !p.size) return;
    const { width, height } = el.getBoundingClientRect();
    if (width < 10 || height < 10) return;
    let [x0, y0, x1, y1] = [Infinity, Infinity, -Infinity, -Infinity];
    for (const q of p.values()) {
      x0 = Math.min(x0, q.x);
      y0 = Math.min(y0, q.y);
      x1 = Math.max(x1, q.x);
      y1 = Math.max(y1, q.y);
    }
    // Margin for icons and labels; more at top and bottom (legend, hint line).
    const [w, h] = [x1 - x0 + 200, y1 - y0 + 150];
    const k = Math.min(1.25, Math.max(0.08, Math.min(width / w, (height - 70) / h)));
    setView({ k, x: width / 2 - ((x0 + x1) / 2) * k, y: (height - 60) / 2 - ((y0 + y1) / 2) * k });
    userView.current = false;
  };

  useLayoutEffect(() => {
    if (lastReset.current !== resetSignal || lastMode.current !== layoutMode) {
      if (lastReset.current !== resetSignal) positions.current = new Map();
      else positions.current = new Map([...positions.current].filter(([id]) => fixed.has(id)));
      lastReset.current = resetSignal;
      lastMode.current = layoutMode;
      userView.current = false;
    }
    const next = layout(nodes, edges, positions.current, fixed, layoutMode);
    positions.current = next;
    setPos(next);
    if (!userView.current) fit(next);
    // Only when the shown set changes, not on every new response with the same content.
  }, [ids, edgeIds, layoutMode, resetSignal]);

  useEffect(() => {
    if (fitSignal) fit(positions.current);
  }, [fitSignal]);

  // Canvas size changes (viewer expanded/collapsed): fit again as long as nobody has zoomed.
  useEffect(() => {
    const el = svg.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      if (!userView.current) fit(positions.current);
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const maxSize = Math.max(1, ...nodes.map((e) => (sizeMode === "degree" ? e.degree : e.weight)));
  const sizeOf = (e: RelEntity) => (sizeMode === "uniform" ? 50 : 42 + 26 * Math.sqrt((sizeMode === "degree" ? e.degree : e.weight) / maxSize));
  const maxEdge = Math.max(1, ...edges.map((e) => e.total));
  const byId = useMemo(() => new Map(nodes.map((e) => [e.id, e])), [nodes]);
  const shown = useMemo(() => {
    const m = new Map<string, number>();
    for (const e of edges) {
      if (!byId.has(e.a) || !byId.has(e.b)) continue;
      m.set(e.a, (m.get(e.a) ?? 0) + 1);
      m.set(e.b, (m.get(e.b) ?? 0) + 1);
    }
    return m;
  }, [edges, byId]);
  const focusId = selected.length === 1 && !selectedEdge ? selected[0]! : hover;
  const near = useMemo(() => {
    if (!focusId) return null;
    const s = new Set([focusId]);
    for (const e of edges) {
      if (e.a === focusId) s.add(e.b);
      if (e.b === focusId) s.add(e.a);
    }
    return s;
  }, [focusId, edges]);

  const point = (ev: PointerEvent | WheelEvent | MouseEvent): Pos => {
    const r = svg.current!.getBoundingClientRect();
    return { x: ev.clientX - r.left, y: ev.clientY - r.top };
  };

  const startPan = (ev: PointerEvent) => {
    if (ev.button !== 0) return;
    const start = point(ev);
    const v0 = view;
    moved.current = false;
    const move = (e: PointerEvent) => {
      const p = point(e);
      if (Math.hypot(p.x - start.x, p.y - start.y) > 3) moved.current = true;
      if (moved.current) {
        userView.current = true;
        setView({ k: v0.k, x: v0.x + p.x - start.x, y: v0.y + p.y - start.y });
      }
    };
    // A cancelled pointer (touch taken over by the browser) ends the pan without a click.
    const end = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", end);
    };
    const up = () => {
      end();
      if (!moved.current) onClear();
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", end);
  };

  const startDrag = (ev: PointerEvent, id: string) => {
    if (ev.button !== 0) return;
    ev.stopPropagation();
    const start = point(ev);
    const p0 = positions.current.get(id);
    if (!p0) return;
    const origin = { ...p0 };
    moved.current = false;
    const additive = ev.shiftKey || ev.ctrlKey || ev.metaKey;
    const move = (e: PointerEvent) => {
      const p = point(e);
      if (Math.hypot(p.x - start.x, p.y - start.y) > 4) moved.current = true;
      if (!moved.current) return;
      const next = new Map(positions.current);
      next.set(id, { x: origin.x + (p.x - start.x) / view.k, y: origin.y + (p.y - start.y) / view.k });
      positions.current = next;
      setPos(next);
    };
    const end = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", end);
    };
    const up = () => {
      end();
      if (!moved.current) onSelect(id, additive);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", end);
  };

  const zoom = (factor: number, at?: Pos) => {
    const el = svg.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    const c = at ?? { x: r.width / 2, y: r.height / 2 };
    userView.current = true;
    setView((v) => {
      const k = Math.min(4, Math.max(0.05, v.k * factor));
      return { k, x: c.x - ((c.x - v.x) / v.k) * k, y: c.y - ((c.y - v.y) / v.k) * k };
    });
  };

  // Current callbacks for the memoised scene (its events must not call stale versions).
  const act = useRef({ onSelectEdge, onExpand, startDrag });
  act.current = { onSelectEdge, onExpand, startDrag };

  const small = view.k < 0.4;
  // Labels stay readable when zooming out (same size on screen down to zoom 0.55).
  const fs = 11 / Math.min(1, Math.max(view.k, 0.55));

  return (
    <div className="rel-canvas">
      <svg
        ref={svg}
        className="rel-canvas__svg"
        role="img"
        aria-label={t("Relationship diagram – click selects, Shift+click selects several, double-click shows more connections")}
        onPointerDown={startPan}
        onWheel={(e) => {
          e.preventDefault();
          zoom(Math.exp(-e.deltaY * 0.0015), point(e));
        }}
      >
        <g transform={`translate(${view.x},${view.y}) scale(${view.k})`} style={{ ["--rel-fs" as string]: `${fs}px`, ["--rel-fs-small" as string]: `${fs * 0.9}px` }}>
          {/* Rebuild edges and nodes only when something about them changes: when panning the
              viewport only the group transform changes (otherwise everything on every mouse move). */}
          {useMemo(
            () => (
              <>
          {edges.map((e) => {
            const [a, b] = [pos.get(e.a), pos.get(e.b)];
            const [na, nb] = [byId.get(e.a), byId.get(e.b)];
            if (!a || !b || !na || !nb) return null;
            const key = edgeKey(e.a, e.b);
            const d = Math.max(1, Math.hypot(b.x - a.x, b.y - a.y));
            const [ux, uy] = [(b.x - a.x) / d, (b.y - a.y) / d];
            const [ra, rb] = [sizeOf(na) / 2 + 5, sizeOf(nb) / 2 + 5];
            if (d < ra + rb + 4) return null;
            const width = e.total ? 1.4 + 7 * Math.sqrt(e.total / maxEdge) : 1.4;
            const head = Math.max(9, width * 2.2);
            const [x1, y1, x2, y2] = [a.x + ux * ra, a.y + uy * ra, b.x - ux * rb, b.y - uy * rb];
            // The line ends before the arrowhead so that the tip stays sharp.
            const [lx1, ly1] = e.backward ? [x1 + ux * head * 0.8, y1 + uy * head * 0.8] : [x1, y1];
            const [lx2, ly2] = e.forward ? [x2 - ux * head * 0.8, y2 - uy * head * 0.8] : [x2, y2];
            const arrow = (x: number, y: number, dx: number, dy: number) => `${x},${y} ${x - dx * head - dy * head * 0.5},${y - dy * head + dx * head * 0.5} ${x - dx * head + dy * head * 0.5},${y - dy * head - dx * head * 0.5}`;
            const kind = DOMINANT.find((k) => e.kinds[k]) ?? "message";
            const on = selectedEdge === key;
            const dim = !on && focusId !== null && e.a !== focusId && e.b !== focusId;
            const showLabel = !small && d * view.k > 110;
            return (
              <g
                key={key}
                className={`rel-edge rel-edge--${kind}${e.enriched ? " rel-edge--enriched" : ""}${on ? " rel-edge--on" : ""}${dim ? " rel-edge--dim" : ""}`}
                onPointerDown={(ev) => ev.stopPropagation()}
                onClick={() => act.current.onSelectEdge(e.a, e.b)}
              >
                <title>{`${titleOf(na)} — ${titleOf(nb)}: ${edgeSummary(e)}`}</title>
                <line className="rel-edge__hit" x1={x1} y1={y1} x2={x2} y2={y2} />
                <line className="rel-edge__line" x1={lx1} y1={ly1} x2={lx2} y2={ly2} strokeWidth={width} />
                {e.forward ? <polygon className="rel-edge__head" points={arrow(x2, y2, ux, uy)} /> : null}
                {e.backward ? <polygon className="rel-edge__head" points={arrow(x1, y1, -ux, -uy)} /> : null}
                {/* Label: level, on a small plate in the middle of the edge, only the number; the full
                    text is the tooltip. Slanted labels ran over nodes and over each other. */}
                {showLabel && e.total ? (
                  <g className="rel-edge__plate" transform={`translate(${(x1 + x2) / 2},${(y1 + y2) / 2})`}>
                    <rect x={-(formatCount(e.total).length * fs * 0.6 + fs) / 2} y={-fs * 0.75} width={formatCount(e.total).length * fs * 0.6 + fs} height={fs * 1.5} rx={fs * 0.75} />
                    <text className="rel-edge__label" dy={fs * 0.32}>
                      {formatCount(e.total)}
                    </text>
                  </g>
                ) : null}
              </g>
            );
          })}
          {nodes.map((e) => {
            const p = pos.get(e.id);
            if (!p) return null;
            const s = sizeOf(e);
            const on = selected.includes(e.id);
            const dim = !on && near !== null && !near.has(e.id);
            const more = e.degree - (shown.get(e.id) ?? 0);
            const title = titleOf(e);
            const sub = subtitleOf(e);
            const cut = (x: string) => (x.length > 30 ? `${x.slice(0, 29)}…` : x);
            return (
              <g
                key={e.id}
                className={`rel-node rel-node--${e.type}${e.subtype === "user" ? " rel-node--user" : ""}${e.enriched ? " rel-node--enriched" : ""}${on ? " rel-node--on" : ""}${dim ? " rel-node--dim" : ""}`}
                transform={`translate(${p.x},${p.y})`}
                onPointerDown={(ev) => act.current.startDrag(ev, e.id)}
                onDblClick={(ev) => {
                  ev.stopPropagation();
                  act.current.onExpand(e.id);
                }}
                onPointerEnter={() => setHover(e.id)}
                onPointerLeave={() => setHover((h) => (h === e.id ? null : h))}
              >
                <title>{[title, sub, more > 0 ? t("{n} more connections", { n: formatCount(more) }) : null].filter(Boolean).join(" · ")}</title>
                {on ? e.type === "person" ? <circle className="rel-node__halo" r={s / 2 + 6} /> : <rect className="rel-node__halo" x={-s / 2 - 6} y={-s / 2 - 6} width={s + 12} height={s + 12} rx={12} /> : null}
                {e.type === "person" ? (
                  <circle className="rel-node__shape" r={s / 2} />
                ) : e.type === "place" ? (
                  <rect className="rel-node__shape" x={-s / 2.3} y={-s / 2.3} width={s / 1.15} height={s / 1.15} rx={6} transform="rotate(45)" />
                ) : (
                  <rect className="rel-node__shape" x={-s / 2} y={-s / 2} width={s} height={s} rx={7} />
                )}
                <path className="rel-node__icon" d={ICONS[iconOf(e)]} transform={`translate(${-s * 0.33},${-s * 0.33}) scale(${(s * 0.66) / 24})`} />
                {more > 0 && !small ? (
                  <g className="rel-node__more" transform={`translate(${s / 2 - 2},${-s / 2 + 2})`}>
                    <rect x={-4} y={-9} width={12 + String(more).length * 6.4} height={17} rx={8.5} />
                    <text x={2 + String(more).length * 3.2} y={3.5}>{`+${more}`}</text>
                  </g>
                ) : null}
                {e.pinned || fixed.has(e.id) ? <circle className={e.pinned ? "rel-node__pin rel-node__pin--curated" : "rel-node__pin"} cx={-s / 2 + 2} cy={-s / 2 + 2} r={5} /> : null}
                {!small || on ? (
                  <>
                    <text className="rel-node__label" y={s / 2 + 4 + fs}>
                      {cut(title)}
                    </text>
                    {sub ? (
                      <text className="rel-node__label rel-node__label--sub" y={s / 2 + 5 + fs * 2.1}>
                        {cut(sub)}
                      </text>
                    ) : null}
                  </>
                ) : null}
              </g>
            );
          })}
              </>
            ),
            [edges, nodes, pos, byId, shown, selected, selectedEdge, focusId, near, view.k, sizeMode, fixed, titleOf, subtitleOf]
          )}
        </g>
      </svg>
      <div className="rel-canvas__zoom" role="group" aria-label={t("Zoom")}>
        <button type="button" className="rel-canvas__zoom-button" title={t("Zoom in")} aria-label={t("Zoom in")} onClick={() => zoom(1.3)}>
          +
        </button>
        <button type="button" className="rel-canvas__zoom-button" title={t("Zoom out")} aria-label={t("Zoom out")} onClick={() => zoom(1 / 1.3)}>
          −
        </button>
      </div>
    </div>
  );
}
