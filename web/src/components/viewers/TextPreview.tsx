// Text preview of a file (text/*), rendered as `.document-preview-text`. At most the first TEXT_PREVIEW_MAX_BYTES are read via
// `api.mediaUrl` (HTTP range); the text is never rendered as HTML, not even for text/html.
import { Hl } from "../Highlight";
import { useEffect, useState } from "react";
import { formatBytes } from "../../format";
import { t } from "../../i18n";
import { fetchByteRange, isAbortError } from "./fetch-bytes";
import { ViewerEmpty, ViewerLoading } from "./ViewerStatus";

/** Size limit of the text preview (bytes from the start of the file). */
export const TEXT_PREVIEW_MAX_BYTES = 256 * 1024;

type State = { phase: "loading" } | { phase: "ready"; text: string; shown: number; total: number | null } | { phase: "failed"; message: string };

export function TextPreview({ url, size }: { url: string; size: number | null }) {
  const [state, setState] = useState<State>({ phase: "loading" });

  useEffect(() => {
    const controller = new AbortController();
    setState({ phase: "loading" });
    fetchByteRange(url, 0, TEXT_PREVIEW_MAX_BYTES, controller.signal)
      .then(({ bytes, total }) => {
        if (controller.signal.aborted) return;
        const all = total ?? size;
        const cut = all !== null ? bytes.length < all : bytes.length >= TEXT_PREVIEW_MAX_BYTES;
        // `stream: true` holds back a UTF-8 character cut in half at the boundary instead of appending "�".
        const text = new TextDecoder("utf-8").decode(bytes, { stream: cut });
        setState({ phase: "ready", text, shown: bytes.length, total: cut ? all : bytes.length });
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted || isAbortError(error)) return;
        setState({ phase: "failed", message: error instanceof Error ? error.message : String(error) });
      });
    return () => controller.abort();
  }, [url, size]);

  if (state.phase === "loading") return <ViewerLoading label={t("Loading text …")} />;
  if (state.phase === "failed")
    return (
      <div className="viewer-card">
        <h3>{t("Text could not be loaded")}</h3>
        <p>{state.message}</p>
      </div>
    );
  if (!state.text.trim()) return <ViewerEmpty label={t("No text")} />;
  const cut = state.total === null || state.shown < state.total;
  return (
    <div className="viewer-stack">
      {cut ? (
        <p className="office-pane__notice" role="note">
          {state.total !== null
            ? t("Truncated: showing the first {shown} of {total}.", { shown: formatBytes(state.shown), total: formatBytes(state.total) })
            : t("Truncated: showing the first {shown}.", { shown: formatBytes(state.shown) })}
        </p>
      ) : null}
      <pre className="document-preview-text">
        <Hl text={state.text} />
      </pre>
    </div>
  );
}
