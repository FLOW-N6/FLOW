// MapLibre styles of the viewer map (ADR 0070): built-in world map, local detail map (PMTiles via
// the server), OpenStreetMap (online, via the server) or no background. All sources are on the
// own origin; nothing is fetched from elsewhere.

import { layers as protomapsLayers, namedFlavor, language_script_pairs } from "@protomaps/basemaps";
import type { FilterSpecification, LayerSpecification, SourceSpecification, StyleSpecification } from "maplibre-gl";
import { basemap } from "./basemap";
import { BASE } from "../base";

export type BaseLayer = "world" | "local" | "osm" | "none";

/** Detail map as reported by `/api/map/status`. */
export type LocalMap = {
  path: string;
  name?: string;
  origin: "case" | "settings";
  size?: number;
  kind?: "vector" | "raster" | "unknown";
  format?: string;
  minZoom?: number;
  maxZoom?: number;
  bounds?: [number, number, number, number];
  schema?: "protomaps" | "openmaptiles" | "other" | "raster";
  vectorLayers?: string[];
  attribution?: string | null;
  version?: string;
  error?: string;
};

type Palette = { ocean: string; land: string; border: string; river: string; text: string; halo: string; none: string; city: string };

const LIGHT: Palette = { ocean: "#cddfeb", land: "#f4f2ed", border: "#b9b3a8", river: "#a8c5da", text: "#4f545b", halo: "#ffffff", none: "#eceef1", city: "#6b7078" };
const DARK: Palette = { ocean: "#1a2530", land: "#2a2d31", border: "#50545a", river: "#2e4a60", text: "#c2c6cc", halo: "#17191c", none: "#1f2226", city: "#9aa0a8" };

const FONT = ["Inter Regular"];
const FONT_BOLD = ["Inter SemiBold"];
/** Font of the counts on clusters and grid cells of the case layers. */
export const COUNT_FONT = FONT_BOLD;

const origin = () => window.location.origin + BASE;
/** Layers built from shared parts: the expression types of the spec are too narrow for spreads. */
const L = (x: unknown) => x as LayerSpecification;

/**
 * Zoom level from which a regional detail map (a country extract) is drawn. Below it the world
 * map shows: the extract's low-zoom tiles cover far more than the extract itself (a zoom-2 tile
 * spans a quarter of the world) and would draw a hard-edged rectangle of half a continent.
 */
const REGIONAL_FROM = 6;

/** Is the detail map an extract of a region rather than (almost) the whole world? */
const regional = (local: LocalMap) => !!local.bounds && local.bounds[2] - local.bounds[0] < 300;

/**
 * Natural Earth layers; under a detail map that brings its own labels, the world map's labels
 * end at `labelsUntil` (the zoom where the detail map takes over; 0 = none).
 */
function worldLayers(p: Palette, labelsUntil = 24): LayerSpecification[] {
  const labels = labelsUntil > 0;
  const out: LayerSpecification[] = [
    { id: "ne-land", type: "fill", source: "ne-countries", paint: { "fill-color": p.land } },
    { id: "ne-lakes", type: "fill", source: "ne-lakes", paint: { "fill-color": p.ocean } },
    { id: "ne-rivers", type: "line", source: "ne-rivers", minzoom: 3, paint: { "line-color": p.river, "line-width": ["interpolate", ["linear"], ["zoom"], 3, 0.5, 8, 1.6] } },
    { id: "ne-borders", type: "line", source: "ne-countries", paint: { "line-color": p.border, "line-width": ["interpolate", ["linear"], ["zoom"], 1, 0.4, 8, 1.4] } }
  ];
  if (!labels) return out;
  const text = (size: number[]) => ({
    "text-font": FONT,
    "text-size": ["interpolate", ["linear"], ["zoom"], ...size],
    "text-field": ["get", "n"],
    "text-max-width": 8
  });
  const paint = { "text-color": p.text, "text-halo-color": p.halo, "text-halo-width": 1.4 };
  out.push(
    L({ id: "ne-country-labels", type: "symbol", source: "ne-labels", maxzoom: 8, filter: ["<=", ["get", "r"], 2], layout: { ...text([1, 10, 6, 14]), "text-font": FONT_BOLD, "text-transform": "uppercase", "text-letter-spacing": 0.08, "symbol-sort-key": ["get", "r"] }, paint: { ...paint, "text-color": p.city } }),
    L({ id: "ne-country-labels-small", type: "symbol", source: "ne-labels", minzoom: 3.5, maxzoom: 8, filter: [">", ["get", "r"], 2], layout: { ...text([3, 9, 8, 12]), "text-font": FONT_BOLD, "text-transform": "uppercase", "text-letter-spacing": 0.06 }, paint: { ...paint, "text-color": p.city } })
  );
  const places = (id: string, filter: unknown, minzoom: number, size: number[]): LayerSpecification[] => [
    L({ id: `${id}-dot`, type: "circle", source: "ne-places", minzoom, filter, paint: { "circle-radius": 2.4, "circle-color": p.city, "circle-stroke-color": p.halo, "circle-stroke-width": 1 } }),
    L({
      id,
      type: "symbol",
      source: "ne-places",
      minzoom,
      filter,
      layout: { ...text(size), "text-anchor": "left", "text-offset": [0.5, 0], "text-optional": true, "symbol-sort-key": ["-", 0, ["get", "p"]] },
      paint
    })
  ];
  out.push(...places("ne-places-major", ["<=", ["get", "r"], 2], 3, [3, 11, 8, 15]), ...places("ne-places-mid", ["all", [">", ["get", "r"], 2], ["<=", ["get", "r"], 4]], 5, [5, 10.5, 9, 13]), ...places("ne-places-minor", [">", ["get", "r"], 4], 7, [7, 10, 10, 12]));
  if (labelsUntil >= 24) return out;
  return out
    .map((l) => (l.type === "symbol" || l.id.endsWith("-dot") ? { ...l, maxzoom: Math.min(l.maxzoom ?? 24, labelsUntil) } : l))
    .filter((l) => (l.minzoom ?? 0) < (l.maxzoom ?? 24));
}

function worldSources(): Record<string, SourceSpecification> {
  const b = basemap();
  const g = (data: unknown, attribution?: string): SourceSpecification => ({ type: "geojson", data: data as never, attribution, tolerance: 0.5 } as SourceSpecification);
  return {
    "ne-countries": g(b.countries, b.attribution),
    "ne-lakes": g(b.lakes),
    "ne-rivers": g(b.rivers),
    "ne-labels": g(b.labels),
    "ne-places": g(b.places)
  };
}

function protomapsLang(lang: string): string {
  const l = lang.toLowerCase();
  if (l === "zh" || l.startsWith("zh-")) return /hant|tw|hk/.test(l) ? "zh-Hant" : "zh-Hans";
  return language_script_pairs.some((p) => p.lang === l) ? l : "en";
}

/** Protomaps basemap style with the viewer's font; layers that need a sprite are left out. */
function protomaps(source: string, p: Palette, dark: boolean, lang: string): LayerSpecification[] {
  // Land and water in the world map's colors, so the edge of an extract does not stand out.
  const flavor = { ...namedFlavor(dark ? "dark" : "light"), earth: p.land, water: p.ocean, regular: "Inter Regular", bold: "Inter SemiBold", italic: "Inter Italic" };
  return protomapsLayers(source, flavor, { lang: protomapsLang(lang) })
    // Own background: the world map underneath stays visible outside the extract.
    .filter((l) => !["background", "roads_oneway", "roads_shields", "pois"].includes(l.id))
    .map((l) => {
      if (l.type !== "symbol" || !l.layout || !("icon-image" in l.layout)) return l;
      const layout = { ...l.layout } as Record<string, unknown>;
      delete layout["icon-image"];
      return { ...l, layout } as LayerSpecification;
    });
}

// `geometry-type` reports multi-geometries as such (MultiPolygon, MultiLineString).
const POLYGON: FilterSpecification = ["in", ["geometry-type"], ["literal", ["Polygon", "MultiPolygon"]]];
const LINE: FilterSpecification = ["in", ["geometry-type"], ["literal", ["LineString", "MultiLineString"]]];

/** Simple style for vector tiles of an unknown schema (e.g. OpenMapTiles): areas, lines, names. */
function genericVector(source: string, names: string[], p: Palette, lang: string): LayerSpecification[] {
  const water = /water|ocean|lake|sea/i;
  const green = /park|landcover|wood|forest|grass|green/i;
  const road = /transport|road|street|highway|rail/i;
  const label = /place|poi|label|name|housenumber/i;
  const out: LayerSpecification[] = [];
  // Areas from the bottom up, whatever the order of the layers in the file (OpenMapTiles lists
  // them alphabetically, which would put land use and parks over the buildings).
  const rank = (n: string) => (/landuse/i.test(n) ? 0 : green.test(n) ? 1 : water.test(n) ? 2 : /building/i.test(n) ? 3 : 1);
  for (const n of [...names].sort((a, b) => rank(a) - rank(b))) {
    // Land use (residential, industrial …) only slightly set off: green would read as a park.
    const fill = water.test(n) ? p.ocean : green.test(n) ? (p === DARK ? "#28382b" : "#d5e6c3") : /building/i.test(n) ? (p === DARK ? "#34373c" : "#e2ddd5") : /landuse/i.test(n) ? (p === DARK ? "#2d3034" : "#eeebe4") : null;
    if (fill) out.push(L({ id: `g-${n}-fill`, type: "fill", source, "source-layer": n, filter: POLYGON, paint: { "fill-color": fill } }));
  }
  for (const n of names) {
    const color = water.test(n) ? p.river : road.test(n) ? (p === DARK ? "#5a5e66" : "#ffffff") : /boundary|admin/i.test(n) ? p.border : null;
    if (!color) continue;
    out.push({
      id: `g-${n}-line`,
      type: "line",
      source,
      "source-layer": n,
      filter: LINE,
      paint: { "line-color": color, "line-width": ["interpolate", ["linear"], ["zoom"], 8, road.test(n) ? 0.6 : 0.8, 16, road.test(n) ? 6 : 1.5], ...(/boundary|admin/i.test(n) ? { "line-dasharray": [3, 2] } : {}) }
    } as LayerSpecification);
  }
  for (const n of names.filter((x) => label.test(x) || road.test(x))) {
    out.push({
      id: `g-${n}-label`,
      type: "symbol",
      source,
      "source-layer": n,
      layout: {
        "text-field": ["coalesce", ["get", `name:${lang}`], ["get", "name"]],
        "text-font": FONT,
        "text-size": 11,
        "symbol-placement": road.test(n) ? "line" : "point",
        "text-optional": true
      },
      paint: { "text-color": p.text, "text-halo-color": p.halo, "text-halo-width": 1.3 }
    } as LayerSpecification);
  }
  return out;
}

export function buildStyle(layer: BaseLayer, local: LocalMap | null, dark: boolean, lang: string): StyleSpecification {
  const p = dark ? DARK : LIGHT;
  const sources: Record<string, SourceSpecification> = {};
  const layers: LayerSpecification[] = [];
  if (layer === "none") {
    layers.push({ id: "flow-background", type: "background", paint: { "background-color": p.none } });
    return { version: 8, sources, layers };
  }
  layers.push({ id: "flow-background", type: "background", paint: { "background-color": p.ocean } });
  if (layer === "osm") {
    sources.osm = {
      type: "raster",
      tiles: [`${origin()}/api/map/osm/{z}/{x}/{y}`],
      tileSize: 256,
      maxzoom: 19,
      attribution: "© OpenStreetMap contributors"
    };
    layers.push({ id: "osm", type: "raster", source: "osm" });
    return { version: 8, sources, layers };
  }
  Object.assign(sources, worldSources());
  const usable = layer === "local" && local && !local.error;
  // The world map stays underneath a detail map: outside its area (a country extract) the
  // map is not empty.
  const from = usable ? Math.max(local.minZoom ?? 0, regional(local) ? REGIONAL_FROM : 0) : 0;
  layers.push(...worldLayers(p, usable ? from : 24));
  if (usable) {
    const tiles = [`${origin()}/api/map/local/{z}/{x}/{y}?v=${encodeURIComponent(local.version ?? "")}`];
    const maxzoom = local.maxZoom ?? 14;
    // Source minzoom: below it MapLibre draws nothing of the source (the world map shows).
    const common = { tiles, minzoom: Math.min(from, maxzoom), maxzoom, bounds: local.bounds, attribution: local.attribution ?? undefined };
    if (local.kind === "raster") {
      sources.local = { type: "raster", tileSize: 256, ...common };
      layers.push({ id: "local", type: "raster", source: "local" });
    } else {
      sources.local = { type: "vector", ...common };
      if (local.schema === "protomaps") layers.push(...protomaps("local", p, dark, lang));
      else layers.push(...genericVector("local", local.vectorLayers ?? [], p, lang));
    }
  }
  return { version: 8, sources, layers };
}
