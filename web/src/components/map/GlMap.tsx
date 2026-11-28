import { useEffect, useRef, useState } from "react";
import type { FeatureCollection, Polygon } from "geojson";
import type { GeoJSONSource, Map as MlMap, MapLayerMouseEvent, Popup } from "maplibre-gl";
import { formatCount, formatTime } from "../../format";
import { getLang, t, tn } from "../../i18n";
import { gl } from "../../map/gl";
import { buildStyle, COUNT_FONT, type BaseLayer, type LocalMap } from "../../map/style";
import type { Place } from "../GeoAnalysis";
import { fitPoints, type MapViewProps } from "./types";

// Map with a base map (ADR 0070): MapLibre GL, Web Mercator. The case data (points, stops, place)
// are overlay layers on top of the chosen base map and are added again after every style change.

type Props = MapViewProps & {
  base: BaseLayer;
  local: LocalMap | null;
  dark: boolean;
  lang: string;
  /** WebGL could not be started: the panel switches to the plain map. */
  onFail(): void;
};

const EMPTY: FeatureCollection = { type: "FeatureCollection", features: [] };

/** Points closer than this (px) form a cluster up to `CLUSTER_MAX_ZOOM`; beyond it every point is
 *  drawn, and points on top of each other are offered in a chooser on click (G15). */
const CLUSTER_RADIUS = 36;
const CLUSTER_MAX_ZOOM = 15;
/** Points under the click within this many pixels count as "on top of each other". */
const HIT_PX = 5;

/** Short count for a cluster or cell label ("12K"). */
function compact(n: number): string {
  try {
    return new Intl.NumberFormat(getLang(), { notation: "compact", maximumFractionDigits: 1 }).format(n);
  } catch {
    return String(n);
  }
}

/** Several points under one click: the list to choose from, at the click position. */
type Choice = { x: number; y: number; items: Array<{ id: number; i: number }> };

function circle(p: Place): Polygon {
  const ring: number[][] = [];
  const dLat = p.radius / 111_320;
  const dLon = dLat / (Math.cos((p.lat * Math.PI) / 180) || 1e-6);
  for (let i = 0; i <= 64; i++) {
    const a = (i / 64) * 2 * Math.PI;
    ring.push([p.lon + dLon * Math.cos(a), p.lat + dLat * Math.sin(a)]);
  }
  return { type: "Polygon", coordinates: [ring] };
}

function cssColor(name: string, fallback: string): string {
  const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  // MapLibre understands plain CSS colors, not `var()` or `color-mix()`.
  return v && !/var\(|color-mix/.test(v) ? v : fallback;
}

export function GlMap(props: Props) {
  const holder = useRef<HTMLDivElement>(null);
  const map = useRef<MlMap | null>(null);
  const loaded = useRef(false);
  const latest = useRef(props);
  latest.current = props;
  const popup = useRef<Popup | null>(null);
  const [choice, setChoice] = useState<Choice | null>(null);

  const pointsData = (): FeatureCollection => {
    const { points, colors } = latest.current;
    return {
      type: "FeatureCollection",
      features: points.map((p, i) => ({ type: "Feature", id: p.id, properties: { id: p.id, i, c: colors.get(p.descriptionId) ?? "#2563eb" }, geometry: { type: "Point", coordinates: [p.lon, p.lat] } }))
    };
  };
  const selectedData = (): FeatureCollection => {
    const { points, selected } = latest.current;
    const p = selected === null ? undefined : points.find((x) => x.id === selected);
    return p ? { type: "FeatureCollection", features: [{ type: "Feature", properties: {}, geometry: { type: "Point", coordinates: [p.lon, p.lat] } }] } : EMPTY;
  };
  const cellsData = (): FeatureCollection => ({
    type: "FeatureCollection",
    features: (latest.current.cells ?? []).map((c, i) => ({ type: "Feature", properties: { i, n: c.count, label: compact(c.count) }, geometry: { type: "Point", coordinates: [c.lon, c.lat] } }))
  });
  const stopsData = (): FeatureCollection => ({
    type: "FeatureCollection",
    features: (latest.current.stops ?? []).map((s, i) => ({ type: "Feature", properties: { i, k: s.kind }, geometry: { type: "Point", coordinates: [s.lon, s.lat] } }))
  });
  const placeData = (): FeatureCollection => {
    const p = latest.current.place;
    return p ? { type: "FeatureCollection", features: [{ type: "Feature", properties: {}, geometry: circle(p) }] } : EMPTY;
  };

  /** Case layers on top of the base map. */
  const addOverlays = (m: MlMap) => {
    const dark = latest.current.dark;
    const accent = cssColor("--accent", dark ? "#8ab4f8" : "#1d4ed8");
    const ring = dark ? "#111316" : "#ffffff";
    const warn = cssColor("--warning", "#d97706");
    m.addSource("flow-place", { type: "geojson", data: placeData() });
    // Clustered (G15): dense areas show one circle with the count; a click zooms in.
    m.addSource("flow-points", { type: "geojson", data: pointsData(), cluster: true, clusterRadius: CLUSTER_RADIUS, clusterMaxZoom: CLUSTER_MAX_ZOOM });
    m.addSource("flow-cells", { type: "geojson", data: cellsData() });
    m.addSource("flow-selected", { type: "geojson", data: selectedData() });
    m.addSource("flow-stops", { type: "geojson", data: stopsData() });
    m.addLayer({ id: "flow-place-fill", type: "fill", source: "flow-place", paint: { "fill-color": accent, "fill-opacity": 0.12 } });
    m.addLayer({ id: "flow-place-line", type: "line", source: "flow-place", paint: { "line-color": accent, "line-width": 1.5 } });
    const count = (id: string, source: string, field: unknown[]) =>
      m.addLayer({
        id,
        type: "symbol",
        source,
        filter: id === "flow-cluster-count" ? ["has", "point_count"] : ["all"],
        layout: { "text-field": field as never, "text-font": COUNT_FONT, "text-size": 11, "text-allow-overlap": true },
        paint: { "text-color": dark ? "#111316" : "#ffffff", "text-halo-color": accent, "text-halo-width": 0.5 }
      });
    // Grid cells of a truncated selection (server-side clustering, G1): size grows with the count.
    m.addLayer({
      id: "flow-cells",
      type: "circle",
      source: "flow-cells",
      paint: {
        "circle-color": accent,
        "circle-opacity": 0.78,
        "circle-radius": ["interpolate", ["linear"], ["sqrt", ["get", "n"]], 1, 9, 30, 18, 300, 30],
        "circle-stroke-color": ring,
        "circle-stroke-width": 1.5
      }
    });
    count("flow-cell-count", "flow-cells", ["get", "label"]);
    m.addLayer({
      id: "flow-clusters",
      type: "circle",
      source: "flow-points",
      filter: ["has", "point_count"],
      paint: {
        "circle-color": accent,
        "circle-opacity": 0.85,
        "circle-radius": ["interpolate", ["linear"], ["sqrt", ["get", "point_count"]], 1, 10, 10, 15, 100, 24],
        "circle-stroke-color": ring,
        "circle-stroke-width": 1.5
      }
    });
    count("flow-cluster-count", "flow-points", ["get", "point_count_abbreviated"]);
    m.addLayer({
      id: "flow-points",
      type: "circle",
      source: "flow-points",
      filter: ["!", ["has", "point_count"]],
      paint: {
        "circle-color": ["get", "c"],
        "circle-radius": ["interpolate", ["linear"], ["zoom"], 2, 4, 12, 6, 18, 7],
        "circle-stroke-color": ring,
        "circle-stroke-width": 1.5,
        "circle-opacity": 0.92
      }
    });
    m.addLayer({ id: "flow-stops", type: "circle", source: "flow-stops", paint: { "circle-radius": 11, "circle-color": "rgba(0,0,0,0)", "circle-stroke-width": ["case", ["==", ["get", "k"], "slow"], 2.5, 2], "circle-stroke-color": ["case", ["==", ["get", "k"], "slow"], warn, dark ? "#9aa0a8" : "#5f6670"] } });
    m.addLayer({ id: "flow-selected", type: "circle", source: "flow-selected", paint: { "circle-radius": 9, "circle-color": "rgba(0,0,0,0)", "circle-stroke-color": dark ? "#ffffff" : "#111316", "circle-stroke-width": 3 } });
  };

  const fitAll = (animate: boolean) => {
    const m = map.current;
    const pts = fitPoints(latest.current.points);
    const cells = latest.current.cells ?? [];
    if (!m || (!pts.length && !cells.length)) return;
    let [w, s, e, n] = [Infinity, Infinity, -Infinity, -Infinity];
    for (const p of pts) {
      w = Math.min(w, p.lon);
      e = Math.max(e, p.lon);
      s = Math.min(s, p.lat);
      n = Math.max(n, p.lat);
    }
    for (const c of cells) {
      w = Math.min(w, c.bounds[0]);
      s = Math.min(s, c.bounds[1]);
      e = Math.max(e, c.bounds[2]);
      n = Math.max(n, c.bounds[3]);
    }
    m.fitBounds(
      [
        [w, s],
        [e, n]
      ],
      { padding: 48, maxZoom: 16, animate }
    );
  };

  // Create once.
  useEffect(() => {
    const el = holder.current;
    if (!el) return;
    let m: MlMap;
    try {
      const ml = gl();
      const p = latest.current;
      m = new ml.Map({
        container: el,
        style: buildStyle(p.base, p.local, p.dark, p.lang),
        attributionControl: { compact: true },
        dragRotate: false,
        pitchWithRotate: false,
        touchPitch: false,
        maxPitch: 0,
        center: [0, 20],
        zoom: 1,
        fadeDuration: 0
      });
      m.touchZoomRotate.disableRotation();
      m.keyboard.disableRotation();
      m.addControl(new ml.ScaleControl({ unit: "metric" }), "bottom-left");
      popup.current = new ml.Popup({ closeButton: false, closeOnClick: false, className: "wb-map__popup", offset: 10 });
    } catch (e) {
      console.warn("Map could not be started", e);
      props.onFail();
      return;
    }
    map.current = m;
    // Icons of a style that are not bundled (sprites): an empty image instead of a warning per tile.
    m.on("styleimagemissing", (e) => {
      if (!m.hasImage(e.id)) m.addImage(e.id, { width: 1, height: 1, data: new Uint8Array(4) });
    });
    m.on("style.load", () => {
      addOverlays(m);
      if (!loaded.current) {
        loaded.current = true;
        if (latest.current.autoFit) fitAll(false);
      }
    });
    m.on("movestart", (e) => {
      setChoice(null);
      if ((e as { originalEvent?: unknown }).originalEvent) latest.current.onUserMove();
    });
    // The shown area, for the cells and points of a truncated selection (G1).
    const reportView = () => {
      const b = m.getBounds();
      const wrap = (x: number) => ((((x + 180) % 360) + 360) % 360) - 180;
      const wide = b.getEast() - b.getWest() >= 360;
      const box: [number, number, number, number] = wide
        ? [-180, Math.max(-90, b.getSouth()), 180, Math.min(90, b.getNorth())]
        : [wrap(b.getWest()), Math.max(-90, b.getSouth()), wrap(b.getEast()), Math.min(90, b.getNorth())];
      latest.current.onView?.(box, m.getZoom());
    };
    m.on("moveend", reportView);
    m.once("load", reportView);
    m.on("error", (e) => {
      // Tiles that fail (no connection, damaged file) are left empty; the rest of the map works.
      const err = (e as unknown as { error?: { message?: string } }).error;
      if (err) console.warn("Map:", err.message);
    });
    m.on("click", (e) => {
      if (latest.current.picking) latest.current.onPlace(e.lngLat.lat, e.lngLat.lng);
    });
    m.on("click", "flow-points", (e: MapLayerMouseEvent) => {
      if (latest.current.picking) return;
      // Every point under the click, not only the top one: several on top of each other are
      // offered in a chooser (G15).
      const box: [[number, number], [number, number]] = [
        [e.point.x - HIT_PX, e.point.y - HIT_PX],
        [e.point.x + HIT_PX, e.point.y + HIT_PX]
      ];
      const seen = new Set<number>();
      const items: Choice["items"] = [];
      for (const f of m.queryRenderedFeatures(box, { layers: ["flow-points"] })) {
        const id = f.properties?.id;
        const i = f.properties?.i;
        if (typeof id === "number" && typeof i === "number" && !seen.has(id)) {
          seen.add(id);
          items.push({ id, i });
        }
      }
      if (items.length > 1) {
        popup.current?.remove();
        setChoice({ x: e.point.x, y: e.point.y, items: items.sort((a, b) => a.i - b.i) });
      } else if (items.length === 1) latest.current.onSelect(items[0].id);
    });
    m.on("click", "flow-clusters", (e: MapLayerMouseEvent) => {
      if (latest.current.picking) return;
      const f = e.features?.[0];
      const id = f?.properties?.cluster_id;
      const src = m.getSource("flow-points") as GeoJSONSource | undefined;
      if (typeof id !== "number" || !src || f?.geometry.type !== "Point") return;
      const [lon, lat] = f.geometry.coordinates;
      void src.getClusterExpansionZoom(id).then((zoom) => m.easeTo({ center: [lon, lat], zoom: Math.min(zoom, 22) }));
    });
    m.on("click", "flow-cells", (e: MapLayerMouseEvent) => {
      if (latest.current.picking) return;
      const i = e.features?.[0]?.properties?.i;
      const c = typeof i === "number" ? latest.current.cells?.[i] : undefined;
      if (!c) return;
      const [w, s, east, n] = c.bounds;
      if (east - w < 1e-6 && n - s < 1e-6) m.easeTo({ center: [w, s], zoom: Math.min(m.getZoom() + 3, 18) });
      else m.fitBounds([[w, s], [east, n]], { padding: 48, maxZoom: 18 });
    });
    m.on("click", "flow-stops", (e: MapLayerMouseEvent) => {
      if (latest.current.picking) return;
      const i = e.features?.[0]?.properties?.i;
      const s = typeof i === "number" ? latest.current.stops?.[i] : undefined;
      if (s) latest.current.onStop(s);
    });
    const hover = (layer: "flow-points" | "flow-stops" | "flow-clusters" | "flow-cells") => {
      m.on("mousemove", layer, (e: MapLayerMouseEvent) => {
        const f = e.features?.[0];
        if (!f) return;
        if (!latest.current.picking) m.getCanvas().style.cursor = "pointer";
        const i = f.properties?.i as number;
        let text = "";
        if (layer === "flow-points") text = latest.current.titles[i] ?? "";
        else if (layer === "flow-clusters") {
          const n = Number(f.properties?.point_count ?? 0);
          text = `${tn(n, "{n} point", "{n} points", { n: formatCount(n) })} · ${t("click to zoom in")}`;
        } else if (layer === "flow-cells") {
          const c = latest.current.cells?.[i];
          if (c) text = `${tn(c.count, "{n} point", "{n} points", { n: formatCount(c.count) })}${c.from !== null ? ` · ${formatTime(c.from)} – ${formatTime(c.to)}` : ""} · ${t("click to zoom in")}`;
        } else {
          const s = latest.current.stops?.[i];
          if (s) text = `${s.kind === "slow" ? t("Stop") : t("Gap")} · ${formatTime(s.from)} – ${formatTime(s.to)}`;
        }
        popup.current?.setLngLat(e.lngLat).setText(text).addTo(m);
      });
      m.on("mouseleave", layer, () => {
        m.getCanvas().style.cursor = latest.current.picking ? "crosshair" : "";
        popup.current?.remove();
      });
    };
    hover("flow-points");
    hover("flow-stops");
    hover("flow-clusters");
    hover("flow-cells");
    const ro = new ResizeObserver(() => m.resize());
    ro.observe(el);
    return () => {
      ro.disconnect();
      popup.current?.remove();
      m.remove();
      map.current = null;
      loaded.current = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Base map: a new style; the overlays follow in `style.load`.
  const styleKey = `${props.base}|${props.local?.path ?? ""}|${props.local?.version ?? ""}|${props.dark}|${props.lang}`;
  const firstStyle = useRef(styleKey);
  useEffect(() => {
    const m = map.current;
    if (!m || styleKey === firstStyle.current) return;
    firstStyle.current = styleKey;
    m.setStyle(buildStyle(props.base, props.local, props.dark, props.lang), { diff: false });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [styleKey]);

  const setData = (id: string, data: () => FeatureCollection) => {
    const src = map.current?.getSource(id) as GeoJSONSource | undefined;
    src?.setData(data());
  };
  useEffect(() => {
    setData("flow-points", pointsData);
    setData("flow-selected", selectedData);
    setChoice(null);
    if (loaded.current && props.autoFit) fitAll(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.points, props.colors]);
  useEffect(() => {
    setData("flow-cells", cellsData);
    if (loaded.current && props.autoFit && !props.points.length) fitAll(true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.cells]);
  useEffect(() => setData("flow-selected", selectedData), [props.selected]);
  useEffect(() => setData("flow-stops", stopsData), [props.stops]);
  useEffect(() => setData("flow-place", placeData), [props.place]);
  useEffect(() => {
    const m = map.current;
    if (m) m.getCanvas().style.cursor = props.picking ? "crosshair" : "";
  }, [props.picking]);

  props.ctl.current = {
    zoomIn: () => map.current?.zoomIn(),
    zoomOut: () => map.current?.zoomOut(),
    fit: () => fitAll(true),
    goTo: (lat, lon) => {
      const m = map.current;
      if (m) m.easeTo({ center: [lon, lat], zoom: Math.max(m.getZoom(), 15) });
    }
  };

  return (
    <div className={props.picking ? "geo-map__canvas wb-map wb-map--gl wb-map--picking" : "geo-map__canvas wb-map wb-map--gl"}>
      {/* MapLibre owns this element's children; overlays of the panel are its siblings. */}
      <div className="wb-map__gl" ref={holder} role="region" aria-label={t("Map of locations")} />
      {!props.points.length && !props.cells?.length ? <div className="wb-map__empty wb-map__empty--overlay">{t("No coordinates in the current selection.")}</div> : null}
      {choice ? (
        <div className="wb-map__choice" role="listbox" aria-label={t("Points at this place")} style={{ left: choice.x, top: choice.y }} onPointerDown={(e) => e.stopPropagation()} onKeyDown={(e) => e.key === "Escape" && setChoice(null)}>
          <div className="wb-map__choice-head">
            {tn(choice.items.length, "{n} point at this place", "{n} points at this place", { n: formatCount(choice.items.length) })}
            <button type="button" className="wb-map__choice-close" aria-label={t("Close")} onClick={() => setChoice(null)}>
              ✕
            </button>
          </div>
          <ul>
            {choice.items.slice(0, 200).map((x) => (
              <li key={x.id}>
                <button
                  type="button"
                  role="option"
                  aria-selected={props.selected === x.id}
                  className={props.selected === x.id ? "wb-map__choice-item wb-map__choice-item--active" : "wb-map__choice-item"}
                  onClick={() => latest.current.onSelect(x.id)}
                >
                  {props.titles[x.i] ?? String(x.id)}
                </button>
              </li>
            ))}
          </ul>
        </div>
      ) : null}
    </div>
  );
}
