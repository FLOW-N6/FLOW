// Geometry of the image stage (zoom, pan, fit).
/**
 * Geometry of the image stage in the viewer (C1): zoom, pan, rotate as a pure
 * view. No DOM — the component (`image-stage.tsx`) measures and calls here.
 *
 * Coordinates: the origin is the centre of the stage. The image lies fitted
 * (`object-fit: contain`) in the stage; `zoom = 1` means "fitted" — at
 * 90°/270° scaled down so that the rotated image fits entirely again.
 */

export type Size = { width: number; height: number };
export type Rotation = 0 | 90 | 180 | 270;
export type StageView = { zoom: number; x: number; y: number; rotation: Rotation };

export const STAGE_VIEW_DEFAULT: StageView = { zoom: 1, x: 0, y: 0, rotation: 0 };
export const STAGE_MIN_ZOOM = 1;
/** One can zoom in at least this far, even for small images. */
export const STAGE_MAX_ZOOM_FLOOR = 8;
/** Beyond 1:1: up to four times an image pixel. */
export const STAGE_MAX_PIXEL_SCALE = 4;
export const STAGE_ZOOM_STEP = 1.25;
export const STAGE_PAN_STEP_PX = 60;

export function isQuarterTurn(rotation: Rotation): boolean {
  return rotation === 90 || rotation === 270;
}

export function rotateBy(rotation: Rotation, delta: 90 | -90): Rotation {
  return ((((rotation + delta) % 360) + 360) % 360) as Rotation;
}

/** Size of the fitted image in the stage (without rotation, zoom 1). */
export function containedSize(viewport: Size, natural: Size | null): Size {
  if (!natural || natural.width <= 0 || natural.height <= 0 || viewport.width <= 0 || viewport.height <= 0) {
    return { width: Math.max(0, viewport.width), height: Math.max(0, viewport.height) };
  }
  const factor = Math.min(viewport.width / natural.width, viewport.height / natural.height);
  return { width: natural.width * factor, height: natural.height * factor };
}

/** Extra factor that makes the rotated image fit entirely into the stage again. */
export function fitFactor(viewport: Size, natural: Size | null, rotation: Rotation): number {
  if (!isQuarterTurn(rotation)) return 1;
  const contained = containedSize(viewport, natural);
  if (contained.width <= 0 || contained.height <= 0) return 1;
  return Math.min(viewport.width / contained.height, viewport.height / contained.width);
}

/** CSS `scale` for the view (fit factor × zoom). */
export function effectiveScale(viewport: Size, natural: Size | null, view: StageView): number {
  return fitFactor(viewport, natural, view.rotation) * view.zoom;
}

/** Visible extent of the image in the stage (after rotation and zoom). */
export function displayedSize(viewport: Size, natural: Size | null, view: StageView): Size {
  const contained = containedSize(viewport, natural);
  const scale = effectiveScale(viewport, natural, view);
  return isQuarterTurn(view.rotation)
    ? { width: contained.height * scale, height: contained.width * scale }
    : { width: contained.width * scale, height: contained.height * scale };
}

/** Zoom at which one pixel of the loaded rendition equals one CSS pixel; `null` without image dimensions. */
export function oneToOneZoom(viewport: Size, natural: Size | null, rotation: Rotation): number | null {
  if (!natural || natural.width <= 0) return null;
  const contained = containedSize(viewport, natural);
  const fittedWidth = contained.width * fitFactor(viewport, natural, rotation);
  return fittedWidth > 0 ? natural.width / fittedWidth : null;
}

/**
 * Smallest zoom: fitted — or 1:1 if the image is smaller than the
 * stage (an icon would be shown enlarged when fitted; 1:1 shrinks it).
 */
export function minZoom(viewport: Size, natural: Size | null, rotation: Rotation): number {
  const oneToOne = oneToOneZoom(viewport, natural, rotation);
  return oneToOne ? Math.min(STAGE_MIN_ZOOM, oneToOne) : STAGE_MIN_ZOOM;
}

export function maxZoom(viewport: Size, natural: Size | null, rotation: Rotation): number {
  const oneToOne = oneToOneZoom(viewport, natural, rotation);
  return Math.max(STAGE_MAX_ZOOM_FLOOR, oneToOne ? oneToOne * STAGE_MAX_PIXEL_SCALE : 0);
}

/** Share of image pixels in the rendition in percent (100 = 1:1); `null` without image dimensions. */
export function pixelPercent(viewport: Size, natural: Size | null, view: StageView): number | null {
  const oneToOne = oneToOneZoom(viewport, natural, view.rotation);
  return oneToOne ? Math.round((view.zoom / oneToOne) * 100) : null;
}

/** Clamp panning: the image cannot be dragged out of the stage. */
export function clampPan(viewport: Size, natural: Size | null, view: StageView): StageView {
  const shown = displayedSize(viewport, natural, view);
  const maxX = Math.max(0, (shown.width - viewport.width) / 2);
  const maxY = Math.max(0, (shown.height - viewport.height) / 2);
  const x = Math.min(maxX, Math.max(-maxX, view.x));
  const y = Math.min(maxY, Math.max(-maxY, view.y));
  return x === view.x && y === view.y ? view : { ...view, x, y };
}

/**
 * Go to `zoom` while keeping point `anchor` (relative to the stage centre)
 * fixed under the pointer.
 */
export function zoomTo(
  viewport: Size,
  natural: Size | null,
  view: StageView,
  zoom: number,
  anchor: { x: number; y: number } = { x: 0, y: 0 }
): StageView {
  const target = Math.min(
    maxZoom(viewport, natural, view.rotation),
    Math.max(minZoom(viewport, natural, view.rotation), zoom)
  );
  if (target === view.zoom) return view;
  const ratio = target / view.zoom;
  const next: StageView = {
    ...view,
    zoom: target,
    x: anchor.x - ratio * (anchor.x - view.x),
    y: anchor.y - ratio * (anchor.y - view.y)
  };
  // Fitted (or smaller): nothing to pan.
  return target <= STAGE_MIN_ZOOM ? { ...next, x: 0, y: 0 } : clampPan(viewport, natural, next);
}

export function panBy(viewport: Size, natural: Size | null, view: StageView, dx: number, dy: number): StageView {
  if (view.zoom <= STAGE_MIN_ZOOM) return view;
  return clampPan(viewport, natural, { ...view, x: view.x + dx, y: view.y + dy });
}

/** Rotate in 90° steps; zoom and viewport start over (fitted). */
export function rotate(view: StageView, delta: 90 | -90): StageView {
  return { zoom: 1, x: 0, y: 0, rotation: rotateBy(view.rotation, delta) };
}

export function isDefaultView(view: StageView): boolean {
  return view.zoom === 1 && view.x === 0 && view.y === 0 && view.rotation === 0;
}

/** CSS transform of the image layer. */
export function stageTransform(viewport: Size, natural: Size | null, view: StageView): string {
  if (isDefaultView(view)) return "none";
  const scale = effectiveScale(viewport, natural, view);
  return `translate(${round(view.x)}px, ${round(view.y)}px) rotate(${view.rotation}deg) scale(${round(scale, 4)})`;
}

function round(value: number, digits = 2): number {
  const factor = 10 ** digits;
  return Math.round(value * factor) / factor;
}
