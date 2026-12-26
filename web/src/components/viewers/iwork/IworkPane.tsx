// iWork view (Pages, Numbers, Keynote): package contents, embedded images and text extract.
// Reads the original bytes via `api.mediaUrl` or the file endpoint and unpacks in the browser.
// Values from the file are inserted only as text nodes or as blob URLs.

import { useEffect, useMemo, useState, type ReactNode } from "react";
import { formatBytes, formatCount } from "../../../format";
import { t } from "../../../i18n";
import { fetchBytesLimited, isAbortError } from "../fetch-bytes";
import { ViewerEmpty, ViewerLoading } from "../ViewerStatus";
import { entryMime, gunzip, isZip, iwaDecompress, iwaObjects, iwaText, xmlText, zipEntries, zipRead, type ZipEntry } from "./iwork";

const MAX_FILE = 128 * 1024 * 1024;
const MAX_IMAGES = 60;
const MAX_IMAGE = 24 * 1024 * 1024;
/** Unpacked bytes of all text parts together; anything above counts as unreadable. */
const MAX_UNPACKED = 512 * 1024 * 1024;

type Loaded = {
  entries: ZipEntry[];
  paragraphs: string[];
  cells: string[];
  legacy: boolean;
  errors: number;
  images: Array<{ name: string; url: string; size: number }>;
};

type State = { status: "loading" } | { status: "error"; message: string } | { status: "ready"; data: Loaded };

async function load(url: string, signal: AbortSignal): Promise<Loaded | "too_large" | "not_zip"> {
  const buf = await fetchBytesLimited(url, MAX_FILE, signal);
  if (buf === "too_large") return "too_large";
  const b = new Uint8Array(buf);
  if (!isZip(b)) return "not_zip";
  const entries = zipEntries(b);
  const paragraphs: string[] = [];
  const cells: string[] = [];
  let errors = 0;
  let legacy = false;
  // Budget across all parts: many entries may point to the same data (crafted archive).
  let unpacked = 0;
  const spend = (n: number) => {
    unpacked += n;
    if (unpacked > MAX_UNPACKED) throw new Error("too_large");
  };
  // Without spread: with very many elements the call stack would otherwise overflow.
  const append = (to: string[], from: string[]) => {
    for (const s of from) to.push(s);
  };
  for (const e of entries) {
    if (signal.aborted) throw new DOMException("Aborted", "AbortError");
    try {
      if (/\.iwa$/i.test(e.name)) {
        spend(0);
        const packed = await zipRead(b, e);
        spend(packed.length);
        const stream = iwaDecompress(packed, MAX_UNPACKED - unpacked);
        spend(stream.length);
        const text = iwaText(iwaObjects(stream));
        append(paragraphs, text.paragraphs);
        append(cells, text.cells);
      } else if (/(^|\/)index\.xml(\.gz)?$/i.test(e.name) || /(^|\/)index\.apxl(\.gz)?$/i.test(e.name)) {
        legacy = true;
        spend(0);
        let raw = await zipRead(b, e);
        if (/\.gz$/i.test(e.name)) raw = await gunzip(raw);
        spend(raw.length);
        append(paragraphs, xmlText(new TextDecoder().decode(raw)));
      }
    } catch {
      errors++;
    }
  }
  const images: Loaded["images"] = [];
  for (const e of entries) {
    if (images.length >= MAX_IMAGES) break;
    if (signal.aborted) {
      for (const i of images) URL.revokeObjectURL(i.url);
      throw new DOMException("Aborted", "AbortError");
    }
    const mime = entryMime(e.name);
    if (!mime?.startsWith("image/") || mime === "image/tiff" || mime === "image/heic" || e.size > MAX_IMAGE || e.size === 0) continue;
    try {
      const data = await zipRead(b, e, MAX_IMAGE);
      images.push({ name: e.name, size: e.size, url: URL.createObjectURL(new Blob([data as BlobPart], { type: mime })) });
    } catch {
      errors++;
    }
  }
  return { entries, paragraphs, cells, legacy, errors, images };
}

type Tab = "text" | "media" | "package";

export function IworkPane({ url, blurred, eye }: { url: string; blurred?: boolean; eye?: ReactNode }) {
  const [state, setState] = useState<State>({ status: "loading" });
  const [tab, setTab] = useState<Tab>("text");
  useEffect(() => {
    const ctl = new AbortController();
    let urls: string[] = [];
    setState({ status: "loading" });
    load(url, ctl.signal)
      .then((r) => {
        // The file has changed in the meantime: discard the result, release the blob URLs.
        if (ctl.signal.aborted) {
          if (typeof r !== "string") for (const i of r.images) URL.revokeObjectURL(i.url);
          return;
        }
        if (r === "too_large") setState({ status: "error", message: t("File larger than {size} — please download it.", { size: formatBytes(MAX_FILE) }) });
        else if (r === "not_zip") setState({ status: "error", message: t("Not an iWork package in ZIP form (probably a package folder — its parts are in the file system view).") });
        else {
          urls = r.images.map((i) => i.url);
          setState({ status: "ready", data: r });
        }
      })
      .catch((e) => {
        if (!isAbortError(e)) setState({ status: "error", message: t("iWork package not readable: {error}", { error: String((e as Error).message ?? e) }) });
      });
    return () => {
      ctl.abort();
      for (const u of urls) URL.revokeObjectURL(u);
    };
  }, [url]);

  const total = useMemo(() => (state.status === "ready" ? state.data.entries.reduce((n, e) => n + e.size, 0) : 0), [state]);
  if (state.status === "loading") return <ViewerLoading label={t("Reading iWork package …")} />;
  if (state.status === "error") return <ViewerEmpty label={state.message} />;
  const d = state.data;
  return (
    <div className="iwork-pane">
      <div className="viewer-tab-bar" role="tablist" aria-label={t("iWork views")}>
        {(
          [
            ["text", t("Text ({n})", { n: formatCount(d.paragraphs.length + d.cells.length) })],
            ["media", t("Media ({n})", { n: formatCount(d.images.length) })],
            ["package", t("Package ({n})", { n: formatCount(d.entries.length) })]
          ] as Array<[Tab, string]>
        ).map(([k, l]) => (
          <button key={k} type="button" role="tab" aria-selected={tab === k} className={tab === k ? "viewer-tab viewer-tab--active" : "viewer-tab"} onClick={() => setTab(k)}>
            {l}
          </button>
        ))}
      </div>
      {tab === "text" ? (
        <div className="iwork-pane__text">
          <p className="list-match__hint" role="note">
            {d.legacy
              ? t("Text extract from the older XML format, without layout.")
              : t("Best-effort text extract from the object archives (IWA), without layout or page order — not a faithful rendering, completeness not guaranteed.")}
            {d.errors ? ` ${t("{n} parts not readable.", { n: d.errors })}` : ""}
          </p>
          {d.paragraphs.length ? (
            <div className="iwork-pane__paras">
              {d.paragraphs.map((p, i) => (
                <p key={i}>{p}</p>
              ))}
            </div>
          ) : null}
          {d.cells.length ? (
            <>
              <h4>{t("Cell values (table strings)")}</h4>
              <ul className="iwork-pane__cells">
                {d.cells.map((c, i) => (
                  <li key={i}>{c}</li>
                ))}
              </ul>
            </>
          ) : null}
          {!d.paragraphs.length && !d.cells.length ? <ViewerEmpty label={t("No text found.")} /> : null}
        </div>
      ) : tab === "media" ? (
        d.images.length ? (
          <div className="iwork-pane__media">
            {eye ? <div className="iwork-pane__eye">{eye}</div> : null}
            {d.images.map((img, i) => (
              // Index as key: a crafted archive can contain the same name several times.
              <figure key={i} className={blurred ? "wb-blurbox wb-blurbox--blurred iwork-pane__figure" : "iwork-pane__figure"}>
                <img src={img.url} alt={img.name} loading="lazy" />
                <figcaption title={img.name}>
                  {img.name} · {formatBytes(img.size)}
                </figcaption>
              </figure>
            ))}
          </div>
        ) : (
          <ViewerEmpty label={t("No displayable images in the package.")} />
        )
      ) : (
        <table className="geo-analysis__table iwork-pane__table">
          <thead>
            <tr>
              <th>{t("Entry")}</th>
              <th>{t("Size")}</th>
              <th>{t("Compressed")}</th>
              <th>CRC-32</th>
            </tr>
          </thead>
          <tbody>
            {d.entries.map((e, i) => (
              <tr key={i}>
                <td>
                  <code>{e.name}</code>
                </td>
                <td>{formatBytes(e.size)}</td>
                <td>{formatBytes(e.compressed)}</td>
                <td>
                  <code>{e.crc.toString(16).padStart(8, "0")}</code>
                </td>
              </tr>
            ))}
          </tbody>
          <tfoot>
            <tr>
              <td>{t("{n} entries", { n: formatCount(d.entries.length) })}</td>
              <td>{formatBytes(total)}</td>
              <td />
              <td />
            </tr>
          </tfoot>
        </table>
      )}
    </div>
  );
}
