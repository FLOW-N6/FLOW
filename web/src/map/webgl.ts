// WebGL check of the map without loading MapLibre: the map code is its own chunk (map/gl.ts),
// loaded only when a map is opened.

/** WebGL 2 is required by MapLibre; without it the viewer falls back to the plain point map. */
export function webglAvailable(): boolean {
  try {
    const c = document.createElement("canvas");
    return !!c.getContext("webgl2");
  } catch {
    return false;
  }
}
