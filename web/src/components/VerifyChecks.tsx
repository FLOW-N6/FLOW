import { useEffect, useRef, useState } from "react";
import { api, type VerifyJob, type VerifyKind, type VerifyStatus } from "../adapter";
import { formatBytes, formatCount, formatTime } from "../format";
import { t, tn } from "../i18n";
import { useApp } from "../state";
import { serverViewOnly } from "../launcher/Server";
import { Spinner } from "./Busy";
import { ts } from "../i18n/server";
import { download } from "../geo";

/** Event on `window`: load the case details (`/api/meta`) again. */
export const RELOAD_META = "flown6:reload-meta";

/** Request from elsewhere (settings menu) to open the case details and start a check. */
let requested: VerifyKind | null = null;
const listeners = new Set<(k: VerifyKind) => void>();

export function openVerify(kind: VerifyKind) {
  requested = kind;
  for (const l of listeners) l(kind);
}

/** Calls `f` when {@link openVerify} is asked for. */
export function useVerifyRequest(f: (k: VerifyKind) => void) {
  const ref = useRef(f);
  ref.current = f;
  useEffect(() => {
    const l = (k: VerifyKind) => ref.current(k);
    listeners.add(l);
    return () => void listeners.delete(l);
  }, []);
}

/** Takes the pending request (once). */
function takeRequest(): VerifyKind | null {
  const k = requested;
  requested = null;
  return k;
}

/** Which checks apply to the open case (server only); null while unknown. */
export function useVerifyAvailable(): VerifyStatus["available"] | null {
  const [a, setA] = useState<VerifyStatus["available"] | null>(null);
  useEffect(() => {
    if (!api.verifyStatus) return;
    let live = true;
    api
      .verifyStatus()
      .then((s) => live && setA(s.available))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, []);
  return a;
}

const label = (k: VerifyKind) => (k === "exhibits" ? t("Verify exhibits") : k === "media" ? t("Verify media store") : t("Verify package"));
const hint = (k: VerifyKind) =>
  k === "exhibits"
    ? t("Re-hashes the case file of every exhibit and compares it with the SHA-256 its run recorded (run.json).")
    : k === "media"
      ? t("Re-hashes every file in the media store (folder and ZIP) and compares it with the SHA-256 in its name. Damaged media are no longer shown as good.")
      : t("Re-hashes every file of the portable package and compares it with SHA256SUMS.txt.");

/** Verification jobs in the case details: start, progress, result, cancel. Runs in the background
 *  on the server; the panel may be closed meanwhile. */
export function VerifyChecks() {
  const { toast } = useApp();
  const [status, setStatus] = useState<VerifyStatus | null>(null);
  const running = !!status && Object.values(status.jobs).some((j) => j?.state === "running");
  const load = () =>
    api.verifyStatus
      ? api
          .verifyStatus()
          .then(setStatus)
          .catch(() => {})
      : Promise.resolve();
  const start = (k: VerifyKind) =>
    api.verifyStart?.(k)
      .then(() => load())
      .catch((e: Error) => toast(e.message));
  useEffect(() => {
    void load().then(() => {
      const k = takeRequest();
      if (k && !serverViewOnly()) void start(k);
    });
  }, []);
  useVerifyRequest((k) => {
    takeRequest();
    if (!serverViewOnly()) void start(k);
  });
  useEffect(() => {
    if (!running) return;
    const id = window.setInterval(() => void load(), 1000);
    return () => window.clearInterval(id);
  }, [running]);
  // An exhibit check that ended changes the case problems: the case details are loaded again.
  const exhibitsRunning = status?.jobs.exhibits?.state === "running";
  const wasRunning = useRef(false);
  useEffect(() => {
    if (wasRunning.current && !exhibitsRunning) window.dispatchEvent(new Event(RELOAD_META));
    wasRunning.current = exhibitsRunning;
  }, [exhibitsRunning]);
  if (!api.verifyStatus || !status) return null;
  const viewOnly = serverViewOnly();
  const kinds = (["exhibits", "media", "package"] as VerifyKind[]).filter((k) => (k === "package" ? !!status.available.package : status.available[k]));
  if (!kinds.length) return null;
  return (
    <section className="wb-verify" aria-label={t("Verification")}>
      <h4 className="wb-verify__title">{t("Verification")}</h4>
      {kinds.map((k) => {
        const job = status.jobs[k];
        return (
          <div key={k} className="wb-verify__row">
            <div className="wb-verify__head">
              <strong title={hint(k)}>{label(k)}</strong>
              {job?.state === "running" ? (
                <button type="button" className="list-match__link" disabled={viewOnly} onClick={() => void api.verifyCancel?.(k).then(() => load()).catch((e: Error) => toast(e.message))}>
                  {t("Cancel")}
                </button>
              ) : (
                // Starting a check is a change to the case (it is recorded): not for a case shared for viewing only.
                <button type="button" className="list-match__link" title={viewOnly ? t("This case is shared with you for viewing only.") : hint(k)} disabled={viewOnly} onClick={() => void start(k)}>
                  {job ? t("Check again") : t("Start")}
                </button>
              )}
            </div>
            {job ? <VerifyResult job={job} /> : <div className="reports-hint">{hint(k)}</div>}
          </div>
        );
      })}
    </section>
  );
}

/** Result lines shown on screen; the rest is counted and can be saved as a file. */
const SHOWN_LINES = 200;

function VerifyResult({ job }: { job: VerifyJob }) {
  const r = job.result;
  const when = job.finishedAt ? formatTime(job.finishedAt) : formatTime(job.startedAt);
  const by = t("{when} · {author}", { when, author: job.author });
  if (job.state === "running") {
    const pct = job.totalBytes ? Math.round((job.bytes / job.totalBytes) * 100) : job.total ? Math.round((job.done / job.total) * 100) : null;
    return (
      <div className="reports-hint" role="status">
        <Spinner /> {job.total ? t("{done} of {total} checked", { done: formatCount(job.done), total: formatCount(job.total) }) : t("Checking …")}
        {pct !== null ? ` · ${pct} %` : ""}
        {job.bytes ? ` · ${formatBytes(job.bytes)}` : ""}
        {job.damagedCount ? ` · ${tn(job.damagedCount, "{n} damaged", "{n} damaged")}` : ""}
      </div>
    );
  }
  if (job.state === "failed") return <div className="reports-hint wb-verify--bad">{t("Check failed: {e}", { e: job.error ?? "" })}</div>;
  if (job.state === "cancelled") return <div className="reports-hint">{t("Cancelled")} · {by}</div>;
  const bad = r?.ok === false;
  // Nothing damaged was found, but not everything could be read: that is no difference.
  const partial = bad && job.kind === "media" && !r?.damagedCount && !!r?.unreadableCount;
  const lines: string[] = [];
  if (job.kind === "exhibits") {
    for (const e of r?.items ?? []) {
      const s =
        e.status === "ok"
          ? t("matches run.json")
          : e.status === "mismatch"
            ? t("differs from run.json (SHA-256 {sha})", { sha: e.actual ?? "" })
            : e.status === "missing"
              ? t("case file missing")
              : e.status === "noRunReport"
                ? t("no run report to compare with")
                : t("not readable: {e}", { e: e.error ?? "" });
      lines.push(`${e.id} ${e.name}: ${s}`);
    }
  } else if (job.kind === "media") {
    lines.push(t("{n} media checked ({size})", { n: formatCount(r?.checked ?? 0), size: formatBytes(job.bytes) }));
    if (r?.damagedCount) lines.push(tn(r.damagedCount, "{n} damaged medium – not served as good:", "{n} damaged media – not served as good:", { n: formatCount(r.damagedCount) }));
    for (const d of r?.damaged ?? []) lines.push(`${d.sha256} (${d.inZip ? "ZIP" : t("folder")}): ${ts(d.problem)}`);
    for (const p of r?.unreadable ?? []) lines.push(t("Unreadable: {path}", { path: p }));
    const unlisted = (r?.unreadableCount ?? 0) - (r?.unreadable?.length ?? 0);
    if (unlisted > 0) lines.push(t("… {n} more", { n: formatCount(unlisted) }));
    if (r?.unexpected?.length) lines.push(t("{n} files in the store without a SHA-256 name", { n: formatCount(r.unexpected.length) }));
    if (r?.notInStore) lines.push(t("{n} media of the case are not in the media store (not extracted or left out of a package)", { n: formatCount(r.notInStore) }));
  } else {
    lines.push(t("{n} files checked ({size})", { n: formatCount(r?.files ?? 0), size: formatBytes(job.bytes) }));
    // Totals first: the list below can be long and is cut on screen.
    const changed = r?.mismatched?.length ?? 0;
    const missing = r?.missing?.length ?? 0;
    const invalid = r?.invalidLines?.length ?? 0;
    if (changed || missing || invalid) lines.push(t("{changed} changed · {missing} missing · {invalid} invalid lines", { changed: formatCount(changed), missing: formatCount(missing), invalid: formatCount(invalid) }));
    for (const f of r?.mismatched ?? []) lines.push(t("changed: {path}", { path: f }));
    for (const f of r?.missing ?? []) lines.push(t("missing: {path}", { path: f }));
    for (const f of r?.invalidLines ?? []) lines.push(t("invalid line: {line}", { line: f }));
    for (const f of r?.notesChanged ?? []) lines.push(t("annotations of the recipient (changed as expected): {path}", { path: f }));
    for (const f of r?.unlisted ?? []) lines.push(t("not in the checksum file (added later): {path}", { path: f }));
  }
  return (
    <div className={bad ? "reports-hint wb-verify--bad" : "reports-hint"}>
      <div>
        {partial ? t("incomplete") : bad ? t("Differences found") : t("No differences")} · {by}
      </div>
      {lines.length ? (
        <ul className="wb-verify__list">
          {lines.slice(0, SHOWN_LINES).map((l, i) => (
            <li key={i}>{l}</li>
          ))}
          {lines.length > SHOWN_LINES ? (
            // Never cut silently: say how many lines are not shown and offer all of them.
            <li>
              {t("… and {n} more lines", { n: formatCount(lines.length - SHOWN_LINES) })}{" "}
              <button type="button" className="st-link" onClick={() => download(`verification-${job.kind}-${job.startedAt}.txt`, [by, ...lines].join("\n") + "\n", "text/plain;charset=utf-8")}>
                {t("Save the full list")}
              </button>
            </li>
          ) : null}
        </ul>
      ) : null}
    </div>
  );
}
