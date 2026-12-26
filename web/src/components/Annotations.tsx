import { createPortal, useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode, type RefObject } from "react";
import { api, TagInUseError, type Note, type Tag } from "../adapter";
import { formatCount, formatTime } from "../format";
import { useApp, useUi } from "../state";
import { t, tn } from "../i18n";
import { CommentIcon } from "../icons";
import { serverViewOnly } from "../launcher/Server";

/** Names of the default tag for comments (ADR 0046): new sidecars name it "Comment", older ones
 *  "Kommentar". Case and surrounding whitespace do not matter, as on the server. */
const COMMENT_NAMES = ["comment", "kommentar"];
const BOOKMARK_NAMES = ["bookmarks", "bookmark", "lesezeichen"];
/** Tags with a fixed meaning (comment and bookmark tag): the server finds them by name, so they
 *  keep it (annotate-09); their colour can change. */
export function isReservedTag(name: string): boolean {
  const n = name.trim().toLowerCase();
  return COMMENT_NAMES.includes(n) || BOOKMARK_NAMES.includes(n);
}

/** Question before deleting a tag that is still assigned (annotate-09): names what goes with it. */
export function describeTagDeleteQuestion(tag: string, assignments: number, comments: number): string {
  const a = tn(assignments, "Delete the tag “{tag}”? It is assigned to {n} record; the assignment is removed.", "Delete the tag “{tag}”? It is assigned to {n} records; all assignments are removed.", { tag });
  return comments > 0 ? `${a} ${tn(comments, "{n} comment on it is deleted too (the text stays in the activity log).", "{n} comments on them are deleted too (the text stays in the activity log).")}` : a;
}

export function findDefaultCommentTag<T extends { name: string }>(tags: T[]): T | null {
  return tags.find((x) => COMMENT_NAMES.includes(x.name.trim().toLowerCase())) ?? null;
}

/** Display name of a tag: the built-in tags (comments, bookmarks from older sidecars) appear in the
 *  display language; tags the examiner named keep their name. */
export function tagLabel(name: string): string {
  const n = name.trim().toLowerCase();
  if (COMMENT_NAMES.includes(n)) return t("Comment");
  if (BOOKMARK_NAMES.includes(n)) return t("Bookmarks");
  return name;
}

/** Comments grouped by tag, groups in the order of their first comment. */
export function groupNotesByTag(notes: Note[]): Array<{ tagId: number; name: string; color: string; notes: Note[] }> {
  const groups = new Map<number, { tagId: number; name: string; color: string; notes: Note[] }>();
  for (const n of notes) {
    let g = groups.get(n.tagId);
    if (!g) groups.set(n.tagId, (g = { tagId: n.tagId, name: n.tagName, color: n.tagColor, notes: [] }));
    g.notes.push(n);
  }
  return [...groups.values()];
}

const COLORS = ["#ef4444", "#f97316", "#f59e0b", "#84cc16", "#10b981", "#06b6d4", "#3b82f6", "#8b5cf6", "#ec4899", "#6b7280"];

/** Closes a popover on an outside click or Escape. `ignore` (e.g. the trigger button) does not close
 *  on mousedown – otherwise the following click on the button would reopen the popover right away. */
/** Annotation target of a record: the stable `record_key` (ADR 0012), not the row ID. */
export const recordTarget = (r: { recordKey: string }) => `r:${r.recordKey}`;

export function useDismiss(ref: RefObject<HTMLElement | null>, onClose: () => void, active = true, ignore?: RefObject<HTMLElement | null>) {
  // Callers usually pass `onClose` as a new function on every render; through the ref the
  // listeners stay registered instead of being removed and (delayed) re-added on every render.
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    if (!active) return;
    const onClose = () => close.current();
    const down = (e: MouseEvent) => {
      const target = e.target as Node;
      if (ignore?.current && ignore.current.contains(target)) return;
      if (ref.current && !ref.current.contains(target)) onClose();
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    const t = window.setTimeout(() => window.addEventListener("mousedown", down), 0);
    window.addEventListener("keydown", key);
    return () => {
      window.clearTimeout(t);
      window.removeEventListener("mousedown", down);
      window.removeEventListener("keydown", key);
    };
  }, [ref, active, ignore]);
}

const FOCUSABLE = 'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

/** Focus the first control (or `[data-autofocus]`) on open; on close return focus
 *  to the trigger – unless the focus has meanwhile deliberately moved elsewhere. */
export function usePopoverFocus(ref: RefObject<HTMLElement | null>, trigger?: RefObject<HTMLElement | null>) {
  useEffect(() => {
    const el = ref.current;
    const back = trigger?.current ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    const first = el?.querySelector<HTMLElement>("[data-autofocus]") ?? el?.querySelector<HTMLElement>(FOCUSABLE);
    (first ?? el)?.focus({ preventScroll: true });
    return () => {
      const active = document.activeElement;
      if (back && back.isConnected && (!active || active === document.body || (el && el.contains(active)))) back.focus({ preventScroll: true });
    };
    // Only on open/close.
  }, []);
}

export function popoverPosition(anchor: DOMRect, width: number, maxHeight: number): CSSProperties {
  const left = Math.max(8, Math.min(anchor.left, window.innerWidth - width - 8));
  const below = anchor.bottom + 4;
  const top = below + Math.min(maxHeight, 200) > window.innerHeight ? Math.max(8, anchor.top - maxHeight - 4) : below;
  return { position: "fixed", left, top, width, maxHeight: Math.min(maxHeight, window.innerHeight - top - 8) };
}

function TagDropdown({ targets, anchor, current, duplicates = 0, onClose }: { targets: string[]; anchor: DOMRect; current: number[]; duplicates?: number; onClose: () => void }) {
  const { tags, bumpAnnotations, toast, readOnly, applyTag, setAnnotating } = useApp();
  /** Tag and comment are one (ADR 0046): from an assigned tag straight to its comments. Only for a
   *  single target – a comment belongs to one record. */
  const openComments = (tagId?: number) => setAnnotating({ kind: "comment", targets: [targets[0]], anchor, currentTags: [...assigned], tagId });
  /** Merged rows (ADR 0072): the tag applies to the whole duplicate group unless switched off. */
  const [withDups, setWithDups] = useState(true);
  const dups = duplicates > 0 && withDups;
  const ref = useRef<HTMLDivElement>(null);
  const [assigned, setAssigned] = useState(new Set(current));
  const [label, setLabel] = useState("");
  const [color, setColor] = useState(COLORS[0]);
  const [palette, setPalette] = useState(false);
  const [busy, setBusy] = useState(false);
  /** Comments per tag on the target (only for a single target); hint about what removal would take along. */
  const [noteCounts, setNoteCounts] = useState<Map<number, number>>(new Map());
  const noteTotal = [...noteCounts.values()].reduce((s, n) => s + n, 0);
  useDismiss(ref, onClose);
  usePopoverFocus(ref);

  useEffect(() => {
    if (targets.length !== 1) return;
    let alive = true;
    api
      .notes(targets[0])
      .then((r) => {
        if (!alive) return;
        const m = new Map<number, number>();
        for (const n of r.notes) m.set(n.tagId, (m.get(n.tagId) ?? 0) + 1);
        setNoteCounts(m);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [targets]);

  /** While `busy` the controls are disabled and lose focus (it would fall to <body>,
   * the keyboard would leave the dialog); afterwards the same element gets it back. */
  const refocus = (el: Element | null) => setTimeout(() => el instanceof HTMLElement && el.isConnected && ref.current?.contains(el) && el.focus({ preventScroll: true }), 0);

  const toggleTag = async (id: number) => {
    const on = !assigned.has(id);
    const active = document.activeElement;
    setBusy(true);
    try {
      if (await applyTag(targets, id, on, dups)) {
        const next = new Set(assigned);
        if (on) next.add(id);
        else {
          next.delete(id);
          // The comments on the assignment went along with it.
          setNoteCounts((m) => {
            const c = new Map(m);
            c.delete(id);
            return c;
          });
        }
        setAssigned(next);
      }
    } catch (e) {
      toast(t("Could not set tag: {error}", { error: (e as Error).message }));
    } finally {
      setBusy(false);
      refocus(active);
    }
  };

  const create = async () => {
    const name = label.trim();
    if (!name) return;
    const active = document.activeElement;
    setBusy(true);
    try {
      const tag = await api.createTag(name, color);
      try {
        await api.setTag(targets, tag.id, true, false, dups);
      } catch (e) {
        // The tag exists now, only the assignment failed: show it, so that it can be assigned
        // with a click instead of being created a second time ("Tag already exists").
        setLabel("");
        bumpAnnotations();
        toast(t("Could not set tag: {error}", { error: (e as Error).message }));
        return;
      }
      setAssigned(new Set([...assigned, tag.id]));
      setLabel("");
      setColor(COLORS[(COLORS.indexOf(color) + 1) % COLORS.length]);
      bumpAnnotations();
    } catch (e) {
      toast((e as Error).message);
    } finally {
      setBusy(false);
      refocus(active);
    }
  };

  return (
    <div ref={ref} tabIndex={-1} className="annotation-dropdown" role="dialog" aria-label={t("Tags")} style={popoverPosition(anchor, 280, 360)}>
      {duplicates > 0 && !readOnly ? (
        <label className="annotation-dropdown__duplicates" title={t("A tag on a merged row applies to all records with the same content unless switched off here.")}>
          <input type="checkbox" checked={withDups} disabled={busy} onChange={(e) => setWithDups(e.currentTarget.checked)} />
          {tn(duplicates, "Also for its {n} duplicate", "Also for its {n} duplicates")}
        </label>
      ) : null}
      <ul className="annotation-dropdown__list">
        {tags.length === 0 ? (
          <li className="annotation-dropdown__empty">{t("No tags created yet.")}</li>
        ) : (
          tags.map((tag) => {
            const n = noteCounts.get(tag.id) ?? 0;
            return (
              <li key={tag.id} className="annotation-dropdown__row">
                <button type="button" className={`annotation-dropdown__item ${assigned.has(tag.id) ? "is-assigned" : ""}`} disabled={busy || readOnly} onClick={() => void toggleTag(tag.id)}>
                  <span className="annotation-dropdown__dot" style={{ backgroundColor: tag.color }} />
                  <span className="annotation-dropdown__label">{tagLabel(tag.name)}</span>
                  {assigned.has(tag.id) ? <span className="annotation-dropdown__check">✓</span> : null}
                </button>
                {assigned.has(tag.id) && targets.length === 1 && (n > 0 || !readOnly) ? (
                  <button
                    type="button"
                    className={n > 0 ? "annotation-dropdown__comments has-comments" : "annotation-dropdown__comments"}
                    data-testid="tag-comments"
                    disabled={busy}
                    title={n > 0 ? tn(n, "{n} comment on “{tag}”", "{n} comments on “{tag}”", { tag: tagLabel(tag.name) }) : t("Write a comment on “{tag}”", { tag: tagLabel(tag.name) })}
                    aria-label={t("Comments on “{tag}”", { tag: tagLabel(tag.name) })}
                    onClick={() => openComments(tag.id)}
                  >
                    <CommentIcon />
                    {n > 0 ? <span>{n}</span> : null}
                  </button>
                ) : null}
              </li>
            );
          })
        )}
      </ul>
      {readOnly ? <div className="annotation-dropdown__empty">{serverViewOnly() ? t("This case is shared with you for viewing only.") : t("HTML export: tags are read-only.")}</div> : <div className="annotation-dropdown__create">
        <div className="annotation-dropdown__color-picker">
          <button type="button" className="annotation-dropdown__color-swatch" style={{ backgroundColor: color }} aria-label={t("Choose color")} title={t("Choose color")} onClick={() => setPalette(!palette)} />
          {palette ? (
            <div className="annotation-dropdown__color-palette" role="menu">
              {COLORS.map((c) => (
                <button
                  key={c}
                  type="button"
                  className={`annotation-dropdown__color-option ${c === color ? "is-active" : ""}`}
                  style={{ backgroundColor: c }}
                  aria-label={t("Color {color}", { color: c })}
                  onClick={() => {
                    setColor(c);
                    setPalette(false);
                  }}
                />
              ))}
            </div>
          ) : null}
        </div>
        <input
          type="text"
          placeholder={t("New tag …")}
          data-autofocus={tags.length === 0 ? "" : undefined}
          value={label}
          disabled={busy}
          onChange={(e) => setLabel(e.currentTarget.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              void create();
            }
          }}
        />
        <button type="button" disabled={busy || !label.trim()} onClick={() => void create()}>
          {t("Create")}
        </button>
      </div>}
      {!readOnly && api.updateTag && tags.length > 0 ? (
        <button type="button" className="annotation-dropdown__manage" data-testid="tag-manage" disabled={busy} onClick={() => setAnnotating({ kind: "manage", targets: [], anchor, currentTags: [] })}>
          {t("Manage tags …")}
        </button>
      ) : null}
      {targets.length === 1 && (noteTotal > 0 || !readOnly) ? (
        <button type="button" className="annotation-dropdown__manage" data-testid="tag-write-comment" disabled={busy} onClick={() => openComments()}>
          {noteTotal > 0 ? t("Comments ({n}) …", { n: noteTotal }) : t("Write a comment …")}
        </button>
      ) : null}
    </div>
  );
}

/** Comments of a target, grouped by tag. Each comment hangs on a tag assignment
 *  (ADR 0046): the default is „Kommentar“; any tag of the case can be chosen. */
/** Unsent comments by target: Escape or a click beside the popover closes it, the text is there
 *  again when it is opened for the same record(s). For this session only. */
const drafts = new Map<string, string>();
function useDraft(key: string): [string, (text: string) => void] {
  const [draft, setDraft] = useState(() => drafts.get(key) ?? "");
  return [
    draft,
    (text) => {
      if (text.trim()) drafts.set(key, text);
      else drafts.delete(key);
      setDraft(text);
    }
  ];
}

function CommentPopover({ target, anchor, initialTag, onClose }: { target: string; anchor: DOMRect; initialTag?: number; onClose: () => void }) {
  const { bumpAnnotations, toast, readOnly, tags } = useApp();
  const ref = useRef<HTMLDivElement>(null);
  const [comments, setComments] = useState<Note[] | null>(null);
  /** Not "No comments yet": they could not be loaded. */
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [draft, setDraft] = useDraft(target);
  /** Selected tag; 0 = „Kommentar“ (the server creates it if needed). */
  const [tagId, setTagId] = useState<number>(initialTag ?? 0);
  const defaultTag = useMemo(() => findDefaultCommentTag<Tag>(tags), [tags]);
  const groups = useMemo(() => groupNotesByTag(comments ?? []), [comments]);
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState<number | null>(null);
  useDismiss(ref, onClose);
  usePopoverFocus(ref);

  useEffect(() => {
    let alive = true;
    setError(null);
    api
      .notes(target)
      .then((r) => alive && setComments(r.notes))
      .catch((e: Error) => alive && setError(e.message));
    return () => {
      alive = false;
    };
  }, [target, attempt]);

  const add = async () => {
    if (!draft.trim()) return;
    setBusy(true);
    try {
      const c = await api.addNote(target, draft.trim(), tagId || undefined);
      // The existing ones are not known: load all, the new one alone would look like the only one.
      if (comments) setComments([...comments, c]);
      else setAttempt((n) => n + 1);
      setDraft("");
      bumpAnnotations();
    } catch (e) {
      toast((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const remove = async (id: number) => {
    setBusy(true);
    try {
      await api.deleteNote(id);
      setComments((comments ?? []).filter((c) => c.id !== id));
      setConfirm(null);
      bumpAnnotations();
    } catch (e) {
      toast(t("Could not delete comment: {error}", { error: (e as Error).message }));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div ref={ref} tabIndex={-1} className="annotation-comment-popover" role="dialog" aria-label={t("Comments")} style={popoverPosition(anchor, 340, 420)}>
      <div className="annotation-comment-popover__header">
        <strong>{t("Comments")}</strong>
        <button type="button" className="annotation-comment-popover__close" aria-label={t("Close")} onClick={onClose}>
          ×
        </button>
      </div>
      {error !== null ? (
        <p className="annotation-comment-popover__empty" role="alert">
          {t("Could not load comments: {error}", { error })}{" "}
          <button type="button" className="st-link" onClick={() => setAttempt((n) => n + 1)}>
            {t("Try again")}
          </button>
        </p>
      ) : null}
      {comments && comments.length === 0 ? <p className="annotation-comment-popover__empty">{t("No comments yet.")}</p> : null}
      {groups.map((g) => (
      <section key={g.tagId} className="annotation-comment-popover__group" data-testid="comment-group">
      <div className="annotation-comment-popover__group-head">
        <span className="annotation-dropdown__dot" style={{ backgroundColor: g.color }} />
        <span>{tagLabel(g.name)}</span>
      </div>
      <ul className="annotation-comment-popover__list">
        {g.notes.map((c) => (
          <li key={c.id} className="annotation-comment-popover__item">
            <div className="annotation-comment-popover__meta">
              <span>{c.author}</span>
              <span>{formatTime(c.createdAt)}</span>
            </div>
            <p>{c.text}</p>
            {readOnly ? null : <div className="annotation-comment-popover__actions">
              {confirm === c.id ? (
                <>
                  <span role="alert">{t("Really delete?")}</span>
                  <button type="button" disabled={busy} onClick={() => void remove(c.id)}>
                    {t("Yes")}
                  </button>
                  <button type="button" disabled={busy} onClick={() => setConfirm(null)}>
                    {t("No")}
                  </button>
                </>
              ) : (
                <button type="button" disabled={busy} onClick={() => setConfirm(c.id)}>
                  {t("Delete")}
                </button>
              )}
            </div>}
          </li>
        ))}
      </ul>
      </section>
      ))}
      {readOnly ? <p className="annotation-comment-popover__empty">{serverViewOnly() ? t("This case is shared with you for viewing only.") : t("HTML export: comments are read-only.")}</p> : <div className="annotation-comment-popover__new">
        <label className="annotation-comment-popover__tag">
          <span>{t("Tag")}</span>
          <select data-testid="comment-tag-select" value={tagId || defaultTag?.id || 0} disabled={busy} onChange={(e) => setTagId(Number(e.currentTarget.value))}>
            {defaultTag ? null : <option value={0}>{t("Comment")}</option>}
            {tags.map((x) => (
              <option key={x.id} value={x.id}>
                {tagLabel(x.name)}
              </option>
            ))}
          </select>
        </label>
        <textarea placeholder={t("Write a new comment …")} rows={3} value={draft} data-autofocus disabled={busy} onChange={(e) => setDraft(e.currentTarget.value)} />
        <button type="button" disabled={busy || !draft.trim()} onClick={() => void add()}>
          {t("Add")}
        </button>
      </div>}
    </div>
  );
}

/** One comment on several records (multi-selection): each gets the comment on the chosen tag's
 *  assignment (default „Kommentar“, ADR 0046), in one request. Existing comments are not listed. */
function BatchCommentPopover({ targets, anchor, onClose }: { targets: string[]; anchor: DOMRect; onClose: () => void }) {
  const { bumpAnnotations, toast, tags } = useApp();
  const ref = useRef<HTMLDivElement>(null);
  const [draft, setDraft] = useDraft(`${targets.length}\n${targets[0] ?? ""}\n${targets[targets.length - 1] ?? ""}`);
  const [tagId, setTagId] = useState<number>(0);
  const defaultTag = useMemo(() => findDefaultCommentTag<Tag>(tags), [tags]);
  const [busy, setBusy] = useState(false);
  useDismiss(ref, onClose);
  usePopoverFocus(ref);
  const add = async () => {
    if (!draft.trim()) return;
    setBusy(true);
    try {
      const r = await api.addNotes(targets, draft.trim(), tagId || undefined);
      setDraft("");
      bumpAnnotations();
      toast(tn(r.added, "Comment added to 1 record.", "Comment added to {n} records.", { n: formatCount(r.added) }));
      onClose();
    } catch (e) {
      toast((e as Error).message);
      setBusy(false);
    }
  };
  return (
    <div ref={ref} tabIndex={-1} className="annotation-comment-popover" role="dialog" aria-label={t("Comment on {n} records", { n: formatCount(targets.length) })} data-testid="batch-comment" style={popoverPosition(anchor, 340, 420)}>
      <div className="annotation-comment-popover__header">
        <strong>{t("Comment on {n} records", { n: formatCount(targets.length) })}</strong>
        <button type="button" className="annotation-comment-popover__close" aria-label={t("Close")} onClick={onClose}>
          ×
        </button>
      </div>
      <p className="annotation-comment-popover__empty">{t("Each selected record gets this comment; existing comments stay.")}</p>
      <div className="annotation-comment-popover__new">
        <label className="annotation-comment-popover__tag">
          <span>{t("Tag")}</span>
          <select data-testid="comment-tag-select" value={tagId || defaultTag?.id || 0} disabled={busy} onChange={(e) => setTagId(Number(e.currentTarget.value))}>
            {defaultTag ? null : <option value={0}>{t("Comment")}</option>}
            {tags.map((x) => (
              <option key={x.id} value={x.id}>
                {tagLabel(x.name)}
              </option>
            ))}
          </select>
        </label>
        <textarea placeholder={t("Write a new comment …")} rows={3} value={draft} data-autofocus disabled={busy} onChange={(e) => setDraft(e.currentTarget.value)} />
        <button type="button" disabled={busy || !draft.trim()} onClick={() => void add()}>
          {t("Add")}
        </button>
      </div>
    </div>
  );
}

/** Rename, recolour and delete the tags of the case (annotate-09). Every change is logged on the
 *  server (`tag.rename`, `tag.recolor`, `tag.delete`); deleting a tag that is still assigned asks
 *  first, naming the assignments and comments that go with it. */
function TagManager({ anchor, onClose }: { anchor: DOMRect; onClose: () => void }) {
  const { tags, bumpAnnotations, toast } = useApp();
  const ref = useRef<HTMLDivElement>(null);
  const [names, setNames] = useState<Record<number, string>>({});
  const [palette, setPalette] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  useDismiss(ref, onClose);
  usePopoverFocus(ref);

  const run = async (f: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await f();
      bumpAnnotations();
    } catch (e) {
      toast((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const rename = (tag: Tag) => {
    const name = (names[tag.id] ?? tag.name).trim();
    if (!name || name === tag.name || !api.updateTag) return;
    void run(async () => {
      await api.updateTag!(tag.id, { name });
      setNames((x) => {
        const n = { ...x };
        delete n[tag.id];
        return n;
      });
      toast(t("Tag renamed: “{from}” → “{to}”", { from: tag.name, to: name }));
    });
  };
  const recolor = (tag: Tag, color: string) => {
    setPalette(null);
    if (color === tag.color || !api.updateTag) return;
    void run(() => api.updateTag!(tag.id, { color }));
  };
  const remove = (tag: Tag) =>
    void run(async () => {
      try {
        await api.deleteTag(tag.id);
      } catch (e) {
        if (!(e instanceof TagInUseError)) throw e;
        if (!window.confirm(describeTagDeleteQuestion(tagLabel(tag.name), e.assignments, e.comments))) return;
        await api.deleteTag(tag.id, true);
      }
      toast(t("Tag “{tag}” deleted", { tag: tagLabel(tag.name) }));
    });

  return (
    <div ref={ref} tabIndex={-1} className="annotation-dropdown tag-manager" role="dialog" aria-label={t("Manage tags")} data-testid="tag-manager" style={popoverPosition(anchor, 340, 420)}>
      <div className="tag-manager__head">{t("Manage tags")}</div>
      <ul className="annotation-dropdown__list">
        {tags.map((tag) => {
          const fixed = isReservedTag(tag.name);
          return (
            <li key={tag.id} className="tag-manager__row">
              <button type="button" className="annotation-dropdown__color-swatch" style={{ backgroundColor: tag.color }} disabled={busy} aria-expanded={palette === tag.id} aria-label={t("Choose color")} title={t("Choose color")} onClick={() => setPalette(palette === tag.id ? null : tag.id)} />
              <input
                type="text"
                aria-label={t("Name of the tag")}
                value={fixed ? tagLabel(tag.name) : (names[tag.id] ?? tag.name)}
                disabled={busy || fixed}
                title={fixed ? t("Built-in tag: its name cannot be changed.") : undefined}
                maxLength={80}
                onChange={(e) => setNames((x) => ({ ...x, [tag.id]: e.currentTarget.value }))}
                onBlur={() => rename(tag)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    rename(tag);
                  }
                }}
              />
              <span className="tag-manager__count" title={t("Assignments")}>{formatCount(tag.count)}</span>
              <button type="button" className="tag-manager__delete" disabled={busy} aria-label={t("Delete tag “{tag}”", { tag: tagLabel(tag.name) })} title={t("Delete tag “{tag}”", { tag: tagLabel(tag.name) })} onClick={() => remove(tag)}>
                ✕
              </button>
              {palette === tag.id ? (
                <div className="tag-manager__palette" role="menu">
                  {COLORS.map((c) => (
                    <button key={c} type="button" className={`annotation-dropdown__color-option ${c === tag.color ? "is-active" : ""}`} style={{ backgroundColor: c }} aria-label={t("Color {color}", { color: c })} onClick={() => recolor(tag, c)} />
                  ))}
                </div>
              ) : null}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** One open tag or comment popover for the whole app. */
export function AnnotationLayer() {
  const { setAnnotating } = useApp();
  const { annotating } = useUi();
  if (!annotating) return null;
  const close = () => setAnnotating(null);
  if (annotating.kind === "manage") return <TagManager anchor={annotating.anchor} onClose={close} />;
  if (annotating.kind === "tag") {
    return <TagDropdown key={annotating.targets.join()} targets={annotating.targets} anchor={annotating.anchor} current={annotating.currentTags} duplicates={annotating.duplicates} onClose={close} />;
  }
  if (annotating.targets.length > 1) {
    return <BatchCommentPopover key={annotating.targets.join()} targets={annotating.targets} anchor={annotating.anchor} onClose={close} />;
  }
  return <CommentPopover key={`${annotating.targets[0]}/${annotating.tagId ?? ""}`} target={annotating.targets[0]} anchor={annotating.anchor} initialTag={annotating.tagId} onClose={close} />;
}

/** Popover on a button (columns, export, more …). `trigger` is the trigger button: it does not close
 *  on an outside click (the button itself toggles) and gets the focus back on close. */
export function Popover({ anchor, className, width, label, role = "menu", trigger, onClose, children }: {
  anchor: DOMRect;
  className: string;
  width: number;
  label: string;
  role?: string;
  trigger?: RefObject<HTMLElement | null>;
  onClose: () => void;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useDismiss(ref, onClose, true, trigger);
  usePopoverFocus(ref, trigger);
  const left = Math.max(8, Math.min(anchor.right - width, window.innerWidth - width - 8));
  // On the page itself (portal): an ancestor with a filter or `backdrop-filter` (the top bar)
  // would otherwise be the reference of `position: fixed` and push the popover off the screen.
  return createPortal(
    <div ref={ref} tabIndex={-1} className={className} role={role as "menu"} aria-label={label} style={{ position: "fixed", left, top: anchor.bottom + 6, width, maxHeight: window.innerHeight - anchor.bottom - 16, zIndex: 1050 }}>
      {children}
    </div>,
    document.body
  );
}
