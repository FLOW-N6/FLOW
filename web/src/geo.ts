// Location analyses and geo exports (offline, pure functions): stops, proximity to a place,
// daily routes; KML/KMZ, GPX, GeoJSON. Everything computed is derived and marked as such. The
// exports' own texts (folder names, "derived", stops) are fixed English, whatever the UI language.

import type { GeoPoint } from "./adapter";

const R = 6_371_008.8;
const rad = (d: number) => (d * Math.PI) / 180;

/** Grosskreisabstand in Metern. */
export function haversine(lat1: number, lon1: number, lat2: number, lon2: number): number {
  const dLat = rad(lat2 - lat1);
  const dLon = rad(lon2 - lon1);
  const a = Math.sin(dLat / 2) ** 2 + Math.cos(rad(lat1)) * Math.cos(rad(lat2)) * Math.sin(dLon / 2) ** 2;
  return 2 * R * Math.asin(Math.min(1, Math.sqrt(a)));
}

/** Centroid; longitudes via the shorter way (date line ±180°). */
export function centroid(points: Array<{ lat: number; lon: number }>): { lat: number; lon: number } {
  let x = 0;
  let y = 0;
  let lat = 0;
  for (const p of points) {
    lat += p.lat;
    x += Math.cos(rad(p.lon));
    y += Math.sin(rad(p.lon));
  }
  return { lat: lat / points.length, lon: (Math.atan2(y, x) * 180) / Math.PI };
}

export type Timed = GeoPoint & { time: number };
/** A time `Date` can hold (±8.64e15 ms); a corrupt timestamp beyond is no point in time. */
export const validTime = (ms: number | null): ms is number => ms !== null && Number.isFinite(ms) && Math.abs(ms) <= 8.64e15;
// Only points with a valid time: tracks, stops and days order and format them as dates.
const timed = (points: GeoPoint[]) => points.filter((p): p is Timed => validTime(p.time)).sort((a, b) => a.time - b.time || a.id - b.id);

/** Tracks: time-ordered points per description, in merged cases per source and
 *  description. Key: description or `<source>\u0001<description>`. */
export function tracks(points: GeoPoint[]): Map<string, Timed[]> {
  const out = new Map<string, Timed[]>();
  for (const p of timed(points)) {
    const key = trackKey(p);
    const list = out.get(key) ?? [];
    list.push(p);
    out.set(key, list);
  }
  return out;
}

export const trackKey = (p: { source?: string; descriptionId: string }) => (p.source ? `${p.source}\u0001${p.descriptionId}` : p.descriptionId);
/** Description and source from a track key. */
export function splitTrack(key: string): { descriptionId: string; source?: string } {
  const i = key.indexOf("\u0001");
  return i < 0 ? { descriptionId: key } : { source: key.slice(0, i), descriptionId: key.slice(i + 1) };
}

export type Meeting = { a: string; b: string; from: number; to: number; count: number; minDistance: number; lat: number; lon: number; ids: number[] };
/** Most point pairs [`findMeetings`] compares; beyond that the result is cut off (`capped`). */
export const MEETING_PAIRS_MAX = 200_000;

/**
 * Meetings of two sources (devices) of a merged case: points of different sources that are
 * at most `radius` metres and `minutes` minutes apart. Consecutive pairs
 * of the same source pair less than `minutes` apart form one meeting.
 */
export function findMeetings(points: GeoPoint[], o: { radius: number; minutes: number }): { meetings: Meeting[]; capped: boolean } {
  const s = timed(points).filter((p) => p.source);
  const win = o.minutes * 60_000;
  const pairs: Array<{ a: string; b: string; t: number; d: number; lat: number; lon: number; ids: [number, number] }> = [];
  let start = 0;
  let capped = false;
  for (let i = 0; i < s.length; i++) {
    while (s[i].time - s[start].time > win) start++;
    for (let j = start; j < i; j++) {
      if (s[j].source === s[i].source) continue;
      const d = haversine(s[i].lat, s[i].lon, s[j].lat, s[j].lon);
      if (d > o.radius) continue;
      const [a, b] = [s[i].source!, s[j].source!].sort();
      // Middle via `centroid`: the mean of the longitudes would be 0° at the date line (179.9° / −179.9°).
      pairs.push({ a, b, t: s[i].time, d, ...centroid([s[i], s[j]]), ids: [s[j].id, s[i].id] });
    }
    // Cut off only while points are left: then later meetings are missing, and the caller must say so.
    if (pairs.length > MEETING_PAIRS_MAX && i < s.length - 1) {
      capped = true;
      break;
    }
  }
  const out: Meeting[] = [];
  const open = new Map<string, Meeting>();
  for (const p of pairs) {
    const k = `${p.a}\u0001${p.b}`;
    const m = open.get(k);
    if (m && p.t - m.to <= win) {
      m.to = p.t;
      m.count += 1;
      m.minDistance = Math.min(m.minDistance, p.d);
      if (m.ids.length < 50) m.ids.push(...p.ids);
    } else {
      const n: Meeting = { a: p.a, b: p.b, from: p.t, to: p.t, count: 1, minDistance: p.d, lat: p.lat, lon: p.lon, ids: [...p.ids] };
      open.set(k, n);
      out.push(n);
    }
  }
  return { meetings: out.sort((x, y) => x.from - y.from), capped };
}

export type Stop = {
  kind: "gap" | "slow";
  descriptionId: string;
  source?: string;
  from: number;
  to: number;
  seconds: number;
  lat: number;
  lon: number;
  count: number;
  ids: number[];
};

/**
 * Stops per track:
 * - "Dwell" (slow): points stay within the radius around the first and move slower than
 *   `maxKmh`, for at least `minSeconds`; place = centroid.
 * - "Gap" (gap): at least `minSeconds` without recording between two points; place =
 *   last point before.
 */
export function findStops(points: GeoPoint[], o: { minSeconds: number; radius: number; maxKmh: number; gaps: boolean }): Stop[] {
  const out: Stop[] = [];
  for (const [key, s] of tracks(points)) {
    const { descriptionId, source } = splitTrack(key);
    if (o.gaps)
      for (let i = 1; i < s.length; i++) {
        const sec = (s[i].time - s[i - 1].time) / 1000;
        if (sec >= o.minSeconds)
          out.push({ kind: "gap", descriptionId, source, from: s[i - 1].time, to: s[i].time, seconds: Math.round(sec), lat: s[i - 1].lat, lon: s[i - 1].lon, count: 2, ids: [s[i - 1].id, s[i].id] });
      }
    let start = 0;
    while (start < s.length - 1) {
      let end = start;
      while (end + 1 < s.length) {
        const n = s[end + 1];
        const sec = (n.time - s[end].time) / 1000;
        const kmh = sec > 0 ? (haversine(s[end].lat, s[end].lon, n.lat, n.lon) / sec) * 3.6 : 0;
        if (haversine(s[start].lat, s[start].lon, n.lat, n.lon) > o.radius || kmh >= o.maxKmh || sec >= o.minSeconds) break;
        end += 1;
      }
      const sec = (s[end].time - s[start].time) / 1000;
      if (end > start && sec >= o.minSeconds) {
        const slice = s.slice(start, end + 1);
        out.push({ kind: "slow", descriptionId, source, from: s[start].time, to: s[end].time, seconds: Math.round(sec), ...centroid(slice), count: slice.length, ids: slice.map((p) => p.id) });
        start = end + 1;
      } else start += 1;
    }
  }
  return out.sort((a, b) => a.from - b.from);
}

export type Visit = { descriptionId: string; source?: string; from: number; to: number; count: number; maxDistance: number; ids: number[] };
export type PlaceHit = { descriptionId: string; source?: string; count: number; ids: number[] };

/** Points within `radius` of the place. */
const within = (points: GeoPoint[], place: { lat: number; lon: number; radius: number }) => points.filter((p) => haversine(p.lat, p.lon, place.lat, place.lon) <= place.radius);

/**
 * Stays near a place, per track, from positions of the device: consecutive points within
 * `radius`. A point outside ends a stay, and so does a period without recording longer than
 * `maxGapMinutes`: presence is not proven during it. A result without duration (one point, or
 * several with the same time) is no stay and is returned in `singles`.
 */
export function nearPlace(points: GeoPoint[], place: { lat: number; lon: number; radius: number }, maxGapMinutes: number): { stays: Visit[]; singles: Visit[] } {
  const all: Visit[] = [];
  const maxGap = maxGapMinutes * 60_000;
  for (const [key, s] of tracks(points)) {
    const { descriptionId, source } = splitTrack(key);
    let open: Visit | null = null;
    for (const p of s) {
      const d = haversine(p.lat, p.lon, place.lat, place.lon);
      if (d > place.radius) {
        open = null;
        continue;
      }
      if (open && p.time - open.to <= maxGap) {
        open.to = p.time;
        open.count += 1;
        open.maxDistance = Math.max(open.maxDistance, d);
        open.ids.push(p.id);
      } else {
        open = { descriptionId, source, from: p.time, to: p.time, count: 1, maxDistance: d, ids: [p.id] };
        all.push(open);
      }
    }
  }
  all.sort((a, b) => a.from - b.from);
  return { stays: all.filter((v) => v.to > v.from), singles: all.filter((v) => v.to === v.from) };
}

/**
 * Hits within `radius` that prove no stay, per collection: `other` are locations that are no
 * positions of the device (searches, saved places, other people), `untimed` are positions of
 * the device without a valid time. `trackPoints` is a subset of the objects in `points`.
 */
export function otherNearPlace(points: GeoPoint[], trackPoints: GeoPoint[], place: { lat: number; lon: number; radius: number }): { other: PlaceHit[]; untimed: PlaceHit[] } {
  const group = (list: GeoPoint[]) => {
    const out = new Map<string, PlaceHit>();
    for (const p of list) {
      const h = out.get(trackKey(p));
      if (h) {
        h.count += 1;
        h.ids.push(p.id);
      } else out.set(trackKey(p), { descriptionId: p.descriptionId, source: p.source, count: 1, ids: [p.id] });
    }
    return [...out.values()];
  };
  const device = new Set(trackPoints);
  return { other: group(within(points.filter((p) => !device.has(p)), place)), untimed: group(within(trackPoints.filter((p) => !validTime(p.time)), place)) };
}

export type Day = { day: string; descriptionId: string; source?: string; first: number; last: number; count: number; meters: number };

/** Daily routes per track (day by `zone`): first/last time, points, distance travelled. */
export function journal(points: GeoPoint[], zone: string): Day[] {
  const fmt = new Intl.DateTimeFormat("sv-SE", { timeZone: zone, year: "numeric", month: "2-digit", day: "2-digit" });
  const out = new Map<string, Day & { prev: Timed }>();
  for (const [track, s] of tracks(points))
    for (const p of s) {
      const { descriptionId, source } = splitTrack(track);
      const day = fmt.format(new Date(p.time));
      const key = `${track}|${day}`;
      const d = out.get(key);
      if (!d) out.set(key, { day, descriptionId, source, first: p.time, last: p.time, count: 1, meters: 0, prev: p });
      else {
        d.meters += haversine(d.prev.lat, d.prev.lon, p.lat, p.lon);
        d.last = p.time;
        d.count += 1;
        d.prev = p;
      }
    }
  return [...out.values()].map(({ prev: _p, ...d }) => ({ ...d, meters: Math.round(d.meters) })).sort((a, b) => a.day.localeCompare(b.day) || a.descriptionId.localeCompare(b.descriptionId));
}

// ------------------------------------------------------------------ Exports

// Characters XML 1.0 does not allow (control characters, U+FFFE/U+FFFF, lone surrogates) are dropped:
// a place name with such a character would otherwise make the whole file unreadable.
const XML_INVALID = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\ufffe\uffff]|[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g;
const xml = (s: string) => s.replace(XML_INVALID, "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
// Outside the range of `Date` (corrupt timestamps) `toISOString` would throw a RangeError.
const iso = (ms: number | null) => (validTime(ms) ? new Date(ms).toISOString() : null);

export type GeoExport = {
  name: string;
  note: string;
  points: GeoPoint[];
  /** Points that form tracks: positions of the device (`views.map.subject: device`, G2). Points
   *  of other people, searches or saved places are placemarks only. Default: `points`. */
  trackPoints?: GeoPoint[];
  title: (descriptionId: string) => string;
  stops?: Stop[];
  place?: { lat: number; lon: number; radius: number; label: string } | null;
};

function placemark(name: string, lat: number, lon: number, desc: string, from: number | null, to?: number | null): string {
  const a = iso(from);
  const b = to === undefined ? null : iso(to);
  const time = a && b && a !== b ? `<TimeSpan><begin>${a}</begin><end>${b}</end></TimeSpan>` : a ? `<TimeStamp><when>${a}</when></TimeStamp>` : "";
  return `<Placemark><name>${xml(name)}</name><description>${xml(desc)}</description>${time}<Point><coordinates>${lon},${lat},0</coordinates></Point></Placemark>`;
}

/** KML with folders: locations, tracks (gx:Track), stops, gaps, place. */
export function buildKml(e: GeoExport): string {
  const locs = e.points.map((p) => placemark(p.label ?? e.title(p.descriptionId), p.lat, p.lon, `${e.title(p.descriptionId)} · #${p.id}`, p.time));
  const label = (k: string) => {
    const { descriptionId, source } = splitTrack(k);
    return source ? `${source} · ${e.title(descriptionId)}` : e.title(descriptionId);
  };
  const trk = [...tracks(e.trackPoints ?? e.points)].map(
    ([d, s]) =>
      `<Placemark><name>${xml(label(d))}</name><description>${xml("derived: points connected in time order")}</description><gx:Track>${s.map((p) => `<when>${iso(p.time)}</when>`).join("")}${s
        .map((p) => `<gx:coord>${p.lon} ${p.lat} 0</gx:coord>`)
        .join("")}</gx:Track></Placemark>`
  );
  const stops = (e.stops ?? []).filter((s) => s.kind === "slow").map((s) => placemark(`Stop ${Math.round(s.seconds / 60)} min`, s.lat, s.lon, `derived · ${e.title(s.descriptionId)} · ${s.count} points`, s.from, s.to));
  const gaps = (e.stops ?? []).filter((s) => s.kind === "gap").map((s) => placemark(`Gap ${Math.round(s.seconds / 60)} min`, s.lat, s.lon, `derived · ${e.title(s.descriptionId)}`, s.from, s.to));
  const place = e.place ? [placemark(e.place.label, e.place.lat, e.place.lon, `Radius ${e.place.radius} m`, null)] : [];
  const folder = (n: string, x: string[]) => `<Folder><name>${xml(n)}</name>${x.join("")}</Folder>`;
  return [
    `<?xml version="1.0" encoding="UTF-8"?>`,
    `<kml xmlns="http://www.opengis.net/kml/2.2" xmlns:gx="http://www.google.com/kml/ext/2.2">`,
    `<Document><name>${xml(e.name)}</name><description>${xml(e.note)}</description>`,
    folder("Locations", locs),
    folder("Tracks", trk),
    folder("Stops", stops),
    folder("Gaps", gaps),
    folder("Place", place),
    `</Document></kml>`
  ].join("\n");
}

/** GPX: waypoints per location and per stop, one track per description. */
export function buildGpx(e: GeoExport): string {
  const wpt = (name: string, lat: number, lon: number, time: number | null, desc: string) =>
    // Order per the GPX 1.1 schema (`wptType`): time before name before desc.
    `<wpt lat="${lat}" lon="${lon}">${iso(time) === null ? "" : `<time>${iso(time)}</time>`}<name>${xml(name)}</name><desc>${xml(desc)}</desc></wpt>`;
  return [
    `<?xml version="1.0" encoding="UTF-8"?>`,
    `<gpx version="1.1" creator="FLOW" xmlns="http://www.topografix.com/GPX/1/1">`,
    `<metadata><name>${xml(e.name)}</name><desc>${xml(e.note)}</desc></metadata>`,
    ...e.points.map((p) => wpt(p.label ?? e.title(p.descriptionId), p.lat, p.lon, p.time, `${e.title(p.descriptionId)} · #${p.id}`)),
    ...(e.stops ?? []).filter((s) => s.kind === "slow").map((s) => wpt(`Stop ${Math.round(s.seconds / 60)} min`, s.lat, s.lon, s.from, `derived · ${e.title(s.descriptionId)}`)),
    ...[...tracks(e.trackPoints ?? e.points)].map(
      ([d, s]) => `<trk><name>${xml(splitTrack(d).source ? `${splitTrack(d).source} · ${e.title(splitTrack(d).descriptionId)}` : e.title(d))}</name><desc>derived</desc><trkseg>${s.map((p) => `<trkpt lat="${p.lat}" lon="${p.lon}"><time>${iso(p.time)}</time></trkpt>`).join("")}</trkseg></trk>`
    ),
    `</gpx>`
  ].join("\n");
}

/** GeoJSON (RFC 7946): points with properties, tracks as LineString, stops as points. */
export function buildGeoJson(e: GeoExport): string {
  const features: unknown[] = e.points.map((p) => ({
    type: "Feature",
    geometry: { type: "Point", coordinates: [p.lon, p.lat] },
    properties: { kind: "location", id: p.id, description: p.descriptionId, source: p.source ?? null, title: e.title(p.descriptionId), label: p.label, time: iso(p.time) }
  }));
  for (const [d, s] of tracks(e.trackPoints ?? e.points))
    if (s.length > 1)
      features.push({ type: "Feature", geometry: { type: "LineString", coordinates: s.map((p) => [p.lon, p.lat]) }, properties: { kind: "track", derived: true, description: splitTrack(d).descriptionId, source: splitTrack(d).source ?? null, title: e.title(splitTrack(d).descriptionId), from: iso(s[0].time), to: iso(s[s.length - 1].time) } });
  for (const s of e.stops ?? [])
    features.push({ type: "Feature", geometry: { type: "Point", coordinates: [s.lon, s.lat] }, properties: { kind: s.kind === "slow" ? "stop" : "gap", derived: true, description: s.descriptionId, from: iso(s.from), to: iso(s.to), seconds: s.seconds, points: s.count } });
  if (e.place) features.push({ type: "Feature", geometry: { type: "Point", coordinates: [e.place.lon, e.place.lat] }, properties: { kind: "place", label: e.place.label, radius: e.place.radius } });
  return JSON.stringify({ type: "FeatureCollection", name: e.name, note: e.note, features }, null, 1);
}

// ZIP ("stored" only, without compression) for KMZ: doc.kml in the archive.
const CRC = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c >>> 0;
  }
  return t;
})();
function crc32(b: Uint8Array): number {
  let c = 0xffffffff;
  for (const x of b) c = CRC[(c ^ x) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

export function buildKmz(kml: string): Uint8Array {
  const name = new TextEncoder().encode("doc.kml");
  const data = new TextEncoder().encode(kml);
  const crc = crc32(data);
  const local = new Uint8Array(30 + name.length);
  const lv = new DataView(local.buffer);
  lv.setUint32(0, 0x04034b50, true);
  lv.setUint16(4, 20, true);
  lv.setUint16(6, 0x0800, true); // UTF-8 names
  lv.setUint32(14, crc, true);
  lv.setUint32(18, data.length, true);
  lv.setUint32(22, data.length, true);
  lv.setUint16(26, name.length, true);
  local.set(name, 30);
  const central = new Uint8Array(46 + name.length);
  const cv = new DataView(central.buffer);
  cv.setUint32(0, 0x02014b50, true);
  cv.setUint16(4, 20, true);
  cv.setUint16(6, 20, true);
  cv.setUint16(8, 0x0800, true);
  cv.setUint32(16, crc, true);
  cv.setUint32(20, data.length, true);
  cv.setUint32(24, data.length, true);
  cv.setUint16(28, name.length, true);
  central.set(name, 46);
  const end = new Uint8Array(22);
  const ev = new DataView(end.buffer);
  ev.setUint32(0, 0x06054b50, true);
  ev.setUint16(8, 1, true);
  ev.setUint16(10, 1, true);
  ev.setUint32(12, central.length, true);
  ev.setUint32(16, local.length + data.length, true);
  const out = new Uint8Array(local.length + data.length + central.length + end.length);
  out.set(local, 0);
  out.set(data, local.length);
  out.set(central, local.length + data.length);
  out.set(end, local.length + data.length + central.length);
  return out;
}

/** Save a file in the browser. */
export function download(name: string, data: string | Uint8Array, type: string) {
  const blob = new Blob([data as BlobPart], { type });
  const a = document.createElement("a");
  a.href = URL.createObjectURL(blob);
  a.download = name;
  a.click();
  window.setTimeout(() => URL.revokeObjectURL(a.href), 5000);
}

