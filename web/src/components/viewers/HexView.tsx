// Hex view of the original, adapted to Preact and i18n. Reads page by page via HTTP range through
// `api.mediaUrl` — even large files are never loaded in full.
import { useEffect, useState } from "react";
import { formatCount } from "../../format";
import { t } from "../../i18n";
import { fetchByteRange } from "./fetch-bytes";

/** Bytes per hex page: 256 lines of 16 bytes. */
export const HEX_PAGE_SIZE = 4096;

/** Hex dump lines: offset, 16 bytes hex, printable ASCII characters. */
export function formatHexLines(bytes: Uint8Array, baseOffset: number): Array<{ offset: string; hex: string; ascii: string }> {
  const lines: Array<{ offset: string; hex: string; ascii: string }> = [];
  for (let start = 0; start < bytes.length; start += 16) {
    const slice = bytes.subarray(start, Math.min(start + 16, bytes.length));
    const hexParts: string[] = [];
    let ascii = "";
    for (let index = 0; index < 16; index += 1) {
      if (index < slice.length) {
        const byte = slice[index]!;
        hexParts.push(byte.toString(16).padStart(2, "0"));
        ascii += byte >= 0x20 && byte < 0x7f ? String.fromCharCode(byte) : ".";
      } else {
        hexParts.push("  ");
      }
    }
    lines.push({ offset: (baseOffset + start).toString(16).padStart(8, "0"), hex: `${hexParts.slice(0, 8).join(" ")}  ${hexParts.slice(8).join(" ")}`, ascii });
  }
  return lines;
}

/** Offset typed by the examiner: `0x…` or with hex letters as hex, otherwise decimal; null if invalid. */
export function parseOffset(text: string): number | null {
  const s = text.trim().replace(/[\s’'_,]/g, "");
  if (!s) return null;
  const hex = /^0x([0-9a-f]+)$/i.exec(s)?.[1] ?? (/^[0-9a-f]*[a-f][0-9a-f]*$/i.test(s) ? s : null);
  const v = hex !== null ? parseInt(hex, 16) : /^\d+$/.test(s) ? Number(s) : NaN;
  return Number.isSafeInteger(v) && v >= 0 ? v : null;
}

const pageOf = (o: number) => Math.floor(o / HEX_PAGE_SIZE) * HEX_PAGE_SIZE;

export function HexView({ url, size, initialOffset }: { url: string; size: number | null; /** Byte to open at (e.g. a carved medium's offset); its line is marked. */ initialOffset?: number | null }) {
  // The offset belongs to its file: another file starts at its initial offset in the same render
  // (no request for the old offset in the new file).
  const start = initialOffset != null && initialOffset >= 0 ? initialOffset : null;
  const [at, setAt] = useState<{ url: string; offset: number; mark: number | null }>({ url, offset: start === null ? 0 : pageOf(start), mark: start });
  const offset = at.url === url ? at.offset : start === null ? 0 : pageOf(start);
  const mark = at.url === url ? at.mark : start;
  const setOffset = (o: number) => setAt({ url, offset: o, mark: null });
  const [goto, setGoto] = useState("");
  const [gotoBad, setGotoBad] = useState(false);
  const jump = () => {
    const o = parseOffset(goto);
    const max = size ?? state?.total ?? null;
    if (o === null || (max !== null && o >= max)) {
      setGotoBad(true);
      return;
    }
    setGotoBad(false);
    setAt({ url, offset: pageOf(o), mark: o });
  };
  const [state, setState] = useState<{ url: string; offset: number; bytes: Uint8Array; total: number | null } | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** Bumped by "Try again" after a page that could not be read. */
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    setError(null);
    fetchByteRange(url, offset, HEX_PAGE_SIZE, controller.signal)
      .then((r) => {
        if (!controller.signal.aborted) setState({ url, offset, bytes: r.bytes, total: r.total ?? size });
      })
      .catch((failure: unknown) => {
        if (!controller.signal.aborted) setError(failure instanceof Error ? failure.message : String(failure));
      });
    return () => controller.abort();
  }, [url, offset, size, attempt]);

  if (error) {
    const none = error === "HTTP 404" && offset === 0;
    return (
      <div className="hex-view">
        <p className="hex-view__status" role="alert">
          {error === "HTTP 404" ? t("No bytes: the file is empty or its content is not available.") : t("Content not readable ({error}).", { error })}
        </p>
        {/* One unreadable page is no dead end: the others stay reachable. */}
        {none ? null : (
          <div className="hex-view__nav" role="group" aria-label={t("Hex pages")}>
            <button type="button" onClick={() => setAttempt((n) => n + 1)}>
              {t("Try again")}
            </button>
            <button type="button" onClick={() => setOffset(Math.max(0, offset - HEX_PAGE_SIZE))} disabled={offset === 0}>
              ‹ {t("Back")}
            </button>
            <button type="button" onClick={() => setOffset(offset + HEX_PAGE_SIZE)} disabled={size !== null && offset + HEX_PAGE_SIZE >= size}>
              {t("Forward")} ›
            </button>
          </div>
        )}
      </div>
    );
  }
  if (!state || state.url !== url || state.offset !== offset) return <p className="hex-view__status">{t("Reading bytes …")}</p>;
  const total = state.total;
  const lines = formatHexLines(state.bytes, offset);
  const hasNext = total !== null ? offset + HEX_PAGE_SIZE < total : state.bytes.length === HEX_PAGE_SIZE;
  const lastOffset = total !== null && total > 0 ? Math.floor((total - 1) / HEX_PAGE_SIZE) * HEX_PAGE_SIZE : offset;
  const range = state.bytes.length === 0 ? t("No bytes") : `0x${offset.toString(16)} – 0x${(offset + state.bytes.length - 1).toString(16)}`;

  return (
    <div className="hex-view">
      <div className="hex-view__nav" role="group" aria-label={t("Hex pages")}>
        <button type="button" onClick={() => setOffset(0)} disabled={offset === 0} aria-label={t("Go to start")}>
          «
        </button>
        <button type="button" onClick={() => setOffset(Math.max(0, offset - HEX_PAGE_SIZE))} disabled={offset === 0}>
          ‹ {t("Back")}
        </button>
        <span className="hex-view__range">{total !== null ? t("{range} of {total} bytes", { range, total: formatCount(total) }) : range}</span>
        <button type="button" onClick={() => setOffset(offset + HEX_PAGE_SIZE)} disabled={!hasNext}>
          {t("Forward")} ›
        </button>
        <button type="button" onClick={() => setOffset(lastOffset)} disabled={!hasNext} aria-label={t("End")}>
          »
        </button>
        <form
          className="hex-view__goto"
          onSubmit={(e) => {
            e.preventDefault();
            jump();
          }}
        >
          <input
            value={goto}
            onInput={(e) => {
              setGoto((e.target as HTMLInputElement).value);
              setGotoBad(false);
            }}
            placeholder="0x…"
            aria-label={t("Go to offset (hex with 0x, or decimal)")}
            title={t("Go to offset (hex with 0x, or decimal)")}
            aria-invalid={gotoBad}
            spellcheck={false}
          />
          <button type="submit">{t("Go")}</button>
        </form>
      </div>
      <pre className="hex-view__dump">
        {lines.map((line, i) => (
          <span key={line.offset} className={mark !== null && mark >= offset + i * 16 && mark < offset + i * 16 + 16 ? "hex-view__line hex-view__line--mark" : "hex-view__line"}>
            <span className="hex-view__offset">{line.offset}</span>
            {"  "}
            <span className="hex-view__hex">{line.hex}</span>
            {"  "}
            <span className="hex-view__ascii">{line.ascii}</span>
            {"\n"}
          </span>
        ))}
      </pre>
    </div>
  );
}
