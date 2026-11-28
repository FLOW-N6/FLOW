import { useEffect, useRef, useState } from "react";
import { formatBytes, formatTime } from "../format";
import { t, tn } from "../i18n";
import { useLauncher, type BrowseNode, type BrowseResult, type DeviceList, type DiskDevice, type FileVersion, type SourceInfo } from "./api";
import { ts } from "../i18n/server";

// Source in the Imager as a tree (ADR 0061): expand disks → volumes → files. A disk
// or volume is acquired as a whole via radio button (physical image); files and folders are
// taken into a logical acquisition (AFF4-L) via checkbox – also from several volumes. Volumes
// spanning several disks (RAID, LVM, spanned volumes) sit one level higher.
// Versions (ADR 0064): deleted files and files from shadow copies sit at their
// original location; several versions of a path are stacked and can be expanded.

/** Selected paths per volume. */
export type Selection = Record<string, { mount?: string; paths: string[] }>;

export type TreeVolume = SourceInfo & { readable: boolean; system?: boolean; disk?: DiskDevice };

/** At most this many entries per folder at once (large folders like WinSxS). */
const PAGE = 400;

type Listing = { loading: boolean; error?: string; result?: BrowseResult };
type VersionList = { loading: boolean; error?: string; list?: FileVersion[] };

function volumeLabel(v: SourceInfo): string {
  // The acquisition names some volumes itself ("Volume without drive letter", "… (BitLocker locked)").
  const model = v.model ? ts(v.model) : undefined;
  if (v.label && model && !v.model!.includes(v.label)) return `${model} – ${v.label}`;
  return model ?? v.label ?? v.path.split(/[\\/]/).filter(Boolean).pop() ?? v.path;
}

function diskLabel(d: { vendor?: string; model?: string; path: string }): string {
  const name = [d.vendor, d.model].filter(Boolean).join(" ").trim();
  return name || d.path;
}

/** File and snapshot times of the source: with their zone (UTC or the chosen display zone), never
 *  the browser's local time without a label. */
function when(secs?: number): string {
  if (!secs) return "";
  return formatTime(secs * 1000);
}

/** Is `p` equal to `a` or below it? */
function under(p: string, a: string): boolean {
  return a === "" || p === a || p.startsWith(`${a}/`);
}

/** As the server selects: carved items (without path) only if `[carved]` itself is selected. */
function covers(a: string, p: string): boolean {
  const carved = (x: string) => x === "[carved]" || x.startsWith("[carved]/");
  return under(p, a) && (!carved(p) || carved(a));
}

/** Label of a version. */
function versionLabel(v: FileVersion): string {
  switch (v.state) {
    case "current":
      return t("today");
    case "snapshot":
      return v.created ? t("Shadow copy {n} of {when}", { n: v.snapshot ?? "?", when: when(v.created) }) : t("shadow copy {n}", { n: v.snapshot ?? "?" });
    case "earlier":
      return t("earlier state ({source})", { source: v.source ?? "" });
    case "name-only":
      return t("deleted, name only ({source})", { source: v.source ?? "" });
    case "carved":
      return t("carved");
    default:
      return t("deleted ({source})", { source: v.source ?? "" });
  }
}

/** Marker of a file whose displayed version is not the current one. */
function stateBadge(state?: string): string | null {
  switch (state) {
    case "snapshot":
      return t("only in shadow copy");
    case "earlier":
      return t("earlier state");
    case "deleted":
      return t("deleted");
    case "name-only":
      return t("deleted, name only");
    case "carved":
      return t("carved");
    default:
      return null;
  }
}

function parentOf(p: string): string {
  const i = p.lastIndexOf("/");
  return i < 0 ? "" : p.slice(0, i);
}

/** All volumes of a device (partitions and those on top of them), flat – for searching by path. */
export function allVolumes(devs: DeviceList | null): TreeVolume[] {
  const out: TreeVolume[] = [];
  const walk = (v: SourceInfo, d: DiskDevice) => {
    out.push({ ...v, readable: d.readable, system: d.system, disk: d });
    (v.children ?? []).forEach((c) => walk(c, d));
  };
  for (const d of [...(devs?.devices ?? []), ...(devs?.groups ?? [])]) {
    out.push({ ...d, disk: d });
    (d.children ?? []).forEach((c) => walk(c, d));
    (d.partitions ?? []).forEach((p) => walk(p, d));
  }
  return out;
}

export function SourceTree({
  devs,
  showOff,
  extra,
  source,
  onSource,
  selection,
  onSelection,
  unlock,
  versions = true
}: {
  devs: DeviceList | null;
  showOff: boolean;
  /** Additionally selected files, images or folders (via "Choose …"). */
  extra: Array<{ path: string; folder: boolean }>;
  source: string;
  onSource: (path: string) => void;
  selection: Selection;
  onSelection: (s: Selection) => void;
  unlock: string[];
  /** A selected folder or file takes all versions along (ADR 0064). */
  versions?: boolean;
}) {
  const launcher = useLauncher();
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [lists, setLists] = useState<Record<string, Listing>>({});
  const [shown, setShown] = useState<Record<string, number>>({});
  const [vers, setVers] = useState<Record<string, VersionList>>({});
  const versRef = useRef(vers);
  versRef.current = vers;
  /** Volumes whose shadow copies are being read right now (for reloading afterwards). */
  const snapLoading = useRef<Record<string, boolean>>({});
  const listsRef = useRef(lists);
  listsRef.current = lists;
  /** Increases with each new device list, new keys and on close: responses and
   * follow-up polls (shadow copies) from before no longer apply. */
  const gen = useRef(0);
  const snapTimers = useRef<Record<string, number>>({});
  const stopSnapTimers = () => {
    Object.values(snapTimers.current).forEach((id) => window.clearTimeout(id));
    snapTimers.current = {};
    snapLoading.current = {};
  };

  // New device list or keys: reload contents, expanded state stays.
  useEffect(() => {
    gen.current++;
    stopSnapTimers();
    const hadLists = Object.keys(listsRef.current);
    const hadVers = Object.keys(versRef.current);
    setLists({});
    setVers({});
    // Re-read expanded folders and versions right away – otherwise the loading indicator would stay
    // there until they are collapsed and expanded again.
    const vols = allVolumes(devs);
    const volOf = (path: string) => vols.find((v) => v.path === path) ?? (extra.some((x) => x.path === path) ? { path } : null);
    const split = (k: string) => {
      const i = k.indexOf("\u0000");
      return [k.slice(0, i), k.slice(i + 1)] as const;
    };
    for (const k of hadLists) {
      const [path, dir] = split(k);
      const vol = volOf(path);
      if (vol && open[dir === "" ? `d\u0000${path}` : `f\u0000${path}\u0000${dir}`]) load(vol, dir);
    }
    for (const k of hadVers) {
      const [path, file] = split(k);
      const vol = volOf(path);
      if (vol && open[`f\u0000${path}\u0000${file}`]) loadVersions(vol, file);
    }
  }, [devs, unlock.join("\n")]);
  useEffect(
    () => () => {
      gen.current++;
      stopSnapTimers();
    },
    []
  );

  const key = (vol: string, dir: string) => `${vol}\u0000${dir}`;

  const load = (vol: TreeVolume | { path: string; mounts?: string[] }, dir: string, refresh = false) => {
    const k = key(vol.path, dir);
    const my = gen.current;
    setLists((l) => ({ ...l, [k]: { loading: true, result: l[k]?.result } }));
    launcher
      .imageBrowse({ source: vol.path, dir, mount: vol.mounts?.[0] ?? null, unlock, refresh })
      .then((r) => {
        if (my !== gen.current) return;
        setLists((l) => ({ ...l, [k]: { loading: false, result: r } }));
        // Shadow copies are read in the background: poll the status, then reload everything open
        // on this volume (the versions are added). At most one poll per volume.
        const sn = r.snapshots;
        if (dir === "" && sn?.loading) {
          snapLoading.current[vol.path] = true;
          window.clearTimeout(snapTimers.current[vol.path]);
          snapTimers.current[vol.path] = window.setTimeout(() => {
            if (my === gen.current) load(vol, "");
          }, 2000);
        } else if (dir === "" && sn?.loaded && snapLoading.current[vol.path]) {
          snapLoading.current[vol.path] = false;
          const prefix = `${vol.path}\u0000`;
          for (const other of Object.keys(listsRef.current)) {
            if (other.startsWith(prefix) && other !== k) load(vol, other.slice(prefix.length));
          }
          setVers((v) => Object.fromEntries(Object.entries(v).filter(([x]) => !x.startsWith(prefix))));
        }
      })
      .catch((e: Error) => {
        if (my !== gen.current) return;
        setLists((l) => ({ ...l, [k]: { loading: false, error: e.message } }));
      });
  };

  const loadVersions = (vol: TreeVolume | { path: string; mounts?: string[] }, path: string) => {
    const k = key(vol.path, path);
    const my = gen.current;
    setVers((v) => ({ ...v, [k]: { loading: true } }));
    launcher
      .imageVersions({ source: vol.path, dir: path, mount: vol.mounts?.[0] ?? null, unlock })
      .then((r) => my === gen.current && setVers((v) => ({ ...v, [k]: { loading: false, list: r.versions } })))
      .catch((e: Error) => my === gen.current && setVers((v) => ({ ...v, [k]: { loading: false, error: e.message } })));
  };

  const toggle = (id: string, onOpen?: () => void) => {
    const now = !open[id];
    setOpen((o) => ({ ...o, [id]: now }));
    if (now && onOpen) onOpen();
  };

  // ---------------------------------------------------------------- Selection

  const selOf = (vol: string) => selection[vol]?.paths ?? [];
  const state = (vol: string, path: string): "on" | "part" | "off" => {
    const s = selOf(vol);
    if (s.some((a) => covers(a, path))) return "on";
    if (s.some((a) => a !== path && under(a, path))) return "part";
    return "off";
  };

  /** Selection of a version: selected individually, or with the file or a folder above it
   * (if "with all versions" is on; bare names without content only individually). */
  const versionState = (vol: string, file: string, v: FileVersion): "on" | "with" | "off" => {
    const s = selOf(vol);
    if (s.includes(v.path)) return "on";
    if (v.state === "current" || (versions && v.state !== "name-only" && v.state !== "carved")) {
      if (s.some((a) => covers(a, file))) return "with";
    }
    return "off";
  };

  const checkVersion = (vol: TreeVolume | { path: string; mounts?: string[] }, path: string) => {
    const s = selOf(vol.path);
    setPaths(vol, s.includes(path) ? s.filter((a) => a !== path) : [...s, path]);
  };

  const setPaths = (vol: TreeVolume | { path: string; mounts?: string[] }, paths: string[]) => {
    const next = { ...selection };
    if (paths.length) next[vol.path] = { mount: vol.mounts?.[0], paths };
    else delete next[vol.path];
    onSelection(next);
  };

  /** Children of a folder, as far as loaded. */
  const childrenOf = (vol: string, dir: string): BrowseNode[] | null => lists[key(vol, dir)]?.result?.nodes ?? null;

  const check = (vol: TreeVolume | { path: string; mounts?: string[] }, path: string) => {
    let s = selOf(vol.path);
    const st = state(vol.path, path);
    if (st === "off" || st === "part") {
      // Whole branch: entries below it are absorbed into it.
      s = [...s.filter((a) => !under(a, path)), path];
      setPaths(vol, s);
      return;
    }
    // Deselect. If a parent folder is selected, it is resolved into its (loaded) children
    // – without the branch being deselected.
    const anc = s.find((a) => covers(a, path) && a !== path);
    s = s.filter((a) => !under(a, path));
    if (anc !== undefined) {
      s = s.filter((a) => a !== anc);
      let cur = path;
      while (cur !== anc) {
        const parent = parentOf(cur);
        const kids = childrenOf(vol.path, parent) ?? [];
        for (const k of kids) if (k.path !== cur) s.push(k.path);
        cur = parent;
      }
    }
    setPaths(vol, s);
  };

  // ---------------------------------------------------------------- Rendering

  /** A click on the row of a disk or volume selects it like the radio button (the row shows
   * the pointer); clicks on buttons and fields in the row keep their own effect. Not while
   * files are checked: a click beside them must not discard the selection. */
  const rowClick = (e: MouseEvent, path: string) => {
    if ((e.target as HTMLElement).closest("button, input, a")) return;
    if (source !== path && !Object.keys(selection).length) onSource(path);
  };

  const chevron = (id: string, onOpen?: () => void, label?: string) => (
    <button type="button" className="im-tree__chev" aria-expanded={!!open[id]} aria-label={open[id] ? t("Collapse {name}", { name: label ?? "" }) : t("Expand {name}", { name: label ?? "" })} onClick={() => toggle(id, onOpen)}>
      <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
        <path d="M6 3l5 5-5 5" fill="none" stroke="currentColor" stroke-width="1.6" />
      </svg>
    </button>
  );

  const badges = (v: SourceInfo & { readable?: boolean; system?: boolean }, top: boolean) => (
    <span className="im-device__badges">
      {top && v.bus ? <span className="wb-badge">{v.bus}</span> : null}
      {v.filesystem ? <span className="wb-badge">{v.filesystem}</span> : null}
      {v.unlocked ? (
        <span className="wb-badge wb-badge--ok" title={t("Unlocked volume: delivers plain text")}>
          {t("unlocked · {kind}", { kind: v.unlocked })}
        </span>
      ) : null}
      {top && v.readOnly ? <span className="wb-badge wb-badge--ok">{t("write-protected")}</span> : null}
      {top && v.system ? <span className="wb-badge hx3-badge--warn">{t("System")}</span> : null}
      {top && v.readable === false ? <span className="wb-badge hx3-badge--warn">{t("no access")}</span> : null}
    </span>
  );

  /** Versions of a file (expanded). */
  const versionRows = (vol: TreeVolume | { path: string; mounts?: string[] }, file: string, depth: number): preact.JSX.Element => {
    const v = vers[key(vol.path, file)];
    const pad = { paddingLeft: `${depth * 18 + 40}px` };
    if (!v || v.loading) {
      return (
        <div className="im-tree__info" style={pad}>
          <span className="wb-progress wb-progress--inline" role="progressbar" aria-label={t("Reading")} /> {t("Reading versions …")}
        </div>
      );
    }
    if (v.error) {
      return (
        <div className="im-tree__info im-tree__info--err" style={pad}>
          {v.error}
        </div>
      );
    }
    return (
      <>
        {(v.list ?? []).map((x) => {
          const st = versionState(vol.path, file, x);
          const label = versionLabel(x);
          return (
            <div key={x.path} role="treeitem" className={["im-tree__row", "im-tree__file", "im-tree__version", st !== "off" ? "im-tree__row--sel" : "", x.state !== "current" ? "im-tree__file--deleted" : "", x.compare === "same" ? "im-tree__version--same" : ""].join(" ")} style={{ paddingLeft: `${depth * 18 + 14}px` }}>
              <span className="im-tree__chev im-tree__chev--none" />
              <input
                type="checkbox"
                checked={st !== "off"}
                disabled={st === "with"}
                title={st === "with" ? t("Selected with the file or folder") : undefined}
                aria-label={t("Acquire {name}", { name: label })}
                onChange={() => checkVersion(vol, x.path)}
              />
              <span className="im-tree__name" title={x.path}>
                {label}
                {x.compare === "differs" ? <span className="wb-badge im-tree__stack im-tree__stack--differs">{t("differs")}</span> : null}
                {x.compare === "same" && x.state !== "current" ? <span className="wb-badge">{t("same as today")}</span> : null}
                {x.compare === "no-current" ? <span className="wb-badge">{t("not present today")}</span> : null}
              </span>
              <span className="im-tree__meta">{when(x.mtime)}</span>
              <span className="im-device__size">{x.state === "name-only" ? "" : formatBytes(x.size)}</span>
            </div>
          );
        })}
      </>
    );
  };

  const fileRows = (vol: TreeVolume | { path: string; mounts?: string[] }, dir: string, depth: number): preact.JSX.Element => {
    const k = key(vol.path, dir);
    const l = lists[k];
    if (!l || (l.loading && !l.result)) {
      return (
        <div className="im-tree__info" style={{ paddingLeft: `${depth * 18 + 40}px` }}>
          <span className="wb-progress wb-progress--inline" role="progressbar" aria-label={t("Reading")} /> {dir ? t("Reading folder …") : t("Reading file system – this can take a while on large volumes …")}
        </div>
      );
    }
    if (l.error) {
      return (
        <div className="im-tree__info im-tree__info--err" style={{ paddingLeft: `${depth * 18 + 40}px` }}>
          {l.error}
        </div>
      );
    }
    const r = l.result as BrowseResult;
    const limit = shown[k] ?? PAGE;
    const nodes = r.nodes.slice(0, limit);
    return (
      <>
        {dir === "" ? (
          <div className="im-tree__info" style={{ paddingLeft: `${depth * 18 + 40}px` }}>
            {r.mode === "raw" ? t("File system read directly ({kind}) – including locked and deleted files", { kind: r.kind }) : t("Read through the operating system – locked files are missing")}
            {r.warnings.map((w) => (
              <span key={w} className="im-tree__warn">
                {ts(w)}
              </span>
            ))}
            {r.snapshots && r.snapshots.total > 0 ? (
              <span className="im-tree__snap">
                {r.snapshots.loading ? <span className="wb-progress wb-progress--inline" role="progressbar" aria-label={t("Reading shadow copies")} /> : null}{" "}
                {r.snapshots.loaded
                  ? t("{n} shadow copies read – {v} versions in the tree", { n: r.snapshots.total, v: r.snapshots.versions })
                  : t("Reading shadow copies ({done}/{n}) – their versions will then appear in the tree", { done: r.snapshots.done, n: r.snapshots.total })}
                {(r.snapshots.errors ?? []).map((e) => (
                  <span key={e} className="im-tree__warn">
                    {e}
                  </span>
                ))}
              </span>
            ) : null}
          </div>
        ) : null}
        {nodes.map((n) => {
          const id = `f\u0000${vol.path}\u0000${n.path}`;
          const st = state(vol.path, n.path);
          const name = n.path === "[carved]" ? t("Carved (no path)") : n.name;
          const badge = n.dir ? null : stateBadge(n.state);
          const stack = !n.dir && (n.versions ?? 0) > 0;
          const vk = key(vol.path, n.path);
          return (
            <div key={id} role="treeitem" aria-expanded={n.dir || stack ? !!open[id] : undefined}>
              <div className={["im-tree__row", "im-tree__file", st === "on" ? "im-tree__row--sel" : "", n.deleted ? "im-tree__file--deleted" : ""].join(" ")} style={{ paddingLeft: `${depth * 18 + 14}px` }}>
                {n.dir ? chevron(id, () => !lists[key(vol.path, n.path)] && load(vol, n.path), name) : stack ? chevron(id, () => !vers[vk] && loadVersions(vol, n.path), name) : <span className="im-tree__chev im-tree__chev--none" />}
                <input
                  type="checkbox"
                  checked={st === "on"}
                  ref={(el) => {
                    if (el) el.indeterminate = st === "part";
                  }}
                  aria-label={t("Acquire {name}", { name })}
                  onChange={() => check(vol, n.path)}
                />
                <span className="im-tree__name" title={n.path}>
                  {n.dir ? <strong>{name}/</strong> : name}
                  {badge ? <span className="wb-badge im-tree__state">{badge}</span> : null}
                  {stack ? (
                    <span className={["wb-badge", "im-tree__stack", n.differs ? "im-tree__stack--differs" : ""].join(" ")} title={t("More versions of this file – expand to view")}>
                      {tn(n.versions ?? 0, "+1 version", "+{n} versions", { n: n.versions ?? 0 })}
                      {n.differs ? ` · ${tn(n.differs, "1 differs", "{n} differ", { n: n.differs })}` : ""}
                    </span>
                  ) : null}
                </span>
                <span className="im-tree__meta">{n.dir ? (n.files !== undefined ? tn(n.files, "1 file", "{n} files", { n: n.files }) : "") : when(n.mtime)}</span>
                <span className="im-device__size">{n.dir && n.files === undefined ? "" : formatBytes(n.size)}</span>
              </div>
              {n.dir && open[id] ? <div role="group">{fileRows(vol, n.path, depth + 1)}</div> : null}
              {stack && open[id] ? <div role="group">{versionRows(vol, n.path, depth + 1)}</div> : null}
            </div>
          );
        })}
        {r.nodes.length > limit ? (
          <div className="im-tree__info" style={{ paddingLeft: `${depth * 18 + 40}px` }}>
            <button type="button" className="im-link" onClick={() => setShown((s) => ({ ...s, [k]: limit + PAGE * 5 }))}>
              {t("Show {n} more entries", { n: r.nodes.length - limit })}
            </button>
          </div>
        ) : null}
        {!r.nodes.length ? (
          <div className="im-tree__info" style={{ paddingLeft: `${depth * 18 + 40}px` }}>
            {t("Empty")}
          </div>
        ) : null}
      </>
    );
  };

  /** Volume row (partition, drive, spanned volume, container) with its subtree. */
  const volumeRow = (v: TreeVolume, depth: number): preact.JSX.Element => {
    const id = `v\u0000${v.path}`;
    const files = `d\u0000${v.path}`;
    const sel = selOf(v.path).length;
    const disabled = !v.readable && !v.mounts?.length;
    return (
      <div key={id} role="treeitem" aria-expanded={!!open[id]}>
        <div className={["im-tree__row", "im-device", source === v.path ? "im-device--on" : "", disabled ? "im-device--off" : ""].join(" ")} style={{ paddingLeft: `${depth * 18 + 14}px` }} title={v.path} onClick={(e) => v.kind !== "folder" && v.readable && rowClick(e, v.path)}>
          {chevron(id, undefined, volumeLabel(v))}
          {v.kind === "folder" ? (
            <span className="im-tree__chev im-tree__chev--none" />
          ) : (
            <input type="radio" name="im-source" checked={source === v.path} disabled={!v.readable} aria-label={t("Acquire {name} as a whole", { name: volumeLabel(v) })} onChange={() => onSource(v.path)} />
          )}
          <span className="im-device__name">
            <strong>{volumeLabel(v)}</strong>
            <span>
              {v.path}
              {v.mounts?.length ? ` → ${v.mounts.join(", ")}` : ""}
              {v.members?.length ? ` · ${t("consists of {list}", { list: v.members.join(", ") })}` : ""}
              {sel ? ` · ${tn(sel, "1 selection", "{n} selections", { n: sel })}` : ""}
            </span>
          </span>
          <span className="im-device__size">{v.size >= 0 ? formatBytes(v.size) : ""}</span>
          {badges(v, depth === 0)}
        </div>
        {open[id] ? (
          <div role="group">
            {(v.children ?? []).map((c) => volumeRow({ ...c, readable: v.readable, system: v.system, disk: v.disk }, depth + 1))}
            <div role="treeitem" aria-expanded={!!open[files]}>
              <div className="im-tree__row im-tree__files" style={{ paddingLeft: `${(depth + 1) * 18 + 14}px` }}>
                {chevron(files, () => !lists[key(v.path, "")] && load(v, ""), t("Files"))}
                <span className="im-tree__name">{t("Files and folders …")}</span>
                <span className="im-tree__meta">{disabled ? t("no access – start as administrator") : t("expand to select")}</span>
                {open[files] && lists[key(v.path, "")]?.result ? (
                  <button type="button" className="im-link" onClick={() => load(v, "", true)}>
                    {t("Read again")}
                  </button>
                ) : (
                  <span />
                )}
              </div>
              {open[files] ? <div role="group">{fileRows(v, "", depth + 2)}</div> : null}
            </div>
          </div>
        ) : null}
      </div>
    );
  };

  const diskRow = (d: DiskDevice, group: boolean): preact.JSX.Element => {
    const id = `k\u0000${d.path}`;
    const disabled = !d.readable;
    const vols: TreeVolume[] = [...(d.children ?? []), ...(d.partitions ?? [])].map((p) => ({ ...p, readable: d.readable, system: d.system, disk: d }));
    if (group) return volumeRow({ ...d, readable: d.readable, system: d.system, disk: d }, 0);
    return (
      <div key={id} role="treeitem" aria-expanded={!!open[id]}>
        <div className={["im-tree__row", "im-device", source === d.path ? "im-device--on" : "", disabled ? "im-device--off" : ""].join(" ")} title={d.note ? ts(d.note) : d.path} onClick={(e) => !disabled && rowClick(e, d.path)}>
          {vols.length || d.filesystem ? chevron(id, undefined, diskLabel(d)) : <span className="im-tree__chev im-tree__chev--none" />}
          <input type="radio" name="im-source" checked={source === d.path} disabled={disabled} aria-label={t("Acquire {name} as a whole", { name: diskLabel(d) })} onChange={() => onSource(d.path)} />
          <span className="im-device__name">
            <strong>{diskLabel(d)}</strong>
            <span>
              {d.path}
              {d.serial ? ` · S/N ${d.serial}` : ""}
              {d.mounts?.length ? ` → ${d.mounts.join(", ")}` : ""}
            </span>
          </span>
          <span className="im-device__size">{formatBytes(d.size)}</span>
          {badges(d, true)}
        </div>
        {open[id] ? (
          <div role="group">
            {vols.map((v) => volumeRow(v, 1))}
            {/* File system directly on the disk (without partition table, e.g. USB stick). */}
            {!vols.length && d.filesystem ? volumeRow({ ...d, model: t("File system on the whole disk"), readable: d.readable, system: d.system, disk: d, bus: undefined }, 1) : null}
          </div>
        ) : null}
      </div>
    );
  };

  const extraRow = (x: { path: string; folder: boolean }): preact.JSX.Element =>
    volumeRow({ path: x.path, kind: x.folder ? "folder" : "file", size: -1, sectorSize: 512, model: x.path.split(/[\\/]/).filter(Boolean).pop() ?? x.path, readable: true }, 0);

  const devices = (devs?.devices ?? []).filter((d) => showOff || d.readable);
  const groups = (devs?.groups ?? []).filter((d) => showOff || d.readable || d.mounts?.length);

  return (
    <div className="im-devices im-tree" role="tree" aria-label={t("Storage devices")}>
      {extra.map(extraRow)}
      {groups.length ? <div className="im-tree__head">{t("Volumes across several disks")}</div> : null}
      {groups.map((g) => diskRow(g, true))}
      {groups.length && devices.length ? <div className="im-tree__head">{t("Storage devices")}</div> : null}
      {devices.map((d) => diskRow(d, false))}
    </div>
  );
}
