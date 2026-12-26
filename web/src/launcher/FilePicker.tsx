import { useEffect, useRef, useState } from "react";
import { formatBytes } from "../format";
import { t, useLang } from "../i18n";
import { Svg } from "../icons";
import { useLauncher, type FsEntry, type FsListing } from "./api";
import { useDialog } from "./useDialog";

/** image: file or folder (FFS, backup); dir: target folder; catalog: catalog folder; case: case.db;
 * keystore/keychain: key file for extraction (any file can be chosen); tool: a program such as ffmpeg or its ZIP. */
export type PickMode = "image" | "dir" | "catalog" | "case" | "fall" | "keystore" | "keychain" | "tool";

function title(mode: PickMode): string {
  return { image: t("Choose image"), dir: t("Choose case folder"), catalog: t("Choose catalog"), case: t("Open case"), fall: t("Choose case"), keystore: t("Choose keystore"), keychain: t("Choose keychain"), tool: t("Choose ffmpeg") }[mode];
}

function kindLabel(kind: string): string {
  return ({ image: t("Image"), backup: t("Backup"), case: t("Case file"), casedir: t("Case"), fall: t("Case with exhibits"), keystore: "Keystore", keychain: "Keychain" } as Record<string, string>)[kind] ?? kind;
}

/** Translate place names from the server (English; older servers: German) into the current language. */
function rootLabel(label: string): string {
  if (label === "Home folder" || label === "Persönlicher Ordner") return t("Home folder");
  if (label === "File system /" || label === "Dateisystem /") return t("File system /");
  let m = /^(?:Drive|Laufwerk) ([A-Za-z]): \(Windows\)$/.exec(label);
  if (m) return t("Drive {x}: (Windows)", { x: m[1] });
  m = /^(?:Drive|Laufwerk) ([A-Za-z]):$/.exec(label);
  if (m) return t("Drive {x}:", { x: m[1] });
  return label;
}

const FolderGlyph = () => (
  <Svg size={16}>
    <path d="M3 7.5A1.5 1.5 0 0 1 4.5 6H9l2 2h8.5A1.5 1.5 0 0 1 21 9.5v8a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z" />
  </Svg>
);

const FileGlyph = () => (
  <Svg size={16}>
    <path d="M7 3h7l5 5v12a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1z" />
    <path d="M14 3v5h5" />
  </Svg>
);

/** Folder above `p`. The root keeps its separator (`/x` → `/`, `C:\x` → `C:\`): `C:` alone would be
 * the drive's current folder on Windows, not its root. */
function parentOf(p: string): string {
  const i = Math.max(p.lastIndexOf("/"), p.lastIndexOf("\\"));
  if (i < 0) return p;
  if (i === 0 || p[i - 1] === ":") return i + 1 < p.length ? p.slice(0, i + 1) : p;
  return p.slice(0, i);
}

/**
 * File picker via the local server: shows folders on the machine where FLOW runs.
 * The browser only receives paths; images are never uploaded.
 */
export function FilePicker({ mode, start, roots, onPick, onCancel, heading }: { mode: PickMode; start: string; roots: Array<{ label: string; path: string; mounted?: boolean }>; onPick: (path: string) => void; onCancel: () => void; heading?: string }) {
  const launcher = useLauncher();
  const [list, setList] = useState<FsListing | null>(null);
  const [draft, setDraft] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const [hidden, setHidden] = useState(false);
  const [selected, setSelected] = useState<FsEntry | null>(null);
  /** Name of the new folder while the input line is open. */
  const [newDir, setNewDir] = useState<string | null>(null);
  const dialog = useRef<HTMLDivElement>(null);
  useLang();

  /** Increases with every folder change: the response for an older (slow) folder no longer counts. */
  const seq = useRef(0);
  const go = (path: string, fallback?: string): Promise<void> => {
    const mine = ++seq.current;
    return launcher
      .list(path, hidden)
      .then((l) => {
        if (mine !== seq.current) return;
        setList(l);
        setDraft(l.path);
        setErr(null);
        setSelected(null);
        setNewDir(null);
      })
      .catch((e: Error) => {
        if (mine !== seq.current) return;
        if (fallback !== undefined) void go(fallback);
        else setErr(e.message);
      });
  };

  /** Path line: a folder is opened. If it holds the path of a file (pasted or typed), the server
   * lists its folder with the file marked; the file is taken if the selection allows it.
   * `take`: also take a folder, if the selection is about one (confirm button). */
  const openDraft = async (take = false) => {
    const p = draft.trim();
    const mine = ++seq.current;
    try {
      const l = await launcher.list(p, hidden);
      if (mine !== seq.current) return;
      const hit = l.selected ? l.entries.find((x) => !x.dir && x.path === l.selected) : undefined;
      if (hit && pickable(hit)) return onPick(resolve(hit));
      if (take && !hit && takesFolder) return onPick(l.path);
      setList(l);
      setDraft(l.path);
      setErr(null);
      setSelected(null);
      setNewDir(null);
    } catch (e) {
      if (mine === seq.current) setErr((e as Error).message);
    }
  };

  useEffect(() => {
    // Start folder: the folder of the current value, otherwise the home folder.
    const s = start.trim();
    void go(s ? (mode === "dir" || mode === "catalog" ? s : parentOf(s)) : "", "");
  }, []);
  useEffect(() => {
    if (list) void go(list.path);
  }, [hidden]);
  useDialog(dialog, onCancel);
  // Closed while a path is being opened: its answer must not be taken any more.
  useEffect(
    () => () => {
      seq.current++;
    },
    []
  );

  const pickable = (e: FsEntry) => {
    if (mode === "image") return !e.dir || e.kind === "backup";
    if (mode === "case") return e.kind === "case" || e.kind === "casedir" || e.kind === "fall";
    if (mode === "fall") return e.kind === "fall";
    if (mode === "keystore" || mode === "keychain" || mode === "tool") return !e.dir;
    return false;
  };
  const resolve = (e: FsEntry) => (mode === "case" && e.kind === "casedir" ? `${e.path}${e.path.includes("\\") ? "\\" : "/"}case.db` : e.path);

  const activate = (e: FsEntry) => {
    if (pickable(e)) onPick(resolve(e));
    else if (e.dir) void go(e.path);
  };

  const keyMode = mode === "keystore" || mode === "keychain" || mode === "tool";
  const confirmLabel = mode === "dir" || mode === "catalog" ? t("Choose this folder") : mode === "image" ? (selected ? t("Select") : t("Use this folder as image")) : keyMode ? t("Select") : t("Open");
  const takesFolder = mode === "dir" || mode === "catalog" || mode === "image";
  /** A path typed or pasted, but not opened yet: it counts, not the folder shown below. */
  const typed = draft.trim() !== "" && draft.trim() !== list?.path;
  const confirm = () => {
    if (typed) void openDraft(true);
    else if (selected && pickable(selected)) onPick(resolve(selected));
    else if (list && takesFolder) onPick(list.path);
  };

  const createDir = () => {
    const name = (newDir ?? "").trim();
    if (!list || !name) return;
    launcher
      .mkdir(list.path, name)
      .then((r) => void go(r.path))
      .catch((e: Error) => setErr(e.message));
  };

  return (
    <div className="wb-picker" role="presentation" onMouseDown={(e) => e.target === e.currentTarget && onCancel()}>
      <div ref={dialog} className="wb-picker__dialog" role="dialog" aria-modal="true" aria-label={heading ?? title(mode)} tabIndex={-1}>
        <header className="wb-picker__head">
          <h3>{heading ?? title(mode)}</h3>
          <button type="button" className="wb-source__close" aria-label={t("Close")} onClick={onCancel}>
            ×
          </button>
        </header>
        <form
          className="wb-picker__pathbar"
          onSubmit={(e) => {
            e.preventDefault();
            void openDraft();
          }}
        >
          <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={!list?.parent} onClick={() => list?.parent && void go(list.parent)} title={t("Parent folder")} aria-label={t("Parent folder")}>
            ↑
          </button>
          <input className="wb-input" aria-label={t("Path")} value={draft} spellcheck={false} onInput={(e) => {
            setDraft((e.target as HTMLInputElement).value);
            setSelected(null);
          }} />
          <button type="submit" className="ui-button ui-button--md wb-button-secondary">
            {t("Open")}
          </button>
          <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={!list} onClick={() => setNewDir((v) => (v === null ? "" : v))} title={t("New folder")}>
            {t("New folder")}
          </button>
        </form>
        <div className="wb-picker__body">
          <nav className="wb-picker__roots" aria-label={t("Places")}>
            {roots.map((r) => (
              <button key={r.path} type="button" className={list?.path === r.path ? "wb-picker__root wb-picker__root--active" : "wb-picker__root"} onClick={() => void go(r.path)}>
                {rootLabel(r.label)}
                {r.mounted === false ? <span className="reports-hint"> {t("(not mounted)")}</span> : null}
              </button>
            ))}
            <label className="reports-check wb-picker__hidden">
              <input type="checkbox" checked={hidden} onChange={(e) => setHidden(e.currentTarget.checked)} />
              {t("Show hidden")}
            </label>
          </nav>
          <div className="wb-picker__list" role="listbox" aria-label={t("Content")}>
            {err ? <p className="wb-error">{err}</p> : null}
            {newDir !== null ? (
              <form
                className="wb-picker__entry wb-picker__newdir"
                onSubmit={(e) => {
                  e.preventDefault();
                  createDir();
                }}
              >
                <span className="wb-picker__glyph" aria-hidden="true">
                  <FolderGlyph />
                </span>
                <input
                  className="wb-input"
                  aria-label={t("Name of the new folder")}
                  placeholder={t("Name of the new folder")}
                  value={newDir}
                  spellcheck={false}
                  autoFocus
                  onInput={(e) => setNewDir((e.target as HTMLInputElement).value)}
                  onKeyDown={(e) => {
                    if (e.key === "Escape") {
                      e.stopPropagation();
                      setNewDir(null);
                    }
                  }}
                />
                <button type="submit" className="ui-button ui-button--md ui-button--primary" disabled={!newDir.trim()}>
                  {t("Create")}
                </button>
                <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={() => setNewDir(null)}>
                  {t("Cancel")}
                </button>
              </form>
            ) : null}
            {list && !list.entries.length && newDir === null ? <p className="reports-hint">{t("Empty folder.")}</p> : null}
            {list?.entries.map((e) => {
              const can = pickable(e);
              const dim = !e.dir && !can && mode !== "image" && !keyMode;
              return (
                <button
                  key={e.path}
                  type="button"
                  role="option"
                  aria-selected={selected?.path === e.path}
                  className={["wb-picker__entry", selected?.path === e.path ? "wb-picker__entry--selected" : "", dim ? "wb-picker__entry--dim" : ""].join(" ")}
                  onClick={() => {
                    if (!can && e.dir) return void go(e.path);
                    setSelected(can ? e : null);
                    if (list) setDraft(list.path);
                  }}
                  onDblClick={() => activate(e)}
                >
                  <span className="wb-picker__glyph" aria-hidden="true">
                    {e.dir ? <FolderGlyph /> : <FileGlyph />}
                  </span>
                  <span className="wb-picker__name">{e.name}</span>
                  {e.kind ? <span className="wb-badge">{kindLabel(e.kind)}</span> : null}
                  <span className="wb-picker__size">{e.size != null ? formatBytes(e.size) : ""}</span>
                </button>
              );
            })}
            {list?.truncated ? <p className="reports-hint">{t("Only the first {n} entries – enter a path above to jump deeper.", { n: 5000 })}</p> : null}
          </div>
        </div>
        <footer className="wb-picker__foot">
          <span className="reports-hint">
            {mode === "image"
              ? t("Double-click an image file, or open a folder and use it as the image (extracted FFS, iTunes backup).")
              : mode === "case"
                ? t("Choose case.db or a case folder.")
                : mode === "fall"
                  ? t("Choose a case folder containing fall.json.")
                : keyMode
                  ? t("Choose the key file from the same extraction.")
                : t("Navigate to the desired folder; you can then add a new name in the field.")}
          </span>
          <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={onCancel}>
            {t("Cancel")}
          </button>
          <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={!typed && (!list || (!takesFolder && !(selected && pickable(selected))))} onClick={confirm}>
            {confirmLabel}
          </button>
        </footer>
      </div>
    </div>
  );
}
