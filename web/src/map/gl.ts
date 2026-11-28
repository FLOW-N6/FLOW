// MapLibre GL (BSD-3-Clause) for the viewer map (ADR 0070). The worker is bundled as text and
// started from a blob URL: the HTML export is a single file without a worker file next to it,
// and the server page allows `worker-src blob:` only for this.

import * as maplibregl from "maplibre-gl";
import workerCode from "maplibre-gl/dist/maplibre-gl-worker.mjs?raw";
import "maplibre-gl/dist/maplibre-gl.css";

let ready = false;

export function gl(): typeof maplibregl {
  if (!ready) {
    ready = true;
    maplibregl.setWorkerUrl(URL.createObjectURL(new Blob([workerCode], { type: "text/javascript" })));
    // One or two workers are enough for a few GeoJSON sources and a tile source.
    maplibregl.setWorkerCount(2);
  }
  return maplibregl;
}

export { webglAvailable } from "./webgl";
