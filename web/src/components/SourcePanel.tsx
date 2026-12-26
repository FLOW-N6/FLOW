import { Fragment, useEffect, useState } from "react";
import { api, type ArtifactDetail } from "../adapter";
import { formatBytesExact, recordTime } from "../format";
import { scopeLabel, useApp } from "../state";
import { t } from "../i18n";
import { deletedLabel } from "../model";
import { mediaMatch } from "./Media";
import { SeedBadge } from "./RecordViewer";
import { FsTime, fnTimeRows, hashNoteText, sourceUnknownText } from "./DetailSections";
import { HexView } from "./viewers/HexView";
import { ts } from "../i18n/server";

/** "Source" tab of the viewer, the full provenance of a record: the record (collection, exhibit,
 *  keys, raw time values, media matching), the source file with its hashes and file times, the
 *  excerpt of the description file and the raw data of the source row. */
export function SourceTab({ detail }: { detail: ArtifactDetail }) {
  const { meta } = useApp();
  const d = meta.descriptions.find((x) => x.id === detail.descriptionId);
  const sf = detail.sourceFile;
  const unknown = sourceUnknownText(sf.path, sf.sha256);
  const source = (meta.sources ?? []).find((x) => detail.path === x.prefix || detail.path.startsWith(`${x.prefix}/`));
  const timeRaw = Object.entries(detail.timeRaw ?? {});
  // Case with exhibits: the raw data needs the exhibit's image, opened only when this tab is shown.
  const [loaded, setLoaded] = useState<{ id: number; raw: ArtifactDetail["raw"] } | null>(null);
  useEffect(() => {
    if (!detail.raw?.deferred || !api.artifactRaw) return;
    let alive = true;
    // Paging on to the next record aborts the read (it opens the exhibit's image on the server).
    const ac = new AbortController();
    api
      .artifactRaw(detail.id, ac.signal)
      .then((raw) => alive && setLoaded({ id: detail.id, raw }))
      .catch((e: Error) => alive && setLoaded({ id: detail.id, raw: { available: false, reason: e.message } }));
    return () => {
      alive = false;
      ac.abort();
    };
  }, [detail.id, detail.raw?.deferred]);
  const raw = detail.raw?.deferred ? (loaded?.id === detail.id ? loaded.raw : null) : detail.raw;
  // A record at a byte offset of its file (`<offset>:<length>`): the file in hex, opened there on request.
  const atMatch = /^(\d+):(\d+)$/.exec(detail.sourceRef);
  const at = atMatch ? Number(atMatch[1]) : null;
  const [hexOpen, setHexOpen] = useState<number | null>(null);
  return (
    <section className="wb-source wb-source--tab" aria-label={t("Source")}>
      <div className="wb-source__grid">
          <div className="wb-source__card">
            <h4>{t("Record")}</h4>
            <dl>
              <dt>{meta.fall ? t("Exhibit") : t("Source")}</dt>
              <dd>{source ? source.name : scopeLabel(meta)}</dd>
              <dt>{t("Collection")}</dt>
              <dd title={d?.id ?? detail.descriptionId}>{d ? `${d.title} (${d.id})` : detail.descriptionId}</dd>
              <dt>ID</dt>
              <dd>#{detail.id}</dd>
              <dt>{t("Record key")}</dt>
              <dd>
                <code title={t("Stable across re-runs; tags and comments are attached to it")}>{detail.recordKey}</code>
              </dd>
              <dt>{t("Time")}</dt>
              <dd>
                {recordTime(detail, d?.primaryTime)}
                {detail.tsField ? <span className="wb-source__muted"> · {t("from field {field}", { field: detail.tsField })}</span> : null}
              </dd>
              <dt>ts (ns)</dt>
              <dd>{detail.tsNs ?? "–"}</dd>
              <dt>Ref</dt>
              <dd>{detail.sourceRef}</dd>
              {timeRaw.map(([field, raw]) => (
                <Fragment key={field}>
                  <dt>{field}</dt>
                  <dd>
                    {t("Raw value")} <code>{String(raw)}</code> → {String(detail.data[field] ?? "–")}
                  </dd>
                </Fragment>
              ))}
              {detail.media.map((m) => (
                <Fragment key={`${m.field}-${m.sha256}`}>
                  <dt title={t("Media matching")}>{m.field}</dt>
                  <dd title={m.path ?? ""}>
                    {m.path ?? "–"} · {mediaMatch(m) ?? t("embedded")}
                  </dd>
                </Fragment>
              ))}
              {detail.deleted ? (
                <>
                  <dt>{t("Deleted")}</dt>
                  <dd>{deletedLabel(detail)}</dd>
                </>
              ) : null}
              {detail.error ? (
                <>
                  <dt>{t("Error")}</dt>
                  <dd className="wb-error">{detail.error}</dd>
                </>
              ) : null}
              {detail.rawValues
                ? Object.entries(detail.rawValues).map(([field, raw]) => (
                    <Fragment key={field}>
                      <dt>
                        {t("Raw value")} <code>{field}</code>
                      </dt>
                      <dd>
                        <code>{typeof raw === "object" ? JSON.stringify(raw) : String(raw)}</code>
                      </dd>
                    </Fragment>
                  ))
                : null}
              {detail.origin === "wal" ? (
                <>
                  <dt>{t("Origin of the content")}</dt>
                  <dd>{t("Only in the WAL, not in the main database file")}</dd>
                </>
              ) : null}
              {detail.extraction?.error ? (
                <>
                  <dt>{t("Incomplete file")}</dt>
                  <dd className="wb-error">{detail.extraction.error}</dd>
                </>
              ) : null}
              {(detail.extraction?.notes ?? []).map((n) => (
                <Fragment key={n}>
                  <dt>{t("Reading limit")}</dt>
                  <dd>{n}</dd>
                </Fragment>
              ))}
            </dl>
          </div>
          <div className="wb-source__card">
            <h4>{t("Source file")}</h4>
            {unknown ? <p className="wb-error">{unknown}</p> : null}
            <dl>
              <dt>{t("Path")}</dt>
              <dd title={sf.path}>{sf.path}</dd>
              <dt>{t("Size")}</dt>
              <dd>{unknown ? "–" : formatBytesExact(sf.size)}</dd>
              <dt>SHA-256</dt>
              <dd>
                <code>{sf.sha256 || "–"}</code>
              </dd>
              {hashNoteText(sf) ? (
                <>
                  <dt>{t("Hash")}</dt>
                  <dd className="wb-error">{hashNoteText(sf)}</dd>
                </>
              ) : null}
              <dt>MD5</dt>
              <dd>
                <code>{sf.md5 || "–"}</code>
              </dd>
              <dt>mtime</dt>
              <dd>
                <FsTime v={sf.mtime} ms={sf.mtimeMs} local={sf.localTimes?.includes("mtime")} />
              </dd>
              <dt>ctime</dt>
              <dd>
                <FsTime v={sf.ctime} ms={sf.ctimeMs} local={sf.localTimes?.includes("ctime")} />
              </dd>
              <dt>atime</dt>
              <dd>
                <FsTime v={sf.atime} ms={sf.atimeMs} local={sf.localTimes?.includes("atime")} />
              </dd>
              <dt>btime</dt>
              <dd>
                <FsTime v={sf.btime} ms={sf.btimeMs} local={sf.localTimes?.includes("btime")} />
              </dd>
              {fnTimeRows(sf).map(([label, value]) => (
                <Fragment key={label}>
                  <dt title={t("NTFS keeps a second set of times in the $FILE_NAME attribute")}>{label}</dt>
                  <dd>{value}</dd>
                </Fragment>
              ))}
              <dt>Inode</dt>
              <dd>{sf.inode ?? "–"}</dd>
            </dl>
          </div>
          <div className="wb-source__card wb-source__card--wide">
            <h4>
              {t("Description file")} <SeedBadge d={d} />
            </h4>
            <div className="wb-source__sub">
              {detail.description.id} v{detail.description.version ?? "?"} · SHA-256 <code>{detail.description.sha256 ?? "–"}</code>
            </div>
            <pre className="wb-source__pre">{detail.description.excerpt ?? t("Description file missing from case file.")}</pre>
          </div>
          <div className="wb-source__card wb-source__card--wide">
            <h4>{t("Raw data of source row")}</h4>
            {raw === null ? (
              <p className="wb-source__muted">{t("Reading the image …")}</p>
            ) : raw?.available ? (
              <pre className="wb-source__pre">{JSON.stringify(raw, null, 2)}</pre>
            ) : (
              <p className="wb-source__muted">{raw?.reason ? ts(String(raw.reason)) : typeof raw?.error === "string" ? raw.error : t("Not available.")}</p>
            )}
          </div>
          {at !== null && api.mode === "server" && meta.image.available ? (
            <div className="wb-source__card wb-source__card--wide">
              <h4>{t("Source file at the record's offset")}</h4>
              {hexOpen === detail.id ? (
                <HexView url={api.fileContentUrl(sf.path)} size={sf.size} initialOffset={at} />
              ) : (
                <button type="button" className="st-btn" onClick={() => setHexOpen(detail.id)}>
                  {t("Show in hex at offset {offset}", { offset: `0x${at.toString(16)}` })}
                </button>
              )}
            </div>
          ) : null}
        </div>
    </section>
  );
}
