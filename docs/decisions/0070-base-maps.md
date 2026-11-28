# ADR 0070: Base maps in the viewer map (built-in, local PMTiles, OpenStreetMap online)

Status: accepted, implemented (2026-11-16)

## Context

The map of the viewer (`MapPanel`, collections with `views.map`) drew points on a blank canvas
with a graticule. ADR 0000 (section 7) asked for "map without online tiles … until someone brings
offline tiles" and "no external requests: no fonts, no CDNs, no tiles". Without countries,
coastlines or streets an investigator cannot read a location (city? motorway? border?) and has to
copy coordinates into another tool.

Tile requests reveal which area is being investigated, so the default must stay offline. At the
same time investigators want a detailed street map, and where a connection exists, an online map.

## Decision

Three base maps plus "no background", chosen in the map toolbar (**Base map**):

1. **World map (built-in)**, always available, offline. Natural Earth 1:50m countries, lakes and
   rivers plus GeoNames places with at least 40 000 inhabitants and all capitals, ~1.1 MB
   (`web/src/map/basemap.json`, built by `web/scripts/build-basemap.mjs` from the devDependencies
   `world-atlas`, `sane-topojson`, `all-the-cities`; compact integer delta encoding, decoded to
   GeoJSON on first use). Longitudes are made continuous so rings across the antimeridian do not
   draw an edge across the map.
2. **Detail map** from a local `.pmtiles` file (PMTiles v3, single file, e.g. a Protomaps
   OpenStreetMap extract of a country). The path is a setting of the machine
   (`<config>/map.json`, `POST /api/map/config`); `map.pmtiles` next to the case (or in the case
   folder of a case with exhibits) takes precedence – that is how a portable case brings its map.
   The server reads the archive itself (`flown6-view/src/pmtiles.rs`: header, gzip directories,
   leaf directories, Hilbert tile ids) and serves `/api/map/local/{z}/{x}/{y}` with the tile's own
   `Content-Encoding`; 204 for no tile. Styles: Protomaps schema → `@protomaps/basemaps` layers
   (sprite layers left out, viewer font); OpenMapTiles/other vector → generic style from the layer
   names; raster PMTiles → raster layer. The world map stays underneath, so outside a country
   extract the map is not empty.
3. **OpenStreetMap (online)**, only on explicit choice. The entry is enabled only after
   `GET /api/map/online` reached `tile.openstreetmap.org/0/0/0.png` (the world tile: says nothing
   about the case; checked when the menu opens, cached 30 s, not at all when the browser reports
   offline). Tiles come through the server (`/api/map/osm/{z}/{x}/{y}`, User-Agent with project URL
   per the OSM tile usage policy, 2 000 tiles cached in memory), so the page keeps
   `connect-src 'self'`. The HTTP client is `flown6_net::download::get_bytes` (network code only in
   flown6-net, ADR 0034/0007); a build without the `net` feature has no online map. The choice is remembered only within the page, never across reloads:
   every session decides anew to send map requests to the internet. The toolbar label turns
   orange while it is active.

Google Maps was considered and dropped: its tiles are only allowed through the paid Map Tiles API
with a key; the unofficial tile URLs violate the terms.

**Renderer.** MapLibre GL JS 6.16 (BSD-3-Clause) in Web Mercator. Its worker is bundled as text
(`?raw`) and started from a blob URL, so the single-file HTML export works too; CSPs gain
`worker-src blob:` (server) / `worker-src blob:` (export). Labels are drawn locally with the page
fonts (no `glyphs` URL, MapLibre ≥ 6 draws glyphs with TinySDF), so no font files are needed.
Points, selection, stops/gaps and the place radius are overlay layers re-added after every style
change. Without WebGL 2 the map falls back to the previous SVG renderer (`components/map/PlainMap`).

**Portable case.** `flowN6 portable --map <file.pmtiles> [--map-size 500M]` and the "Map around the
locations" option of "Create portable case" (default on, uses the detail map of the settings)
write `map.pmtiles` next to the case: the full world overview up to zoom 5 plus, zoom level by
zoom level up to 16, the tiles of the 0.1° cells that contain locations (with a margin; at most
5 000 cells, 0/0 ignored). A level that would exceed the size limit is left out entirely. The file
is listed in `SHA256SUMS.txt` and in the report (`map`).

## Consequences

- The bundle grows from 1.4 MB to 4.3 MB (MapLibre ~1.1 MB, worker 0.5 MB, world map 1.1 MB as a
  string parsed only when a map opens); the HTML export grows accordingly.
- The data layer is unchanged (canonical-data-layer: `latitude`/`longitude`, `/api/locations`).
- New third-party material: MapLibre and its dependencies, `@protomaps/basemaps` (lockfile), and
  the world map data (`licenses/third-party/World-map-data.txt`: Natural Earth public domain,
  GeoNames CC BY 4.0 with attribution in the map).
- Tested: PMTiles reader/writer and extract (unit tests incl. the reference tile id
  12/3423/1763 = 19 078 479), the map in headless Chrome against a real case (world map, a raster
  test PMTiles, OpenStreetMap at world zoom; no request left the page), the portable extract via
  the CLI.
- Tested on 17 November 2026 with real map files:
  - a Protomaps extract of Switzerland (daily build, 1.0 GB, zoom 0–15): schema detected, served
    tiles byte-identical to the `pmtiles` reference tool, world to street zoom in light and dark,
    no request left the page;
  - an OpenMapTiles extract (OpenFreeMap tiles, converted to PMTiles): schema detected, generic
    style;
  - the portable extract from the real file (48 MB, 5 550 tiles): `pmtiles verify` clean, tiles
    identical to the source, SHA256SUMS correct, shown with origin "case" without any setting;
  - OpenStreetMap online at street zoom (the page itself made no external request);
  - the HTML export opened from `file://`: WebGL map under the export CSP, menu without online map,
    detail map disabled;
  - Windows (`flowN6.exe` native): detail map from a path on a second drive, settings saved, error for a
    missing file, OpenStreetMap through the server, `portable --map` with a size limit (zoom 15
    left out, file valid).
- Fixes from these tests: a regional extract (bounds narrower than 300° of longitude) is drawn from
  zoom 6 only, with the world map and its labels below (the extract's low-zoom tiles cover far more
  than the extract and drew a hard-edged rectangle); Protomaps land and water take the world
  map's colors; points at the null point (|lat|, |lon| ≤ 1e-6, incl. denormal values of carved
  records) are left out when fitting the view but stay on the map; the generic style draws
  multi-geometries (`geometry-type` reports `MultiPolygon`), orders areas land use → green →
  water → buildings regardless of the layer order in the file, and no longer colours land use
  green.

## Addendum 2026-11-27: large selections, clusters, list follows the map, never online (geo-rel G1, G13, G15)

- **Above 20,000 points** (`UNPAGED_MAX`) `/api/locations` no longer cuts silently to the oldest
  points. It returns the real `total`, `totalIsLowerBound: true`, a **time-stratified sample**
  (every `sampleEvery`-th point in time order, from the first to the last) and **grid cells**
  over all points (`cells`: count, mean position, time span and box per cell; canonical layer
  6.5 `geo/points/grid`). `cell` (degrees) sets the cell size, `bbox=west,south,east,north`
  limits the answer to an area (also across the date line). The WebGL map shows the cells with
  their counts and asks again for the shown area after every move; once the area holds at most
  20,000 points they are drawn one by one. Analysis and exports work on the sample and say so:
  the export note reads "TRUNCATED: n of total locations of the selection, every k-th in time
  order", the analysis header names the sample. A selected record that is not among the shown
  points gets a hint on the map.
- **Clusters and stacked points:** the point source is clustered (MapLibre, radius 36 px up to
  zoom 15); a click on a cluster zooms in. A click on points lying on top of each other lists
  them to choose from instead of taking the top one.
- **The list follows the map:** a record chosen on the map is selected in the list, which
  scrolls to it; when its row is not loaded, `/api/artifacts/position?id=…` (same filters as the
  list) counts its position for the orders by time.
- **Online map:** the connection is probed only when the OpenStreetMap entry is chosen, not on
  opening the menu. The setting **Never go online** (`neverOnline` in `<config>/map.json`)
  hides the entry; the server then neither probes nor fetches tiles (`403`). Switching it on
  is allowed from anywhere, switching it off again only at the computer itself (not from the
  browser access of ADR 0079).
