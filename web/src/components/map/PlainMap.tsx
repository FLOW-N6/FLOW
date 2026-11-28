import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { GeoPoint } from "../../adapter";
import { formatTime } from "../../format";
import { t } from "../../i18n";
import { fitPoints, type MapViewProps } from "./types";

// Fallback without WebGL (ADR 0070): points on an empty canvas with a graticule, equidistant
// cylindrical projection around the map center. No base map.

type ViewBox = { cx: number; cy: number; scale: number };

function niceStep(deg: number): number {
  const steps = [0.0001, 0.0002, 0.0005, 0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1, 2, 5, 10, 20, 45];
  return steps.find((s) => s >= deg) ?? 90;
}

function fit(all: GeoPoint[], w: number, h: number): ViewBox {
  const points = fitPoints(all);
  if (!points.length) return { cx: 0.5, cy: 0.5, scale: Math.min(w, h) / 1.5 };
  let [minLat, maxLat, minLon, maxLon] = [Infinity, -Infinity, Infinity, -Infinity];
  for (const p of points) {
    minLat = Math.min(minLat, p.lat);
    maxLat = Math.max(maxLat, p.lat);
    minLon = Math.min(minLon, p.lon);
    maxLon = Math.max(maxLon, p.lon);
  }
  const cy = (minLat + maxLat) / 2;
  const k = Math.cos((cy * Math.PI) / 180) || 1;
  const spanX = Math.max((maxLon - minLon) * k, 0.002);
  const spanY = Math.max(maxLat - minLat, 0.002);
  return { cx: (minLon + maxLon) / 2, cy, scale: Math.min((w * 0.85) / spanX, (h * 0.85) / spanY) };
}

export function PlainMap({ points, colors, titles, selected, stops, place, picking, autoFit, onSelect, onPlace, onStop, onUserMove, ctl }: MapViewProps) {
  const holder = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ w: 600, h: 500 });
  const [view, setView] = useState<ViewBox>({ cx: 0.5, cy: 0.5, scale: 400 });
  const [drag, setDrag] = useState<{ x: number; y: number; v: ViewBox } | null>(null);

  useEffect(() => {
    if (autoFit) setView(fit(points, size.w, size.h));
  }, [points, size.w, size.h, autoFit]);

  useLayoutEffect(() => {
    const el = holder.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setSize({ w: Math.max(200, el.clientWidth), h: Math.max(200, el.clientHeight) }));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // Dragging: at most one new view per frame, not per pointer event.
  const frame = useRef(0);
  const pendingView = useRef<ViewBox | null>(null);
  const setViewSoon = (v: ViewBox) => {
    pendingView.current = v;
    if (frame.current) return;
    frame.current = window.requestAnimationFrame(() => {
      frame.current = 0;
      if (pendingView.current) setView(pendingView.current);
      pendingView.current = null;
    });
  };
  useEffect(() => () => window.cancelAnimationFrame(frame.current), []);

  const k = Math.cos((view.cy * Math.PI) / 180) || 1;
  const px = (lon: number) => (lon - view.cx) * view.scale * k + size.w / 2;
  const py = (lat: number) => (view.cy - lat) * view.scale + size.h / 2;
  const lonAt = (x: number) => (x - size.w / 2) / (view.scale * k) + view.cx;
  const latAt = (y: number) => view.cy - (y - size.h / 2) / view.scale;

  const step = niceStep(90 / view.scale);
  const grid: Array<{ kind: "lat" | "lon"; v: number }> = [];
  for (let v = Math.ceil(latAt(size.h) / step) * step; v <= latAt(0); v += step) grid.push({ kind: "lat", v });
  for (let v = Math.ceil(lonAt(0) / step) * step; v <= lonAt(size.w); v += step) grid.push({ kind: "lon", v });
  const digits = Math.max(0, -Math.floor(Math.log10(step)));

  const zoom = (factor: number, x = size.w / 2, y = size.h / 2) => {
    onUserMove();
    const lon = lonAt(x);
    const lat = latAt(y);
    const scale = Math.min(5e7, Math.max(2, view.scale * factor));
    const k2 = Math.cos((view.cy * Math.PI) / 180) || 1;
    setView({ scale, cx: lon - (x - size.w / 2) / (scale * k2), cy: lat + (y - size.h / 2) / scale });
  };
  ctl.current = {
    zoomIn: () => zoom(1.6),
    zoomOut: () => zoom(1 / 1.6),
    fit: () => setView(fit(points, size.w, size.h)),
    goTo: (lat, lon) => setView((v) => ({ ...v, cx: lon, cy: lat, scale: Math.max(v.scale, 20000) }))
  };
  const metersToPx = (m: number) => (m / 111_320) * view.scale;

  return (
    <div
      className={picking ? "geo-map__canvas wb-map wb-map--picking" : "geo-map__canvas wb-map"}
      ref={holder}
      onWheel={(e) => {
        e.preventDefault();
        const r = (e.currentTarget as HTMLDivElement).getBoundingClientRect();
        zoom(e.deltaY < 0 ? 1.25 : 0.8, e.clientX - r.left, e.clientY - r.top);
      }}
      onPointerDown={(e) => {
        if (picking) {
          const r = (e.currentTarget as HTMLDivElement).getBoundingClientRect();
          onPlace(latAt(e.clientY - r.top), lonAt(e.clientX - r.left));
          return;
        }
        if ((e.target as Element).closest("circle")) return;
        onUserMove();
        setDrag({ x: e.clientX, y: e.clientY, v: view });
        (e.currentTarget as HTMLDivElement).setPointerCapture(e.pointerId);
      }}
      onPointerMove={(e) => {
        if (!drag) return;
        const kk = Math.cos((drag.v.cy * Math.PI) / 180) || 1;
        setViewSoon({ ...drag.v, cx: drag.v.cx - (e.clientX - drag.x) / (drag.v.scale * kk), cy: drag.v.cy + (e.clientY - drag.y) / drag.v.scale });
      }}
      onPointerUp={() => setDrag(null)}
      onPointerCancel={() => setDrag(null)}
    >
      <svg
        width={size.w}
        height={size.h}
        role="img"
        aria-label={t("Map of locations")}
        onClick={(e) => {
          // One listener for all points instead of one per point.
          const id = (e.target as Element).closest?.("[data-point]")?.getAttribute("data-point");
          if (id) onSelect(Number(id));
        }}
      >
        {grid.map((g) =>
          g.kind === "lat" ? (
            <g key={`a${g.v}`}>
              <line className="wb-map__grid" x1={0} x2={size.w} y1={py(g.v)} y2={py(g.v)} />
              <text className="wb-map__label" x={4} y={py(g.v) - 3}>
                {g.v.toFixed(digits)}°
              </text>
            </g>
          ) : (
            <g key={`o${g.v}`}>
              <line className="wb-map__grid" y1={0} y2={size.h} x1={px(g.v)} x2={px(g.v)} />
              <text className="wb-map__label" x={px(g.v) + 3} y={size.h - 4}>
                {g.v.toFixed(digits)}°
              </text>
            </g>
          )
        )}
        {points.map((p, i) => {
          // Draw only points in the view: zoomed in, those are few of up to 20 000.
          const x = px(p.lon);
          const y = py(p.lat);
          if (x < -10 || y < -10 || x > size.w + 10 || y > size.h + 10) return null;
          return (
            <circle
              key={p.id}
              className={p.id === selected ? "wb-map__point wb-map__point--selected" : "wb-map__point"}
              cx={x}
              cy={y}
              r={p.id === selected ? 8 : 5.5}
              fill={colors.get(p.descriptionId)}
              data-point={p.id}
            >
              <title>{titles[i]}</title>
            </circle>
          );
        })}
        {(stops ?? []).map((s, i) => (
          <circle key={`s${i}`} className={s.kind === "slow" ? "wb-map__stop" : "wb-map__gap"} cx={px(s.lon)} cy={py(s.lat)} r={11} onClick={() => onStop(s)}>
            <title>{`${s.kind === "slow" ? t("Stop") : t("Gap")} · ${formatTime(s.from)} – ${formatTime(s.to)}`}</title>
          </circle>
        ))}
        {place ? (
          <g className="wb-map__place">
            <circle cx={px(place.lon)} cy={py(place.lat)} r={Math.max(6, metersToPx(place.radius))} />
            <line x1={px(place.lon) - 7} x2={px(place.lon) + 7} y1={py(place.lat)} y2={py(place.lat)} />
            <line y1={py(place.lat) - 7} y2={py(place.lat) + 7} x1={px(place.lon)} x2={px(place.lon)} />
          </g>
        ) : null}
      </svg>
      {!points.length ? <div className="wb-map__empty">{t("No coordinates in the current selection.")}</div> : null}
    </div>
  );
}
