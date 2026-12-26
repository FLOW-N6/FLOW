// Copy list of a medium (ADR 0019): locations of the same file in the case and near-identical or
// similar images from the similarity index. Near-identical is a review aid, not proof.

import { useEffect, useState } from "react";
import { api, type Copies, type MediaRef, type SimilarImage } from "../adapter";
import { formatCount, recordTime, shortHash } from "../format";
import { useApp, useIsUnblurred } from "../state";
import { t, tn } from "../i18n";
import { openRecordLink } from "../recordLink";

function Thumb({ s }: { s: SimilarImage }) {
  const isUnblurred = useIsUnblurred();
  const [url, setUrl] = useState<string | null>(null);
  const m = { sha256: s.sha256, hasThumb: s.hasThumb, blocked: s.blocked } as MediaRef;
  useEffect(() => {
    let alive = true;
    setUrl(null);
    const pending = api.thumbUrl(m);
    pending.then((u) => alive && setUrl(u)).catch(() => undefined);
    return () => {
      alive = false;
      // In the HTML export return the blob: URL (only if it was actually delivered).
      void pending.then(() => api.releaseThumb?.(m), () => undefined);
    };
  }, [s.sha256]);
  // Like every other thumbnail: blurred if „Blur media“ is selected in the menu.
  return url ? <img className={isUnblurred(m) ? "wb-copies__thumb" : "wb-copies__thumb wb-copies__thumb--blurred"} src={url} alt="" loading="lazy" /> : <span className="wb-copies__thumb wb-copies__thumb--empty" />;
}

function Similar({ items, note }: { items: SimilarImage[]; note: (s: SimilarImage) => string }) {
  return (
    <ul className="wb-copies__similar">
      {items.map((s) => (
        <li key={s.sha256} title={`SHA-256 ${s.sha256}`}>
          <Thumb s={s} />
          <span>
            <code>{shortHash(s.sha256)}</code>
            <span className="list-match__muted">
              {" "}
              · {t("PDQ distance {d}", { d: s.distance })} · {note(s)} · {t("{n} file locations", { n: formatCount(s.locations) })}
            </span>
          </span>
        </li>
      ))}
    </ul>
  );
}

export function CopiesPanel({ sha256 }: { sha256: string }) {
  const { toast, meta } = useApp();
  const [c, setC] = useState<Copies | null>(null);
  useEffect(() => {
    let alive = true;
    setC(null);
    api
      .copies(sha256)
      .then((x) => alive && setC(x))
      .catch((e: Error) => alive && toast(e.message));
    return () => {
      alive = false;
    };
  }, [sha256]);
  if (!c) return <div className="viewer-stack" />;
  return (
    <div className="viewer-stack wb-copies">
      <p className="wb-copies__head">
        {tn(c.locationsTotal, "{n} location in the case", "{n} locations in the case", { n: formatCount(c.locationsTotal) })}
        {c.nearlySame.length ? ` · ${t("{n} near-identical", { n: formatCount(c.nearlySame.length) })}` : ""}
      </p>
      <section className="viewer-card">
        <h4>{t("Same file (SHA-256)")}</h4>
        <ul className="wb-copies__locations">
          {c.locations.map((l) => {
            const body = (
              <>
                <span>{l.title ?? l.descriptionId}</span>
                <span className="list-match__muted">
                  {" "}
                  · {l.field}
                  {l.ts !== null ? ` · ${recordTime(l, meta.descriptions.find((x) => x.id === l.descriptionId)?.primaryTime)}` : ""}
                  {l.deleted ? ` · ${t("deleted")}` : ""}
                </span>
                <div>
                  <code title={l.path}>{l.path}</code>
                </div>
              </>
            );
            return (
              <li key={`${l.id}-${l.field}`}>
                {/* Opens that record over the current view (record link, `#r=`). */}
                {l.recordKey ? (
                  <a className="wb-copies__open" href={`#r=${encodeURIComponent(l.recordKey)}`} title={t("Open record")} onClick={(e) => openRecordLink(e, l.recordKey!)}>
                    {body}
                  </a>
                ) : (
                  body
                )}
              </li>
            );
          })}
        </ul>
        {c.locationsTotal > c.locations.length ? <p className="list-match__hint">{t("The first {n} locations.", { n: formatCount(c.locations.length) })}</p> : null}
      </section>
      {c.indexed ? (
        <>
          {c.nearlySame.length ? (
            <section className="viewer-card">
              <h4>{t("Near-identical")}</h4>
              <Similar items={c.nearlySame} note={(s) => (s.level === "strict" ? t("strict level · in the same stack") : t("normal level · in the same stack"))} />
            </section>
          ) : null}
          {c.similar.length ? (
            <section className="viewer-card">
              <h4>{t("Similar")}</h4>
              <Similar items={c.similar} note={() => t("suggestion only · not stacked")} />
            </section>
          ) : null}
          {c.tooUniform ? (
            <p className="list-match__hint">{t("This image is too uniform for PDQ (e.g. a single colour) and is not compared with other images.")}</p>
          ) : c.nearlySame.length || c.similar.length ? (
            <p className="list-match__hint">{t("PDQ distance in bits (0 = visually identical, up to 31 = similar). A review aid, not proof of identity.")}</p>
          ) : (
            <p className="list-match__hint">{t("No near-identical or similar images in the case.")}</p>
          )}
        </>
      ) : (
        <p className="list-match__hint">{c.index ? t("There is no PDQ hash for this medium (not an image or not readable).") : t("Similarity index missing: similar images cannot be searched (List matching › Known images).")}</p>
      )}
    </div>
  );
}
