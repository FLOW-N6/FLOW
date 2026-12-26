// File versions (ADR 0064), like `flown6_image::versions` in Rust: deleted files,
// files from shadow copies and earlier states lie under `[deleted]/<stand>/<path>`; they are
// displayed at their original path, several versions of a path stacked.

export type VersionState = "current" | "snapshot" | "earlier" | "deleted" | "name-only" | "carved";
export type VersionCompare = "same" | "differs" | "no-current" | "unknown";

const DELETED = "[deleted]/";

/** `(stand, original path)`; `[deleted]` may lie under a prefix. */
export function splitState(path: string): [string | null, string] {
  const at = path.startsWith(DELETED) ? 0 : path.indexOf(`/${DELETED}`) + 1;
  if (at < 0 || (at === 0 && !path.startsWith(DELETED))) return [null, path];
  const rest = path.slice(at + DELETED.length);
  const slash = rest.indexOf("/");
  if (slash < 0) return [null, path];
  return [rest.slice(0, slash), path.slice(0, at) + rest.slice(slash + 1)];
}

export function stateKind(state: string | null, size: number): { kind: VersionState; snapshot?: number } {
  if (state === null) return { kind: "current" };
  // A further deleted file with the same path carries its discriminator in the state
  // (`mft#81`, ADR 0064 addendum); the kind is that of the state before it.
  const disc = state.indexOf("#");
  if (disc >= 0) state = state.slice(0, disc);
  const m = /^vss-(\d+)$/.exec(state);
  if (m) return { kind: "snapshot", snapshot: Number(m[1]) };
  if (state === "carved" || state.startsWith("carved-")) return { kind: "carved" };
  // APFS: an earlier state (`xid-<n>`) without content is the earlier name of a living file.
  if (["usn", "i30", "logfile"].includes(state) || ((state === "mft" || state === "dirent" || state.startsWith("xid-")) && size === 0)) return { kind: "name-only" };
  if (state.startsWith("session") || state.startsWith("gen") || state.startsWith("checkpoint") || state.startsWith("copy-")) return { kind: "earlier" };
  return { kind: "deleted" };
}

/** Is this the placeholder of a source file whose entry was lost through damage to the case file
 *  (ADR 0065)? Its size and hashes are unknown. Like `flown6_case::is_unknown_source` in Rust. */
export function sourceUnknown(path: string, sha256: string | null | undefined): boolean {
  return !sha256 && /(^|\/)\[source file unknown\]\/[^/]*$/.test(path);
}

/** Only the name is known (or the content was overwritten), or not even that: no hash, never an
 *  empty file. Like `content_unknown` in files.rs; without image the size from the record is not
 *  known, so this sees the bare names only. */
export function contentUnknown(path: string, size: number): boolean {
  return size === 0 && (stateKind(splitState(path)[0], 0).kind === "name-only" || sourceUnknown(path, null));
}

/** Original path and kind; carved files under `[carved]/`. */
export function origin(path: string, size: number): { orig: string; state: string | null; kind: VersionState; snapshot?: number } {
  const [state, orig] = splitState(path);
  const k = stateKind(state, size);
  return { ...k, state, orig: k.kind === "carved" ? `[carved]/${orig}` : orig };
}

/** Name without the discriminator that runs before 2026-11-27 appended to a further deleted file
 *  with the same path (`a.txt.81`, `a.txt.83-41`, `a.txt.4711.2`, a stream after it: `a.txt.81:ads`),
 *  like `versions::legacy_dup_suffix` in Rust. Whether it is one, only the existence of the name
 *  without it in the same state tells. */
export function legacyDupSuffix(name: string): string | null {
  const colon = name.indexOf(":");
  const base = colon >= 0 ? name.slice(0, colon) : name;
  const stream = colon >= 0 ? name.slice(colon) : "";
  const digits = (s: string) => /^\d{1,20}$/.test(s);
  const dot = base.lastIndexOf(".");
  if (dot <= 0) return null;
  const head = base.slice(0, dot);
  const last = base.slice(dot + 1);
  let cut: number | null = null;
  if (digits(last)) {
    cut = head.length;
    const d2 = head.lastIndexOf(".");
    if (d2 > 0 && digits(head.slice(d2 + 1)) && head.slice(0, d2).includes(".")) cut = d2;
  } else if (/^\d{1,20}-\d{1,20}$/.test(last)) cut = head.length;
  return cut !== null && cut > 0 ? base.slice(0, cut) + stream : null;
}

/** Displayed original path of a deleted file from an older case file whose name carries such a
 *  discriminator: the path without it, if that path exists in the same state (`exists` asks for the
 *  unique path); otherwise null. Newer runs put the discriminator into the state (`mft#81`). */
export function legacyDupOrigin(path: string, exists: (uniquePath: string) => boolean): string | null {
  const [state, orig] = splitState(path);
  if (state === null || state.includes("#")) return null;
  const slash = path.lastIndexOf("/");
  const plain = legacyDupSuffix(path.slice(slash + 1));
  if (plain === null) return null;
  const unique = path.slice(0, slash + 1) + plain;
  if (!exists(unique)) return null;
  const oslash = orig.lastIndexOf("/");
  return orig.slice(0, oslash + 1) + plain;
}

/** Order: current, shadow copies new → old, earlier states, deleted, bare names, carved. */
export function versionOrder(kind: VersionState, snapshot?: number): [number, number] {
  const rank: Record<VersionState, number> = { current: 0, snapshot: 1, earlier: 2, deleted: 3, "name-only": 4, carved: 5 };
  return [rank[kind], -(snapshot ?? 0)];
}

type Key = { size: number; mtime: number | null; hash?: string | null };

export function compareVersion(kind: VersionState, v: Key, cur: Key | null): VersionCompare {
  if (!cur) return "no-current";
  if (kind === "name-only") return "unknown";
  if (v.hash && cur.hash) return v.hash.toLowerCase() === cur.hash.toLowerCase() ? "same" : "differs";
  return v.size === cur.size && (v.mtime ?? null) === (cur.mtime ?? null) ? "same" : "differs";
}
