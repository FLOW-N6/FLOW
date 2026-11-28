import { createContext, useContext, useState, type ReactNode } from "react";
import { Svg } from "../icons";
import { t } from "../i18n";

/** Arrangement of workspace and viewer: side by side (default) or stacked (e.g. on a laptop). */
const LayoutContext = createContext<{ stacked: boolean; toggle: () => void } | null>(null);

const STACK_KEY = "flown6-viewer-stacked";

/** Remembered arrangement per area; without an own choice `fallback` applies. */
function storedStacked(scope: string, fallback: boolean): boolean {
  try {
    const v = localStorage.getItem(`${STACK_KEY}:${scope}`);
    return v === null ? fallback : v === "1";
  } catch {
    return fallback;
  }
}

/** Button in a viewer's header: table and viewer stacked instead of side by side (and back). Outside
 *  a [`ViewerLayout`] nothing appears. */
export function LayoutSwitch({ className = "viewer-window-button" }: { className?: string }) {
  const ctx = useContext(LayoutContext);
  if (!ctx) return null;
  const label = ctx.stacked ? t("Table and viewer side by side") : t("Table and viewer stacked");
  return (
    <button type="button" className={className} aria-label={label} title={label} aria-pressed={ctx.stacked} data-layout-switch onClick={ctx.toggle}>
      <Svg strokeWidth={1.6} viewBox="0 0 20 20">
        <rect x="3" y="4" width="14" height="12" rx="1.5" />
        {ctx.stacked ? <path d="M11 4v12" /> : <path d="M3 10.5h14" />}
      </Svg>
    </button>
  );
}

/** Workspace + resizable, collapsible viewer (analysis-layout / viewer-layout): to the right
 *  or – via [`LayoutSwitch`] – below. `stackScope` separates the remembered arrangement per area,
 *  `defaultStacked` is its default (timeline: stacked). `stackedViewerFirst` puts the viewer above
 *  the table when stacked (timeline: plot on top, table below); side by side is unaffected. */
export function ViewerLayout({ main, viewer, collapsed, onCollapsed, mainClassName, viewerClassName, layoutClassName, width: initialWidth = 435, variant = "analysis", tableCollapsed: tableCollapsedProp = false, onTableCollapsed, empty = false, stackScope = "main", defaultStacked = false, stackedViewerFirst = false }: {
  main: ReactNode;
  viewer: ReactNode;
  collapsed: boolean;
  onCollapsed: (c: boolean) => void;
  mainClassName?: string;
  viewerClassName?: string;
  layoutClassName?: string;
  width?: number;
  variant?: "analysis" | "viewer";
  /** Map: table collapsed, the viewer fills the area. */
  tableCollapsed?: boolean;
  onTableCollapsed?: (c: boolean) => void;
  /** Nothing selected: the viewer has no content, "Show viewer" would have no effect. */
  empty?: boolean;
  stackScope?: string;
  defaultStacked?: boolean;
  stackedViewerFirst?: boolean;
}) {
  const [width, setWidth] = useState(initialWidth);
  const [stacked, setStacked] = useState(() => storedStacked(stackScope, defaultStacked));
  const [height, setHeight] = useState(() => Math.round(window.innerHeight * 0.44));
  const toggleStacked = () => {
    const next = !stacked;
    setStacked(next);
    try {
      localStorage.setItem(`${STACK_KEY}:${stackScope}`, next ? "1" : "0");
    } catch {
      // without storage it applies only to this session
    }
  };
  // Stacked there is no collapsed table (map): the viewer lies below anyway.
  const tableCollapsed = tableCollapsedProp && !stacked;
  const startDragY = (e: PointerEvent) => {
    if ((e.target as HTMLElement).closest("button")) return;
    e.preventDefault();
    const y0 = e.clientY;
    const h0 = height;
    const room = (e.currentTarget as HTMLElement).parentElement?.clientHeight ?? window.innerHeight;
    // Viewer on top: dragging down enlarges it.
    const dir = stackedViewerFirst ? -1 : 1;
    const move = (ev: PointerEvent) => setHeight(Math.min(Math.max(140, h0 - dir * (ev.clientY - y0)), Math.max(140, room - 150)));
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  };
  const startDrag = (e: PointerEvent) => {
    if ((e.target as HTMLElement).closest("button")) return;
    e.preventDefault();
    const x0 = e.clientX;
    const w0 = width;
    const move = (ev: PointerEvent) => setWidth(Math.min(Math.max(320, w0 - (ev.clientX - x0)), window.innerWidth - 520));
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  };
  const a = variant === "analysis";
  const layoutClass = [
    a ? "analysis-layout" : "viewer-layout",
    layoutClassName,
    collapsed ? (a ? "analysis-layout--collapsed" : "viewer-layout--collapsed") : "",
    tableCollapsed && !collapsed ? "analysis-layout--table-collapsed" : ""
  ]
    .filter(Boolean)
    .join(" ");
  if (stacked) {
    const cls = [a ? "analysis-layout" : "viewer-layout", layoutClassName, "layout--stacked", stackedViewerFirst ? "layout--stacked-viewer-first" : "", collapsed ? "layout--stacked-collapsed" : ""].filter(Boolean).join(" ");
    return (
      <LayoutContext.Provider value={{ stacked, toggle: toggleStacked }}>
        <section className={cls} style={collapsed ? undefined : { ["--viewer-panel-height" as string]: `${height}px` }}>
          <article className={["workspace-surface workspace-surface--main", a ? "analysis-layout__main" : "viewer-layout__main", mainClassName].filter(Boolean).join(" ")}>{main}</article>
          {collapsed ? (
            <div className="stack-bar">
              <button type="button" className="stack-bar__button" disabled={empty} onClick={() => onCollapsed(false)}>
                <Svg strokeWidth={2} viewBox="0 0 20 20">
                  <path d="M5.5 12.5 10 8l4.5 4.5" />
                </Svg>
                {empty ? t("Viewer: select a row") : t("Show viewer")}
              </button>
              <LayoutSwitch className="stack-bar__button stack-bar__button--icon" />
            </div>
          ) : (
            <>
              <div className="stack-resizer" role="separator" aria-orientation="horizontal" aria-label={t("Resize viewer height")} aria-valuetext={t("{n} pixels high", { n: height })} onPointerDown={startDragY} />
              <aside className={["workspace-surface workspace-surface--viewer", a ? "analysis-layout__viewer" : "viewer-layout__side", viewerClassName].filter(Boolean).join(" ")}>{viewer}</aside>
            </>
          )}
        </section>
      </LayoutContext.Provider>
    );
  }
  const resizerClass = ["viewer-resizer", collapsed ? "viewer-resizer--collapsed" : "", tableCollapsed && !collapsed ? "viewer-resizer--table-collapsed" : ""].filter(Boolean).join(" ");
  return (
    <LayoutContext.Provider value={{ stacked, toggle: toggleStacked }}>
    <section className={layoutClass} style={collapsed ? undefined : { ["--viewer-panel-width" as string]: `${width}px` }}>
      <article className={["workspace-surface workspace-surface--main", a ? "analysis-layout__main" : "viewer-layout__main", mainClassName].filter(Boolean).join(" ")}>{main}</article>
      <div
        className={resizerClass}
        role="separator"
        aria-label={t("Resize viewer")}
        aria-valuetext={collapsed ? t("Viewer collapsed") : tableCollapsed ? t("Table collapsed") : t("{n} pixels wide", { n: width })}
        onPointerDown={collapsed || tableCollapsed ? undefined : startDrag}
      >
        <button
          type="button"
          className="viewer-resizer__toggle"
          aria-label={collapsed ? t("Show viewer") : t("Collapse viewer")}
          title={collapsed ? t("Show viewer") : undefined}
          disabled={collapsed && empty}
          onClick={() => onCollapsed(!collapsed)}
        >
          <span className="viewer-resizer__toggle-icon">
            <Svg strokeWidth={2} viewBox="0 0 20 20">
              <path d="M7.5 5.5 12 10l-4.5 4.5" />
            </Svg>
          </span>
        </button>
        {tableCollapsed && !collapsed && onTableCollapsed ? (
          <button type="button" className="viewer-resizer__toggle viewer-resizer__table-toggle" aria-label={t("Show table")} title={t("Show table")} onClick={() => onTableCollapsed(false)}>
            <span className="viewer-resizer__toggle-icon">
              <Svg strokeWidth={2} viewBox="0 0 20 20">
                <path d="M7.5 5.5 12 10l-4.5 4.5" />
              </Svg>
            </span>
          </button>
        ) : null}
      </div>
      <aside
        className={[
          "workspace-surface workspace-surface--viewer",
          a ? "analysis-layout__viewer" : "viewer-layout__side",
          viewerClassName,
          collapsed ? "viewer-pane--collapsed" : ""
        ]
          .filter(Boolean)
          .join(" ")}
      >
        {collapsed ? (
          // Collapsed: the column says what opens here, instead of an empty card. Only a label: the
          // toggle of the resizer lies over the whole column and takes the click and the keyboard.
          <div className={empty ? "viewer-pane__handle viewer-pane__handle--empty" : "viewer-pane__handle"} aria-hidden="true">
            <Svg strokeWidth={2} viewBox="0 0 20 20">
              <path d="M12.5 5.5 8 10l4.500 4.500" />
            </Svg>
            <span>{t("Details")}</span>
          </div>
        ) : (
          viewer
        )}
      </aside>
    </section>
    </LayoutContext.Provider>
  );
}
