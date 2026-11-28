// Decoding of the column-wise map points of `/api/locations` (`GeoColumns`, see
// crates/flown6-view/src/api/dto.rs) into the `GeoPoint` objects the map and the geo analysis use.
import type { GeoColumns } from "./generated/GeoColumns";
import type { GeoPoint, GeoPoints } from "./types";

export function decodeGeoColumns(c: GeoColumns): GeoPoints {
  const n = c.lat.length;
  const points: GeoPoint[] = new Array(n);
  // `Number()`: a delta beyond 2^53 would arrive as text (parseJson); row ids and times never are.
  let id = 0;
  let time = 0;
  for (let i = 0; i < n; i++) {
    id += Number(c.id[i]);
    const dt = c.time[i];
    if (dt !== null) time += Number(dt);
    const l = c.label[i];
    const p: GeoPoint = {
      id,
      lat: c.lat[i],
      lon: c.lon[i],
      time: dt === null ? null : time,
      label: l === null ? null : c.labels[l],
      descriptionId: c.descriptionIds[c.descriptionId[i]]
    };
    const s = c.source?.[i];
    if (s !== undefined && s !== null && c.sources) p.source = c.sources[s];
    points[i] = p;
  }
  const out: GeoPoints = { points };
  if (c.totalIsLowerBound !== undefined) out.totalIsLowerBound = c.totalIsLowerBound;
  if (c.total !== undefined) out.total = Number(c.total);
  if (c.sampleEvery !== undefined) out.sampleEvery = Number(c.sampleEvery);
  if (c.cells) out.cells = c.cells;
  return out;
}
