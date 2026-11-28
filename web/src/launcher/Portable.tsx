import { useEffect, useRef, useState } from "react";
import { formatBytes, formatCount } from "../format";
import { t } from "../i18n";
import { FilePicker } from "./FilePicker";
import { PathField } from "./PathField";
import { UnlockPanel } from "./Unlock";
import { launcher, type CaseEntry, type EncryptedVolume, type PortableInfo, type PortableJob } from "./api";
import { usePoll } from "./usePoll";
import { useDialog } from "./useDialog";
import { ts, tsLines } from "../i18n/server";

type NotesMode = "full" | "noEntries" | "none";

// "Create portable case" (ADR 0032): case file or case with all exhibits (ADR 0033), all
// media, notes and FLOW Explore in a new folder for handing over. The case itself is only
// read.

/** `…/Case/case.db` → `…/Case-portable`; case folder `…/Case` (or `…/Case/fall.json`) → `…/Case-portable`. */
export function suggestOut(casePath: string, fall = false): string {
  const p = casePath.replace(/[\\/]+$/, "");
  const dir = fall && !/fall\.json$/i.test(p) ? p : (/^(.*?)[\\/]+[^\\/]+$/.exec(p)?.[1] ?? "");
  return dir ? `${dir.replace(/[\\/]+$/, "")}-portable` : "";
}

/** Image and checked keys of an exhibit (`""` = single case file). */
interface ImageChoice {
  image: string;
  unlock: string[];
}

/** Image field with detection of encrypted volumes and unlocking (ADR 0023). */
function ImageField({ label, value, hint, onChange, onUnlock, onBrowse, onError }: { label: string; value: string; hint: string; onChange: (v: string) => void; onUnlock: (specs: string[]) => void; onBrowse: () => void; onError: (e: string) => void }) {
  const [volumes, setVolumes] = useState<EncryptedVolume[]>([]);
  const [checking, setChecking] = useState(false);
  const scanSeq = useRef(0);

  // After the image path changes, check whether it has encrypted volumes. Errors (e.g.
  // a half-typed path) are reported only on start.
  useEffect(() => {
    const seq = ++scanSeq.current;
    setVolumes([]);
    const p = value.trim();
    if (!p) return;
    const timer = window.setTimeout(() => {
      launcher
        .portableScan(p)
        .then((r) => seq === scanSeq.current && setVolumes(r.volumes))
        .catch(() => undefined);
    }, 400);
    return () => window.clearTimeout(timer);
  }, [value]);

  const tryUnlock = (specs: string[]) => {
    const seq = scanSeq.current;
    setChecking(true);
    launcher
      .portableScan(value.trim(), specs)
      .then((r) => {
        if (seq !== scanSeq.current) return;
        setVolumes(r.volumes);
        onUnlock(specs);
      })
      .catch((e: Error) => seq === scanSeq.current && onError(e.message))
      .finally(() => setChecking(false));
  };
  const locked = volumes.filter((v) => !v.unlocked && v.supported).length;
  return (
    <div className="wb-field">
      <span className="wb-field__label">{label}</span>
      <PathField label={label} value={value} placeholder={t("without image: only media from the case folder")} onChange={onChange} onBrowse={onBrowse} />
      <span className="reports-hint">{hint}</span>
      {volumes.length ? (
        <>
          {locked ? <span className="reports-hint wb-hint--warn">{t("The image is encrypted. With a password, recovery key or key it is decrypted while reading.")}</span> : null}
          <UnlockPanel volumes={volumes} checking={checking} onUnlock={tryUnlock} />
        </>
      ) : null}
    </div>
  );
}

function mediaHint(total: number, inStore: number, bytes: number): string {
  const notInStore = total - inStore;
  return notInStore > 0
    ? t("{n} of {total} media files are not in the case folder and come from the image.", { n: formatCount(notInStore), total: formatCount(total) })
    : t("All {total} media files are already in the case folder ({size}); the image is not needed.", { total: formatCount(total), size: formatBytes(bytes) });
}

export function PortableDialog({ c, roots, onClose }: { c: CaseEntry; roots: Array<{ label: string; path: string; mounted?: boolean }>; onClose: () => void }) {
  const [info, setInfo] = useState<PortableInfo | null>(null);
  const [outDir, setOutDir] = useState(() => suggestOut(c.path, !!c.fall));
  // Image per exhibit; for a single case file under "".
  const [images, setImages] = useState<Record<string, ImageChoice>>(() => ({ "": { image: c.image ?? c.facts?.image ?? "", unlock: [] } }));
  const [limit, setLimit] = useState(0);
  const [notes, setNotes] = useState<NotesMode>("full");
  const [viewer, setViewer] = useState(true);
  const [webview2, setWebview2] = useState(false);
  const [mediaZip, setMediaZip] = useState(true);
  const [withMap, setWithMap] = useState(true);
  // "dir" or the image of an exhibit (`image:<identifier>`).
  const [picker, setPicker] = useState<string | null>(null);
  const [job, setJob] = useState<PortableJob | null>(null);
  const [log, setLog] = useState<string[]>([]);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const logRef = useRef<HTMLPreElement>(null);

  useEffect(() => {
    launcher
      .portableInfo(c.path)
      .then((i) => {
        setInfo(i);
        if (!i.viewer) setViewer(false);
        // Suggest images from run.json or fall.json only if they still exist.
        setImages((cur) => {
          if (i.exhibits) return Object.fromEntries(i.exhibits.map((e) => [e.id, { image: e.image && e.imageExists ? e.image : "", unlock: [] }]));
          const one = cur[""];
          return one?.image || !i.image || !i.imageExists ? cur : { "": { image: i.image, unlock: [] } };
        });
      })
      .catch((e: Error) => setErr(e.message));
  }, [c.path]);

  const setImage = (key: string, image: string) => setImages((cur) => ({ ...cur, [key]: { image, unlock: [] } }));
  const setUnlock = (key: string, unlock: string[]) => setImages((cur) => ({ ...cur, [key]: { image: cur[key]?.image ?? "", unlock } }));

  // Poll the job every second until it ends.
  const id = job?.id;
  const running = job?.status === "running";
  usePoll(() => {
    if (id === undefined || !running) return null;
    let next = 0;
    return {
      fetch: () => launcher.portableJob(id, next),
      onData: (j) => {
        setErr(null);
        next = j.next;
        if (j.log.length) setLog((l) => [...l, ...j.log].slice(-2000));
        setJob(j);
        return j.status === "running" ? undefined : false;
      },
      onError: (e, gone) => {
        const error = (e as Error).message;
        // No response (connection) or a passing server error: keep polling. If the server no longer
        // knows the job, it ends here as failed – otherwise the dialog would stay at "running" and
        // could not be closed.
        if (gone) setJob((cur) => (cur && cur.id === id ? { ...cur, status: "failed", error, finishedMs: Date.now() } : cur));
        else setErr(error);
      },
      interval: 1000,
      retry: 2000
    };
  }, [id, running]);

  useEffect(() => {
    if (logRef.current) logRef.current.scrollTop = logRef.current.scrollHeight;
  }, [log]);

  const start = async () => {
    setBusy(true);
    setErr(null);
    try {
      const one = images[""] ?? { image: "", unlock: [] };
      const r = await launcher.portableStart({
        case: c.path,
        outDir: outDir.trim(),
        image: info?.exhibits ? null : one.image.trim() || null,
        unlock: info?.exhibits ? [] : one.unlock,
        images: info?.exhibits ? Object.entries(images).filter(([k, v]) => k && v.image.trim()).map(([exhibit, v]) => ({ exhibit, image: v.image.trim(), unlock: v.unlock })) : undefined,
        maxMediaMb: limit,
        notes: hasNotes && notes !== "none",
        listEntries: notes === "full",
        viewer,
        webview2: viewer && webview2,
        mediaZip,
        map: withMap
      });
      setLog([]);
      setJob({ id: r.id, status: "running", case: outDir.trim(), image: one.image.trim(), startedMs: Date.now(), finishedMs: null, log: [], next: 0, summary: null, error: null });
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const hasNotes = !!info?.notes;
  const s = job?.summary ?? null;
  const close = () => {
    if (!running) onClose();
  };
  const dialog = useRef<HTMLDivElement>(null);
  useDialog(dialog, close);

  return (
    <div className="wb-picker" role="presentation" onMouseDown={(e) => e.target === e.currentTarget && close()}>
      <div ref={dialog} className="wb-picker__dialog hx3-portable" role="dialog" aria-modal="true" aria-label={t("Create portable case")}>
        <header className="wb-picker__head">
          <h3>{t("Create portable case")}</h3>
          <button type="button" className="wb-source__close" aria-label={t("Close")} disabled={running} onClick={close}>
            ×
          </button>
        </header>
        <div className="hx3-portable__body">
          {job ? (
            <>
              <p role="status">
                <strong>{job.status === "running" ? t("Creating the portable case …") : job.status === "done" ? t("The portable case is ready.") : job.status === "cancelled" ? t("Cancelled; the destination folder has been emptied again.") : t("Failed: {error}", { error: ts(job.error ?? "") })}</strong>
              </p>
              {s ? (
                <ul className="hx3-portable__facts">
                  {s.fall ? <li>{t("Case {name} with {n} exhibits", { name: s.fall.name, n: s.fall.exhibits.length })}</li> : null}
                  {s.fall?.exhibits.map((e) => (
                    <li key={e.id}>{t("{id} {name}: {n} of {total} media files", { id: e.id, name: e.name, n: formatCount(e.media.included), total: formatCount(e.media.total) })}</li>
                  ))}
                  <li>{t("{n} of {total} media files in the package ({size})", { n: formatCount(s.media.included), total: formatCount(s.media.total), size: formatBytes(s.media.bytes) })}</li>
                  {s.media.fromStore ? <li>{t("{n} of them from the media store", { n: formatCount(s.media.fromStore) })}</li> : null}
                  {s.media.fromImage ? <li>{t("{n} of them fetched from the image", { n: formatCount(s.media.fromImage) })}</li> : null}
                  {s.media.tooLarge ? <li>{t("{n} above the size limit: thumbnail, hash and path only", { n: formatCount(s.media.tooLarge) })}</li> : null}
                  {s.media.missing ? <li>{t("{n} not available: thumbnail, hash and path only", { n: formatCount(s.media.missing) })}</li> : null}
                  {s.media.blocked ? <li>{t("{n} blocked: not included", { n: formatCount(s.media.blocked) })}</li> : null}
                  {s.mediaZip ? <li>{t("Media as a single ZIP file (case.media.zip, uncompressed)")}</li> : null}
                  <li>{s.viewer ? t("FLOW Explore is included and opens the case on start.") : t("Without FLOW Explore: the case folder only.")}</li>
                  <li>{s.notesIncluded ? (s.listEntriesIncluded ? t("Tags, notes, reports and lists are included.") : t("Tags, notes, reports and lists are included; the lists without their entries.")) : t("Tags, notes, reports and lists are not included.")}</li>
                  {s.map ? <li>{t("Map around the locations: zoom up to {zoom}, {size}", { zoom: s.map.maxZoom, size: formatBytes(s.map.bytes) })}</li> : null}
                  <li>{t("{n} files, {size}; checksums in SHA256SUMS.txt", { n: formatCount(s.files), size: formatBytes(s.bytes) })}</li>
                  {s.warnings.map((w) => (
                    <li key={w} className="hx3-portable__warn">
                      {ts(w)}
                    </li>
                  ))}
                </ul>
              ) : null}
              <pre ref={logRef} className="wb-runlog" aria-live="polite">
                {tsLines(log).join("\n")}
              </pre>
            </>
          ) : (
            <>
              <p className="reports-hint">
                {info?.exhibits
                  ? t("Copies the case {name} with all {n} exhibits, their media and FLOW Explore into a new folder. The recipient needs neither the images nor an installation. The case itself stays unchanged.", { name: c.name, n: info.exhibits.length })
                  : t("Copies the case {name} with all media and FLOW Explore into a new folder. The recipient needs neither the image nor an installation. The case itself stays unchanged.", { name: c.name })}
              </p>
              <div className="wb-field">
                <span className="wb-field__label">{t("Destination folder (new or empty)")}</span>
                <PathField label={t("Destination folder (new or empty)")} value={outDir} onChange={setOutDir} onBrowse={() => setPicker("dir")} />
              </div>
              {info?.exhibits ? (
                info.exhibits.map((e) => (
                  <ImageField
                    key={e.id}
                    label={t("Image of {id} ({name})", { id: e.id, name: e.name })}
                    value={images[e.id]?.image ?? ""}
                    hint={mediaHint(e.mediaTotal, e.mediaInStore, e.mediaBytes)}
                    onChange={(v) => setImage(e.id, v)}
                    onUnlock={(specs) => setUnlock(e.id, specs)}
                    onBrowse={() => setPicker(`image:${e.id}`)}
                    onError={setErr}
                  />
                ))
              ) : (
                <ImageField
                  label={t("Image of the case")}
                  value={images[""]?.image ?? ""}
                  hint={info ? mediaHint(info.mediaTotal, info.mediaInStore, info.mediaBytes) : ""}
                  onChange={(v) => setImage("", v)}
                  onUnlock={(specs) => setUnlock("", specs)}
                  onBrowse={() => setPicker("image:")}
                  onError={setErr}
                />
              )}
              <div className="wb-field">
                <span className="wb-field__label">{t("Media")}</span>
                <select className="wb-input" aria-label={t("Media")} value={String(limit)} onChange={(e) => setLimit(Number(e.currentTarget.value))}>
                  <option value="0">{info ? t("all media ({size})", { size: formatBytes(info.mediaBytes) }) : t("all media")}</option>
                  <option value="1024">{t("up to {size} per file", { size: "1 GB" })}</option>
                  <option value="200">{t("up to {size} per file", { size: "200 MB" })}</option>
                  <option value="50">{t("up to {size} per file", { size: "50 MB" })}</option>
                </select>
                <span className="reports-hint">{t("Blocked media (hash set, list with the effect “Block”) are never copied.")}</span>
              </div>
              <label className="reports-check" title={t("One file instead of one per media item: much faster to copy and move. The viewer reads directly from the ZIP.")}>
                <input type="checkbox" checked={mediaZip} onChange={(e) => setMediaZip(e.currentTarget.checked)} />
                {t("Media as a single ZIP file (uncompressed)")}
              </label>
              {mediaZip ? <span className="reports-hint">{t("Drives formatted with FAT32 allow at most 4 GB per file; hand over the media as a folder there.")}</span> : null}
              <label className="reports-check" title={t("From the detail map set up in the viewer (.pmtiles): the tiles around the locations of the case, at most 500 MB. Without a detail map nothing is added.")}>
                <input type="checkbox" checked={withMap} onChange={(e) => setWithMap(e.currentTarget.checked)} />
                {t("Map around the locations")}
              </label>
              <div className="wb-field">
                <span className="wb-field__label">{t("Tags, notes, reports and lists")}</span>
                <select className="wb-input" aria-label={t("Tags, notes, reports and lists")} value={hasNotes ? notes : "none"} disabled={!hasNotes} onChange={(e) => setNotes(e.currentTarget.value as NotesMode)}>
                  <option value="full">{t("include, lists with their entries")}</option>
                  <option value="noEntries">{t("include, lists without their entries")}</option>
                  <option value="none">{t("do not include")}</option>
                </select>
                <span className="reports-hint">
                  {!hasNotes
                    ? t("There are no notes for this case yet.")
                    : notes === "noEntries"
                      ? t("Lists and their hits stay visible; the entries of the hash and keyword lists are not included. The recipient then cannot run a new match.")
                      : notes === "full"
                        ? t("Imported hash and keyword lists are included in full.")
                        : t("Blocked media stay blocked even without notes.")}
                </span>
              </div>
              <label className="reports-check" title={info?.viewer ?? t("FLOW Explore is not located next to this program.")}>
                <input type="checkbox" checked={viewer} disabled={!info?.viewer} onChange={(e) => setViewer(e.currentTarget.checked)} />
                {t("Include FLOW Explore (opens the case on start)")}
              </label>
              {info && !info.viewer ? <span className="reports-hint">{t("FLOW Explore is not located next to this program.")}</span> : null}
              {info?.webview2 ? (
                <label className="reports-check" title={t("For computers without an installed WebView2 runtime; makes the package considerably larger.")}>
                  <input type="checkbox" checked={viewer && webview2} disabled={!viewer} onChange={(e) => setWebview2(e.currentTarget.checked)} />
                  {t("Include WebView2 runtime")}
                </label>
              ) : null}
            </>
          )}
          {err ? (
            <p className="hx3-portable__warn" role="alert">
              {err}
            </p>
          ) : null}
        </div>
        <footer className="wb-picker__foot">
          <span className="reports-hint" />
          {job ? (
            running ? (
              <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={() => void launcher.cancel(job.id).catch((e: Error) => setErr(e.message))}>
                {t("Cancel")}
              </button>
            ) : (
              <>
                {job.status === "done" ? (
                  <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={() => void launcher.reveal(s?.out ?? job.case).catch((e: Error) => setErr(e.message))}>
                    {t("Show folder")}
                  </button>
                ) : (
                  <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={() => setJob(null)}>
                    {t("Back")}
                  </button>
                )}
                <button type="button" className="ui-button ui-button--primary ui-button--md" onClick={onClose}>
                  {t("Close")}
                </button>
              </>
            )
          ) : (
            <>
              <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={onClose}>
                {t("Cancel")}
              </button>
              <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy || !info || !outDir.trim()} onClick={() => void start()}>
                {t("Create")}
              </button>
            </>
          )}
        </footer>
      </div>
      {picker ? (
        <FilePicker
          mode={picker === "dir" ? "dir" : "image"}
          heading={picker === "dir" ? t("Choose destination folder") : undefined}
          roots={roots}
          start={picker === "dir" ? outDir : (images[picker.slice("image:".length)]?.image ?? "")}
          onCancel={() => setPicker(null)}
          onPick={(p) => {
            if (picker === "dir") setOutDir(p);
            else setImage(picker.slice("image:".length), p);
            setPicker(null);
          }}
        />
      ) : null}
    </div>
  );
}
