import { useEffect, useRef, useState } from "react";
import { formatCount } from "../format";
import { t, tn } from "../i18n";
import { ts } from "../i18n/server";
import { FilePicker } from "./FilePicker";
import { PathField } from "./PathField";
import { UnlockPanel } from "./Unlock";
import { Side } from "./Tool";
import { phaseLine } from "./phase";
import { LauncherError, useLauncher, type BatchExhibit, type BatchState, type KeyKind } from "./api";
import { useForget } from "./area";
import { usePoll } from "./usePoll";
import { BACKUP_KINDS, DetectInfo, ImageWarnings, KEY_KINDS, NO_KEY, PLATFORM_LABELS, baseName, suggestKeys, type Detect, type KeyState } from "./Processing";

// Several exhibits into one case at once: further exhibits below the first one in "New case" and
// "Add to case", and the progress of such a batch. The server creates the case first, reserves
// all exhibit IDs, runs the exhibits one after another and builds the case index once at the end.

/** A further exhibit in the form (the first one is the image at the top). */
export interface ExtraExhibit {
  key: number;
  image: string;
  exhibitId: string;
  exhibitName: string;
  detect: Detect;
  unlock: string[];
  keys: Record<KeyKind, KeyState>;
}

let nextKey = 1;

export function newExtraExhibit(): ExtraExhibit {
  return { key: nextKey++, image: "", exhibitId: "", exhibitName: "", detect: { status: "idle" }, unlock: [], keys: { keystore: NO_KEY, keychain: NO_KEY } };
}

/** Key files an exhibit needs: Android or iOS extraction detected (not for backups). */
function neededKeys(x: ExtraExhibit) {
  const d = x.detect.status === "done" ? x.detect.result : null;
  if (!d || BACKUP_KINDS.has(d.kind)) return [];
  const ids = new Set(d.systems.map((s) => s.platform));
  return KEY_KINDS.filter((k) => ids.has(k.platform));
}

/** Can this exhibit be started? `null` = yes, otherwise what is missing. */
export function extraMissing(x: ExtraExhibit, anyway = false): string | null {
  if (!x.image.trim()) return t("Choose an image for every exhibit.");
  if (x.detect.status === "running" || x.detect.status === "idle") return t("Detecting operating system …");
  if (x.detect.status === "error" && (x.detect.missing || !anyway))
    return x.detect.missing
      ? t("Exhibit {id}: the image was not found.", { id: x.exhibitId.trim() || baseName(x.image) })
      : t("Exhibit {id}: the image could not be detected. Choose another image or tick “Process anyway”.", { id: x.exhibitId.trim() || baseName(x.image) });
  if (x.detect.status === "done" && x.detect.result.locked) return t("Exhibit {id}: the image is encrypted.", { id: x.exhibitId.trim() || baseName(x.image) });
  const missing = neededKeys(x).find(({ kind }) => !x.keys[kind].skip && !x.keys[kind].path.trim());
  if (missing) return missing.kind === "keystore" ? t("Choose a keystore or continue without.") : t("Choose a keychain or continue without.");
  return null;
}

/** Platforms of a further exhibit: detected ones (if the catalog has them), otherwise `fallback`. */
export function extraPlatforms(x: ExtraExhibit, available: string[], fallback: string[]): { ids: string[]; detected: boolean } {
  const d = x.detect.status === "done" ? x.detect.result : null;
  const hit = (d?.systems ?? []).map((s) => s.platform).filter((p) => available.includes(p));
  return hit.length ? { ids: [...new Set(hit)], detected: true } : { ids: fallback, detected: false };
}

/** The exhibit as the server takes it. */
export function toBatchExhibit(x: ExtraExhibit, platforms: string[]): BatchExhibit {
  return {
    image: x.image.trim(),
    exhibitId: x.exhibitId.trim() || undefined,
    exhibitName: x.exhibitName.trim() || baseName(x.image.trim()),
    unlock: x.unlock,
    keyFiles: neededKeys(x)
      .filter(({ kind }) => !x.keys[kind].skip && x.keys[kind].path.trim())
      .map(({ kind }) => ({ kind, path: x.keys[kind].path.trim() })),
    platforms
  };
}

/** One further exhibit: image with detection, encryption, key files, ID and name. */
function ExtraExhibitCard({
  x,
  n,
  roots,
  platforms,
  onChange,
  onRemove
}: {
  x: ExtraExhibit;
  n: number;
  roots: Array<{ label: string; path: string; mounted?: boolean }>;
  platforms: { ids: string[]; detected: boolean };
  onChange: (f: (x: ExtraExhibit) => ExtraExhibit) => void;
  onRemove: () => void;
}) {
  const launcher = useLauncher();
  const [picker, setPicker] = useState<"image" | KeyKind | null>(null);
  const [unlocking, setUnlocking] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const seq = useRef(0);
  // Keys dropped: detected again without them.
  const [redo, setRedo] = useState(0);
  useForget(() => {
    if (x.unlock.length || unlocking) setRedo((n) => n + 1);
  });

  // Detection like for the first image (debounced, older responses expire).
  useEffect(() => {
    const p = x.image.trim();
    const mine = ++seq.current;
    onChange((v) => ({ ...v, unlock: [], detect: p ? { status: "running" } : { status: "idle" } }));
    if (!p) return;
    const ac = new AbortController();
    const timer = window.setTimeout(() => {
      launcher
        .detect(p, undefined, ac.signal)
        .then((result) => {
          if (mine !== seq.current) return;
          onChange((v) => ({ ...v, detect: { status: "done", result }, keys: suggestKeys(v.keys, result.keyFiles) }));
        })
        .catch((e: Error) => {
          if (mine === seq.current) onChange((v) => ({ ...v, detect: { status: "error", error: e.message, missing: e instanceof LauncherError && e.code === "not_found" } }));
        });
    }, 400);
    return () => {
      window.clearTimeout(timer);
      // Another image: the server stops opening this one.
      ac.abort();
    };
  }, [x.image, redo]);

  const detected = x.detect.status === "done" ? x.detect.result : null;
  const label = t("Exhibit {n}", { n: String(n) });
  return (
    <fieldset className="wb-exhibit">
      <legend>
        {label}
        <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" onClick={onRemove} title={t("Remove this exhibit from the batch")}>
          {t("Remove")}
        </button>
      </legend>
      <PathField
        label={t("Image of exhibit {n}", { n: String(n) })}
        value={x.image}
        placeholder={t("E01, FFS as tar/zip, raw/dd, AFF4, VMDK/VHD(X)/QCOW2, iTunes or adb backup, folder")}
        onChange={(v) => onChange((p) => ({ ...p, image: v }))}
        onBrowse={() => setPicker("image")}
      />
      <DetectInfo detect={x.detect} />
      {detected?.encrypted?.length ? (
        <>
          {detected.locked ? <p className="reports-hint wb-hint--warn">{t("The image is encrypted. With a password, recovery key or key it is decrypted while reading.")}</p> : null}
          <UnlockPanel
            key={detected.image}
            volumes={detected.encrypted}
            checking={unlocking}
            onUnlock={(specs) => {
              const mine = ++seq.current;
              setUnlocking(true);
              launcher
                .detect(x.image.trim(), specs)
                .then((result) => {
                  if (mine === seq.current) onChange((v) => ({ ...v, detect: { status: "done", result }, unlock: specs }));
                })
                .catch((e: Error) => {
                  if (mine === seq.current) setErr(e.message);
                })
                .finally(() => setUnlocking(false));
            }}
          />
        </>
      ) : null}
      {neededKeys(x).map(({ kind, platform }) => {
        const k = x.keys[kind];
        const keyLabel = kind === "keystore" ? t("Keystore (Android)") : t("Keychain (iOS)");
        return (
          <div key={kind} className="wb-field">
            <span className="wb-field__label">{keyLabel}</span>
            <PathField
              label={keyLabel}
              value={k.path}
              disabled={k.skip}
              placeholder={kind === "keystore" ? t("Keystore file from the same extraction") : t("Keychain file from the same extraction (e.g. keychain.plist)")}
              onChange={(v) => onChange((p) => ({ ...p, keys: { ...p.keys, [kind]: { path: v, auto: false, skip: false } } }))}
              onBrowse={() => setPicker(kind)}
            />
            {k.path ? null : (
              <>
                {k.skip ? null : <p className="reports-hint wb-hint--warn">{t("No matching file was found in the image's folder. Please choose the file from the same {platform} extraction.", { platform: PLATFORM_LABELS[platform] })}</p>}
                <label className="reports-check">
                  <input type="checkbox" checked={k.skip} onChange={(e) => onChange((p) => ({ ...p, keys: { ...p.keys, [kind]: { ...k, skip: e.currentTarget.checked } } }))} />
                  {kind === "keystore" ? t("Continue without keystore") : t("Continue without keychain")}
                </label>
              </>
            )}
          </div>
        );
      })}
      <div className="wb-row">
        <label className="wb-field wb-field--inline wb-field--short">
          <span className="wb-field__label">{t("Exhibit ID")}</span>
          <input className="wb-input" title={t("Short ID, e.g. A1; appears as a folder in the file view and cannot be changed later.")} placeholder={t("next free ID")} value={x.exhibitId} onInput={(e) => onChange((p) => ({ ...p, exhibitId: (e.target as HTMLInputElement).value }))} />
        </label>
        <label className="wb-field wb-field--inline">
          <span className="wb-field__label">{t("Exhibit name")}</span>
          <input className="wb-input" placeholder={x.image.trim() ? baseName(x.image.trim()) : t("Name, e.g. suspect's iPhone")} value={x.exhibitName} onInput={(e) => onChange((p) => ({ ...p, exhibitName: (e.target as HTMLInputElement).value }))} />
        </label>
      </div>
      {x.image.trim() && x.detect.status === "done" && !detected?.locked ? (
        <p className="reports-hint">
          {platforms.detected
            ? t("Platforms: {list} (detected)", { list: platforms.ids.map((p) => PLATFORM_LABELS[p] ?? p).join(", ") })
            : t("Platforms: {list} (as chosen under Options)", { list: platforms.ids.map((p) => PLATFORM_LABELS[p] ?? p).join(", ") || "–" })}
        </p>
      ) : null}
      {err ? <p className="wb-error">{err}</p> : null}
      {picker ? (
        <FilePicker
          mode={picker}
          roots={roots}
          start={picker === "image" ? x.image : x.keys[picker].path || x.image}
          onCancel={() => setPicker(null)}
          onPick={(p) => {
            const mode = picker;
            setPicker(null);
            if (mode === "image") onChange((v) => ({ ...v, image: p }));
            else onChange((v) => ({ ...v, keys: { ...v.keys, [mode]: { path: p, auto: false, skip: false } } }));
          }}
        />
      ) : null}
    </fieldset>
  );
}

/** Further exhibits of the case (Step "Case"): a list of cards and "Add another exhibit". */
export function MoreExhibits({
  extras,
  setExtras,
  roots,
  available,
  fallback
}: {
  extras: ExtraExhibit[];
  setExtras: (f: (prev: ExtraExhibit[]) => ExtraExhibit[]) => void;
  roots: Array<{ label: string; path: string; mounted?: boolean }>;
  /** Platforms of the catalog. */
  available: string[];
  /** Platforms chosen under Options (for exhibits without detected system). */
  fallback: string[];
}) {
  return (
    <div className="wb-exhibits">
      {extras.map((x, i) => (
        <ExtraExhibitCard
          key={x.key}
          x={x}
          n={i + 2}
          roots={roots}
          platforms={extraPlatforms(x, available, fallback)}
          onChange={(f) => setExtras((prev) => prev.map((v) => (v.key === x.key ? f(v) : v)))}
          onRemove={() => setExtras((prev) => prev.filter((v) => v.key !== x.key))}
        />
      ))}
      <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={() => setExtras((prev) => [...prev, newExtraExhibit()])} title={t("Process several images into this case in one go: one after another, the case index is built once at the end.")}>
        {t("Add another exhibit")}
      </button>
      {extras.length ? <p className="reports-hint">{t("The exhibits are processed one after another with the same options. The case index is built once after the last one.")}</p> : null}
    </div>
  );
}

function statusLabel(s: string): string {
  return (
    ({ queued: t("waiting"), running: t("running"), done: t("done"), failed: t("failed"), cancelled: t("cancelled"), interrupted: t("interrupted") } as Record<string, string>)[s] ?? s
  );
}

/** Progress of a batch: one row per exhibit, then the case index. */
export function BatchProgress({ id, busy, openErr, viewerStarted, onBack, onOpen }: { id: string; /** The case is being opened. */ busy: boolean; openErr: string | null; viewerStarted: boolean; onBack: () => void; onOpen: (fall: string) => void }) {
  const launcher = useLauncher();
  const [b, setB] = useState<BatchState | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [gone, setGone] = useState(false);
  const [cancelling, setCancelling] = useState(false);

  usePoll(
    () => ({
      fetch: () => launcher.batch(id),
      onData: (v) => {
        setB(v);
        setErr(null);
        return v.done ? false : undefined;
      },
      onError: (e, gone) => {
        setErr((e as Error).message);
        // The server no longer knows the batch (e.g. restarted).
        if (gone) setGone(true);
        else return document.visibilityState === "visible" ? 700 : 2500;
      },
      interval: 700,
      hiddenInterval: 2500
    }),
    [id]
  );

  const jobs = b?.jobs ?? [];
  const finished = jobs.filter((j) => !["queued", "running"].includes(j.status)).length;
  const failed = jobs.filter((j) => j.status === "failed" || j.status === "interrupted").length;
  const done = !!b?.done;
  const idx = b?.index;
  const title = !b
    ? t("Processing running …")
    : done
      ? failed
        ? t("Batch complete with errors")
        : jobs.some((j) => j.status === "cancelled")
          ? t("Batch cancelled")
          : t("Batch complete")
      : idx?.state === "running"
        ? t("Building the case index …")
        : t("Processing exhibit {n} of {total} …", { n: String(Math.min(finished + 1, jobs.length)), total: String(jobs.length) });
  return (
    <>
      <div className="reports-builder__scroll">
        <header className="reports-builder__head">
          <h3>{title}</h3>
          {b ? (
            <p className="wb-lean__path" title={b.fall}>
              {b.name} → <code>{b.fall}</code>
            </p>
          ) : null}
        </header>
        {!done && !gone ? <div className="wb-progress" role="progressbar" aria-label={t("Processing running")} /> : null}
        <table className="wb-hits wb-batch">
          <tbody>
            {jobs.map((j) => (
              <tr key={j.id}>
                <td>
                  <strong>{j.exhibitId}</strong>
                </td>
                <td>
                  {j.exhibitName}
                  {baseName(j.image) !== j.exhibitName ? (
                    <>
                      <br />
                      <span className="reports-hint" title={j.image}>
                        {baseName(j.image)}
                      </span>
                    </>
                  ) : null}
                </td>
                <td>
                  <span className={j.status === "done" ? "wb-badge wb-badge--ok" : j.status === "failed" || j.status === "interrupted" ? "wb-badge wb-badge--seed" : "wb-badge"}>{statusLabel(j.status)}</span>
                  {j.status === "running" ? (
                    <>
                      <br />
                      <span className="reports-hint" role="status">
                        {phaseLine(j.phase, j.step, j.percent) || ts(j.lastLog ?? "")}
                      </span>
                    </>
                  ) : null}
                  {j.error ? (
                    <>
                      <br />
                      <span className="wb-error">{ts(j.error)}</span>
                    </>
                  ) : null}
                  {j.status === "done" && (j.imageWarnings?.length || j.imageFiles === 0) ? <ImageWarnings warnings={j.imageWarnings ?? []} files={j.imageFiles} /> : null}
                </td>
                <td className="wb-num">{typeof j.artifacts === "number" ? tn(j.artifacts, "1 artifact", "{n} artifacts", { n: formatCount(j.artifacts) }) : null}</td>
              </tr>
            ))}
            {idx ? (
              <tr>
                <td colSpan={2}>{t("Case index")}</td>
                <td colSpan={2}>
                  {idx.state === "waiting" ? (
                    <span className="wb-badge">{t("after the last exhibit")}</span>
                  ) : idx.state === "running" ? (
                    <>
                      <span className="wb-badge">{statusLabel("running")}</span>
                      {idx.step ? <span className="reports-hint"> {ts(idx.step)}</span> : null}
                    </>
                  ) : idx.state === "done" ? (
                    <span className="wb-badge wb-badge--ok">{idx.report ? `${t("{n} records", { n: formatCount(idx.report.artifacts) })} · ${idx.report.seconds.toFixed(1)} s` : t("done")}</span>
                  ) : idx.state === "caseNode" ? (
                    <span className="reports-hint">{t("The case node of the case takes in the exhibits and builds the case index.")}</span>
                  ) : (
                    <span className="wb-error">{ts(idx.error ?? t("failed"))}</span>
                  )}
                </td>
              </tr>
            ) : null}
          </tbody>
        </table>
        {idx?.report?.warnings?.length ? (
          <ul className="reports-hint">
            {idx.report.warnings.map((w) => (
              <li key={w}>{ts(w)}</li>
            ))}
          </ul>
        ) : null}
        {done && failed ? <p className="reports-hint">{t("Exhibits that failed are not in the case; process them again with “Add to case”.")}</p> : null}
        {viewerStarted ? <p className="reports-hint" role="status">{t("FLOW Explore has been started.")}</p> : null}
        {openErr ? <p className="wb-error" role="alert">{openErr}</p> : null}
        {err ? <p className="wb-error">{err}</p> : null}
      </div>
      <footer className="reports-builder__footer">
        <Side
          title={t("Job")}
          rows={[
            { label: t("Case"), value: b?.fall ?? "–", mono: true },
            { label: t("Exhibits"), value: b ? t("{done} of {total} finished", { done: String(finished), total: String(jobs.length) }) : "–" }
          ]}
        />
        <div className="reports-builder__summary" role="status" />
        {!done && !gone ? (
          <button
            type="button"
            className="ui-button ui-button--md wb-button-secondary"
            disabled={cancelling}
            title={t("Stops the running exhibit and drops the waiting ones; the exhibits already processed stay in the case.")}
            onClick={() => {
              setCancelling(true);
              void launcher
                .cancelBatch(id)
                .catch((e: Error) => setErr(e.message))
                .finally(() => setCancelling(false));
            }}
          >
            {t("Cancel")}
          </button>
        ) : (
          <>
            <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={onBack}>
              {t("Back")}
            </button>
            {b && jobs.some((j) => j.status === "done") && idx?.state !== "failed" ? (
              <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy} onClick={() => onOpen(b.fall)}>
                {t("Open in FLOW Explore")}
              </button>
            ) : null}
          </>
        )}
      </footer>
    </>
  );
}
