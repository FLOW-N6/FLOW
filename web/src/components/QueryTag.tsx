import { useEffect, useMemo, useRef, useState } from "react";
import { api, CommentLossError, type Query, type QueryTagJob, type Tag, type TagRun } from "../adapter";
import { formatCount } from "../format";
import { useApp } from "../state";
import { t, tn } from "../i18n";
import { ts } from "../i18n/server";
import { pollWait } from "../poll";
import { Spinner } from "./Busy";
import { findDefaultCommentTag, popoverPosition, tagLabel, useDismiss, usePopoverFocus } from "./Annotations";

// Tagging all hits of the record list on the server (`/api/annotate/query`): for lists larger than
// a selection can hold. The dialog counts the hits first and asks with the exact number; the
// writing then runs on the server, and its progress shows next to the messages (QueryTagProgress),
// also after leaving the list or reloading the page.

/** Whether the server can tag all hits of a query (not in the HTML export, not view-only). */
export function canTagQuery(readOnly: boolean): boolean {
  return !readOnly && typeof api.annotateQuery === "function";
}

// The running job, shared between the dialog that starts it and the progress display.
let watched: QueryTagJob | null = null;
const listeners = new Set<(j: QueryTagJob | null) => void>();
function watch(j: QueryTagJob | null) {
  watched = j;
  listeners.forEach((l) => l(j));
}

/** Dialog: choose the tag (and an optional comment), count, confirm the exact number, start. */
export function QueryTagDialog({ query, on, shown, anchor, onClose }: { query: Query; on: boolean; shown: string; anchor: DOMRect; onClose: () => void }) {
  const { tags, toast } = useApp();
  const ref = useRef<HTMLDivElement>(null);
  const defaultTag = useMemo(() => findDefaultCommentTag<Tag>(tags), [tags]);
  const choices = on ? tags : tags.filter((x) => x.count > 0);
  const [tagId, setTagId] = useState<number>(choices[0]?.id ?? 0);
  const [text, setText] = useState("");
  const [job, setJob] = useState<QueryTagJob | null>(null);
  const [busy, setBusy] = useState(false);
  const jobRef = useRef<QueryTagJob | null>(null);
  jobRef.current = job;
  // Closing before the start drops the counted job on the server.
  const close = () => {
    const j = jobRef.current;
    if (j && (j.state === "counting" || j.state === "ready")) void api.annotateCancel?.(j.id).catch(() => {});
    onClose();
  };
  useDismiss(ref, close);
  usePopoverFocus(ref);

  // While counting: ask for the result.
  useEffect(() => {
    if (!job || job.state !== "counting") return;
    const ctl = new AbortController();
    void (async () => {
      await pollWait(400, ctl.signal);
      if (ctl.signal.aborted) return;
      try {
        const j = await api.annotateJob!(job.id);
        if (!ctl.signal.aborted) setJob(j);
      } catch (e) {
        if (!ctl.signal.aborted) {
          toast((e as Error).message);
          setJob(null);
        }
      }
    })();
    return () => ctl.abort();
  }, [job]);

  const count = async () => {
    setBusy(true);
    try {
      const comment = on ? text.trim() : "";
      setJob(await api.annotateQuery!(query, { tagId: tagId || undefined, on, text: comment || undefined }));
    } catch (e) {
      toast((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const start = async () => {
    if (!job) return;
    setBusy(true);
    try {
      const loss = job.commentLoss?.comments ?? 0;
      let started: QueryTagJob;
      try {
        started = await api.annotateStart!(job.id, loss > 0);
      } catch (e) {
        if (!(e instanceof CommentLossError)) throw e;
        // Comments were added since counting: ask again with the new number.
        setJob({ ...job, commentLoss: { targets: e.targets, comments: e.comments } });
        setBusy(false);
        return;
      }
      watch(started);
      onClose();
    } catch (e) {
      toast((e as Error).message);
      setBusy(false);
    }
  };

  const ready = job?.state === "ready" && job.total !== null ? job : null;
  const name = ready ? tagLabel(ready.tag) : "";
  const total = ready?.total ?? 0;
  const title = on ? t("Tag all {n} hits …", { n: shown }) : t("Remove tag from all {n} hits …", { n: shown });
  return (
    <div ref={ref} tabIndex={-1} className="annotation-comment-popover" role="dialog" aria-label={title} data-testid="query-tag" style={popoverPosition(anchor, 360, 440)}>
      <div className="annotation-comment-popover__header">
        <strong>{title}</strong>
        <button type="button" className="annotation-comment-popover__close" aria-label={t("Close")} onClick={close}>
          ×
        </button>
      </div>
      {ready ? (
        <>
          <p role="alert">
            <strong>
              {on
                ? tn(total, "Tag {n} record with “{tag}”?", "Tag {n} records with “{tag}”?", { n: formatCount(total), tag: name })
                : tn(total, "Remove “{tag}” from {n} record?", "Remove “{tag}” from {n} records?", { n: formatCount(total), tag: name })}
            </strong>
          </p>
          {ready.duplicates ? <p className="annotation-comment-popover__empty">{tn(ready.duplicates, "Includes {n} duplicate merged behind the rows.", "Includes {n} duplicates merged behind the rows.", { n: formatCount(ready.duplicates) })}</p> : null}
          {ready.comment ? <p className="annotation-comment-popover__empty">{t("Each record gets the comment.")}</p> : null}
          {ready.commentLoss?.comments ? (
            <p className="wb-error">{tn(ready.commentLoss.comments, "{n} comment on these assignments will be deleted.", "{n} comments on these assignments will be deleted.", { n: formatCount(ready.commentLoss.comments) })}</p>
          ) : null}
          <div className="annotation-comment-popover__new">
            <button type="button" className="primary" data-autofocus disabled={busy || total === 0} onClick={() => void start()}>
              {on ? t("Tag {n} records", { n: formatCount(total) }) : t("Remove from {n} records", { n: formatCount(total) })}
            </button>
            <button type="button" disabled={busy} onClick={close}>
              {t("Cancel")}
            </button>
          </div>
        </>
      ) : job && job.state === "counting" ? (
        <p className="annotation-comment-popover__empty">
          <Spinner size="sm" /> {t("Counting hits …")}
        </p>
      ) : (
        <div className="annotation-comment-popover__new">
          {job && job.state === "failed" ? <p className="wb-error">{ts(job.error ?? "")}</p> : null}
          <label className="annotation-comment-popover__tag">
            <span>{t("Tag")}</span>
            <select data-testid="query-tag-select" value={tagId} disabled={busy} onChange={(e) => setTagId(Number(e.currentTarget.value))}>
              {on && !defaultTag ? <option value={0}>{t("Comment")}</option> : null}
              {choices.map((x) => (
                <option key={x.id} value={x.id}>
                  {tagLabel(x.name)}
                </option>
              ))}
            </select>
          </label>
          {on ? <textarea placeholder={t("Comment on each record (optional) …")} rows={3} value={text} disabled={busy} onChange={(e) => setText(e.currentTarget.value)} /> : null}
          <button type="button" disabled={busy || (!tagId && !(on && text.trim()))} onClick={() => void count()}>
            {t("Count hits")}
          </button>
        </div>
      )}
    </div>
  );
}

/** Starts undoing a run (`/api/annotate/runs/{run}/undo`); its progress shows like a tagging. */
export async function undoRun(run: number): Promise<void> {
  watch(await api.annotateUndo!(run));
}

/** Whether runs can be undone here (server with write access). */
export function canUndoRuns(readOnly: boolean): boolean {
  return !readOnly && typeof api.annotateUndo === "function";
}

/** One line about what a run did: "Tagged 994,697 records with “X”". */
export function runSummary(r: TagRun): string {
  const tag = tagLabel(r.tag);
  if (r.kind === "undo") return tn(r.changed, "Undo: {n} record restored", "Undo: {n} records restored", { n: formatCount(r.changed) });
  return r.on ? tn(r.done, "Tagged {n} record with “{tag}”", "Tagged {n} records with “{tag}”", { n: formatCount(r.done), tag }) : tn(r.done, "Removed “{tag}” from {n} record", "Removed “{tag}” from {n} records", { n: formatCount(r.done), tag });
}

/** State of a run and of its undo, for the log and the list of runs. */
export function runState(r: TagRun): string {
  const parts: string[] = [];
  if (r.state === "running") parts.push(t("running"));
  else if (r.state === "cancelled") parts.push(t("cancelled"));
  else if (r.state === "failed") parts.push(t("failed"));
  else if (r.state === "interrupted") parts.push(t("interrupted"));
  if (r.kind === "tag" && r.done !== r.changed) parts.push(tn(r.changed, "{n} changed", "{n} changed", { n: formatCount(r.changed) }));
  if (r.skipped) parts.push(tn(r.skipped, "{n} skipped (changed after the run)", "{n} skipped (changed after the run)", { n: formatCount(r.skipped) }));
  const u = r.undo;
  if (u?.state === "running") parts.push(t("being undone"));
  else if (u?.state === "undone") parts.push(t("undone by {author}", { author: u.by }));
  else if (u?.state === "partial") parts.push(t("partly undone by {author}", { author: u.by }));
  if (u && u.skipped && u.state !== "running") parts.push(tn(u.skipped, "{n} skipped (changed after the run)", "{n} skipped (changed after the run)", { n: formatCount(u.skipped) }));
  return parts.join(" · ");
}

/** "Undo" of a run, with a confirmation that names the number of changes. */
export function UndoRunButton({ run }: { run: TagRun }) {
  const { toast, readOnly } = useApp();
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  if (!run.undoable || !canUndoRuns(readOnly)) return null;
  const go = async () => {
    setBusy(true);
    try {
      await undoRun(run.id);
    } catch (e) {
      toast(ts((e as Error).message));
    } finally {
      setBusy(false);
      setConfirm(false);
    }
  };
  if (!confirm)
    return (
      <button type="button" className="reports-link-button" onClick={() => setConfirm(true)}>
        {run.undo?.state === "partial" ? t("Continue undo") : t("Undo")}
      </button>
    );
  return (
    <span className="lr-log__confirm">
      <button type="button" className="reports-link-button" disabled={busy} data-autofocus onClick={() => void go()}>
        {tn(run.items, "Undo {n} change?", "Undo {n} changes?", { n: formatCount(run.items) })}
      </button>
      <button type="button" className="reports-link-button" disabled={busy} onClick={() => setConfirm(false)}>
        {t("Cancel")}
      </button>
    </span>
  );
}

/** Message of a finished job. */
function finished(j: QueryTagJob): string {
  const name = tagLabel(j.tag);
  if (j.kind === "undo") {
    if (j.state === "failed") return t("Undo failed: {error}", { error: ts(j.error ?? "") });
    if (j.state === "cancelled") return t("Undo cancelled after {done} of {total} records; it can be continued.", { done: formatCount(j.done), total: formatCount(j.total ?? 0) });
    const msg = tn(j.changed, "Undone: {n} record restored", "Undone: {n} records restored", { n: formatCount(j.changed) });
    return j.skipped ? `${msg} · ${tn(j.skipped, "{n} skipped (changed after the run)", "{n} skipped (changed after the run)", { n: formatCount(j.skipped) })}` : msg;
  }
  if (j.state === "failed") return t("Tagging all hits failed: {error}", { error: ts(j.error ?? "") });
  if (j.state === "cancelled") return t("Cancelled after {done} of {total} records.", { done: formatCount(j.done), total: formatCount(j.total ?? 0) });
  const n = formatCount(j.done);
  const msg = j.on ? tn(j.done, "Tag “{tag}” set on {n} record", "Tag “{tag}” set on {n} records", { tag: name, n }) : tn(j.done, "Tag “{tag}” removed from {n} record", "Tag “{tag}” removed from {n} records", { tag: name, n });
  return j.comments > 0 && !j.on ? `${msg} · ${tn(j.comments, "{n} comment deleted", "{n} comments deleted", { n: formatCount(j.comments) })}` : msg;
}

/** Progress of a running job with "Cancel"; afterwards the views reload like after a tag change. */
export function QueryTagProgress() {
  const { bumpAnnotations, toast, readOnly } = useApp();
  const [job, setJob] = useState<QueryTagJob | null>(watched);
  useEffect(() => {
    listeners.add(setJob);
    return () => void listeners.delete(setJob);
  }, []);
  // After a reload: a job of this person still writing on the server.
  useEffect(() => {
    if (!canTagQuery(readOnly) || watched) return;
    void api
      .annotateCurrent!()
      .then((r) => r.job?.state === "running" && watch(r.job))
      .catch(() => {});
  }, []);
  const running = job?.state === "running";
  useEffect(() => {
    if (!job || !running) return;
    const ctl = new AbortController();
    void (async () => {
      let failures = 0;
      while (!ctl.signal.aborted) {
        await pollWait(800, ctl.signal);
        if (ctl.signal.aborted) return;
        try {
          const j = await api.annotateJob!(job.id);
          failures = 0;
          if (ctl.signal.aborted) return;
          if (j.state === "running") setJob(j);
          else {
            watch(null);
            bumpAnnotations();
            // A tagging that changed something can be undone right from its message.
            const run = j.run;
            const undoable = j.kind !== "undo" && run && (j.state === "done" || j.state === "cancelled") && j.changed + j.comments > 0 && canUndoRuns(readOnly);
            toast(
              finished(j),
              undoable
                ? {
                    label: t("Undo"),
                    run: () =>
                      void undoRun(run).catch((e: Error) => toast(ts(e.message)))
                  }
                : undefined
            );
            return;
          }
        } catch {
          // The server restarted or dropped the job: stop asking after a few tries.
          if (++failures >= 5) {
            watch(null);
            bumpAnnotations();
            return;
          }
        }
      }
    })();
    return () => ctl.abort();
  }, [job?.id, running]);
  if (!job || !running) return null;
  const total = job.total ?? 0;
  return (
    <div className="ui-toast ui-toast--info query-tag-progress" role="status" data-testid="query-tag-progress">
      <Spinner size="sm" />
      <span className="ui-toast__text">
        {job.kind === "undo" ? t("Undoing “{tag}”: {done} of {total}", { tag: tagLabel(job.tag), done: formatCount(job.done), total: formatCount(total) }) : job.on ? t("Tagging all hits with “{tag}”: {done} of {total}", { tag: tagLabel(job.tag), done: formatCount(job.done), total: formatCount(total) }) : t("Removing “{tag}” from all hits: {done} of {total}", { tag: tagLabel(job.tag), done: formatCount(job.done), total: formatCount(total) })}
        <progress max={total || 1} value={job.done} />
      </span>
      <button type="button" className="ui-toast__action" onClick={() => void api.annotateCancel?.(job.id).catch((e: Error) => toast(e.message))}>
        {t("Cancel")}
      </button>
    </div>
  );
}
