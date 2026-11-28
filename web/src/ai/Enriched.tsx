// Display of AI enrichment (ADR 0071) in the viewer: transcript of a voice message or recording,
// translation of a text, and the dialog to enrich the open case. Every value is marked as
// enriched (✦, canonical-data-layer §4.7) and names its model and service.

import { Busy } from "../components/Busy";
import { formatElapsed, formatTime } from "../format";
import { useEffect, useState } from "react";
import { t, tn, useLang } from "../i18n";
import { pageVisible } from "../poll";
import { enrichApi, languageName, openEnrichDialog, refreshEnrichment, useEnrichDialogOpen, useEnrichStatus, useShowTranslations, type Provenance, type Replaced, type Transcript, type Translation } from "./api";

export function provenanceText(p: Provenance | undefined | null): string {
  if (!p) return "";
  const where = p.service && p.service !== "local" ? p.service : t("this computer");
  const sha = p.modelSha256 ? ` · ${p.modelSha256.slice(0, 12)}…` : "";
  return t("AI-generated with {model} ({where}){sha} – check against the original", { model: p.model || p.engine, where, sha });
}

const FLAG_LABELS: Record<string, () => string> = {
  "removed-credits": () => t("removed: subtitle credits invented by the model"),
  "removed-filler": () => t("removed: filler without speech"),
  "removed-thanks": () => t("removed: phrase of thanks without speech"),
  repetition: () => t("repetition shortened"),
  "too-much-text": () => t("more text than fits the duration"),
  "doubtful-speech": () => t("model doubts that there is speech"),
  "low-confidence": () => t("model unsure"),
  "longer-than-limit": () => t("longer than the set limit"),
  "no-speech": () => t("part without speech skipped")
};

function flagLabel(f: string, lang: string): string {
  const base = f.split(":")[0] ?? f;
  if (base === "language") return t("other language: {lang}", { lang: languageName(f.slice(9), lang) });
  if (base === "language-uncertain") return t("language uncertain ({p})", { p: f.split(":")[1] ?? "" });
  if (base === "no-speech") return t("part without speech skipped");
  return FLAG_LABELS[base]?.() ?? f;
}

/** Earlier versions of a transcript or translation (a re-run or discarding replaced them): the
 * current one is shown, these stay retrievable with their provenance. */
function EarlierVersions({ items }: { items: Array<{ text: string | null; provenance: Provenance; createdMs: number } & Replaced> }) {
  const [open, setOpen] = useState(false);
  if (!items.length) return null;
  const why = (r: Replaced["replacedBy"]) => (r === "clear" ? t("discarded") : r === "import" ? t("other version on import") : t("replaced by a new run"));
  return (
    <div className="ai-history">
      <button type="button" className="list-match__link" aria-expanded={open} onClick={(e) => (e.stopPropagation(), setOpen(!open))}>
        {open ? "▾" : "▸"} {tn(items.length, "1 earlier version", "{n} earlier versions")}
      </button>
      {open ? (
        <ol className="ai-history__list">
          {items.map((v, i) => (
            <li key={i} title={provenanceText(v.provenance)}>
              <span className="reports-hint">
                {t("{created}, run {run} · {why} {replaced}", { created: formatTime(v.createdMs), run: v.runId ?? "–", why: why(v.replacedBy), replaced: formatTime(v.replacedMs) })} · {v.provenance.model || v.provenance.engine}
              </span>
              <p className="ai-translation__text">{v.text}</p>
            </li>
          ))}
        </ol>
      ) : null}
    </div>
  );
}

/** Translation of a text: below the original, marked as enriched. */
export function TranslationLine({ tl, compact }: { tl: Translation; compact?: boolean }) {
  const lang = useLang();
  if (tl.status !== "ok" || !tl.translated) return null;

  return (
    <div className={`ai-translation${compact ? " ai-translation--compact" : ""}`} title={provenanceText(tl.provenance)}>
      <span className="enriched-badge ai-label">
        <span className="enriched__mark" aria-hidden="true">
          ✦
        </span>
        {tl.sourceLang ? t("Translation {from} → {to}", { from: languageName(tl.sourceLang, lang), to: languageName(tl.target, lang) }) : t("Translation → {to}", { to: languageName(tl.target, lang) })}
      </span>
      <p className="ai-translation__text">{tl.translated}</p>
      <EarlierVersions items={(tl.history ?? []).map((h) => ({ ...h, text: h.translated }))} />
    </div>
  );
}

/** Transcript of a recording with its segments; translation of the transcript where present. */
export function TranscriptBlock({ tr, compact, onSeek }: { tr: Transcript; compact?: boolean; onSeek?: (s: number) => void }) {
  const lang = useLang();
  const [show] = useShowTranslations();
  const [open, setOpen] = useState(!compact);
  if (tr.status === "failed" || tr.status === "unsupported") {
    return (
      <div className="ai-transcript ai-transcript--empty" title={tr.error ?? ""}>
        <span className="enriched-badge ai-label">
          <span className="enriched__mark" aria-hidden="true">
            ✦
          </span>
          {tr.status === "failed" ? t("Transcription failed") : t("Recording not decodable")}
        </span>
      </div>
    );
  }
  if (tr.status === "empty" || !tr.text) {
    return (
      <div className="ai-transcript ai-transcript--empty" title={provenanceText(tr.provenance)}>
        <span className="enriched-badge ai-label">
          <span className="enriched__mark" aria-hidden="true">
            ✦
          </span>
          {t("No speech recognised")}
        </span>
        <EarlierVersions items={tr.history ?? []} />
      </div>
    );
  }
  const segs = tr.segments ?? [];
  const flags = [...new Set([...(tr.flags ?? []), ...segs.flatMap((s) => s.flags ?? [])])];
  return (
    <div className="ai-transcript" title={provenanceText(tr.provenance)}>
      <div className="ai-transcript__head">
        <span className="enriched-badge ai-label">
          <span className="enriched__mark" aria-hidden="true">
            ✦
          </span>
          {tr.language ? t("Transcript ({lang})", { lang: languageName(tr.language, lang) }) : t("Transcript")}
        </span>
        {tr.durationS ? <span className="reports-hint">{formatElapsed(tr.durationS)}</span> : null}
        {compact && segs.length > 1 ? (
          <button type="button" className="list-match__link" onClick={(e) => (e.stopPropagation(), setOpen(!open))}>
            {open ? t("text only") : tn(segs.length, "1 segment", "{n} segments")}
          </button>
        ) : null}
      </div>
      {open && segs.length > 1 ? (
        <ol className="ai-segments">
          {segs
            .filter((s) => s.text.trim())
            .map((s, i) => (
              <li key={i} className={s.flags?.length ? "ai-segment ai-segment--flagged" : "ai-segment"} title={(s.flags ?? []).map((f) => flagLabel(f, lang)).join("\n") || undefined}>
                {onSeek ? (
                  <button type="button" className="ai-segment__time" onClick={(e) => (e.stopPropagation(), onSeek(s.start))} title={t("Play from here")}>
                    {formatElapsed(s.start)}
                  </button>
                ) : (
                  <span className="ai-segment__time">{formatElapsed(s.start)}</span>
                )}
                <span>{s.text}</span>
              </li>
            ))}
        </ol>
      ) : (
        <p className="ai-transcript__text">{tr.text}</p>
      )}
      {flags.length ? <p className="ai-flags">{flags.map((f) => flagLabel(f, lang)).join(" · ")}</p> : null}
      <EarlierVersions items={tr.history ?? []} />
      {show && tr.translation ? <TranslationLine tl={tr.translation} compact={compact} /> : null}
    </div>
  );
}

function providerLabel(p: string | undefined): string {
  switch (p) {
    case "local":
      return t("this computer");
    case "endpoint":
      return t("existing service");
    case "node":
      return t("AI machine in the network");
    default:
      return t("off");
  }
}

/** Status of the last enrichment run in words. A run stored as running while this viewer runs no
 *  job is either running elsewhere (`flowN6 enrich`) or was ended without finishing (killed). */
function runStatus(status: string, live: boolean): string {
  switch (status) {
    case "done":
      return t("done");
    case "failed":
      return t("failed");
    case "cancelled":
      return t("cancelled");
    case "interrupted":
      return t("interrupted");
    case "running":
      return live ? t("running") : t("not finished – running elsewhere or interrupted");
    default:
      return status;
  }
}

/** Viewer › menu › AI enrichment …: state of the case, start, stop, discard. */
export function EnrichDialog({ onClose }: { onClose: () => void }) {
  const lang = useLang();
  const status = useEnrichStatus();
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [show, setShow] = useShowTranslations();
  const running = status?.job?.status === "running";

  useEffect(() => {
    void refreshEnrichment();
  }, []);
  useEffect(() => {
    if (!running) return;
    const timer = window.setInterval(() => pageVisible() && void refreshEnrichment(true), 1500);
    return () => window.clearInterval(timer);
  }, [running]);
  useEffect(() => {
    const k = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, []);

  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setErr(null);
    try {
      await f();
      await refreshEnrichment();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const c = status?.counts;
  const s = status?.settings;
  const n = (o: Record<string, number> | undefined, k: string) => o?.[k] ?? 0;
  const p = status?.job?.progress;
  return (
    <div className="wb-shortcuts-backdrop" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="wb-shortcuts agent-settings ai-enrich" role="dialog" aria-label={t("AI enrichment")}>
        <h3>{t("AI enrichment")}</h3>
        <p className="agent-settings__intro">{t("Transcripts of voice messages and recordings and translations of chat texts. They are enriched values: produced by a model, stored in the sidecar with model and service, and marked with ✦. The case file stays unchanged.")}</p>
        {!status ? (
          <Busy variant="block" />
        ) : (
          <>
            <table className="net-table">
              <tbody>
                <tr>
                  <td>{t("Transcripts")}</td>
                  <td>
                    {t("{ok} with text, {empty} without speech, {failed} failed", { ok: n(c?.transcripts, "ok"), empty: n(c?.transcripts, "empty"), failed: n(c?.transcripts, "failed") + n(c?.transcripts, "unsupported") })}
                  </td>
                </tr>
                <tr>
                  <td>{t("Translations")}</td>
                  <td>{t("{ok} translated, {failed} failed", { ok: n(c?.translations, "ok"), failed: n(c?.translations, "failed") })}</td>
                </tr>
                {c?.languages && Object.keys(c.languages).length ? (
                  <tr>
                    <td>{t("Spoken languages")}</td>
                    <td>
                      {Object.entries(c.languages)
                        .map(([l, k]) => `${languageName(l, lang)} ${k}`)
                        .join(" · ")}
                    </td>
                  </tr>
                ) : null}
                {c?.lastRun ? (
                  <tr>
                    <td>{t("Last run")}</td>
                    <td>
                      {formatTime(c.lastRun.startedMs)} · {c.lastRun.author} · {runStatus(c.lastRun.status, running)}
                    </td>
                  </tr>
                ) : null}
              </tbody>
            </table>
            <label className="agent-settings__check">
              <input type="checkbox" checked={show} onChange={(e) => setShow((e.target as HTMLInputElement).checked)} />
              <span>{t("Show translations below the texts")}</span>
            </label>
            {running && p ? (
              <div className="ai-enrich__progress">
                <div className="wb-progress" role="progressbar" aria-valuenow={p.total ? Math.round((p.done / p.total) * 100) : undefined} />
                <span className="reports-hint">
                  {p.phase === "transcribe" ? t("Transcription") : t("Translation")}: {p.total ? `${p.done} / ${p.total}` : p.done}
                  {p.current ? ` · ${p.current}` : ""}
                </span>
              </div>
            ) : null}
            {status.job && !running ? (
              <p className={status.job.status === "failed" ? "agent-settings__msg agent-settings__msg--error" : "agent-settings__msg"}>
                {status.job.status === "done" ? t("Finished.") : status.job.status === "cancelled" ? t("Cancelled; what is done is kept.") : status.job.error}
              </p>
            ) : null}
            {status.job?.log?.length ? (
              <details>
                <summary className="reports-hint">{t("Log")}</summary>
                <pre className="ai-enrich__log">{status.job.log.join("\n")}</pre>
              </details>
            ) : null}
            {!s?.available ? (
              <p className="agent-settings__note">{t("This program cannot enrich; use FLOW.")}</p>
            ) : !s.active ? (
              <p className="agent-settings__note">{t("The AI services are switched off. Switch them on in FLOW › Settings › AI services …")}</p>
            ) : s.missingConsent?.length ? (
              <p className="agent-settings__note agent-settings__note--cloud">{t("Not approved yet: {hosts}. Runs with these services are refused.", { hosts: s.missingConsent.join(", ") })}</p>
            ) : s.caseMissingConsent?.length ? (
              <div className="agent-settings__note agent-settings__note--cloud">
                <p>{t("The enrichment sends voice messages and texts of this case to {hosts}. This has not yet been approved for this case. The approval is recorded with your name in the activity log.", { hosts: s.caseMissingConsent.join(", ") })}</p>
                <button type="button" className="ui-button ui-button--tonal ui-button--md" disabled={busy || !!status?.readOnly} onClick={() => void act(() => enrichApi.consent(true))}>
                  {t("Approve for this case")}
                </button>
              </div>
            ) : (
              <p className="agent-settings__note">
                {t("Transcription: {tr} · Translation: {tl} → {target}", { tr: providerLabel(s.transcription), tl: providerLabel(s.translation), target: languageName(s.target, lang) })}
                {s.cloudHosts?.length ? (
                  <>
                    {" · "}
                    {t("approved for this case: {hosts}", { hosts: s.cloudHosts.join(", ") })}{" "}
                    <button type="button" className="list-match__link" disabled={busy || running || !!status?.readOnly} onClick={() => void act(() => enrichApi.consent(false))}>
                      {t("revoke")}
                    </button>
                  </>
                ) : null}
              </p>
            )}
            {status.readOnly ? <p className="agent-settings__note">{t("The sidecar is not writable; results could not be kept")}</p> : null}
          </>
        )}
        {err ? <p className="agent-settings__msg agent-settings__msg--error">{err}</p> : null}
        <div className="agent-settings__actions">
          {c?.present && !running ? (
            <button
              type="button"
              className="ui-button ui-button--ghost ui-button--md"
              disabled={busy}
              onClick={() => {
                if (window.confirm(t("Discard all transcripts and translations of this case? They can be produced again."))) void act(() => enrichApi.clear("all"));
              }}
            >
              {t("Discard results")}
            </button>
          ) : null}
          <button type="button" className="ui-button ui-button--ghost ui-button--md" onClick={onClose}>
            {t("Close")}
          </button>
          {running ? (
            <button type="button" className="ui-button ui-button--tonal ui-button--md" disabled={busy} onClick={() => void act(() => enrichApi.cancel())}>
              {t("Stop")}
            </button>
          ) : (
            <>
              {n(c?.transcripts, "failed") + n(c?.translations, "failed") > 0 ? (
                <button type="button" className="ui-button ui-button--tonal ui-button--md" disabled={busy || !s?.active || !!status?.readOnly} onClick={() => void act(() => enrichApi.run({ redoFailed: true }))}>
                  {t("Retry failed")}
                </button>
              ) : null}
              <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy || !s?.active || !!status?.readOnly || !!s?.missingConsent?.length || !!s?.caseMissingConsent?.length} onClick={() => void act(() => enrichApi.run())}>
                {c?.present && (n(c.transcripts, "ok") || n(c.translations, "ok")) ? t("Enrich new items") : t("Start enrichment")}
              </button>
            </>
          )}
        </div>
      </div>
    </div>
  );
}

/** Renders the dialog while it is open (menu entry in the shell). */
export function EnrichDialogHost() {
  const open = useEnrichDialogOpen();
  return open ? <EnrichDialog onClose={() => openEnrichDialog(false)} /> : null;
}
