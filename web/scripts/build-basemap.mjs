// Builds the built-in world map of the viewer (ADR 0070): `src/map/basemap.json`.
//
// Sources (devDependencies, nothing is downloaded at runtime):
// - world-atlas 2.0.2 (ISC): Natural Earth 1:50m countries with names (public domain data)
// - sane-topojson 4.0.0 (MIT): Natural Earth 1:50m lakes and rivers (public domain data)
// - all-the-cities 3.1.0 (MIT): GeoNames places with population (data CC BY 4.0, attribution
//   "GeoNames" in the map)
//
// Run: `node scripts/build-basemap.mjs` (from web/). The output is committed.

import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const read = (p) => JSON.parse(readFileSync(require.resolve(p), "utf8"));

/** Places with at least this many inhabitants (capitals always). */
const MIN_POPULATION = 40000;

const round = (v, d) => Math.round(v * 10 ** d) / 10 ** d;

// ---------------------------------------------------------------- TopoJSON → GeoJSON

function decodeArcs(topo) {
  const t = topo.transform;
  return topo.arcs.map((arc) => {
    let x = 0;
    let y = 0;
    return arc.map(([dx, dy]) => {
      if (!t) return [dx, dy];
      x += dx;
      y += dy;
      return [x * t.scale[0] + t.translate[0], y * t.scale[1] + t.translate[1]];
    });
  });
}

function geometry(topo, arcs, g, digits) {
  const line = (ids) => {
    const out = [];
    for (const id of ids) {
      const a = id < 0 ? arcs[~id].slice().reverse() : arcs[id];
      for (let i = out.length ? 1 : 0; i < a.length; i++) out.push(a[i]);
    }
    // Drop repeated points after rounding. Longitudes are made continuous: a ring that crosses
    // the antimeridian (Russia, Fiji) would otherwise draw an edge across the whole map.
    const r = [];
    let prev = null;
    for (const [x0, y] of out) {
      let x = x0;
      if (prev !== null) while (x - prev > 180) x -= 360;
      if (prev !== null) while (prev - x > 180) x += 360;
      prev = x;
      const p = [round(x, digits), round(y, digits)];
      const q = r[r.length - 1];
      if (!q || q[0] !== p[0] || q[1] !== p[1]) r.push(p);
    }
    return r;
  };
  const ring = (ids) => {
    const r = line(ids);
    if (r.length && (r[0][0] !== r[r.length - 1][0] || r[0][1] !== r[r.length - 1][1])) r.push(r[0]);
    return r;
  };
  switch (g.type) {
    case "Polygon":
      return { type: "Polygon", coordinates: g.arcs.map(ring).filter((r) => r.length >= 4) };
    case "MultiPolygon":
      return { type: "MultiPolygon", coordinates: g.arcs.map((p) => p.map(ring).filter((r) => r.length >= 4)).filter((p) => p.length) };
    case "LineString":
      return { type: "LineString", coordinates: line(g.arcs) };
    case "MultiLineString":
      return { type: "MultiLineString", coordinates: g.arcs.map(line).filter((l) => l.length >= 2) };
    default:
      return null;
  }
}

function features(topo, name, digits, props = () => ({})) {
  const arcs = decodeArcs(topo);
  return topo.objects[name].geometries
    .map((g) => ({ type: "Feature", properties: props(g), geometry: geometry(topo, arcs, g, digits) }))
    .filter((f) => f.geometry && f.geometry.coordinates.length);
}

// ---------------------------------------------------------------- label points

function ringArea(r) {
  let a = 0;
  for (let i = 0, j = r.length - 1; i < r.length; j = i++) a += (r[j][0] + r[i][0]) * (r[j][1] - r[i][1]);
  return Math.abs(a / 2);
}

function centroid(r) {
  let x = 0;
  let y = 0;
  let a = 0;
  for (let i = 0, j = r.length - 1; i < r.length; j = i++) {
    const f = r[j][0] * r[i][1] - r[i][0] * r[j][1];
    x += (r[j][0] + r[i][0]) * f;
    y += (r[j][1] + r[i][1]) * f;
    a += f * 3;
  }
  return a ? [x / a, y / a] : r[0];
}

/** Label at the centroid of the largest part of a country. */
function labelPoint(geom) {
  const polys = geom.type === "Polygon" ? [geom.coordinates] : geom.coordinates;
  let best = null;
  let area = -1;
  for (const p of polys) {
    const a = ringArea(p[0]);
    if (a > area) {
      area = a;
      best = p[0];
    }
  }
  return { at: centroid(best).map((v) => round(v, 2)), area };
}

// ---------------------------------------------------------------- places

async function cities() {
  const { PbfReader: Pbf } = await import("pbf");
  const buf = readFileSync(require.resolve("all-the-cities/cities.pbf"));
  const pbf = new Pbf(buf);
  const out = [];
  let lastLat = 0;
  let lastLon = 0;
  while (pbf.pos < pbf.length) {
    out.push(
      pbf.readMessage(
        (tag, c, p) => {
          if (tag === 1) c.cityId = p.readSVarint();
          else if (tag === 2) c.name = p.readString();
          else if (tag === 3) c.country = p.readString();
          else if (tag === 4) c.altName = p.readString();
          else if (tag === 5) c.muni = p.readString();
          else if (tag === 6) c.muniSub = p.readString();
          else if (tag === 7) c.featureCode = p.readString();
          else if (tag === 8) c.adminCode = p.readString();
          else if (tag === 9) c.population = p.readVarint();
          else if (tag === 10) {
            lastLon += p.readSVarint();
            c.lon = lastLon / 1e5;
          } else if (tag === 11) {
            lastLat += p.readSVarint();
            c.lat = lastLat / 1e5;
          }
        },
        { name: "", featureCode: "", population: 0, lat: 0, lon: 0 }
      )
    );
  }
  return out;
}

// ---------------------------------------------------------------- build

const countriesTopo = read("world-atlas/countries-50m.json");
const countries = features(countriesTopo, "countries", 2, (g) => ({ n: g.properties?.name ?? "" }));
const labels = countries
  .map((f) => {
    const { at, area } = labelPoint(f.geometry);
    // Rank by size: large countries are labeled first and at lower zoom levels.
    return { type: "Feature", properties: { n: f.properties.n, r: area > 400 ? 1 : area > 50 ? 2 : area > 5 ? 3 : 4 }, geometry: { type: "Point", coordinates: at } };
  })
  .filter((f) => f.properties.n);

const world = read("sane-topojson/dist/world_50m.json");
const lakes = features(world, "lakes", 2);
const rivers = features(world, "rivers", 2);

const all = await cities();
const places = all
  .filter((c) => c.population >= MIN_POPULATION || c.featureCode === "PPLC")
  .sort((a, b) => b.population - a.population)
  .map((c) => ({
    type: "Feature",
    properties: {
      n: c.name,
      p: c.population,
      // 1 capital, 2 ≥ 1 M, 3 ≥ 250 k, 4 ≥ 100 k, 5 smaller
      r: c.featureCode === "PPLC" ? 1 : c.population >= 1e6 ? 2 : c.population >= 2.5e5 ? 3 : c.population >= 1e5 ? 4 : 5
    },
    geometry: { type: "Point", coordinates: [round(c.lon, 3), round(c.lat, 3)] }
  }));

// Compact form (decoded in src/map/basemap.ts): coordinates as integers in 1/100 degree,
// each ring or line as a flat list [x0, y0, dx1, dy1, …]; places as [lon·1000, lat·1000, name,
// population, rank]. About a third of the size of GeoJSON.
const q = (v) => Math.round(v * 100);
const flat = (pts) => {
  const out = [];
  let px = 0;
  let py = 0;
  pts.forEach(([x, y], i) => {
    const [ix, iy] = [q(x), q(y)];
    if (i === 0) out.push(ix, iy);
    else out.push(ix - px, iy - py);
    [px, py] = [ix, iy];
  });
  return out;
};
const enc = (g) => {
  switch (g.type) {
    case "Polygon":
      return [g.coordinates.map(flat)];
    case "MultiPolygon":
      return g.coordinates.map((p) => p.map(flat));
    case "LineString":
      return [flat(g.coordinates)];
    case "MultiLineString":
      return g.coordinates.map(flat);
  }
};
const out = {
  attribution: "Natural Earth · GeoNames (CC BY 4.0)",
  countries: countries.map((f) => [f.properties.n, enc(f.geometry)]),
  labels: labels.map((f) => [f.properties.n, f.properties.r, q(f.geometry.coordinates[0]), q(f.geometry.coordinates[1])]),
  lakes: lakes.map((f) => enc(f.geometry)),
  rivers: rivers.map((f) => enc(f.geometry)),
  places: places.map((f) => [Math.round(f.geometry.coordinates[0] * 1000), Math.round(f.geometry.coordinates[1] * 1000), f.properties.n, f.properties.p, f.properties.r])
};
mkdirSync(new URL("../src/map/", import.meta.url), { recursive: true });
const text = JSON.stringify(out);
writeFileSync(new URL("../src/map/basemap.json", import.meta.url), text);
console.log(
  `basemap.json: ${(text.length / 1024).toFixed(0)} KiB · ${countries.length} countries · ${lakes.length} lakes · ${rivers.length} rivers · ${places.length} places`
);
