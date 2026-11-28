// Image stage with zoom and panning, adapted to Preact and FLOW's i18n. The geometry lives unchanged in `image-stage-math.ts`, the styles in app.css
// (`.image-stage…`) and viewers.css.
import {
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useRef,
  useState
} from "react";
import { t } from "../../i18n";
import {
  type Size,
  type StageView,
  STAGE_PAN_STEP_PX,
  STAGE_VIEW_DEFAULT,
  STAGE_ZOOM_STEP,
  isDefaultView,
  maxZoom,
  minZoom,
  oneToOneZoom,
  panBy,
  pixelPercent,
  rotate,
  stageTransform,
  zoomTo
} from "./image-stage-math";

/**
 * Image stage with zoom, panning and rotation. View only: downloads are always the
 * unmodified original. A rotation is shown as "✦ enriched" below the image while it is in effect.
 *
 * Controls: mouse wheel (zooms around the pointer; when fitted, scrolling down keeps scrolling the
 * viewer), dragging pans, double click toggles between 1:1 and fitted; with focus "+"/"−",
 * "0" (reset), "R"/"⇧R" (rotate), arrow keys (pan only when zoomed in).
 */
export function ImageStage({
  children,
  resetKey,
  leading,
  label
}: {
  /** The image (an `<img>` somewhere inside). */
  children: ReactNode;
  /** Changes with the image: zoom, pan and rotation start over. */
  resetKey: string;
  /** On the left of the toolbar (e.g. "Thumbnail instead of original"). */
  leading?: ReactNode;
  label?: string;
}) {
  const viewportRef = useRef<HTMLDivElement | null>(null);
  const contentRef = useRef<HTMLDivElement | null>(null);
  const [view, setView] = useState<StageView>(STAGE_VIEW_DEFAULT);
  const [viewport, setViewport] = useState<Size>({ width: 0, height: 0 });
  const [natural, setNatural] = useState<Size | null>(null);
  const [dragging, setDragging] = useState(false);

  // The wheel listener is native (not passive) and lives across renders.
  const stateRef = useRef({ view, viewport, natural });
  stateRef.current = { view, viewport, natural };

  // New image: reset the view.
  useEffect(() => {
    setView(STAGE_VIEW_DEFAULT);
    setDragging(false);
  }, [resetKey]);

  // Dimensions of the stage.
  useEffect(() => {
    const element = viewportRef.current;
    if (!element) return undefined;
    const measure = () => {
      const next = { width: element.clientWidth, height: element.clientHeight };
      setViewport((current) => (current.width === next.width && current.height === next.height ? current : next));
    };
    measure();
    if (typeof ResizeObserver === "undefined") return undefined;
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  // Pixel size of the loaded <img> (`load` does not bubble, hence in the capture phase).
  useEffect(() => {
    const content = contentRef.current;
    if (!content) return undefined;
    const read = () => {
      const img = content.querySelector("img");
      const next = img && img.naturalWidth > 0 && img.naturalHeight > 0 ? { width: img.naturalWidth, height: img.naturalHeight } : null;
      setNatural((current) => (current?.width === next?.width && current?.height === next?.height ? current : next));
    };
    read();
    content.addEventListener("load", read, true);
    return () => content.removeEventListener("load", read, true);
  });

  const apply = useCallback((change: (state: { view: StageView; viewport: Size; natural: Size | null }) => StageView) => {
    setView((current) => change({ ...stateRef.current, view: current }));
  }, []);

  const zoomStep = useCallback(
    (direction: 1 | -1, anchor?: { x: number; y: number }) =>
      apply(({ view: v, viewport: vp, natural: nat }) => zoomTo(vp, nat, v, v.zoom * (direction > 0 ? STAGE_ZOOM_STEP : 1 / STAGE_ZOOM_STEP), anchor)),
    [apply]
  );

  const anchorOf = (clientX: number, clientY: number) => {
    const rect = viewportRef.current?.getBoundingClientRect();
    if (!rect) return { x: 0, y: 0 };
    return { x: clientX - rect.left - rect.width / 2, y: clientY - rect.top - rect.height / 2 };
  };

  // Mouse wheel: zooms around the pointer. Fitted and wheel down → the viewer scrolls normally.
  useEffect(() => {
    const element = viewportRef.current;
    if (!element) return undefined;
    const onWheel = (event: WheelEvent) => {
      if (event.deltaY === 0) return;
      const { view: v, viewport: vp, natural: nat } = stateRef.current;
      const hinein = event.deltaY < 0;
      if (!hinein && v.zoom <= minZoom(vp, nat, v.rotation)) return;
      event.preventDefault();
      const rect = element.getBoundingClientRect();
      const anchor = { x: event.clientX - rect.left - rect.width / 2, y: event.clientY - rect.top - rect.height / 2 };
      setView((current) => zoomTo(vp, nat, current, current.zoom * (hinein ? STAGE_ZOOM_STEP : 1 / STAGE_ZOOM_STEP), anchor));
    };
    element.addEventListener("wheel", onWheel, { passive: false });
    return () => element.removeEventListener("wheel", onWheel);
  }, []);

  // Dragging pans (only when zoomed in).
  const dragRef = useRef<{ pointerId: number; x: number; y: number } | null>(null);
  const onPointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (event.button !== 0 || view.zoom <= 1) return;
    dragRef.current = { pointerId: event.pointerId, x: event.clientX, y: event.clientY };
    event.currentTarget.setPointerCapture?.(event.pointerId);
    setDragging(true);
  };
  const onPointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) return;
    const dx = event.clientX - drag.x;
    const dy = event.clientY - drag.y;
    drag.x = event.clientX;
    drag.y = event.clientY;
    apply(({ view: v, viewport: vp, natural: nat }) => panBy(vp, nat, v, dx, dy));
  };
  const endDrag = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (dragRef.current?.pointerId !== event.pointerId) return;
    dragRef.current = null;
    setDragging(false);
  };

  const toggleOneToOne = (anchor?: { x: number; y: number }) =>
    apply(({ view: v, viewport: vp, natural: nat }) => {
      const oneToOne = oneToOneZoom(vp, nat, v.rotation);
      // Without image dimensions: double click zooms to double size or fits again.
      const target = oneToOne ?? 2;
      if (Math.abs(v.zoom - target) < 0.01 || (Math.abs(target - 1) < 0.01 && v.zoom !== 1)) return { ...v, zoom: 1, x: 0, y: 0 };
      return zoomTo(vp, nat, v, target, anchor);
    });

  const onKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.ctrlKey || event.metaKey || event.altKey) return;
    const handled = () => {
      event.preventDefault();
      event.stopPropagation();
    };
    switch (event.key) {
      case "+":
      case "=":
        handled();
        zoomStep(1);
        return;
      case "-":
      case "_":
      case "−":
        handled();
        zoomStep(-1);
        return;
      case "0":
        handled();
        setView(STAGE_VIEW_DEFAULT);
        return;
      case "r":
        handled();
        setView((current) => rotate(current, 90));
        return;
      case "R":
        handled();
        setView((current) => rotate(current, -90));
        return;
      case "ArrowLeft":
      case "ArrowRight":
      case "ArrowUp":
      case "ArrowDown": {
        // When fitted, the arrow keys belong to switching to the neighbouring object.
        if (view.zoom <= 1) return;
        handled();
        const step = event.shiftKey ? STAGE_PAN_STEP_PX * 4 : STAGE_PAN_STEP_PX;
        const dx = event.key === "ArrowLeft" ? step : event.key === "ArrowRight" ? -step : 0;
        const dy = event.key === "ArrowUp" ? step : event.key === "ArrowDown" ? -step : 0;
        apply(({ view: v, viewport: vp, natural: nat }) => panBy(vp, nat, v, dx, dy));
        return;
      }
      default:
    }
  };

  const percent = pixelPercent(viewport, natural, view);
  const oneToOne = oneToOneZoom(viewport, natural, view.rotation);
  const canZoomIn = view.zoom < maxZoom(viewport, natural, view.rotation) - 1e-6;
  const canZoomOut = view.zoom > minZoom(viewport, natural, view.rotation) + 1e-6;
  const atOneToOne = oneToOne !== null && Math.abs(view.zoom - oneToOne) < 0.01;
  const isDefault = isDefaultView(view);
  const zoomLabel = percent !== null ? `${percent} %` : `${Math.round(view.zoom * 100) / 100}×`;
  const classNames = ["image-stage", view.zoom > 1 ? "image-stage--zoomed" : "", view.rotation !== 0 ? "image-stage--rotated" : "", dragging ? "image-stage--dragging" : ""]
    .filter(Boolean)
    .join(" ");

  return (
    <div className={classNames} data-zoom={view.zoom} data-rotation={view.rotation}>
      <div className="image-stage__bar">
        {leading ? <div className="image-stage__leading">{leading}</div> : null}
        <div className="image-stage__tools" role="toolbar" aria-label={t("Image view")}>
          <button type="button" className="image-stage__button" onClick={() => zoomStep(-1)} disabled={!canZoomOut} title={t("Zoom out (−)")} aria-label={t("Zoom out")}>
            −
          </button>
          <output
            className="image-stage__value"
            title={percent !== null ? t("Scale of the loaded rendering (100 % = one image pixel per screen pixel)") : t("Magnification relative to “fit”")}
            aria-live="polite"
          >
            {zoomLabel}
          </output>
          <button type="button" className="image-stage__button" onClick={() => zoomStep(1)} disabled={!canZoomIn} title={t("Zoom in (+)")} aria-label={t("Zoom in")}>
            +
          </button>
          <button
            type="button"
            className="image-stage__button image-stage__button--text"
            onClick={() => toggleOneToOne()}
            disabled={oneToOne === null}
            aria-pressed={atOneToOne}
            title={t("1:1 — one image pixel per screen pixel (double-click in the image)")}
          >
            1:1
          </button>
          <span className="image-stage__divider" aria-hidden="true" />
          <button
            type="button"
            className="image-stage__button"
            onClick={() => setView((current) => rotate(current, -90))}
            title={t("Rotate view 90° left (⇧R) — the file stays unchanged")}
            aria-label={t("Rotate view left")}
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <polyline points="1 4 1 10 7 10" />
              <path d="M3.51 15a9 9 0 1 0 2.13-9.36L1 10" />
            </svg>
          </button>
          <button
            type="button"
            className="image-stage__button"
            onClick={() => setView((current) => rotate(current, 90))}
            title={t("Rotate view 90° right (R) — the file stays unchanged")}
            aria-label={t("Rotate view right")}
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <polyline points="23 4 23 10 17 10" />
              <path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10" />
            </svg>
          </button>
          <button
            type="button"
            className="image-stage__button image-stage__button--text"
            onClick={() => setView(STAGE_VIEW_DEFAULT)}
            disabled={isDefault}
            title={t("Reset view: fit, not rotated (0)")}
          >
            {t("Reset")}
          </button>
        </div>
      </div>
      <div
        ref={viewportRef}
        className="image-stage__viewport"
        tabIndex={0}
        role="group"
        aria-label={t("{label} — mouse wheel or +/− zooms, drag or arrow keys pan, double-click 1:1, R rotates, 0 resets", { label: label ?? t("Picture") })}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={endDrag}
        onPointerCancel={endDrag}
        onDblClick={(event) => toggleOneToOne(anchorOf(event.clientX, event.clientY))}
        onKeyDown={onKeyDown}
      >
        <div ref={contentRef} className="image-stage__content" style={isDefault ? undefined : { transform: stageTransform(viewport, natural, view) }}>
          {children}
        </div>
      </div>
      {/* Hint BELOW the stage: above it, it would shift the image under the pointer. */}
      {view.rotation !== 0 ? (
        <p className="image-stage__note" role="status">
          <span className="enriched-badge" title={t("enriched: view rotated by {deg}° in the viewer — the rotation does not come from the source; file, preview and download stay unchanged", { deg: view.rotation })}>
            <span aria-hidden="true">✦</span> {t("View rotated by {deg}°", { deg: view.rotation })}
          </span>
        </p>
      ) : null}
    </div>
  );
}
