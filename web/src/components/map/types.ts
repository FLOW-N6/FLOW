import type { GeoCell, GeoPoint } from "../../adapter";
import type { Stop } from "../../geo";
import type { Place } from "../GeoAnalysis";

/** Commands of the map toolbar to the map view. */
export type MapCtl = { zoomIn(): void; zoomOut(): void; fit(): void; goTo(lat: number, lon: number): void };

/** Common props of the WebGL map and the plain fallback. */
export type MapViewProps = {
  points: GeoPoint[];
  /** Point color per description. */
  colors: Map<string, string>;
  /** Tooltip per point (same order as `points`). */
  titles: string[];
  selected: number | null;
  stops: Stop[] | null;
  place: Place | null;
  /** Next click on the map sets the place. */
  picking: boolean;
  /** Fit to all points whenever they change (until the user moves the map). */
  autoFit: boolean;
  onSelect(id: number): void;
  onPlace(lat: number, lon: number): void;
  onStop(s: Stop): void;
  /** The user moved or zoomed the map by hand. */
  onUserMove(): void;
  /** Truncated selection (G1): all points of the shown area counted in grid cells (server-side
   *  clustering), drawn with their counts; a click zooms into the cell. */
  cells?: GeoCell[] | null;
  /** The shown area changed: `[west, south, east, north]` and the zoom (WebGL map only). */
  onView?(bbox: [number, number, number, number], zoom: number): void;
  ctl: { current: MapCtl | null };
};

/**
 * Points used to fit the view: without points at the null point (0/0, also denormal values of
 * damaged or carved records), which would otherwise stretch the view across half the world.
 * They stay on the map; only when nothing else is left are they used.
 */
export function fitPoints(points: GeoPoint[]): GeoPoint[] {
  const ok = points.filter((p) => Math.abs(p.lat) > 1e-6 || Math.abs(p.lon) > 1e-6);
  return ok.length ? ok : points;
}
