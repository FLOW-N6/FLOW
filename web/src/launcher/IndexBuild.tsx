// Case index built in the background while FLOW Explore is open (server: `index_build.rs`).
//
// - `IndexBuildScreen`: no previous index to show (new case folder, index of another schema):
//   progress page until the new index is open.
// - `IndexBuildBanner`: the previous index is shown meanwhile; a pill at the bottom reports the
//   progress and offers "Load now" when the new index is ready.
import { useEffect, useState } from "react";
import { usePoll } from "./usePoll";
import { Spinner } from "../components/Busy";
import { formatElapsed } from "../format";
import { t, useLang } from "../i18n";
import { ts } from "../i18n/server";
import { api } from "../adapter";
import { launcher, LauncherError, type FallJob, type IndexBuild } from "./api";

/**
 * Opens a case in this FLOW Explore. If its case index must be rebuilt (other program version,
 * changed or removed exhibit), the server answers `409`: a rebuild takes hours for large cases, so
 * it asks first. `false`: the user declined.
 */
export async function openCaseConfirmed(path: string, image?: string | null): Promise<boolean> {
  try {
    await launcher.open(path, image);
    return true;
  } catch (e) {
    if (!(e instanceof LauncherError && e.status === 409)) throw e;
    const question = t("{reason} Rebuild the case index? The case opens right away with the previous index; the new one is built in the background (large cases: hours). If a different program version caused this, open the case with the matching version instead.", { reason: ts(e.message) });
    if (!window.confirm(question)) return false;
    await launcher.open(path, image, true);
    return true;
  }
}

function title(b: Pick<IndexBuild, "name"> & { mode: IndexBuild["mode"] | "fresh" }): string {
  if (b.mode === "fresh") return t("Checking the case index of {name} …", { name: b.name });
  if (b.mode === "append") return t("Adding new exhibits to the case index of {name} …", { name: b.name });
  if (b.mode === "create") return t("Building the case index of {name} …", { name: b.name });
  return t("Rebuilding the case index of {name} …", { name: b.name });
}

/** Polls the build while it runs (every 2.5 s; not at all in a background window). */
function useIndexBuild(initial: IndexBuild | null): IndexBuild | null {
  const [b, setB] = useState<IndexBuild | null>(initial);
  usePoll(
    () => ({
      fetch: () => launcher.indexBuild(),
      onData: (r) => {
        setB(r);
        return r?.state === "running" ? undefined : false;
      },
      // Server busy or briefly unreachable: keep polling.
      onError: () => 2500,
      // A build runs for minutes to hours; 2.5 s is fine-grained enough for the progress bar and
      // keeps the load low when many people have the case open (server mode, ADR 0079).
      interval: 2500,
      hiddenInterval: 5000,
      skipHidden: true
    }),
    []
  );
  return b;
}

/** Full page while the viewer has nothing to show yet; `onOpen` once the new index is open. */
export function IndexBuildScreen({ initial, onOpen, onBack }: { initial: IndexBuild; onOpen: () => void; onBack: () => void }) {
  useLang();
  const polled = useIndexBuild(initial);
  const b = polled ?? initial;
  // `null`: the server no longer knows a build (finished and handed over, or restarted). Polling
  // has stopped then; start over instead of spinning forever.
  const gone = polled === null;
  const [cancelling, setCancelling] = useState(false);
  const [cancelErr, setCancelErr] = useState<string | null>(null);
  useEffect(() => {
    if (b.state === "cancelled") onBack();
    else if (gone || b.state === "ready") onOpen();
  }, [b.state, gone]);
  const cancel = async () => {
    setCancelling(true);
    setCancelErr(null);
    try {
      // The poll reports `cancelled` once the build has stopped; then back to the case selection.
      await launcher.cancelIndexBuild();
    } catch (e) {
      setCancelErr(ts((e as Error).message));
      setCancelling(false);
    }
  };
  if (b.state === "failed")
    return (
      <div className="loading-shell index-build-page" role="alert">
        <h2>{t("The case index of {name} could not be built", { name: b.name })}</h2>
        <p className="wb-error">{ts(b.error ?? "")}</p>
        <button type="button" onClick={onBack}>
          {t("Back to the case selection")}
        </button>
      </div>
    );
  return (
    <div className="loading-shell index-build-page" role="status" aria-live="polite" aria-busy="true">
      <Spinner size="lg" />
      <h2>{title(b)}</h2>
      <p className="index-build-page__step">{[b.step ? ts(b.step) : t("Please wait …"), formatElapsed(b.seconds)].join(" · ")}</p>
      <p className="index-build-page__note">
        {ts(b.reason)}. {t("Large cases take a while; the case opens by itself as soon as the index is ready.")}
      </p>
      {cancelErr ? <p className="wb-error">{cancelErr}</p> : null}
      <button type="button" disabled={cancelling} onClick={() => void cancel()}>
        {cancelling ? <Spinner size="sm" /> : null}
        {t("Cancel and go back to the case selection")}
      </button>
    </div>
  );
}

/** Pill at the bottom while the previous index is shown. */
export function IndexBuildBanner({ initial }: { initial: IndexBuild | null }) {
  useLang();
  const b = useIndexBuild(initial);
  const [hidden, setHidden] = useState(false);
  const [loading, setLoading] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  if (!b || !b.stale || hidden || b.state === "cancelled") return null;
  const cancel = async () => {
    setCancelling(true);
    setErr(null);
    try {
      await launcher.cancelIndexBuild();
    } catch (e) {
      setErr(ts((e as Error).message));
      setCancelling(false);
    }
  };
  const load = async () => {
    setLoading(true);
    setErr(null);
    try {
      await launcher.open(b.case);
      window.location.reload();
    } catch (e) {
      setErr((e as Error).message);
      setLoading(false);
    }
  };
  return (
    <div className={`index-build-banner index-build-banner--${b.state}`} role="status" aria-live="polite">
      {b.state === "running" ? (
        <>
          <Spinner size="sm" />
          <span className="index-build-banner__text">
            <strong>{title(b)}</strong>
            <span>
              {[b.step ? ts(b.step) : null, formatElapsed(b.seconds)].filter(Boolean).join(" · ")}
              {" – "}
              {t("You are seeing the previous state until then.")}
            </span>
            {err ? <span className="wb-error">{err}</span> : null}
          </span>
          {/* The previous index stays open; the case index stays to be rebuilt. */}
          <button type="button" disabled={cancelling} onClick={() => void cancel()}>
            {cancelling ? <Spinner size="sm" /> : null}
            {t("Cancel")}
          </button>
        </>
      ) : b.state === "ready" ? (
        <>
          <span className="index-build-banner__text">
            <strong>{t("The new case index is ready.")}</strong>
            <span>{t("Loading it resets the current view.")}</span>
            {err ? <span className="wb-error">{err}</span> : null}
          </span>
          <button type="button" className="primary" disabled={loading} onClick={() => void load()}>
            {loading ? <Spinner size="sm" /> : null}
            {t("Load now")}
          </button>
          <button type="button" onClick={() => setHidden(true)}>
            {t("Later")}
          </button>
        </>
      ) : (
        <>
          <span className="index-build-banner__text">
            <strong>{t("The case index of {name} could not be built", { name: b.name })}</strong>
            <span className="wb-error">{ts(b.error ?? "")}</span>
          </span>
          <button type="button" aria-label={t("Close")} onClick={() => setHidden(true)}>
            ×
          </button>
        </>
      )}
    </div>
  );
}

/** The pill of the banner placed inside a case row (it is fixed at the bottom of the window otherwise). */
const IN_ROW = { position: "static", transform: "none", maxWidth: "100%", marginTop: 6, boxShadow: "none", zIndex: "auto" } as const;

/**
 * Index update started from FLOW's case list (exhibit added or removed, server: `fall_api.rs`): a
 * line under the case with step and time while it runs, the error if it failed. Polls the job until
 * it ends and then calls `onDone` once (the case list reloads).
 */
export function FallJobStatus({ job, onDone }: { job: FallJob; onDone?: (j: FallJob) => void }) {
  useLang();
  const [j, setJ] = useState<FallJob>(job);
  const [hidden, setHidden] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  useEffect(() => {
    setJ(job);
    setHidden(false);
    setCancelling(false);
  }, [job.id, job.state]);
  const cancel = async () => {
    setCancelling(true);
    try {
      setJ(await launcher.fallJobCancel(j.id));
    } catch {
      // Finished meanwhile: the poll reports the end.
      setCancelling(false);
    }
  };
  usePoll<FallJob>(
    () =>
      job.state !== "running"
        ? null
        : {
            fetch: () => launcher.fallJob(job.id),
            onData: (r) => {
              setJ(r);
              if (r.state === "running") return;
              onDone?.(r);
              return false;
            },
            // Server busy or briefly unreachable: keep polling (a job the server no longer knows ends it).
            retry: 2500,
            interval: 2500,
            hiddenInterval: 5000,
            skipHidden: true
          },
    [job.id, job.state]
  );
  // A cancelled update leaves the index to be updated again; the case list shows that.
  if (hidden || j.state === "ready" || j.state === "cancelled") return null;
  if (j.state === "failed")
    return (
      <div className="index-build-banner index-build-banner--failed" style={IN_ROW} role="alert">
        <span className="index-build-banner__text">
          <strong>{t("The case index of {name} could not be built", { name: j.name })}</strong>
          <span className="wb-error">{ts(j.error ?? "")}</span>
        </span>
        <button type="button" aria-label={t("Close")} onClick={() => setHidden(true)}>
          ×
        </button>
      </div>
    );
  return (
    <div className="index-build-banner index-build-banner--running" style={IN_ROW} role="status" aria-live="polite">
      <Spinner size="sm" />
      <span className="index-build-banner__text">
        <strong>{title(j)}</strong>
        <span>{[j.step ? ts(j.step) : t("Please wait …"), formatElapsed(j.seconds)].join(" · ")}</span>
      </span>
      <button type="button" disabled={cancelling} onClick={() => void cancel()}>
        {cancelling ? <Spinner size="sm" /> : null}
        {t("Cancel")}
      </button>
    </div>
  );
}

/**
 * Another program (FLOW's case list, `flowN6 fall add`/`remove`, a second FLOW Explore) changed the
 * open case folder: exhibits added or removed, or the case index replaced. The view no longer matches
 * the case on disk, so the server refuses new annotations; this bar asks to reload.
 */
export function CaseChangedBanner() {
  useLang();
  const [changed, setChanged] = useState<{ changed: string; path: string | null } | null>(null);
  const [loading, setLoading] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  usePoll(
    () =>
      !api.caseChanged
        ? null
        : {
            fetch: () => api.caseChanged!(),
            onData: (r) => {
              if (!r.changed) return;
              setChanged({ changed: r.changed, path: r.path });
              return false;
            },
            // An older server (404) ends the watch; a request that failed once does not.
            interval: 10000,
            hiddenInterval: 30000,
            skipHidden: true
          },
    []
  );
  if (!changed) return null;
  const reload = async () => {
    setLoading(true);
    setErr(null);
    try {
      // Without a path the case lies on another computer, which opens it itself.
      if (changed.path === null || (await openCaseConfirmed(changed.path))) window.location.reload();
      else setLoading(false);
    } catch (e) {
      setErr(ts((e as Error).message));
      setLoading(false);
    }
  };
  return (
    <div className="index-build-banner index-build-banner--failed" role="alert">
      <span className="index-build-banner__text">
        <strong>{t("The case was changed by another program ({reason}).", { reason: ts(changed.changed) })}</strong>
        <span>{t("Reload it to see the current state. Until then, tags and comments cannot be changed.")}</span>
        {err ? <span className="wb-error">{err}</span> : null}
      </span>
      <button type="button" className="primary" disabled={loading} onClick={() => void reload()}>
        {loading ? <Spinner size="sm" /> : null}
        {t("Reload")}
      </button>
    </div>
  );
}
