// Property list of a file: a binary plist (`bplist00`) as a tree of keys and typed values, an XML
// plist as its text. Reads at most PLIST_MAX_BYTES of the original.
import { useEffect, useState } from "react";
import { formatBytes, formatCount } from "../../../format";
import { t } from "../../../i18n";
import { fetchBytesLimited, isAbortError } from "../fetch-bytes";
import { TextPreview } from "../TextPreview";
import { ViewerLoading } from "../ViewerStatus";
import { isBplist, parseBplist, plistDateMs, type PlistNode } from "./bplist";

/** Largest plist decoded in the browser. */
export const PLIST_MAX_BYTES = 16 * 1024 * 1024;
/** Bytes of a data value shown as hex. */
const DATA_SHOWN = 64;

type State = { phase: "loading" } | { phase: "binary"; root: PlistNode } | { phase: "text" } | { phase: "failed"; message: string };

export function PlistView({ url, size }: { url: string; size: number | null }) {
  const [state, setState] = useState<State>({ phase: "loading" });
  useEffect(() => {
    const controller = new AbortController();
    setState({ phase: "loading" });
    fetchBytesLimited(url, PLIST_MAX_BYTES, controller.signal)
      .then((buf) => {
        if (controller.signal.aborted) return;
        if (buf === "too_large") return setState({ phase: "failed", message: t("Too large for the plist view (more than {max}).", { max: formatBytes(PLIST_MAX_BYTES) }) });
        const bytes = new Uint8Array(buf);
        if (!isBplist(bytes)) return setState({ phase: "text" });
        try {
          setState({ phase: "binary", root: parseBplist(bytes) });
        } catch (e) {
          setState({ phase: "failed", message: t("Binary plist not readable: {error}", { error: e instanceof Error ? e.message : String(e) }) });
        }
      })
      .catch((e: unknown) => {
        if (controller.signal.aborted || isAbortError(e)) return;
        setState({ phase: "failed", message: e instanceof Error ? e.message : String(e) });
      });
    return () => controller.abort();
  }, [url]);
  if (state.phase === "loading") return <ViewerLoading label={t("Reading the plist …")} />;
  if (state.phase === "text") return <TextPreview url={url} size={size} />;
  if (state.phase === "failed") return <p className="hex-view__status">{state.message}</p>;
  return (
    <div className="plist-view">
      <p className="st-hint">{t("Binary property list, decoded. Dates are shown in UTC; data as hex.")}</p>
      <ul className="plist-view__tree">
        <PlistItem name={t("Root")} node={state.root} open />
      </ul>
    </div>
  );
}

const typeName = (n: PlistNode) => n.t;

/** Text of a scalar value; null for collections. */
function scalar(n: PlistNode): string | null {
  switch (n.t) {
    case "null":
      return "null";
    case "bool":
      return n.v ? "true" : "false";
    case "int":
    case "real":
      return String(n.v);
    case "date": {
      const ms = plistDateMs(n.v);
      const iso = Number.isFinite(ms) && Math.abs(ms) < 8.64e15 ? new Date(ms).toISOString().replace("T", " ").replace(/\.000Z$|Z$/, "") : String(n.v);
      return `${iso} UTC (${n.v})`;
    }
    case "data": {
      const hex = Array.from(n.v.subarray(0, DATA_SHOWN), (b) => b.toString(16).padStart(2, "0")).join(" ");
      return `${hex}${n.v.length > DATA_SHOWN ? " …" : ""} (${t("{n} bytes", { n: formatCount(n.v.length) })})`;
    }
    case "string":
      return n.v;
    case "uid":
      return `UID ${n.v}`;
    case "cycle":
      return t("reference to object {n} (cycle)", { n: n.v });
    default:
      return null;
  }
}

function PlistItem({ name, node, open }: { name: string; node: PlistNode; open?: boolean }) {
  const s = scalar(node);
  if (s !== null)
    return (
      <li className="plist-view__row">
        <span className="plist-view__key">{name}</span> <span className="plist-view__type">{typeName(node)}</span> <span className="plist-view__value st-mono">{s}</span>
      </li>
    );
  const children: Array<[string, PlistNode]> = node.t === "dict" ? node.v : node.t === "array" || node.t === "set" ? node.v.map((c, i) => [String(i), c]) : [];
  return (
    <li className="plist-view__row">
      <details open={open}>
        <summary>
          <span className="plist-view__key">{name}</span> <span className="plist-view__type">{typeName(node)}</span> <span className="st-mut">({formatCount(children.length)})</span>
        </summary>
        <ul className="plist-view__tree">
          {children.map(([k, c], i) => (
            <PlistItem key={i} name={k} node={c} />
          ))}
        </ul>
      </details>
    </li>
  );
}
