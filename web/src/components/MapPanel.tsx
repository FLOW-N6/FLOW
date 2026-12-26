import { lazy, Suspense, useEffect, useMemo, useRef, useState } from "react";
import { api, type ArtifactDetail, type GeoCell, type GeoPoint, type MapStatus, type Query } from "../adapter";
import { formatBytes, formatCount, formatTime } from "../format";
import { useApp } from "../state";
import { cachedDetail, isAbort, loadDetail } from "../hooks";
import { t, tn, useLang } from "../i18n";
import { CollapseIcon, Icon } from "../icons";
import { OriginBlock } from "./RecordViewer";
import { MoreMenu, type MenuEntry } from "./Toolbar";
import { LayoutSwitch } from "./ViewerLayout";
import { GeoAnalysis, type Place } from "./GeoAnalysis";
import { PlainMap } from "./map/PlainMap";
import type { MapCtl } from "./map/types";
import { webglAvailable } from "../map/webgl";
import { Busy, LoadError } from "./Busy";
import type { BaseLayer } from "../map/style";
import { buildGeoJson, buildGpx, buildKml, buildKmz, download, type GeoExport, type Stop } from "../geo";

// Map of the locations (ADR 0070): base map built in (Natural Earth), from a local .pmtiles file or,
// on explicit choice, OpenStreetMap online through the server. Without WebGL: points on an empty
// canvas (PlainMap).

// MapLibre, the base map and its styles (~3 MB) load only when a map is opened, not with every page.
const GlMap = lazy(() => import("./map/GlMap").then((m) => ({ default: m.GlMap })));

const COLORS = ["#2563eb", "#dc2626", "#059669", "#d97706", "#7c3aed", "#db2777", "#0891b2", "#65a30d"];
const LAYER_KEY = "flown6-map-layer";

/** Offline choice of the base map, remembered per browser; `null` = automatic (detail map if set up). */
function storedLayer(): BaseLayer | null {
  try {
    const v = localStorage.getItem(LAYER_KEY);
    return v === "world" || v === "local" || v === "none" ? v : null;
  } catch {
    return null;
  }
}

function storeLayer(l: BaseLayer) {
  try {
    localStorage.setItem(LAYER_KEY, l);
  } catch {
    // private window: only for this page
  }
}

/** The online map is never remembered across reloads: each session decides anew to send map
 *  requests to the internet. Within the page it survives closing and reopening the map. */
let onlineThisPage = false;

/** Grid cell of about this many pixels for the server-side clusters (G1). */
const CELL_PX = 48;
/** MapLibre's world is 512 px wide at zoom 0. */
const cellDegrees = (zoom: number) => (360 / (512 * 2 ** zoom)) * CELL_PX;

/** Points of the shown area of a truncated selection: all of them (`cells` null) or, if still
 *  too many, grid cells over all of them. */
type ViewData = { key: string; points: GeoPoint[]; cells: GeoCell[] | null };

export function MapPanel({ query, selected, onSelect, onCollapse }: { query: Query; selected: number | null; onSelect: (id: number) => void; onCollapse: () => void }) {
  const { annotationVersion, countVersion, meta, toast, zone, theme } = useApp();
  const lang = useLang();
  const [points, setPoints] = useState<GeoPoint[]>([]);
  const [truncated, setTruncated] = useState(false);
  // Truncated (G1): the real number, the sample step and the cells over all points.
  const [total, setTotal] = useState<number | null>(null);
  const [sampleEvery, setSampleEvery] = useState<number | null>(null);
  const [baseCells, setBaseCells] = useState<GeoCell[] | null>(null);
  const [viewData, setViewData] = useState<ViewData | null>(null);
  const viewTimer = useRef<number | null>(null);
  const viewAbort = useRef<AbortController | null>(null);
  const [detail, setDetail] = useState<ArtifactDetail | null>(null);
  const [analysis, setAnalysis] = useState(false);
  const [stops, setStops] = useState<Stop[] | null>(null);
  const [place, setPlace] = useState<Place | null>(null);
  const [picking, setPicking] = useState(false);
  // As long as the view has not been changed by hand, always fit to all points.
  const [touched, setTouched] = useState(false);
  const ctl = useRef<MapCtl | null>(null);
  const [glOk, setGlOk] = useState(webglAvailable);
  const [status, setStatus] = useState<MapStatus | null>(null);
  const [chosen, setChosen] = useState<BaseLayer | null>(() => (onlineThisPage ? "osm" : storedLayer()));
  const [online, setOnline] = useState<boolean | "checking" | null>(onlineThisPage ? true : null);
  const [fileDialog, setFileDialog] = useState(false);
  const key = JSON.stringify(query);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  /** Bumped by "Try again". */
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let alive = true;
    const ac = new AbortController();
    setLoading(true);
    setError(null);
    api
      .locations(query, ac.signal)
      .then((r) => {
        if (!alive) return;
        setTouched(false);
        setPoints(r.points);
        setStops(null);
        setTruncated(!!r.totalIsLowerBound);
        setTotal(r.total ?? null);
        setSampleEvery(r.sampleEvery ?? null);
        setBaseCells(r.cells ?? null);
        setViewData(null);
        setLoading(false);
      })
      .catch((e: Error) => {
        if (!alive || isAbort(e)) return;
        // Nothing of the previous selection may stay: neither its cells nor its number.
        setPoints([]);
        setStops(null);
        setTruncated(false);
        setTotal(null);
        setSampleEvery(null);
        setBaseCells(null);
        setViewData(null);
        setLoading(false);
        setError(e.message);
      });
    return () => {
      alive = false;
      ac.abort();
    };
  }, [key, countVersion, attempt]);

  useEffect(() => {
    let alive = true;
    api.mapStatus?.()
      .then((s) => alive && setStatus(s))
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, []);

  // Through the shared detail cache; again after tags/comments (they are part of the detail).
  useEffect(() => {
    if (selected === null) {
      setDetail(null);
      return;
    }
    const hit = cachedDetail(selected, annotationVersion);
    if (hit) {
      setDetail(hit);
      return;
    }
    let alive = true;
    const { promise, release } = loadDetail(selected, annotationVersion);
    promise.then((d) => alive && setDetail(d)).catch(() => undefined);
    return () => {
      alive = false;
      release();
    };
  }, [selected, annotationVersion]);

  // The shown area of a truncated selection (G1): after moving or zooming, the server answers
  // with all points of the area or, if still too many, with its grid cells at this zoom.
  const onView = (bbox: [number, number, number, number], zoom: number) => {
    if (!truncated || !api.locations) return;
    if (viewTimer.current !== null) window.clearTimeout(viewTimer.current);
    viewTimer.current = window.setTimeout(() => {
      viewAbort.current?.abort();
      const ac = new AbortController();
      viewAbort.current = ac;
      const at = key;
      api
        .locations({ ...query, bbox: bbox.map((x) => x.toFixed(6)).join(","), cell: cellDegrees(zoom).toPrecision(4) }, ac.signal)
        .then((r) => setViewData({ key: at, points: r.totalIsLowerBound ? [] : r.points, cells: r.totalIsLowerBound ? (r.cells ?? []) : null }))
        .catch((e: Error) => {
          if (!isAbort(e)) console.warn("Map area:", e.message);
        });
    }, 250);
  };
  useEffect(
    () => () => {
      if (viewTimer.current !== null) window.clearTimeout(viewTimer.current);
      viewAbort.current?.abort();
    },
    []
  );
  const view = viewData?.key === key ? viewData : null;
  // On the WebGL map a truncated selection shows cells (or the area's points); the plain map
  // and the analysis keep the time-stratified sample.
  const gridded = truncated && glOk && !!baseCells;
  const mapPoints = gridded ? (view ? view.points : []) : points;
  const mapCells = gridded ? (view ? view.cells : baseCells) : null;

  // Positions of the device (G2): only these form tracks, stops, routes and meetings.
  const deviceIds = useMemo(() => new Set(meta.descriptions.filter((x) => x.views?.map?.subject === "device").map((x) => x.id)), [meta]);
  const trackPoints = useMemo(() => points.filter((p) => deviceIds.has(p.descriptionId)), [points, deviceIds]);

  const colors = useMemo(() => {
    const ids = [...new Set([...points, ...mapPoints].map((p) => p.descriptionId))].sort();
    return new Map(ids.map((id, i) => [id, COLORS[i % COLORS.length]]));
  }, [points, mapPoints]);
  // Tooltips per point once per selection, not on every pan or zoom (up to 20 000 points,
  // each with a date formatting and a lookup in the descriptions).
  const titles = useMemo(() => {
    const byId = new Map(meta.descriptions.map((x) => [x.id, x.title]));
    return mapPoints.map((p) => `${p.label ?? byId.get(p.descriptionId) ?? ""} · ${formatTime(p.time)} · ${p.lat.toFixed(5)}, ${p.lon.toFixed(5)}`);
  }, [mapPoints, meta, zone]);

  const local = status?.local ?? null;
  const localOk = !!local && !local.error;
  // Effective base map: a choice that is not available falls back to the world map.
  // The online map only after its connection check succeeded, never while "never go online" is set.
  const neverOnline = !!status?.neverOnline;
  const base: BaseLayer =
    chosen === "osm" ? (online === true && !neverOnline ? "osm" : "world") : chosen === "local" ? (localOk ? "local" : "world") : chosen ?? (localOk ? "local" : "world");

  const choose = (l: BaseLayer) => {
    setChosen(l);
    onlineThisPage = l === "osm";
    if (l !== "osm") storeLayer(l);
    // The connection is checked only when the online map is chosen (G13), not on opening the menu.
    if (l === "osm" && online !== true) checkOnline();
  };
  const setNeverOnline = (on: boolean) => {
    if (!api.setNeverOnline) return;
    api
      .setNeverOnline(on)
      .then((s) => {
        setStatus(s);
        if (on && chosen === "osm") choose("world");
      })
      .catch((e: Error) => toast(e.message));
  };
  const checkOnline = () => {
    if (!api.mapOnline || online === "checking" || neverOnline) return;
    if (typeof navigator !== "undefined" && navigator.onLine === false) {
      setOnline(false);
      return;
    }
    setOnline("checking");
    api
      .mapOnline()
      .then((r) => setOnline(r.osm))
      .catch(() => setOnline(false));
  };

  const sample = truncated && total !== null && sampleEvery ? { total, every: sampleEvery } : null;
  const exportData = (): GeoExport => ({
    name: meta.name,
    note: [
      t("FLOW · {n} locations · tracks, stops and gaps are derived · SHA-256 case file {sha}", { n: points.length, sha: meta.caseSha256 ?? "–" }),
      // The export says when it is not the whole selection (G1).
      sample ? t("TRUNCATED: {n} of {total} locations of the selection, every {k}th in time order", { n: points.length, total: sample.total, k: sample.every }) : "",
      t("tracks only from positions of the device")
    ]
      .filter(Boolean)
      .join(" · "),
    points,
    trackPoints,
    title: (id) => meta.descriptions.find((x) => x.id === id)?.title ?? id,
    stops: stops ?? undefined,
    place
  });
  const base_ = `${meta.name.replace(/[^\p{L}\p{N}._-]+/gu, "_")}-locations`;
  const pick = (ids: number[], lat: number, lon: number) => {
    if (ids.length) onSelect(ids[0]);
    setTouched(true);
    ctl.current?.goTo(lat, lon);
  };

  const sel = mapPoints.find((p) => p.id === selected) ?? points.find((p) => p.id === selected);
  // The selected record has coordinates but is not among the points shown (truncated selection).
  const selMissing = selected !== null && truncated && !mapPoints.some((p) => p.id === selected) && !!detail && detail.id === selected && !!meta.descriptions.find((x) => x.id === detail.descriptionId)?.views?.map;
  const d = detail ? meta.descriptions.find((x) => x.id === detail.descriptionId) : undefined;

  const baseLabel = !glOk
    ? t("No base map (no WebGL)")
    : base === "local"
      ? t("Detail map: {name}", { name: local?.name ?? "" })
      : base === "osm"
        ? t("OpenStreetMap (online)")
        : base === "none"
          ? t("No background")
          : t("World map (built-in)");
  const onlineLabel =
    online === "checking" ? t("OpenStreetMap (online) – checking connection …") : online === false ? t("OpenStreetMap (online) – no connection") : t("OpenStreetMap (online)");
  const baseEntries: MenuEntry[] = [
    { kind: "heading", label: t("Base map") },
    { kind: "item", label: t("World map (built-in)"), checked: base === "world", title: t("Countries, lakes, rivers and larger places; works offline"), onSelect: () => choose("world") },
    {
      kind: "item",
      label: local ? t("Detail map: {name}", { name: local.name ?? local.path }) : t("Detail map (no map file)"),
      checked: base === "local",
      disabled: !localOk,
      title: local?.error ? t("Map file not usable: {error}", { error: local.error }) : local ? local.path : t("No map file set up"),
      onSelect: () => choose("local")
    },
    ...(api.mapOnline && !neverOnline
      ? [
          {
            kind: "item" as const,
            label: onlineLabel,
            checked: base === "osm",
            disabled: online === "checking",
            title: t("Map tiles are loaded from openstreetmap.org through FLOW: the tile server sees which area is shown, not the case data. The connection is checked only when you choose this entry."),
            onSelect: () => choose("osm")
          }
        ]
      : []),
    { kind: "item", label: t("No background"), checked: base === "none", onSelect: () => choose("none") },
    ...(api.setNeverOnline && status?.persistent
      ? [
          {
            kind: "item" as const,
            label: t("Never go online"),
            checked: neverOnline,
            title: neverOnline ? t("The online map is switched off on this computer: no request leaves it. Click to allow it again.") : t("Switch the online map off on this computer: the entry is hidden and FLOW never contacts the tile server."),
            onSelect: () => setNeverOnline(!neverOnline)
          }
        ]
      : []),
    ...(api.setMapFile && status?.persistent ? [{ kind: "heading" as const, label: t("Detail map") }, { kind: "item" as const, label: t("Choose map file …"), onSelect: () => setFileDialog(true) }] : [])
  ];

  const viewProps = {
    points: mapPoints,
    cells: mapCells,
    onView,
    colors,
    titles,
    selected,
    stops,
    place,
    picking,
    // Fit to all points or cells, but not to the points of the shown area (that would move the
    // area again and again).
    autoFit: !touched && !(gridded && view),
    onSelect,
    onPlace: (lat: number, lon: number) => {
      setPlace({ lat, lon, radius: place?.radius ?? 200, label: t("Place") });
      setPicking(false);
    },
    onStop: (s: Stop) => pick(s.ids, s.lat, s.lon),
    onUserMove: () => setTouched(true),
    ctl
  };

  return (
    <div className="location-viewer">
      <div className="geo-map geo-map--compact">
        <div className="workspace-toolbar toolbar geo-map__toolbar" role="group" aria-label={t("Map toolbar")}>
          <div className="workspace-toolbar__cluster toolbar__where">
            <span className={base === "osm" && glOk ? "workspace-toolbar__pill workspace-toolbar__pill--online" : "workspace-toolbar__pill"} title={base === "osm" ? t("Map tiles are loaded from openstreetmap.org through FLOW: the tile server sees which area is shown, not the case data.") : baseLabel}>
              {baseLabel}
            </span>
          </div>
          <div className="toolbar__what">
            <div
              className="workspace-toolbar__summary"
              title={
                sample
                  ? t("More points than the map takes at once: the analysis and the exports use every {k}th point in time order; the map counts all points in clusters. Zoom in or narrow the filter to see every point.", { k: sample.every })
                  : tn(points.length, "{n} point", "{n} points", { n: formatCount(points.length) })
              }
            >
              {error !== null
                ? "–"
                : loading && !points.length
                ? t("Loading …")
                : sample
                ? t("{n} of {total} points · sample over time", { n: formatCount(points.length), total: formatCount(sample.total) })
                : tn(points.length, "{n} point", "{n} points", { n: formatCount(points.length) })}
              {truncated && !sample ? ` · ${t("truncated, narrow the filter")}` : null}
            </div>
          </div>
          <div className="workspace-toolbar__actions toolbar__do">
            {glOk ? <MoreMenu slot="view" label={t("Base map")} icon={<Icon name="basemap" />} entries={baseEntries} /> : null}
            <div className="toolbar__action" data-slot="view">
              <button type="button" className="workspace-toolbar__icon" aria-label={t("Zoom in")} title={t("Zoom in")} onClick={() => ctl.current?.zoomIn()}>
                +
              </button>
            </div>
            <div className="toolbar__action" data-slot="view">
              <button type="button" className="workspace-toolbar__icon" aria-label={t("Zoom out")} title={t("Zoom out")} onClick={() => ctl.current?.zoomOut()}>
                −
              </button>
            </div>
            <div className="toolbar__action" data-slot="view">
              <button
                type="button"
                className="workspace-toolbar__icon"
                aria-label={t("Zoom to all points")}
                title={t("Zoom to all points")}
                onClick={() => {
                  setTouched(false);
                  // Truncated: back to the cells of the whole selection, which the map then fits.
                  if (gridded && view) setViewData(null);
                  else ctl.current?.fit();
                }}
              >
                <Icon name="locations" />
              </button>
            </div>
            <div className="toolbar__action" data-slot="view">
              <button
                type="button"
                className={analysis ? "workspace-toolbar__icon workspace-toolbar__icon--active" : "workspace-toolbar__icon"}
                aria-pressed={analysis}
                aria-label={t("Analysis")}
                title={t("Analysis: stops, proximity to a place, daily routes")}
                onClick={() => setAnalysis(!analysis)}
              >
                <Icon name="activities" />
              </button>
            </div>
            <MoreMenu
              slot="export"
              label={t("Export locations")}
              icon={<Icon name="download" />}
              entries={[
                { kind: "heading", label: t("Export locations") },
                { kind: "item", label: "KML", disabled: !points.length, onSelect: () => download(`${base_}.kml`, buildKml(exportData()), "application/vnd.google-earth.kml+xml") },
                { kind: "item", label: "KMZ", disabled: !points.length, onSelect: () => download(`${base_}.kmz`, buildKmz(buildKml(exportData())), "application/vnd.google-earth.kmz") },
                { kind: "item", label: "GPX", disabled: !points.length, onSelect: () => download(`${base_}.gpx`, buildGpx(exportData()), "application/gpx+xml") },
                { kind: "item", label: "GeoJSON", disabled: !points.length, onSelect: () => download(`${base_}.geojson`, buildGeoJson(exportData()), "application/geo+json") }
              ]}
            />
            <div className="toolbar__action" data-slot="view">
              <LayoutSwitch className="workspace-toolbar__icon" />
              <button type="button" className="workspace-toolbar__icon" aria-label={t("Collapse map")} title={t("Collapse map")} onClick={onCollapse}>
                <CollapseIcon />
              </button>
            </div>
          </div>
        </div>
        <div className="geo-map__body">
          <div className="geo-map__canvas-wrap">
            {glOk ? (
              <Suspense fallback={<Busy label={t("Loading …")} />}>
                <GlMap {...viewProps} base={base} local={local} dark={theme === "dark"} lang={lang} onFail={() => setGlOk(false)} />
              </Suspense>
            ) : (
              <PlainMap {...viewProps} />
            )}
            <Busy variant="overlay" active={loading} />
            {error !== null ? <LoadError message={error} onRetry={() => setAttempt((n) => n + 1)} /> : null}
            {fileDialog && api.setMapFile ? (
              <MapFileDialog
                status={status}
                onClose={() => setFileDialog(false)}
                onSaved={(s) => {
                  setStatus(s);
                  setFileDialog(false);
                  if (s.local && !s.local.error) choose("local");
                }}
              />
            ) : null}
            {selMissing ? (
              <div className="wb-map__info" onPointerDown={(e) => e.stopPropagation()}>
                <span className="wb-map__note">{t("The selected record is not among the points shown: zoom in on its area or narrow the filter.")}</span>
              </div>
            ) : sel && detail && detail.id === sel.id ? (
              <div className="wb-map__info" onPointerDown={(e) => e.stopPropagation()}>
                <strong>
                  {sel.label ?? d?.title} · {formatTime(sel.time)} · {sel.lat.toFixed(6)}, {sel.lon.toFixed(6)}
                </strong>
                <OriginBlock path={detail.path} sourceSha256={detail.sourceSha256} d={d} detail={detail} />
              </div>
            ) : null}
          </div>
          {analysis ? <GeoAnalysis points={points} trackPoints={trackPoints} sample={sample} onPick={pick} stops={stops} setStops={setStops} place={place} setPlace={setPlace} picking={picking} setPicking={setPicking} /> : null}
        </div>
      </div>
    </div>
  );
}

/** Path of the `.pmtiles` file of the detail map; stored in the settings of this machine. */
function MapFileDialog({ status, onClose, onSaved }: { status: MapStatus | null; onClose: () => void; onSaved: (s: MapStatus) => void }) {
  const { toast } = useApp();
  const [path, setPath] = useState(status?.configured ?? "");
  const [busy, setBusy] = useState(false);
  const save = (p: string | null) => {
    if (!api.setMapFile) return;
    setBusy(true);
    api
      .setMapFile(p)
      .then(onSaved)
      .catch((e: Error) => toast(t("Could not set the map file: {error}", { error: e.message })))
      .finally(() => setBusy(false));
  };
  const local = status?.local;
  return (
    <div className="wb-map__dialog" role="dialog" aria-label={t("Detail map")} onPointerDown={(e) => e.stopPropagation()}>
      <strong>{t("Detail map")}</strong>
      <p>{t("A .pmtiles file with map tiles, e.g. an extract of OpenStreetMap for a country or region (Protomaps). FLOW reads it locally; nothing is loaded from the internet.")}</p>
      {local?.origin === "case" ? <p className="wb-map__dialog-note">{t("This case brings its own map ({name}); it takes precedence.", { name: local.name ?? "" })}</p> : null}
      {local && local.origin === "settings" && !local.error ? (
        <p className="wb-map__dialog-note">
          {t("In use: {name} · {size} · zoom {min}–{max}", { name: local.name ?? "", size: formatBytes(local.size ?? 0), min: local.minZoom ?? 0, max: local.maxZoom ?? 0 })}
        </p>
      ) : null}
      <label className="wb-map__dialog-field">
        <span>{t("Path of the map file")}</span>
        <input
          type="text"
          value={path}
          placeholder={t("e.g. D:\\Maps\\switzerland.pmtiles")}
          spellcheck={false}
          onInput={(e) => setPath((e.target as HTMLInputElement).value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && path.trim()) save(path.trim());
            if (e.key === "Escape") onClose();
          }}
        />
      </label>
      <div className="wb-map__dialog-actions">
        {status?.configured ? (
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={busy} onClick={() => save(null)}>
            {t("Remove")}
          </button>
        ) : null}
        <span className="wb-map__dialog-spacer" />
        <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={busy} onClick={onClose}>
          {t("Cancel")}
        </button>
        <button type="button" className="ui-button ui-button--primary ui-button--sm" disabled={busy || !path.trim()} onClick={() => save(path.trim())}>
          {t("Use")}
        </button>
      </div>
    </div>
  );
}
