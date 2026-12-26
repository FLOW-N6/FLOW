// Search by meaning (ADR 0080): a panel that lists the records closest to a text, or similar
// to one record, from the embeddings of the case (`case.vectors`). A hit opens the record
// through its link (`#r=<record_key>`), whatever view is active.
import { useEffect, useRef, useState } from "react";
import { api, type EmbedHit, type EmbedStatus, type MediaRef } from "../adapter";
import { url as caseUrl } from "../base";
import { formatCount, recordTime } from "../format";
import { t } from "../i18n";
import { ts } from "../i18n/server";
import { openRecordLink } from "../recordLink";
import { useApp, useIsUnblurred } from "../state";
import { Spinner } from "./Busy";
import { serverUser } from "../launcher/Server";
import { pageVisible } from "../poll";
import { onAiSettingsClosed, openAiSettings, useAiSettingsReachable } from "../ai/open";

const OPEN = "flown6:semantic";

/** Opens the panel; with `similarTo` it lists what is similar to that record. */
export function openSemanticSearch(detail: { q?: string; similarTo?: string } = {}) {
  window.dispatchEvent(new CustomEvent(OPEN, { detail }));
}

// Embeddings of this case: asked once per page and again while a run creates them.
let status: EmbedStatus | null = null;
let asked: Promise<EmbedStatus | null> | null = null;
const listeners = new Set<() => void>();

function refresh(): Promise<EmbedStatus | null> {
  asked = api.embedStatus
    ? api
        .embedStatus()
        .catch(() => status)
        .then((s) => {
          status = s;
          for (const l of listeners) l();
          return s;
        })
    : Promise.resolve(null);
  return asked;
}
// An embedding service set up in the AI settings: ask again (G14).
onAiSettingsClosed(() => void refresh());

/** Embeddings of this case and the service for them; null where there is neither (HTML export). */
export function useEmbedStatus(): EmbedStatus | null {
  const [, force] = useState(0);
  useEffect(() => {
    const l = () => force((n) => n + 1);
    listeners.add(l);
    if (!asked) void refresh();
    return () => {
      listeners.delete(l);
    };
  }, []);
  return status;
}

/** Whether this case has embeddings (for buttons that only make sense then). */
export function useEmbeddings(): EmbedStatus | null {
  const s = useEmbedStatus();
  return s?.available ? s : null;
}

export function SemanticSearch() {
  const { meta, readOnly } = useApp();
  const isUnblurred = useIsUnblurred();
  const status = useEmbedStatus();
  // The AI settings live in FLOW: a link only where this server offers them (G14).
  const job = status?.job ?? null;
  const creating = job?.state === "running";
  const [open, setOpen] = useState(false);
  const aiReachable = useAiSettingsReachable(open && !!status && !status.configured);
  const [q, setQ] = useState("");
  const [similarTo, setSimilarTo] = useState<string | null>(null);
  const [kind, setKind] = useState<"" | "text" | "image">("");
  const [hits, setHits] = useState<EmbedHit[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const input = useRef<HTMLInputElement>(null);

  const cancel = () => {
    abortRef.current?.abort();
    abortRef.current = null;
  };

  const search = (text: string, key: string | null, k: "" | "text" | "image") => {
    cancel();
    const seq = ++run.current;
    if (!key && !text.trim()) {
      setHits(null);
      setError(null);
      setBusy(false);
      return;
    }
    const ctrl = new AbortController();
    abortRef.current = ctrl;
    setBusy(true);
    setError(null);
    const call = key ? api.embedSimilar?.(key, k, undefined, ctrl.signal) : api.embedSearch?.(text.trim(), k, undefined, ctrl.signal);
    void (call ?? Promise.resolve({ hits: [] }))
      .then((r) => seq === run.current && setHits(r.hits))
      .catch((e: Error) => {
        if (seq !== run.current || ctrl.signal.aborted) return;
        setError(e.message);
        setHits(null);
      })
      .finally(() => {
        if (seq === run.current) setBusy(false);
      });
  };

  const kindRef = useRef(kind);
  kindRef.current = kind;
  const searchRef = useRef(search);
  searchRef.current = search;

  useEffect(() => {
    const on = (e: Event) => {
      const d = (e as CustomEvent<{ q?: string; similarTo?: string }>).detail ?? {};
      setOpen(true);
      setSimilarTo(d.similarTo ?? null);
      if (d.q !== undefined) setQ(d.q);
      if (d.similarTo) searchRef.current("", d.similarTo, kindRef.current);
      else if (d.q?.trim()) searchRef.current(d.q, null, kindRef.current);
      else {
        cancel();
        run.current += 1;
        setHits(null);
        setError(null);
        setBusy(false);
        setTimeout(() => input.current?.focus(), 0);
      }
    };
    window.addEventListener(OPEN, on);
    return () => {
      window.removeEventListener(OPEN, on);
      cancel();
    };
  }, []);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        cancel();
        setOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open]);

  // While embeddings are being created, ask how far the run is.
  useEffect(() => {
    if (!creating) return;
    const timer = setInterval(() => pageVisible() && void refresh(), 1500);
    return () => clearInterval(timer);
  }, [creating]);

  const create = (redo: boolean) => {
    if (redo && !window.confirm(t("Discard the embeddings of this case and compute all of them again?"))) return;
    setError(null);
    void api
      .embedRun?.(redo)
      .then(() => refresh())
      .catch((e: Error) => setError(e.message));
  };

  const consent = (on: boolean) => {
    setError(null);
    void api
      .embedConsent?.(on)
      .then(() => refresh())
      .catch((e: Error) => setError(ts(e.message)));
  };

  if (!open || !status) return null;
  // The server refuses as well; "similar content" works without the service and stays available.
  const refused = status.missingConsent?.length ? status.missingConsent : (status.caseMissingConsent ?? []);
  const blocked = status.configured && refused.length > 0;
  const mayApprove = !readOnly && !!api.embedConsent && (!serverUser() || !!serverUser()?.admin);
  const approval = !blocked ? (
    status.configured && status.cloudHosts?.length ? (
      <p className="reports-hint">
        {t("approved for this case: {hosts}", { hosts: status.cloudHosts.join(", ") })}{" "}
        {mayApprove ? (
          <button type="button" className="list-match__link" disabled={creating} onClick={() => consent(false)}>
            {t("revoke")}
          </button>
        ) : null}
      </p>
    ) : null
  ) : status.missingConsent?.length ? (
    <p className="agent-settings__note agent-settings__note--cloud">{t("Not approved yet: {hosts}. Runs with these services are refused.", { hosts: refused.join(", ") })}</p>
  ) : (
    <div className="agent-settings__note agent-settings__note--cloud">
      <p>{t("Search by meaning sends the texts and preview images of this case and every search text to {hosts}. This has not yet been approved for this case. The approval is recorded with your name in the activity log.", { hosts: refused.join(", ") })}</p>
      <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={!mayApprove} onClick={() => consent(true)}>
        {t("Approve for this case")}
      </button>
    </div>
  );
  const label = (id: string) => meta.descriptions.find((x) => x.id === id)?.title ?? id;
  const canCreate = status.configured && !blocked && !readOnly && !!api.embedRun;
  const maintenance = (
    <div className="wb-semantic__create">
      {creating ? (
        <>
          <Spinner />
          <span>
            {job.phase === "probe" ? t("Asking the embedding service …") : job.phase === "embed-images" ? t("Creating embeddings of images: {done} of {total}", { done: formatCount(job.done), total: formatCount(job.total) }) : job.total ? t("Creating embeddings of texts: {done} of {total} records", { done: formatCount(job.done), total: formatCount(job.total) }) : t("Creating embeddings …")}
          </span>
          <button type="button" className="list-match__link" onClick={() => void api.embedCancel?.().then(() => refresh())}>
            {t("Cancel")}
          </button>
        </>
      ) : (
        <>
          {job?.state === "failed" ? <div className="wb-error">{ts(job.error ?? "")}</div> : null}
          {job?.state === "done" && job.summary ? (
            <span>
              {t("Embeddings created: {texts} texts, {images} images, {failed} failed.", { texts: formatCount((job.summary.textsNew + job.summary.reused)), images: formatCount(job.summary.imagesNew), failed: formatCount(job.summary.errors) })}
              {job.summary.imagesNote ? ` ${t("Images were left out: {why}", { why: job.summary.imagesNote })}` : ""}
            </span>
          ) : status.available && status.counts ? (
            <span>{t("{texts} texts and {images} images of this case have embeddings.", { texts: formatCount(status.counts.texts), images: formatCount(status.counts.images) })}</span>
          ) : !status.available ? (
            <span>
              {status.configured ? t("This case has no embeddings yet. Creating them sends the texts and preview images of the case to the embedding service of the AI settings.") : t("This case has no embeddings yet, and no embedding service is set up (AI settings).")}
              {!status.configured && aiReachable ? (
                <>
                  {" "}
                  <button type="button" className="list-match__link" data-testid="semantic-ai-settings" onClick={() => openAiSettings()}>
                    {t("Open the AI settings …")}
                  </button>
                </>
              ) : !status.configured && aiReachable === false ? (
                <> {t("Set one up in FLOW under “AI services”, then open the case from there.")}</>
              ) : null}
            </span>
          ) : null}
          {canCreate ? (
            <span className="wb-semantic__actions">
              <button type="button" className={status.available ? "list-match__link" : "ui-button ui-button--primary ui-button--sm"} title={t("Embeds what has none yet; what is there stays.")} onClick={() => create(false)}>
                {status.available ? t("Complete embeddings") : t("Create embeddings")}
              </button>
              {status.available ? (
                <button type="button" className="list-match__link" title={t("For another embedding model: throws away what is there.")} onClick={() => create(true)}>
                  {t("Compute again")}
                </button>
              ) : null}
            </span>
          ) : null}
        </>
      )}
    </div>
  );
  return (
    <aside className="wb-semantic" aria-label={t("Search by meaning")}>
      <header className="wb-semantic__head">
        <strong>{similarTo ? t("Similar content") : t("Search by meaning")}</strong>
        <button
          type="button"
          className="viewer-window-button"
          aria-label={t("Close")}
          title={t("Close")}
          onClick={() => {
            cancel();
            setOpen(false);
          }}
        >
          ×
        </button>
      </header>
      {!status.available ? (
        <>
          {maintenance}
          {approval}
          {error ? <div className="wb-error">{error}</div> : null}
        </>
      ) : null}
      {status.available ? (
      <>
      <form
        className="wb-semantic__form"
        onSubmit={(e) => {
          e.preventDefault();
          setSimilarTo(null);
          search(q, null, kind);
        }}
      >
        <input ref={input} className="wb-input" value={q} placeholder={t("Describe what you are looking for …")} aria-label={t("Search by meaning")} onInput={(e) => setQ((e.target as HTMLInputElement).value)} />
        <select
          className="wb-input"
          aria-label={t("Kind of content")}
          value={kind}
          onChange={(e) => {
            const k = (e.target as HTMLSelectElement).value as "" | "text" | "image";
            setKind(k);
            search(q, similarTo, k);
          }}
        >
          <option value="">{t("Texts and images")}</option>
          <option value="text">{t("Texts")}</option>
          <option value="image">{t("Images")}</option>
        </select>
        <button type="submit" className="ui-button ui-button--primary ui-button--sm" disabled={busy || blocked || !q.trim()}>
          {t("Search")}
        </button>
      </form>
      <p className="reports-hint wb-semantic__note">
        {similarTo
          ? t("Records whose content is closest to the chosen record, computed from the embeddings of this case.")
          : t("Finds records by what they mean, not by their words: the text is sent to the embedding service ({model}). Results are a suggestion of a model; check them against the record.", { model: status.model?.model ?? "" })}
      </p>
      {approval}
      {error ? <div className="wb-error">{error}</div> : null}
      {busy ? <Spinner /> : null}
      {hits && !busy ? (
        hits.length ? (
          <ul className="wb-semantic__list">
            {hits.map((h) => (
              <li key={`${h.recordKey}:${h.kind}`}>
                <a className="wb-semantic__hit" href={`#r=${encodeURIComponent(h.recordKey)}`} title={t("Open this record")} onClick={(e) => openRecordLink(e, h.recordKey)}>
                  {h.mediaSha256 ? <img className={isUnblurred({ sha256: h.mediaSha256 } as MediaRef) ? "wb-semantic__thumb" : "wb-semantic__thumb wb-semantic__thumb--blurred"} src={caseUrl(`/media/${h.mediaSha256}/thumb`)} alt="" loading="lazy" /> : null}
                  <span className="wb-semantic__text">
                    <span className="wb-semantic__summary">{h.summary || label(h.descriptionId)}</span>
                    <span className="wb-semantic__meta">
                      {label(h.descriptionId)}
                      {h.ts !== null ? ` · ${recordTime(h, meta.descriptions.find((x) => x.id === h.descriptionId)?.primaryTime)}` : ""}
                    </span>
                  </span>
                  <span className="wb-semantic__score" title={t("Similarity (1 = same meaning)")}>
                    {h.score.toFixed(2)}
                  </span>
                </a>
              </li>
            ))}
          </ul>
        ) : (
          <p className="reports-hint">{t("Nothing similar found.")}</p>
        )
      ) : null}
      {maintenance}
      </>
      ) : null}
    </aside>
  );
}
