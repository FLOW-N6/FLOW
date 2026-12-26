import type { VersionCompare, VersionState } from "../versions";
import type { ArtifactRow as ArtifactRowWire } from "./generated/ArtifactRow";
import type { MediaRef as MediaRefWire } from "./generated/MediaRef";
import type { DescriptionRef } from "./generated/DescriptionRef";
import type { SourceFile } from "./generated/SourceFile";
import type { Extraction } from "./generated/Extraction";
import type { ThreadRow } from "./generated/ThreadRow";
import type { TimelineCounts } from "./generated/TimelineCounts";
import type { Lanes } from "./generated/Lanes";
import type { Histogram } from "./generated/Histogram";
import type { ColumnValues } from "./generated/ColumnValues";
import type { Tag } from "./generated/Tag";
import type { Note } from "./generated/Note";
import type { Activity } from "./generated/Activity";
export type { Activity, ColumnValues, DescriptionRef, Extraction, Histogram, Lanes, Note, SourceFile, Tag, ThreadRow, TimelineCounts };
// Frontend data access: one interface, two implementations with identical signatures
// (HTTP against `flowN6 view`, sql.js against the exported case.db). No view knows SQL.

/** A point on the map: coordinates of a record (6.5). The server sends the points column-wise
 *  (`GeoColumns`); `http.ts` decodes them into this shape, the HTML export builds it directly. */
export type GeoPoint = {
  id: number;
  lat: number;
  lon: number;
  /** Time of the record in milliseconds (UTC). */
  time: number | null;
  label: string | null;
  descriptionId: string;
  /** Source of a merged case (first path component). */
  source?: string;
};
export type GeoPoints = {
  points: GeoPoint[];
  /** More points exist than were delivered (the map is truncated, G1). */
  totalIsLowerBound?: boolean;
  /** Real number of points of the selection (in `bbox`, if asked); absent from older servers. */
  total?: number;
  /** Truncated: the points are every n-th point in time order (time-stratified sample). */
  sampleEvery?: number;
  /** Truncated: all points counted in grid cells (server-side clustering). */
  cells?: GeoCell[];
};
import type { GeoCell } from "./generated/GeoCell";
export type { GeoCell };

export type FieldInfo = { name: string; type: string; label: string | null; key: boolean; nullable: boolean };

export type ChatViewDef = { thread: string; sender: string; body: string; time: string; direction?: string; recipient?: string; media?: string };
/** `subject`: whose positions the points are (G2); without it `other` (no tracks). */
export type MapViewDef = { lat: string; lon: string; time?: string; label?: string; subject?: "device" | "other" };
export type GalleryViewDef = { media: string; time?: string };

export type DescriptionInfo = {
  id: string;
  version: number;
  sha256: string;
  title: string;
  description: string | null;
  status: "seed" | "tested" | "verified" | "draft";
  seed: boolean;
  /** Local description from FLOW Identify (ADR 0060), not from the official catalog. */
  local?: boolean;
  verifiedBy: Array<{ by: string; package: string; date: string; appVersion: string | null }>;
  platform: string | null;
  app: { package: string; name: string | null; versions: string[] } | null;
  category: string;
  categoryLabel: string;
  group: string;
  /** Not in the data tree nor in a category or group scope (file system timestamps, ADR 0082). */
  hidden?: boolean;
  sourceKind: string | null;
  pathGlob: string | null;
  fields: FieldInfo[];
  views: { chat?: ChatViewDef; map?: MapViewDef; gallery?: GalleryViewDef; timeline?: string[] } | null;
  timelineFields: string[];
  primaryTime: string | null;
  viewName: string | null;
  count: number;
  parseError: string | null;
  /** Only in the record detail (`ArtifactDetail.description`); not in `meta`. */
  excerpt?: string;
};

export type Group = { key: string; label: string; categories: Array<{ key: string; label: string }> };

export type SkippedDescription = { id: string; requires: number; sha256: string };

/** Skipped descriptions from the meta table (ADR 0078): `skipped_descriptions` of the case file and
 * `sources[].skippedDescriptions` of a case index, each (id, sha256) once, sorted by id – as the server does. */
export function skippedFromMeta(meta: Record<string, string>): SkippedDescription[] {
  const parse = (s: string | undefined): unknown => {
    try {
      return s ? JSON.parse(s) : null;
    } catch {
      return null;
    }
  };
  const lists: unknown[] = [parse(meta.skipped_descriptions)];
  const sources = parse(meta.sources);
  if (Array.isArray(sources)) for (const src of sources) lists.push((src as Record<string, unknown>)?.skippedDescriptions);
  const seen = new Map<string, SkippedDescription>();
  for (const l of lists) {
    if (!Array.isArray(l)) continue;
    for (const d of l as Array<Record<string, unknown>>) {
      if (typeof d?.id !== "string" || typeof d?.sha256 !== "string") continue;
      const key = `${d.id}\u0000${d.sha256}`;
      if (!seen.has(key)) seen.set(key, { id: d.id, requires: Number(d.requires ?? 0), sha256: d.sha256 });
    }
  }
  return [...seen.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)).map(([, v]) => v);
}

export type CaseMeta = {
  name: string;
  path: string;
  /** SHA-256 of the case file; null while the server is still computing it (`caseSha256Pending`). */
  caseSha256: string | null;
  caseSha256Pending?: boolean;
  caseSha256Error?: string | null;
  /** SHA-256 the run report (`run.json`) recorded for the case file; null without a run report. */
  caseSha256Expected?: string | null;
  /** Whether the case file still matches `caseSha256Expected`; null while computing or without a run report. */
  caseSha256Verified?: boolean | null;
  meta: Record<string, string>;
  /** Descriptions the run skipped because they need a newer FLOW (ADR 0078); `requires` 0 = newer schema. */
  skippedDescriptions?: SkippedDescription[];
  /** The full-text index folds German spellings (ß/ss, ä/ae, ö/oe, ü/ue; tokenizer `flown6_fold`):
   *  the highlighting of hits folds the same way (src/fold.ts). Missing = no. */
  ftsFold?: boolean;
  descriptions: DescriptionInfo[];
  groups: Group[];
  totals: { artifacts: number; sourceFiles: number; media: number; errors: number };
  timeMin: number | null;
  timeMax: number | null;
  notes: { available: boolean; readOnly: boolean; persistent: boolean; path: string | null; boundCase: string | null; warning: string | null };
  /** Finding about the case file (damaged, rescued copy, partly readable); absent in the HTML export. */
  caseHealth?: { degraded: boolean; salvaged: boolean; problems: string[]; notes: string[]; message: string | null } | null;
  /** Processing errors from `errors.jsonl` (ADR 0065), fields per canonical-data-layer Q5. */
  problems?: {
    import_error: string | null;
    import_skipped_count: number;
    import_error_samples: { stage: string; kind: string; source: string | null; count: number; example: string }[];
    total: number;
    byKind: Record<string, number>;
    /** Notices of the image access (stage `image`): the evidence was not read completely. */
    imageWarnings?: number;
    imageWarningSamples?: string[];
  } | null;
  image: { available: boolean; path: string | null };
  store: { path: string | null; available: boolean };
  hashset: { count: number; sources: string[] };
  /** Sources of a merged case (`flowN6 merge`); empty for an image. */
  sources?: Array<{ name: string; prefix: string; caseSha256: string; imageKind: string | null; createdAt: string | null }>;
  /** Case with several exhibits (ADR 0033); `sources` are then the exhibits. */
  fall?: { dir: string; id: string; name: string; reference: string | null; exhibits: Array<{ id: string; name: string; case: string; image?: string | null }> } | null;
  author: string;
  mode: "server" | "export";
  session: string;
  version: string;
};

// Wire shape of records and media (ADR 0081): generated from the Rust structs in
// crates/flown6-view/src/api/dto.rs by `cargo test`. Do not edit the generated files; change the
// struct, run `cargo test -p flown6-view --lib export_bindings` and the TypeScript build shows
// every place (views and the sql.js adapter) that has to follow.

/** A medium referenced by a record; `artifactId`/`ts` only in conversation attachments and the gallery. */
export type MediaRef = MediaRefWire & { artifactId?: number; ts?: number | null };

/** One record in a list; `field`/`t` only for timeline events (field and time in ms). */
export type ArtifactRow = ArtifactRowWire & { field?: string; t?: number };

export type ArtifactDetail = ArtifactRow & {
  sourceFile: SourceFile;
  description: DescriptionRef;
  /** `deferred`: not loaded yet (case with exhibits: the image is only opened on request, see `artifactRaw`). */
  raw: { available: boolean; reason?: string; deferred?: boolean; [k: string]: unknown };
  listHits?: ListHit[];
  /** How the description read the file (ADR 0088); null if the case file records nothing for it. */
  extraction?: Extraction | null;
};

/** Relations (ADR 0030): entity and connection of a view excerpt. */
export type RelKind = "message" | "call" | "email" | "uses" | "place" | "owns";
export type RelEntity = {
  /** `person:…`, `tel:…`, `mail:…`, `name:<app>:…`, `geraet[:<source>]` (device), `ort:<cell>` (place). The ID prefixes stay German: curation stored in cases refers to them. */
  id: string;
  type: "person" | "identifier" | "device" | "place";
  /** Person: user (device user) | contact | manual; identifier: tel | mail | name. */
  subtype: string;
  /** From the source (name, spelling, source of the device); empty if the UI names it. */
  label: string;
  /** Own label (curation). */
  customLabel: string | null;
  /** Identifier: name of the person; device user: source of the device. */
  secondary: string | null;
  /** Derived (person, place) – not stated as such in the source. */
  enriched: boolean;
  /** Why in focus: device, user (device user), pinned, marked. */
  focus: string[];
  pinned: boolean;
  note: string;
  weight: number;
  degree: number;
  first: number | null;
  last: number | null;
  /** Person: their identifiers. */
  members: Array<{ id: string; label: string }>;
  /** Identifier: spellings in the sources. */
  variants: string[];
  /** Person: names in the sources. */
  names: string[];
  apps: string[];
  lat: number | null;
  lon: number | null;
  contacts: number;
};
export type RelEdge = {
  a: string;
  b: string;
  kinds: Partial<Record<RelKind, number>>;
  total: number;
  /** Directed count a → b or b → a. */
  forward: number;
  backward: number;
  first: number | null;
  last: number | null;
  threads: number;
  enriched: boolean;
};
export type RelGraph = {
  level: "person" | "identifier";
  nodes: RelEntity[];
  /** All connections among the delivered and the already shown (`have`) entities. */
  edges: RelEdge[];
  entities: number;
  connections: number;
  messages: number;
  /** Total neighbours or search hits. */
  more: number | null;
  /** Path or common neighbours found. */
  found: boolean | null;
};
export type RelRequest = {
  mode?: "focus" | "top" | "neighbors" | "path" | "common" | "nodes" | "search";
  level?: "person" | "identifier";
  /** Time range of the view in milliseconds (UTC), in addition to the global filters. */
  from?: number | null;
  to?: number | null;
  ids?: string[];
  have?: string[];
  limit?: number;
  offset?: number;
  q?: string;
  /** Evidence: only this kind. */
  kind?: RelKind | null;
};
export type RelEvidence = {
  total: number;
  offset: number;
  limit: number;
  /** `dir`: 1 = ids[0] → ids[1], 2 = reverse, 0 = undirected. */
  rows: Array<{ id: number; ts: number | null; kind: RelKind; dir: 0 | 1 | 2; descriptionId: string; thread: string | null; data: Record<string, unknown> }>;
  kinds: Partial<Record<RelKind, number>>;
  threads: Array<{ thread: string; count: number }>;
};
export type RelCuration = {
  entities: Array<{ id: string; label: string | null; focus: "pin" | "exclude" | null; note: string }>;
  /** `target` null = split off from its person. */
  merges: Array<{ member: string; target: string | null }>;
  hidden: Array<{ a: string; b: string }>;
};
export type RelChange =
  | { op: "entity"; id: string; label?: string | null; note?: string; focus?: "pin" | "exclude" | null }
  | { op: "merge"; member: string; target: string }
  | { op: "detach" | "unmerge"; member: string }
  | { op: "hide" | "unhide"; a: string; b: string };

export type FileEntry = {
  name: string;
  path: string;
  kind: "dir" | "file";
  size: number;
  /** Folder: number of files below it. */
  files?: number | null;
  mtime?: number | null;
  ctime?: number | null;
  atime?: number | null;
  btime?: number | null;
  /** File: read in the case; folder: number of files below it that occur in the case. */
  inCase: boolean | number | null;
  sha256?: string | null;
  md5?: string | null;
  records: number;
  media?: string | null;
  mime?: string | null;
  /** The medium has a thumbnail; absent where unknown (HTML export). */
  hasThumb?: boolean;
  /** Versions (ADR 0064): displayed original path, if it differs from `path`. */
  orig?: string;
  /** Kind of the displayed version, if not the current one. */
  state?: VersionState;
  /** Further versions under the same path; of those, the ones differing from the current state. */
  versions?: number;
  differs?: number;
  /** Folder without a currently existing file. */
  deleted?: boolean;
  /** Size from the file system record when the content is lost (deleted, clusters reused). */
  recordedSize?: number;
  /** Only the name is known, or the content was overwritten: there is no hash (not that of an empty file). */
  contentUnknown?: boolean;
  /** Times stored as local wall-clock time without zone (FAT, ZIP DOS times …; ADR 0088), e.g.
   *  `["mtime"]`; absent when all times are UTC or the case predates schema 11. */
  localTimes?: string[];
};
/** A version of a file (ADR 0064). */
export type FileVersionRow = FileEntry & {
  state: VersionState;
  /** State in the file system (`vss-2`, `mft`, `usn` …). */
  source?: string;
  snapshot?: number;
  compare: VersionCompare;
};
/** Counts of the folder filter per subfolder (ADR 0069). `files`: files below the folder. */
export type FolderCounts = {
  parent: string;
  complete: boolean;
  folders: Array<{ name: string; path: string; files: number; n: number }>;
  here: number | null;
};
/** `sort`: order of a folder's files, `name|size|mtime|btime` + `.asc|.desc` (files-04; not for flat lists). */
export type FilesPage = { recursive?: boolean; offset?: number; limit?: number; sort?: string };

export type FileListing = {
  source: "image" | "case";
  dir: string;
  dirs: FileEntry[];
  files: FileEntry[];
  totalFiles: number;
  /** Folder listing: files in and below the folder, counted like the recursive listing. */
  filesBelow?: number;
  truncated: boolean;
  /** Flat list (recursive or search): page from `offset`, no folder rows. */
  flat?: boolean;
  offset?: number;
  imageFiles: number | null;
  caseFiles: number | null;
  /** Preliminary: the case index or the exhibit's image is still being read (asking again later gives the full listing). */
  pending?: boolean;
};

export type ListKind = "hash" | "keyword" | "pdq";
export type ListPolicy = "alert" | "known" | "block";
export type ListInfo = {
  id: number;
  name: string;
  kind: ListKind;
  policy: ListPolicy;
  format: "lines" | "csv" | "nsrl" | "vics";
  source: string | null;
  sourceSha256: string | null;
  entries: number;
  rejected: number;
  status: "new" | "stale" | "matching" | "ready" | "error";
  error: string | null;
  matchedAt: number | null;
  matchedCase: string | null;
  fileHits: number;
  hits: number;
  author: string;
  createdAt: number;
  /** Entries read so far by a running match (NSRL). */
  progress?: number;
};
export type ListHit = { listId: number; name: string; kind: ListKind; policy: ListPolicy; value: string; category: string | null; label: string | null; distance: number | null };
export type ListMatch = {
  value: string;
  category: string | null;
  label: string | null;
  files: number;
  records: number;
  minDistance: number | null;
  samples?: Array<{ id: number; descriptionId: string; title: string | null; ts: number | null; path: string; deleted: boolean }>;
};
export type NewList = { name: string; kind: ListKind; policy: ListPolicy; format?: string; raw?: string; path?: string };
export type ListImport = { list: ListInfo; rejected: number; rejectedSamples: string[] };
export type SimilarityStatus = {
  state: "missing" | "running" | "partial" | "current";
  images: number;
  indexed: number;
  /** Indexed images too uniform for PDQ (quality below 50): PDQ lists and similar images skip them. */
  tooUniform?: number;
  failed: number;
  inCaseFile: boolean;
  canCompute: boolean;
  progress: { done: number; total: number } | null;
};
export type CopyLocation = { id: number; descriptionId: string; title: string | null; field: string; path: string; ts: number | null; deleted: boolean; /** Stable key: opens the record via `#r=`. */ recordKey?: string | null; /** Local wall-clock times and the field `ts` comes from, for [`recordTime`]. */ localTimes?: string[]; tsField?: string };
export type SimilarImage = { sha256: string; distance: number; colorDistance: number | null; level: "strict" | "normal" | "similar"; locations: number; hasThumb: boolean; blocked: boolean };
export type Copies = { sha256: string; locations: CopyLocation[]; locationsTotal: number; nearlySame: SimilarImage[]; similar: SimilarImage[]; indexed: boolean; tooUniform?: boolean; index: number };

/** A run that creates the embeddings from FLOW Explore (`phase`: `probe` while the service is asked how it works, then `embed-text` or `embed-images`). */
export type EmbedJob = { state: "running" | "done" | "failed" | "cancelled"; phase: string; done: number; total: number; error?: string; summary?: { textsNew: number; imagesNew: number; reused: number; errors: number; imagesNote?: string | null; firstError?: string | null } };
export type EmbedStatus = { available: boolean; configured: boolean; model?: { model: string; dimensions: number; format: string } | null; counts?: { texts: number; images: number; records: number }; job?: EmbedJob | null } & EmbedService;
/** A cloud embedding service needs the consent of the settings and of the case (ADR 0080). */
export type EmbedService = { cloudHosts?: string[]; missingConsent?: string[]; caseMissingConsent?: string[] };
/** Verification jobs of FLOW Explore (opt-in, in the background): exhibits against their run
 *  reports, the media store against the SHA-256 names, the portable package against SHA256SUMS.txt. */
export type VerifyKind = "exhibits" | "media" | "package";
export type VerifyExhibit = { id: string; name: string; case: string; expected: string | null; actual: string | null; status: "ok" | "mismatch" | "missing" | "noRunReport" | "error"; error?: string };
export type VerifyJob = {
  kind: VerifyKind;
  state: "running" | "done" | "failed" | "cancelled";
  author: string;
  startedAt: number;
  finishedAt: number | null;
  done: number;
  total: number;
  bytes: number;
  totalBytes?: number;
  damagedCount?: number;
  current: string | null;
  error: string | null;
  result:
    | null
    | {
        ok?: boolean;
        /** exhibits */
        items?: VerifyExhibit[];
        differing?: string[];
        unchecked?: number;
        /** media */
        checked?: number;
        damaged?: Array<{ sha256: string; file: string; inZip: boolean; problem: string }>;
        damagedCount?: number;
        unexpected?: string[];
        notInStore?: number;
        /** Folders and files of the media store that could not be read ("path: reason", capped). */
        unreadable?: string[];
        unreadableCount?: number;
        /** package */
        root?: string;
        files?: number;
        mismatched?: string[];
        missing?: string[];
        notesChanged?: string[];
        invalidLines?: string[];
        /** files the checksum file does not list (a warning) */
        unlisted?: string[];
      };
};
export type VerifyStatus = { jobs: Record<VerifyKind, VerifyJob | null>; available: { exhibits: boolean; media: boolean; package: string | null } };
/** `score`: cosine similarity (−1 … 1); `ts` in ms. */
export type EmbedHit = { score: number; kind: "text" | "image"; recordKey: string; id: number; descriptionId: string; ts: number | null; summary: string; mediaSha256: string | null; /** Local wall-clock times and the field `ts` comes from, for [`recordTime`]. */ localTimes?: string[]; tsField?: string };

/** Removing a tag failed because comments hang on the assignment (ADR 0046): `targets` targets with
 *  `comments` comments in total. Call again with `deleteComments` if they should go too. */
/** Error answer of the server with its HTTP status and, if sent, its `code` (canonical-data-layer §6). */
export class ApiError extends Error {
  constructor(message: string, readonly status: number, readonly code?: string) {
    super(message);
    this.name = "ApiError";
  }
}

/** What setting or removing a tag changed: every target (`all`), otherwise the targets named
 *  (with the duplicates the change included). */
export type TagChanged = { all: boolean; changed: string[] | null };

export class CommentLossError extends Error {
  constructor(message: string, readonly targets: number, readonly comments: number) {
    super(message);
    this.name = "CommentLossError";
  }
}

/** Deleting a tag that is still assigned (annotate-09): `assignments` assignments and `comments`
 *  comments on `targets` records go with it. Repeat with confirmation. */
export class TagInUseError extends CommentLossError {
  constructor(message: string, readonly assignments: number, targets: number, comments: number) {
    super(message, targets, comments);
    this.name = "TagInUseError";
  }
}

/** Tagging all hits of a list filter on the server (`/api/annotate/query`): counted first
 *  (`ready` with the exact numbers to confirm), then written in chunks (`running`, `done` of
 *  `total`). `total` = `hits` (rows of the list) + `duplicates` (merged behind them). */
export type QueryTagJob = {
  id: number;
  /** `undo`: reverting a run (`undoOf`), with `changed` = reverted and `skipped` = changed since. */
  kind?: "tag" | "undo";
  undoOf?: number | null;
  /** The run in the sidecar once the job writes; what "Undo" refers to. */
  run?: number | null;
  skipped?: number;
  state: "counting" | "ready" | "running" | "done" | "cancelled" | "failed";
  tagId: number | null;
  tag: string;
  on: boolean;
  comment: boolean;
  query: string;
  total: number | null;
  hits: number | null;
  duplicates: number | null;
  /** Removing: records with comments on the assignment and those comments (they go along). */
  commentLoss: { targets: number; comments: number } | null;
  done: number;
  changed: number;
  comments: number;
  error: string | null;
};

/** A run of tagging all hits (or its undo) as kept in the sidecar (`/api/annotate/runs`). */
export type TagRun = {
  id: number;
  kind: "tag" | "undo";
  undoOf: number | null;
  author: string;
  at: number;
  endedAt: number | null;
  /** `interrupted`: the process that wrote it ended. */
  state: "running" | "done" | "cancelled" | "failed" | "interrupted";
  tagId: number;
  tag: string;
  tagExists: boolean;
  on: boolean;
  comment: string | null;
  query: string;
  total: number;
  hits: number;
  duplicates: number;
  done: number;
  changed: number;
  comments: number;
  skipped: number;
  /** Records with a change kept for undo. */
  items: number;
  undo: { run: number; by: string; at: number; endedAt: number | null; state: "running" | "partial" | "undone"; done: number; skipped: number } | null;
  undoable: boolean;
  blocked: "undo" | "running" | "undoing" | "undone" | "tagDeleted" | "empty" | null;
};

/** Display of a category in the report. */
export type ReportDisplay = "list" | "chat" | "thumbs";
/** `author`: who created the report; absent in responses from older servers. */
export type Report = { id: number; title: string; author?: string; createdAt: number; tagIds: number[]; formats: string[] };
export type MapStatus = {
  local: import("../map/style").LocalMap | null;
  configured?: string | null;
  persistent: boolean;
  online: { provider: "osm"; maxZoom: number };
  /** The online map is switched off on this machine (G13): entry hidden, nothing is probed. */
  neverOnline?: boolean;
};

export type Unblur = { all: boolean; images: string[] };

export type Query = Record<string, string | number | undefined | null>;
export type Page<R> = { total: number; offset: number; limit?: number; hasMore?: boolean; rows: R[] };

/** Read queries take an `AbortSignal`: if a query is replaced by a new one, the client aborts
 *  it and the server stops it (ADR 0013). sql.js ignores it. */
export interface DataAdapter {
  readonly mode: "server" | "export";
  /** Sidecar writes possible (not in the HTML export). */
  readonly readOnly: boolean;
  meta(): Promise<CaseMeta>;
  /** Counts per description; `deleted` = of those, deleted (recovered) records. */
  /** `kinds`: records per file kind of the medium (subcategories of "Media" and "Documents", across all
   *  descriptions); `groups`: total records of these two groups. */
  tree(q: Query, signal?: AbortSignal): Promise<{ items: Array<{ descriptionId: string; count: number; deleted: number; alerts?: number; duplicates?: number }>; kinds?: Record<string, number>; groups?: Record<string, number> }>;
  artifacts(q: Query, signal?: AbortSignal): Promise<Page<ArtifactRow>>;
  /** Records the list folds away under `q` ("each file once", duplicate groups): `folded` = count
   *  without folding minus the list's total; null when it cannot be told. */
  folded?(q: Query, signal?: AbortSignal): Promise<{ folded: number | null; total?: number }>;
  histogram(q: Query, signal?: AbortSignal): Promise<Histogram>;
  /** Values of a column (`column=d.<field>` or `c.<f1>|<f2>`) in the selection with counts; `values`
   *  is null when there are more than 25 or the selection is too large to count. */
  values(q: Query, signal?: AbortSignal): Promise<ColumnValues>;
  /** Details of one record; `signal` aborts it when another record is chosen meanwhile (paging with the arrow keys). */
  artifact(id: number, signal?: AbortSignal): Promise<ArtifactDetail>;
  /** Raw data of the source row when the detail has it `deferred`. */
  /** Embeddings of the case (ADR 0080): are there any, of which model. Missing in the HTML export. */
  embedStatus?(): Promise<EmbedStatus>;
  /** Creates or completes the embeddings of the open case in the background; `redo` throws away what is there. */
  embedRun?(redo?: boolean): Promise<EmbedJob>;
  /** Has another program changed the open case folder (exhibits added or removed, index replaced)?
   *  `changed`: the reason, `null` if not (server only). */
  caseChanged?(): Promise<{ changed: string | null; path: string | null }>;
  /** Verification jobs (server only). */
  verifyStatus?(): Promise<VerifyStatus>;
  verifyStart?(kind: VerifyKind): Promise<VerifyJob>;
  verifyCancel?(kind: VerifyKind): Promise<void>;
  embedCancel?(): Promise<void>;
  /** Consent of this case for the cloud embedding service (texts, preview images, search texts). */
  embedConsent?(on: boolean): Promise<EmbedService>;
  /** Records closest in meaning to a text (needs the embedding service). */
  embedSearch?(q: string, kind: "" | "text" | "image", limit?: number, signal?: AbortSignal): Promise<{ hits: EmbedHit[] }>;
  /** Records similar to one record, from the stored vectors alone. */
  embedSimilar?(recordKey: string, kind: "" | "text" | "image", limit?: number, signal?: AbortSignal): Promise<{ hits: EmbedHit[] }>;
  /** Row of the record with this stable key, or null: what a link to a record points to. */
  recordByKey(key: string): Promise<number | null>;
  artifactRaw?(id: number, signal?: AbortSignal): Promise<ArtifactDetail["raw"]>;
  /** A OneNote section or table of contents of the image read into pages (ADR 0092); server only. */
  oneNote?(path: string, signal?: AbortSignal): Promise<OneNoteDoc>;
  /** The other records of the duplicate group of `id` (ADR 0072), representative first. */
  duplicates(id: number, signal?: AbortSignal): Promise<{ rows: ArtifactRow[]; hasMore: boolean }>;
  threads(q: Query, signal?: AbortSignal): Promise<Page<ThreadRow> & { all: number; messages: number; histogram: Histogram }>;
  thread(key: string, signal?: AbortSignal): Promise<ThreadRow>;
  /** Messages of a conversation, paged and newest first. */
  /** `around`: artifact ID; the page then contains that message (`offset` moves, `focus` = the ID, null if not in the conversation).
   *  `at`: time in ms; the page with the oldest message at or after it (after the newest message: the newest), `focus` = its ID. */
  messages(key: string, page: { offset?: number; limit?: number; around?: number; at?: number }, signal?: AbortSignal): Promise<{ messages: ArtifactRow[]; total: number; offset: number; limit: number; hasMore: boolean; focus?: number | null }>;
  /** Attachments of a conversation, newest first like the history; `offset`/`limit` count the messages with media
   *  (`messages` of them in all). */
  attachments(key: string, page: { offset?: number; limit?: number }, signal?: AbortSignal): Promise<{ attachments: MediaRef[]; messages: number; offset: number; limit: number; hasMore: boolean }>;
  /** Map points; `bbox` (`west,south,east,north`) and `cell` (degrees) narrow the answer to the
   *  shown area and set the grid of a truncated answer. */
  locations(q: Query, signal?: AbortSignal): Promise<GeoPoints>;
  /** Position of record `id` in the list of `q` (orders by time only); null if unknown. Server only. */
  position?(q: Query, id: number, signal?: AbortSignal): Promise<number | null>;
  /** Base maps (ADR 0070): local detail map and online map; server only. */
  mapStatus?(): Promise<MapStatus>;
  /** Sets the `.pmtiles` file of the detail map (`null` removes it). */
  setMapFile?(path: string | null): Promise<MapStatus>;
  /** Switches the online map off (`true`) or on again (only at this computer). */
  setNeverOnline?(on: boolean): Promise<MapStatus>;
  /** Whether the online map can be reached; asks the tile server only when called. */
  mapOnline?(): Promise<{ osm: boolean; error?: string | null }>;
  events(q: Query, signal?: AbortSignal): Promise<Page<ArtifactRow>>;
  lanes(q: Query, signal?: AbortSignal): Promise<Lanes>;
  timeline(q: Query, signal?: AbortSignal): Promise<TimelineCounts>;
  tags(): Promise<{ tags: Tag[] }>;
  createTag(name: string, color: string): Promise<Tag>;
  /** Deleting a tag that is still assigned fails with {@link TagInUseError} (naming its assignments
   *  and comments), unless `confirmed` (annotate-09). An unused tag is deleted at once. */
  deleteTag(id: number, confirmed?: boolean): Promise<void>;
  /** Renames and/or recolours a tag (logged); not in the HTML export. */
  updateTag?(id: number, change: { name?: string; color?: string }): Promise<Tag>;
  /** Answers which targets changed, so that undoing leaves earlier assignments alone. */
  /** Removing with comments on the assignment fails with {@link CommentLossError}, unless `deleteComments`. */
  /** `duplicates`: also for the other records of the duplicate groups of the targets (ADR 0072). */
  setTag(targets: string[], tagId: number, on: boolean, deleteComments?: boolean, duplicates?: boolean): Promise<TagChanged>;
  notes(target: string): Promise<{ notes: Note[] }>;
  addNote(target: string, text: string, tagId?: number): Promise<Note>;
  /** The same comment on several targets in one request (multi-selection). */
  addNotes(targets: string[], text: string, tagId?: number): Promise<{ added: number }>;
  /** Tag all hits of the filter `q` (server only; missing in the HTML export): counts them in the
   *  background. Without `tagId` and with `text`: the comment tag. */
  annotateQuery?(q: Query, action: { tagId?: number; on: boolean; text?: string }): Promise<QueryTagJob>;
  annotateJob?(id: number): Promise<QueryTagJob>;
  /** The caller's latest job (also after a reload), or null. */
  annotateCurrent?(): Promise<{ job: QueryTagJob | null }>;
  /** Writes a counted job; removing with comments on the assignments fails with {@link CommentLossError} unless `deleteComments`. */
  annotateStart?(id: number, deleteComments?: boolean): Promise<QueryTagJob>;
  annotateCancel?(id: number): Promise<QueryTagJob>;
  /** Recent runs of tagging all hits, newest first, with their undo state. */
  annotateRuns?(limit?: number, before?: number): Promise<{ runs: TagRun[] }>;
  /** Reverts the changes of a run in the background (a job like `annotateQuery`). */
  annotateUndo?(run: number): Promise<QueryTagJob>;
  deleteNote(id: number): Promise<void>;
  setBookmark(target: string, on: boolean): Promise<void>;
  unblur(): Promise<Unblur>;
  setUnblur(change: { all?: boolean; image?: string; on?: boolean }): Promise<Unblur>;
  reports(): Promise<{ reports: Report[] }>;
  /** `comments`: the examiner comments on the reported assignments (default: included). */
  createReport(tagIds: number[], formats: string[], provenance: boolean, options?: { display?: Record<string, ReportDisplay>; limit?: number; labels?: Record<string, string>; lang?: string; comments?: boolean }): Promise<ReportCreated>;
  /** Records carrying the tag per description, as the report counts them (outline preview); server only. */
  reportOutline?(tagId: number): Promise<{ items: Array<{ descriptionId: string; count: number }> }>;
  deleteReport(id: number): Promise<void>;
  reportUrl(id: number, format: string): string;
  /** Activity log of the sidecar (newest first). */
  activity(limit?: number, before?: number): Promise<{ activity: Activity[] }>;
  /** The log with the per-record entries of bulk runs folded into their headline entry
   *  (target `run:<id>`); `runs` describes the runs on the page. */
  activityGrouped?(limit?: number, before?: number): Promise<{ activity: Activity[]; runs: Record<string, TagRun> }>;
  /** The entries of one bulk run, oldest first, after entry `after`. */
  activityRun?(run: number, after?: number, limit?: number): Promise<{ activity: Activity[]; run: TagRun }>;
  /** Address of the whole log as CSV, streamed by the server. */
  activityCsvUrl?(): string;
  /** File system: folder `dir` (live with an image, otherwise from the paths in the case file); `q` searches the path. */
  /** Folder contents; with `q` or `recursive` all files below it, flat and paged. */
  files(dir: string, q?: string, page?: FilesPage, signal?: AbortSignal): Promise<FileListing>;
  /** All versions of the file with original path `path` (ADR 0064). */
  fileVersions(path: string): Promise<{ path: string; versions: FileVersionRow[] }>;
  /** Folder filter (ADR 0069): matching records (filters `q`) per subfolder of `parent` and
   *  directly in it; `complete: false` if the time budget ran out. */
  folderCounts(parent: string, q: Query, signal?: AbortSignal): Promise<FolderCounts>;
  fileContentUrl(path: string): string;
  /** Builds the relation facts of the filters `q` in the background (G11); server only. */
  warmRelations?(q: Query): Promise<void>;
  /** Relations (ADR 0030): excerpt of the graph under the filters `q`. */
  relations(q: Query, r: RelRequest, signal?: AbortSignal): Promise<RelGraph>;
  /** Records behind the connection `r.ids[0]` ↔ `r.ids[1]`, paged. */
  relationEvidence(q: Query, r: RelRequest, signal?: AbortSignal): Promise<RelEvidence>;
  /** Curation of the relations; changes only in the viewer (sidecar + activity log). */
  relationCuration(): Promise<RelCuration>;
  curateRelation(change: RelChange): Promise<RelCuration>;
  /** List matching (ADR 0019); empty and read-only in the HTML export. */
  lists(): Promise<{ lists: ListInfo[]; caseSha256?: string | null }>;
  createList(l: NewList): Promise<ListImport>;
  updateList(id: number, change: { name: string; policy?: ListPolicy }): Promise<ListInfo>;
  deleteList(id: number): Promise<void>;
  replaceListEntries(id: number, src: { raw?: string; path?: string; format?: string }): Promise<{ rejected: number; rejectedSamples: string[] }>;
  matchList(id: number): Promise<void>;
  listMatches(id: number, limit?: number): Promise<{ list: ListInfo; matches: ListMatch[]; truncated: boolean }>;
  /** Similarity index (PDQ) and copy list of a medium. */
  similarity(): Promise<SimilarityStatus>;
  computeSimilarity(): Promise<void>;
  copies(sha256: string): Promise<Copies>;
  /** Size of the gallery stacks across the whole selection (filters of `q`): number of records per key. */
  stackCounts(q: Query, mode: "identical" | "strict" | "normal", keys: string[], signal?: AbortSignal): Promise<{ counts: Record<string, number> }>;
  /** Download a CSV of the filtered rows. */
  downloadCsv(q: Query, columns: Array<{ key: string; label: string }>): Promise<void>;
  /** URL of the original or null (then hash and path only). */
  mediaUrl(m: MediaRef): string | null;
  /** URL that downloads the original as `name` (`/media/<sha>?download=1&name=…`, decision D7b);
   *  without it the `download` attribute of the link names the file. */
  mediaDownloadUrl?(m: MediaRef, name: string): string | null;
  /** URL of the thumbnail (JPEG from `media.thumb`) or null. */
  thumbUrl(m: MediaRef): Promise<string | null>;
  /** Still `index` of the filmstrip (JPEG); null without a filmstrip or when blocked. */
  frameUrl(m: MediaRef, index: number): Promise<string | null>;
  /**
   * Counterpart to `thumbUrl` (without `index`) or `frameUrl` (with `index`): the component no longer
   * shows the URL. Only the HTML export needs this (blob: URLs hold memory until they are
   * released); call exactly once per call of `thumbUrl`/`frameUrl` with the same medium. Without
   * releasing, the URL stays valid until the page is closed.
   */
  releaseThumb?(m: MediaRef, index?: number): void;
}

/** Result of creating a report. With characters no installed font covers (ADR 0068 addendum):
 *  how many, up to 12 of them, and the same as code points (`U+8BC1, …`). */
export type ReportCreated = { id: number; uncoveredChars?: number; uncoveredSample?: string; uncoveredCodePoints?: string };

/** A paragraph of a OneNote page: text, last change (Unix seconds) and author. */
export type OneNoteParagraph = { text: string; modified: number | null; author: string | null };
/** A page of a OneNote section (ADR 0092). `linked: false`: the section no longer lists it. */
export type OneNotePage = {
  number: number;
  id: string;
  title: string | null;
  level: number | null;
  created: number | null;
  /** Set if `created` is not stored for the page but taken from its paragraphs. */
  createdSource?: string | null;
  modified: number | null;
  /** Set if `modified` is not the time stored for the page but a paragraph's. */
  modifiedSource?: string | null;
  /** The stored change time, if a paragraph changed later. */
  modifiedStored?: number | null;
  authors: string[];
  linked: boolean;
  paragraphs: OneNoteParagraph[];
  titleLines: string[];
  links: string[];
  /** Indexes into `OneNoteDoc.files`. */
  files: number[];
  /** Text only earlier revisions or page versions hold. */
  history: OneNoteParagraph[];
  revisions: number;
};
export type OneNoteFile = {
  name: string | null;
  extension: string | null;
  reference: string;
  storage: "inline" | "external" | "missing";
  offset: number | null;
  size: number | null;
  page: number | null;
  picture: boolean;
};
/** `/api/files/onenote`: the plain model of a `.one` or `.onetoc2`. */
export type OneNoteDoc = {
  kind: "section" | "toc";
  fileGuid: string;
  ancestorGuid: string | null;
  fileVersion: string;
  generation: number;
  writers: number[];
  expectedLen: number;
  len: number;
  encrypted: boolean;
  pages: OneNotePage[];
  sections: Array<{ name: string; fileGuid: string | null; order: number | null; current: boolean }>;
  files: OneNoteFile[];
  earlierTitles: string[];
  warnings: string[];
  /** Per file: path under `[onenote]/<path of the section>/`, null if its content is not in the file. */
  filePaths: Array<string | null>;
};
