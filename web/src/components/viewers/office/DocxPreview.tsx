// DOCX preview in the browser (rendered in one piece), adapted to Preact and FLOW's adapter. No rendering
// in slices (accesses library internals) and no text-extract fallback (there is no server route
// for it); search terms are highlighted in the generated HTML.
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { highlightHtml, useSearchTerms } from "../../Highlight";
// Static, not `import()`: the HTML export embeds exactly one module script; a lazily loaded
// chunk would not be reachable there.
import { parseAsync, renderDocument, type HElement, type Options } from "docx-preview";
import { formatBytes } from "../../../format";
import { t } from "../../../i18n";
import { fetchBytesLimited, isAbortError } from "../fetch-bytes";
import { ViewerLoading } from "../ViewerStatus";
import { blurDocxImages, buildDocxSrcDoc, sanitizeRenderedDocx } from "./sanitize-docx";
import { checkZipBudget, type ZipBudgetVerdict } from "./zip-budget";

/** Upper limit of the browser preview; larger documents only as download. */
export const DOCX_PREVIEW_MAX_BYTES = 30 * 1024 * 1024;
/** Padding of the docx-preview wrapper per page (library default style). */
const WRAPPER_PADDING_PX = 30;

const RENDER_OPTIONS: Partial<Options> = {
  className: "docx",
  inWrapper: true,
  breakPages: true,
  // Images and fonts as data: URL instead of blob: — the srcdoc document has no access to
  // the app's object URLs, and the CSP only allows data:.
  useBase64URL: true,
  renderHeaders: true,
  renderFooters: true,
  renderFootnotes: true,
  renderEndnotes: true,
  // Comments and track changes are forensically relevant.
  renderComments: true,
  renderChanges: true,
  // altChunk embeds raw HTML from the document as an iframe — never.
  renderAltChunks: false,
  // Tab stop calculation measures in the live DOM; pointless in the detached document.
  experimental: false,
  ignoreLastRenderedPageBreak: true
};

/**
 * Element factory of docx-preview, bound to a detached document without a browsing context:
 * there the browser loads nothing, not even the images, before sanitizing could check them.
 */
function createDetachedElementFactory(target: Document): (elem: HElement | Node | string) => Node {
  const h = (elem: HElement | Node | string): Node => {
    if (typeof elem === "string") return target.createTextNode(elem);
    if (elem instanceof Node) return elem;
    const { ns, tagName, className, style, children, ...props } = elem;
    if (tagName === "#fragment") return target.createDocumentFragment();
    if (tagName === "#comment") return target.createComment(String(children?.[0] ?? ""));
    const result = ns ? target.createElementNS(ns, tagName) : target.createElement(tagName);
    if (className) result.setAttribute("class", className);
    if (style) {
      if (typeof style === "string") result.setAttribute("style", style);
      else Object.assign((result as HTMLElement).style, style);
    }
    for (const [key, value] of Object.entries(props)) {
      if (value !== undefined) (result as unknown as Record<string, unknown>)[key] = value;
    }
    children?.forEach((child) => result.appendChild(h(child)));
    return result;
  };
  return h;
}

function pageWidthPx(page: HTMLElement): number {
  const match = /^([\d.]+)pt$/.exec(page.style.width.trim());
  return match ? (Number(match[1]) * 96) / 72 : 0;
}

/** DOCX bytes → sanitized srcdoc document plus the width of the widest page. */
export async function renderDocxToSrcDoc(bytes: ArrayBuffer): Promise<{ srcDoc: string; pageWidthPx: number | null }> {
  const detached = document.implementation.createHTMLDocument("docx-preview");
  const options: Partial<Options> = { ...RENDER_OPTIONS, h: createDetachedElementFactory(detached) };
  const parsed = await parseAsync(bytes, options);
  const nodes = await renderDocument(parsed, options);
  const container = detached.createElement("div");
  for (const node of nodes) container.appendChild(node.ownerDocument === detached ? node : detached.adoptNode(node));
  const srcDoc = buildDocxSrcDoc(sanitizeRenderedDocx(container));
  const widest = Array.from(container.querySelectorAll<HTMLElement>("section.docx")).reduce((max, page) => Math.max(max, pageWidthPx(page)), 0);
  return { srcDoc, pageWidthPx: widest > 0 ? Math.ceil(widest + 2 * WRAPPER_PADDING_PX) : null };
}

/**
 * Fit the page to the viewer width. The document in the sandbox iframe cannot scale itself
 * (no scripts); instead the iframe gets the full page width and is scaled down as
 * a whole.
 */
function useFitScale(pageWidth: number | null) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [box, setBox] = useState<{ width: number; height: number } | null>(null);
  useEffect(() => {
    const element = containerRef.current;
    if (!element || typeof ResizeObserver === "undefined") return undefined;
    const measure = () => setBox({ width: element.clientWidth, height: element.clientHeight });
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, [pageWidth]);
  if (!pageWidth || !box || box.width <= 0 || box.height <= 0) return { containerRef, frameStyle: undefined };
  // Margin for the iframe's scrollbar.
  const scale = Math.min(1, box.width / (pageWidth + 16));
  if (scale >= 1) return { containerRef, frameStyle: undefined };
  return {
    containerRef,
    frameStyle: { width: `${pageWidth + 16}px`, height: `${box.height / scale}px`, transform: `scale(${scale})`, transformOrigin: "0 0" }
  };
}

/** Understandable message why the browser preview is NOT created. */
function describeZipBudgetVerdict(verdict: Extract<ZipBudgetVerdict, { ok: false }>): string {
  if (verdict.reason === "too_many_entries") return t("The document contains more than {limit} archive entries — no browser preview.", { limit: verdict.limit });
  if (verdict.reason === "suspicious") {
    const reason =
      verdict.detail === "zip64"
        ? t("ZIP64 archive")
        : verdict.detail === "verfahren-unbekannt"
          ? t("unknown compression method")
          : verdict.detail === "kein-zip"
            ? t("not a ZIP archive")
            : t("directory damaged or inconsistent");
    return t("The document's archive is suspicious ({reason}) — no browser preview.", { reason });
  }
  return t("Unpacked, the document would be {size} (limit {limit}) — no browser preview.", { size: formatBytes(verdict.bytes), limit: formatBytes(verdict.limit) });
}

type PaneState =
  | { phase: "loading" }
  | { phase: "ready"; srcDoc: string; pageWidthPx: number | null }
  | { phase: "too_large"; verdict?: Extract<ZipBudgetVerdict, { ok: false }> }
  | { phase: "failed"; message: string };

/**
 * "Preview" tab for DOCX: docx-preview renders the original in the browser. Only the
 * sanitized HTML is shown, as `srcdoc` in `<iframe sandbox="">` (no scripts, own origin) with
 * a CSP that forbids any loading. `blurred`: the images are blurred, the text stays readable;
 * `eye` is the button to reveal this document.
 */
export function DocxPreview({ url, size, blurred, eye, fallback }: { url: string; size: number | null; blurred?: boolean; eye?: ReactNode; fallback: ReactNode }) {
  const [state, setState] = useState<PaneState>({ phase: "loading" });
  const terms = useSearchTerms();
  const { containerRef, frameStyle } = useFitScale(state.phase === "ready" ? state.pageWidthPx : null);
  // Highlighting parses the whole document (often several MB with embedded images): only for a new
  // document or new search, not on every render (resize, toast, context menu …).
  const highlighted = useMemo(() => (state.phase === "ready" ? highlightHtml(state.srcDoc, terms) : ""), [state, terms]);
  const shownDoc = useMemo(() => (blurred ? blurDocxImages(highlighted) : highlighted), [highlighted, blurred]);

  useEffect(() => {
    if (size !== null && size > DOCX_PREVIEW_MAX_BYTES) {
      setState({ phase: "too_large" });
      return undefined;
    }
    const controller = new AbortController();
    setState({ phase: "loading" });
    void (async () => {
      try {
        const bytes = await fetchBytesLimited(url, DOCX_PREVIEW_MAX_BYTES, controller.signal);
        if (controller.signal.aborted) return;
        if (bytes === "too_large") return setState({ phase: "too_large" });
        // Unpack limit BEFORE parsing — otherwise JSZip unpacks without limit on the main thread.
        const verdict = await checkZipBudget(bytes, {}, controller.signal);
        if (controller.signal.aborted) return;
        // "Not a ZIP" is not a bomb: JSZip fails on it immediately and names the reason.
        if (!verdict.ok && !(verdict.reason === "suspicious" && verdict.detail === "kein-zip")) return setState({ phase: "too_large", verdict });
        const result = await renderDocxToSrcDoc(bytes);
        if (!controller.signal.aborted) setState({ phase: "ready", ...result });
      } catch (error) {
        if (controller.signal.aborted || isAbortError(error)) return;
        setState({ phase: "failed", message: error instanceof Error && error.message ? error.message : String(error) });
      }
    })();
    return () => controller.abort();
  }, [url, size]);

  if (state.phase === "loading") return <ViewerLoading label={t("Creating DOCX preview …")} />;
  if (state.phase === "ready") {
    return (
      <div className="office-pane">
        <p className="office-pane__badge">{t("Browser preview (docx-preview) — layout may differ from the original")}</p>
        <div className="wb-blurbox wb-blurbox--frame">
          <div className="document-frame office-pane__frame" ref={containerRef}>
            <iframe title={t("DOCX preview")} sandbox="" srcDoc={shownDoc} style={frameStyle} />
          </div>
          {eye}
        </div>
      </div>
    );
  }
  return (
    <div className="office-pane">
      <div className="office-pane__notice" role="status">
        <span>
          {state.phase === "too_large" ? (
            state.verdict ? (
              describeZipBudgetVerdict(state.verdict)
            ) : (
              t("The document is larger than {limit} — no browser preview.", { limit: formatBytes(DOCX_PREVIEW_MAX_BYTES) })
            )
          ) : (
            <>
              <strong>{t("DOCX preview failed:")}</strong> {state.message}
            </>
          )}
        </span>
      </div>
      {fallback}
    </div>
  );
}
