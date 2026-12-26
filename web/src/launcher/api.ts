import { createContext } from "preact";
import { useContext } from "react";
import { ApiError } from "../adapter/types";
import { apiRequest, type RequestOptions } from "../adapter/request";
// Entry pages of the four programs: interface to `/api/launcher/*` (not in the HTML export).

/** `server`: entry page of a case server in the browser (ADR 0079). */
export type AppName = "viewer" | "processing" | "analyse" | "flow" | "imager" | "server";

export interface LauncherStatus {
  app: AppName;
  /** Shared by all programs; null as long as never chosen. */
  settings: { lang: string | null; theme: string | null; design?: string | null; density?: string | null; view?: string | null; style?: string | null; seeds?: string | null; zone?: string | null };
  open: { path: string; name: string; image: string | null } | null;
  /** Case index built in the background after opening (FLOW Explore only). */
  indexBuild?: IndexBuild | null;
  catalog: {
    path: string | null;
    descriptions?: number;
    version?: string;
    platforms?: Array<{ id: string; count: number }>;
    error?: string;
  };
  recent: RecentCase[];
  running: number[];
  /** Image the program was started with (`--image`), e.g. FLOW Identify from FLOW. */
  startImage?: string | null;
  home: string;
  defaultCaseDir: string;
  sep: string;
  roots: Array<{ label: string; path: string; mounted?: boolean }>;
  /** Set when the page comes from a case server: who is signed in. */
  server?: { user: ServerUser; name: string; readOnly?: boolean } | null;
}

/** `/api/launcher/status?light=1`: the part of the status a page needs to boot. */
export type LauncherBootStatus = Pick<LauncherStatus, "app" | "settings" | "open" | "indexBuild" | "running" | "startImage" | "server">;

/** Case index built in the background while FLOW Explore is open (`/api/launcher/index-build`). */
export interface IndexBuild {
  case: string;
  name: string;
  mode: "create" | "append" | "rebuild";
  reason: string;
  state: "running" | "ready" | "failed" | "cancelled";
  step: string;
  error: string | null;
  /** The previous index is shown meanwhile; the new one applies after "Load now". */
  stale: boolean;
  seconds: number;
  warnings: string[];
}

/**
 * Case index update started from FLOW's case list (exhibit added or removed, index update): runs in
 * the background, `GET /api/launcher/fall/jobs/{id}` reports it. Same fields as {@link IndexBuild}.
 */
export interface FallJob extends Omit<IndexBuild, "mode"> {
  id: number;
  op: "add" | "remove" | "index";
  mode: IndexBuild["mode"] | "fresh";
  /** Report of the build once it is ready (`mode`, `added`, `artifacts`, …). */
  report: { mode: string; added: string[]; artifacts: number; addedArtifacts: number; seconds: number } | null;
  finishedMs: number | null;
}

/** Limit of concurrent FLOW Process runs on this computer (`/api/launcher/processing-settings`). */
export interface ProcessingSettings {
  /** Chosen by the user; `null`: the organisation's default or automatic applies. */
  parallelRuns: number | "auto" | null;
  /** Default of the organisation (`flown6-defaults.json`). */
  default: number | "auto" | null;
  /** What "automatic" means on this computer. */
  auto: number;
  effective: number;
  /** Node in network mode: its slots apply instead (0 = not a node). */
  network: number;
  max: number;
  cores: number;
  threads: number;
  memAvailable: number | null;
}

export interface RecentCase {
  path: string;
  name: string;
  image: string | null;
  openedMs: number;
  exists: boolean;
  summary: { artifacts: number | null; image: string | null; createdAt: string | null } | null;
}

export type EntryKind = "image" | "backup" | "case" | "casedir" | "fall" | "keystore" | "keychain" | null;

/** A FLOW Explore window started from FLOW that could not open its case (reported once). */
export interface ViewerFailure {
  id: number;
  case: string;
  error: string;
  atMs: number;
}

export interface FsEntry {
  name: string;
  path: string;
  dir: boolean;
  size: number | null;
  kind: EntryKind;
}

export interface FsListing {
  path: string;
  parent: string | null;
  entries: FsEntry[];
  truncated: boolean;
  /** Path of the file when a file path was asked for: its folder is listed, the file is marked. */
  selected?: string | null;
}

export type KeyKind = "keystore" | "keychain";

export type HashAlgo = "sha256" | "md5" | "sha1";

export interface RunRequest {
  image: string;
  /** Quick preview (ADR 0061): process volumes/selections directly, without an acquisition. */
  preview?: SelectPart[];
  outDir: string;
  catalog?: string;
  platforms: string[];
  /** Hash algorithms per file; SHA-256 is always included. */
  hashes: HashAlgo[];
  extractMedia: boolean;
  /** Largest media file for the case folder in MB; unset 50, `0` = no limit. */
  maxMediaMb?: number;
  /** Search unallocated space for files (carving); disk images only. */
  carve?: boolean;
  /** Also deliver incomplete files when carving. */
  carveFragments?: boolean;
  /** Generate thumbnails for documents (first page); default: on. */
  docPreviews?: boolean;
  /** Full-text search finds German spelling variants of each other (Grüße, Grüsse, Gruesse;
   *  tokenizer `flown6_fold`); default off. Into a case it switches the case's setting on too. */
  ftsFold?: boolean;
  /** Also load local descriptions of FLOW Identify that are not verified yet (status `pending`, ADR 0060). */
  localPending?: boolean;
  overwrite?: boolean;
  /** With `overwrite`: also replace a case made from a different image (asked after `different_image`). */
  replaceDifferentImage?: boolean;
  /** Hash the whole image and compare with the hashes an E01/AFF4 container stores; default off. */
  verifyStoredHashes?: boolean;
  keyFiles?: Array<{ kind: KeyKind; path: string }>;
  /** Keys for encrypted volumes (`password:…`, `recovery:…`, …); not stored. */
  unlock?: string[];
  /** As an exhibit into a case (ADR 0033); `outDir` then does not apply. */
  fall?: FallTarget;
  /** Portable case directly from Processing (ADR 0032). */
  portable?: PortableTarget;
  /** Priority in a node's queue (ADR 0034). */
  priority?: Priority;
  /** AI enrichment after the run (ADR 0071); missing = setting of the AI services. */
  enrich?: boolean;
  /** Cloud services of the enrichment the person was shown and approved for this case (ADR 0071). The
   *  computer that runs the job sends nothing if it is set up with another one. */
  enrichCloudHosts?: string[];
  /** Embeddings for search by meaning after the run (ADR 0080); missing = setting of the AI services. */
  embed?: boolean;
  /** Like `enrichCloudHosts` for the embedding service. */
  embedCloudHosts?: string[];
}

/** One exhibit of a batch: image and what belongs to it alone. */
export interface BatchExhibit {
  image: string;
  /** Empty = next free identifier (A1, A2 …). */
  exhibitId?: string;
  exhibitName?: string;
  unlock?: string[];
  keyFiles?: Array<{ kind: KeyKind; path: string }>;
  /** Platforms of this exhibit; missing = those of the batch. */
  platforms?: string[];
}

/** Several exhibits into one case at once: the options apply to all, the case is created first,
 *  the runs go one after another and the case index is built once at the end. */
export interface BatchRequest extends Omit<RunRequest, "image" | "outDir" | "fall" | "portable" | "overwrite" | "replaceDifferentImage" | "keyFiles" | "unlock" | "preview"> {
  fall: { dir: string; create?: boolean; name?: string; reference?: string; caseNode?: { id: string; name: string }; allowSameImage?: boolean };
  exhibits: BatchExhibit[];
  /** One after another (default) or all at once. */
  sequential?: boolean;
}

export interface BatchJob {
  id: number;
  exhibitId: string;
  exhibitName: string;
  status: JobState["status"];
  image: string;
  phase?: string;
  step?: string | null;
  percent?: number | null;
  artifacts?: number | null;
  error?: string | null;
  lastLog?: string | null;
  startedMs?: number | null;
  finishedMs?: number | null;
  /** Notices of the image access of a finished run (`run.json` › `image.warnings`). */
  imageWarnings?: string[] | null;
  /** Files read from the image (0: nothing could be read). */
  imageFiles?: number | null;
}

export interface BatchState {
  id: string;
  fall: string;
  name: string;
  jobs: BatchJob[];
  /** The case index, built once after the last exhibit. `caseNode`: another computer keeps it. */
  index: { state: "waiting" | "running" | "done" | "failed" | "caseNode"; step: string; error: string | null; report: { mode: string; artifacts: number; seconds: number; warnings: string[] } | null };
  done: boolean;
}

/** Portable case from Processing: `also` = additionally in `dir`; `only` = the case is created
 *  directly in the package folder `dir` (target folder or case folder lies inside it). */
export interface PortableTarget {
  mode: "also" | "only";
  dir: string;
  /** Largest media file in the package (`also`); `0` = all. With `only`, the Processing limit applies. */
  maxMediaMb?: number;
  viewer: boolean;
  webview2?: boolean;
  /** Media as uncompressed `case.media.zip` (ADR 0036); default `true`. */
  mediaZip?: boolean;
}

/** Target "case" in Processing: new or existing case folder, ID and label of the exhibit. */
export interface FallTarget {
  dir: string;
  create: boolean;
  name?: string;
  reference?: string;
  exhibitId?: string;
  exhibitName?: string;
  /** New case in network mode: case node that keeps the case index and notes (ADR 0034). */
  caseNode?: { id: string; name: string };
  /** Add the image although an exhibit of the case comes from it (after the `same_image` answer). */
  allowSameImage?: boolean;
}

/** Exhibit of a case in FLOW's list. */
export interface FallExhibit {
  id: string;
  name: string;
  case: string;
  image: string | null;
  exists: boolean;
  artifacts: number | null;
}

/** Case with several exhibits (`fall.json`, ADR 0033). */
export interface FallInfo {
  id: string;
  name: string;
  reference: string | null;
  exhibits: FallExhibit[];
  artifacts: number;
  index: { state: "fresh" | "append" | "rebuild"; pending?: number; reason?: string };
  nextId: string;
  /** Network mode (ADR 0034): case node, queued exhibits, path on the share. */
  caseNode?: { id: string; name: string; sinceMs: number } | null;
  pending?: Array<{ id: string; name: string; error?: string | null }>;
  share?: string | null;
  /** Optional content index for the content filter (ADR 0067); off by default. */
  contentIndex?: { on: boolean; state: "off" | "building" | "ready" | "missing" | "error"; progress?: string | null; error?: string | null };
  /** Full-text search folds German spellings (`fall.json` `ftsFold`); applied by the next index build. */
  ftsFold?: boolean;
  /** Latest index update of this case from the case list (running, or finished within the hour). */
  indexJob?: FallJob | null;
}

/** Job "Create portable case"; `case` is the target folder. */
export type PortableJob = Omit<JobState, "summary"> & { summary: PortableReport | null };

/** Key figures of a case for "Create portable case" (ADR 0032). */
export interface PortableInfo {
  mediaTotal: number;
  mediaBytes: number;
  mediaInStore: number;
  notes: boolean;
  image: string | null;
  imageExists: boolean;
  viewer: string | null;
  webview2: boolean;
  /** Case with exhibits (ADR 0033): name; media per exhibit in `exhibits`. */
  fall?: string;
  exhibits?: PortableExhibitInfo[];
}

export interface PortableExhibitInfo {
  id: string;
  name: string;
  mediaTotal: number;
  mediaBytes: number;
  mediaInStore: number;
  image: string | null;
  imageExists: boolean;
}

export interface PortableRequest {
  case: string;
  outDir: string;
  image?: string | null;
  /** Largest media file in MB; `0` = all media. */
  maxMediaMb: number;
  notes: boolean;
  /** Include the entries of imported lists along with the notes. */
  listEntries: boolean;
  viewer: boolean;
  webview2: boolean;
  /** Media as uncompressed `case.media.zip` (ADR 0036); `false` = folder `case.media/`. */
  mediaZip: boolean;
  /** Map extract around the locations from the detail map of the settings (ADR 0070). */
  map?: boolean;
  /** Keys for an encrypted image; not stored. */
  unlock?: string[];
  /** Case with exhibits: image per exhibit; `image`/`unlock` then do not apply. */
  images?: Array<{ exhibit: string; image: string; unlock: string[] }>;
}

export interface PortableReport {
  out: string;
  caseDb: string;
  caseSha256: string;
  media: { total: number; included: number; fromStore: number; fromImage: number; bytes: number; tooLarge: number; missing: number; blocked: number; damaged: number };
  imageUsed: boolean;
  notesIncluded: boolean;
  listEntriesIncluded: boolean;
  viewer: string | null;
  webview2Included: boolean;
  /** Media in the package as `case.media.zip` (ADR 0036). */
  mediaZip: boolean;
  manifest: string;
  files: number;
  bytes: number;
  warnings: string[];
  /** Case with exhibits (ADR 0033). */
  /** Map extract around the locations (ADR 0070). */
  map?: { file: string; tiles: number; bytes: number; maxZoom: number; areas: number };
  fall?: { name: string; reference: string | null; indexCopied: boolean; exhibits: Array<{ id: string; name: string; caseDb: string; caseSha256: string; media: PortableReport["media"]; imageUsed: boolean }> };
}

/** A detected encrypted volume (BitLocker, LUKS, CoreStorage; ADR 0023). */
export interface EncryptedVolume {
  scheme: "bitlocker" | "luks1" | "luks2" | "corestorage" | string;
  name: string;
  /** `p1`, `p2`, … or `whole`. */
  location: string;
  label: string;
  start: number;
  len: number;
  cipher?: string;
  /** `password`, `recovery`, `startup-key`, `tpm`, `tpm-pin`, `clear-key`, … */
  protectors: string[];
  id?: string;
  supported: boolean;
  unlocked: boolean;
  unlockedWith?: string;
  error?: string;
}

/** An operating system detected in the image (`flowN6 detect`). */
export interface DetectedSystem {
  platform: string;
  name: string | null;
  /** Folder in the image (`""` = root), e.g. partitions. */
  roots: string[];
  evidence: string[];
}

export interface DetectResult {
  image: string;
  kind: string;
  files: number;
  systems: DetectedSystem[];
  /** Keystore/keychain files next to the image, matching the detected platforms. */
  keyFiles: Array<{ kind: KeyKind; path: string; size: number }>;
  warnings: string[];
  /** Encrypted volumes with unlock status. */
  encrypted?: EncryptedVolume[];
  /** Without a (matching) key nothing is readable. */
  locked?: boolean;
  /** Disk image with file systems of its own: only then can carving find anything. */
  carvable?: boolean;
  message?: string;
}

export interface RunSummary {
  totals: {
    descriptions_checked: number;
    descriptions_hit: number;
    files_matched: number;
    artifacts: number;
    conversion_errors: number;
    file_errors: number;
    uncovered_files: number;
    media_resolved: number;
    media_unresolved: number;
    packages_with_untouched_files: number;
  };
  case: { path: string; sha256: string };
  /** `run.json` › `image`: notices of the image access and the number of files read. */
  image?: { path: string; kind: string; files: number; warnings?: string[] } | null;
  hits: Array<{ id: string; rows: number; errors: number; status: string }>;
  uncovered?: Array<{ id: string; path: string; reason: string }>;
  untouched: Array<{ platform: string; package: string; files: number; bytes: number }>;
  untouchedTotal: number;
  media?: { copied: number; already_present: number; skipped_too_large: number; missing: number; bytes: number };
  /** Carving (ADR 0028, `run.json` › `image.carving`); `null` if the run had no carving. */
  carving?: CarvingSummary | null;
  /** Check of the hashes stored in E01/AFF4 (`run.json` › `image.stored_hashes_check`); `null` if not asked for. */
  storedHashesCheck?: StoredHashesCheck | null;
  /** Build of the engine (git commit, `+dirty`, or `unknown`). */
  engineBuild?: string | null;
  /** Run as an exhibit into a case (ADR 0033). */
  fall?: { dir: string; name: string; exhibit: string; exhibits: number } | null;
  /** Portable case from Processing (ADR 0032); `error` if it was not created. */
  portable?: (Partial<PortableReport> & { error?: string }) | null;
}

export interface StoredHashesCheck {
  /** `verified`, `mismatch`, `damaged` or `not_applicable`. */
  result: string;
  compared?: string[];
  mismatches?: string[];
  computed?: Record<string, string>;
  bytes: number;
  bad_bytes?: number;
  warnings?: string[];
  seconds: number;
}

export interface CarvingSummary {
  /** Complete files. */
  files: number;
  /** Fragments (incomplete files). */
  fragmentFiles: number;
  /** Were fragments requested? */
  fragments: boolean;
  scannedBytes: number;
  /** Finds per extension, most frequent first. */
  byType: Array<{ type: string; count: number }>;
  /** File systems without allocation information: not searched. */
  skipped: string[];
  /** Headers of virtual disks (VDI, VMDK, VHDX, QCOW2, VHD) in unallocated space (ADR 0038). */
  diskHeaders?: Array<{
    format: string;
    location: string;
    offset: number;
    /** Size of the virtual disk according to the header, 0 = unknown. */
    diskSize: number;
    /** Whole container file contiguous in free space. */
    complete: boolean;
    uuid?: string | null;
  }>;
}

export type Priority = "low" | "normal" | "high" | "urgent";

export interface JobState {
  id: number;
  /** `queued`: waiting in a node's queue (ADR 0034); `interrupted`: not resumed after a restart. */
  status: "queued" | "running" | "done" | "failed" | "cancelled" | "interrupted";
  case: string;
  image: string;
  startedMs: number;
  finishedMs: number | null;
  log: string[];
  next: number;
  /** Phase, step and percent as in the run's status file (`RunInfo`). */
  phase?: string;
  step?: string | null;
  percent?: number | null;
  summary: RunSummary | null;
  error: string | null;
  priority?: Priority;
  queuedMs?: number;
  submittedBy?: { orchestrator?: string; user?: string } | null;
  runId?: string | null;
  /** Batch the run belongs to (several exhibits into one case at once). */
  batch?: string | null;
}

export type AnalyseProvider = "anthropic" | "openai" | "local";

/** Whether agentic analysis (`flowN6 contribute`) is possible on this machine. */
export interface AnalyseCheck {
  available: boolean;
  reason?: string;
  cli?: string;
  agentDir?: string;
  /** `localHost`: host of `FLOWN6_BASE_URL` if the environment sets one. */
  env: { anthropic: boolean; openai: boolean; local: boolean; localHost?: string | null };
  defaults: { anthropic: string; openai: string };
  /** Remembered from the last start; `keys` only says for which provider a key is saved. */
  saved: { provider: string; baseUrl: string; models: Record<string, string>; keys: Record<string, boolean>; keyUrls: Record<string, string> };
  /** Where a saved key goes (ADR 0077): key store of the system, unencrypted file, or nowhere. */
  keyStore: "os" | "file" | "none";
  /** `windows`, `macos`, `linux` …: names the key store in the note. */
  platform: string;
}

export interface AnalyseRequest {
  /** With `case`: empty (the image comes from the case, ADR 0060) unless the image is no longer where the case records it. */
  image: string;
  /** Existing case: case folder, `fall.json` or `case.db`. */
  case?: string;
  /** Exhibit when the case has several exhibits. */
  exhibit?: string;
  /** "New analysis round" after round N (deviations as context). */
  previous?: number;
  package?: string;
  catalog?: string;
  truth?: string;
  staging?: string;
  provider: AnalyseProvider;
  model?: string;
  apiKey?: string;
  /** Own server only. Whether data leaves the computer follows from this address (no choice). */
  baseUrl?: string;
  /** Keep the typed key for later starts. */
  saveKey?: boolean;
}

/** An exhibit of a case as FLOW Identify would search it: the image the case records and whether it is there. */
export interface AnalyseCaseExhibit {
  id: string;
  name: string;
  image: string | null;
  imageExists: boolean;
}

/** Result of "Test model" (`flowN6 model-check`). */
export interface AnalyseTest {
  ok: boolean;
  /** Message of the CLI if the model does not answer. */
  error?: string;
  label?: string;
  ms?: number;
  /** The model called the offered test tool; the agent needs that. */
  tools?: boolean;
  toolsError?: string | null;
  /** Context window in tokens the model's server runs the model with, if it says so. */
  context?: number | null;
  /** Smallest context window the search works with. */
  contextMin?: number;
}

export interface AnalyseEvent {
  t: "say" | "ask" | "answer";
  text: string;
}

export interface AnalyseState {
  id: number;
  status: "running" | "asking" | "done" | "failed" | "cancelled";
  events: AnalyseEvent[];
  next: number;
  ask: string | null;
  /** The open question has options to tick; the answer is their numbers (`2`, `1,3`) or free text. */
  askOptions?: { options: Array<{ label: string; detail: string }>; multi: boolean } | null;
  net: { level: string; hosts: string[] };
  /** In case mode (ADR 0060): `status` `pending_verification`/`failed`, plus `fall` and `rounds`. */
  result: {
    status: string;
    url?: string | null;
    staging: string;
    attempts: number;
    passed: boolean;
    fall?: string | null;
    rounds?: Array<{ round: number; package: string; status: string; supplement: string | null; descriptions: Array<{ id: string; version: number | string; sha256?: string }>; dir: string }>;
  } | null;
  error: string | null;
}

/** FLOW: a startable program. */
export interface ProgramInfo {
  id: "viewer" | "processing" | "analyse";
  title: string;
  available: boolean;
  via: "desktop" | "cli" | null;
  path: string | null;
}

export interface ProgramsInfo {
  programs: ProgramInfo[];
  self: string | null;
  versions: { program: string; engine: string; caseSchema: number; descriptionSchema: number };
  catalog: LauncherStatus["catalog"];
  configDir: string | null;
  runsDir: string | null;
  dataDir: string | null;
  portable: boolean;
}

export type CaseState = "ok" | "missing" | "unavailable" | "invalid" | "too_new";

/** FLOW: case from `recent.json` with key figures from case file and sidecar (read only). */
export interface CaseEntry {
  path: string;
  name: string;
  image: string | null;
  openedMs: number;
  state: CaseState;
  drive?: string;
  size?: number;
  modifiedMs?: number | null;
  facts?: {
    schema: number | null;
    artifacts: number | null;
    descriptions: number | null;
    engineVersion: string | null;
    catalogVersion: string | null;
    imageKind: string | null;
    createdAt: string | null;
    image: string | null;
    error: string | null;
    tooNew: boolean;
    /** Schema < 5: without derived structures, FLOW Explore computes live and opens more slowly. */
    legacy?: boolean;
  };
  mediaStore?: boolean;
  sidecar?: { tags: number; tagged: number; notes: number; bookmarks: number; reports: number; error: string | null } | null;
  /** Case folder with several exhibits (ADR 0033). */
  fall?: FallInfo;
}

export interface Page<T> {
  rows: T[];
  total: number;
  offset: number;
  limit: number;
  hasMore: boolean;
}

export type RunState = "running" | "done" | "failed" | "cancelled" | "interrupted";

/** Status file of a run (`<config>/runs/<id>.json`, ADR 0014). */
export interface RunInfo {
  version: number;
  id: string;
  pid: number;
  host: string;
  program: "processing" | "cli" | "analyse" | string;
  image: string;
  output: string | null;
  startedMs: number;
  updatedMs: number;
  finishedMs: number | null;
  state: RunState;
  phase: string;
  step: string | null;
  progress: { current: number; total: number; percent: number | null; files: number; imageFiles: number | null };
  artifacts: number | null;
  exitCode: number | null;
  error: string | null;
  /** State `cancelled`: who asked for it (ADR 0034); missing when the program stopped the run. */
  cancelledBy?: { orchestrator?: string; user?: string } | null;
  /** Whether the run's case file still exists (null: no result). */
  outputExists?: boolean | null;
}

export type CaseSort = "opened" | "name" | "size" | "modified" | "artifacts" | "created" | "schema";

/** Failed launcher request: the shared [`ApiError`] of the API (message, status, code). */
export const LauncherError = ApiError;
export type LauncherError = ApiError;

/**
 * The server answered that a polled job does not exist (any more) or the request is refused for
 * good (4xx, e.g. after a restart). Server errors (5xx, e.g. a busy server or a proxy in server
 * mode) and timeouts are passing: polling continues and the job is not given up.
 */
export const jobGone = (e: unknown): e is LauncherError => e instanceof LauncherError && e.status >= 400 && e.status < 500 && e.status !== 408 && e.status !== 429;

/** Shared request (`apiRequest`): errors throw `ApiError` with the server's message, an ended
 *  session on a case server reloads the page to the sign-in. `opts.root`: the address belongs to the
 *  server, not to the case of this page (sign-in, list of cases). */
function call<T>(method: string, url: string, body?: unknown, opts: RequestOptions = {}): Promise<T> {
  return apiRequest<T>(method, url, body, opts);
}

// ------------------------------------------------------------------ Create disk image (ADR 0021)

export interface SourceInfo {
  path: string;
  kind: "disk" | "partition" | "file" | "image" | string;
  container?: string;
  size: number;
  sectorSize: number;
  physicalSectorSize?: number;
  vendor?: string;
  model?: string;
  serial?: string;
  bus?: string;
  removable?: boolean;
  readOnly?: boolean;
  /** Already unlocked volume that yields plaintext (`BitLocker`, `dm-crypt LUKS2`). */
  unlocked?: string;
  /** File system according to the operating system (ADR 0061). */
  filesystem?: string;
  label?: string;
  /** Mountpoints (`/`, `C:\\`). */
  mounts?: string[];
  /** Volumes that lie exactly on this device (LUKS, LVM, APFS container). */
  children?: SourceInfo[];
  /** Composite volumes: devices involved. */
  members?: string[];
}

export interface DiskDevice extends SourceInfo {
  partitions?: SourceInfo[];
  readable: boolean;
  note?: string;
  system?: boolean;
}

export interface DeviceList {
  devices: DiskDevice[];
  /** Volumes spanning several disks (RAID, LVM, spanned volumes), ADR 0061. */
  groups?: DiskDevice[];
  hints: string[];
  windows: boolean;
  wsl: boolean;
  /** Runs with administrator or root privileges. */
  elevated?: boolean;
}

/** An entry when browsing a volume (ADR 0061). */
export interface BrowseNode {
  name: string;
  path: string;
  dir: boolean;
  size: number;
  /** Folder: number of files below it (only known when read raw). */
  files?: number;
  mtime?: number;
  /** Not in the current state (file: shown version; folder: nothing below). */
  deleted?: boolean;
  /** Kind of the displayed version, if not current (ADR 0064). */
  state?: VersionState;
  /** Further versions under the same path; of which differing. */
  versions?: number;
  differs?: number;
}

export type VersionState = "current" | "snapshot" | "earlier" | "deleted" | "name-only" | "carved";

/** A version of a file (ADR 0064). */
export interface FileVersion {
  /** Unique path for selection (`[deleted]/<stand>/…` or the current path). */
  path: string;
  state: VersionState;
  /** State in the file system (`vss-2`, `mft`, `usn` …). */
  source?: string;
  snapshot?: number;
  created?: number;
  size: number;
  mtime?: number;
  compare: "same" | "differs" | "no-current" | "unknown";
}

/** Reading the shadow copies of a volume (in the background). */
export interface SnapshotStatus {
  total: number;
  done: number;
  loading: boolean;
  loaded: boolean;
  versions: number;
  errors?: string[];
}

export interface BrowseResult {
  /** `raw`: file system read by us; `host`: via the operating system. */
  mode: "raw" | "host";
  kind: string;
  warnings: string[];
  nodes: BrowseNode[];
  snapshots?: SnapshotStatus;
}

/** Selected files and folders of a volume for a logical acquisition. */
export interface SelectPart {
  source: string;
  mount?: string | null;
  mode?: "raw" | "host" | null;
  paths: string[];
}

export type ImageFormat = "e01" | "aff4" | "raw" | "zip";
export type RepairMode = "auto" | "off" | "sector" | "rescue" | "intensive";

export interface ImageMetadata {
  caseNumber: string;
  evidenceNumber: string;
  examiner: string;
  description: string;
  notes: string;
}

export interface ImageRequest {
  source: string;
  target: string;
  format: ImageFormat;
  compression?: string;
  md5: boolean;
  sha1: boolean;
  segmentSize?: number | null;
  repair: RepairMode;
  verify: boolean;
  verifySource: boolean;
  resume: boolean;
  keepRescueImage: boolean;
  metadata: ImageMetadata;
  pipeline: { process?: { outDir: string; catalog?: string | null } | null; agent: boolean };
  unlock?: string[];
  /** For encrypted volumes: encrypted only (`none`), decrypted only (`only`) or both. */
  decrypt?: "none" | "only" | "both";
  /** Software write block during acquisition (ADR 0035), off by default. */
  writeBlock?: boolean;
  /** Windows: read from a shadow copy (ADR 0061). */
  snapshot?: boolean;
  /** Logical acquisition in AFF4-L (ADR 0061). */
  select?: SelectPart[];
  /** Logical acquisition: folders and files with all versions (default), otherwise current only (ADR 0064). */
  versions?: boolean;
}

/** Software write block of an acquisition (report). */
export interface WriteBlockInfo {
  applied: boolean;
  method: string;
  devices: string[];
  verified: boolean;
  alreadyReadOnly: boolean;
  restored?: boolean;
  policyNewDevices?: boolean;
  notes?: string[];
}

/** Protection for newly attached disks. */
export interface WriteBlockPolicy {
  supported: boolean;
  active: boolean;
  automount?: boolean;
  canChange: boolean;
  method: string;
  notes?: string[];
}

export interface ImageDigests {
  md5?: string;
  sha1?: string;
  sha256: string;
}

export interface ImageReport {
  state: string;
  error?: string;
  started: string;
  finished: string;
  durationSecs: number;
  source: SourceInfo;
  target: { format: string; files: string[]; compression: string; segmentSize?: number; storedBytes: number };
  sourceSize: number;
  mediaSize: number;
  hashes?: ImageDigests | null;
  /** `cancelled`: verification cancelled by the user – image complete, not verified. */
  /** `sourceStored`: a source image matches (`true`) or not (`false`) the hashes stored in it. */
  verification: { ok: boolean | null; cancelled?: boolean; image?: ImageDigests; source?: ImageDigests; notes?: string[]; sourceStored?: boolean };
  repair: {
    mode: string;
    level: number;
    readErrors: number;
    recoveredSectors: number;
    badSectors: number;
    badBytes: number;
    /** Bytes a damaged source image only delivered as zeros. */
    damagedBytes?: number;
    levels: Array<{ level: number; name: string; reason: string; offset: number }>;
    mapFile?: string;
  };
  warnings?: string[];
  reportFile?: string;
  encryption?: EncryptedVolume[];
  decrypted?: boolean;
  related?: Array<{ role: "encrypted" | "decrypted"; files: string[]; hashes?: ImageDigests; reportFile?: string; state: string }>;
  writeBlock?: WriteBlockInfo;
  /** Logical acquisition (ADR 0061). */
  logical?: { mode: string; filesystem: string; selection: string[]; files: number; bytes: number; skipped?: string[]; skippedTotal?: number; fileList?: string };
  /** Acquired from the live system (ADR 0061). */
  live?: { host: string; user: string; elevated: boolean; os: string; system: boolean; mounted?: string[]; snapshot?: string; program: string };
  /** The computer that made the acquisition; absent in reports written before 2026-11-26. */
  host?: { name: string; os: string; osVersion: string; arch: string; tool: string };
}

export interface ImageProgress {
  phase: string;
  done: number;
  total: number;
  badBytes: number;
  level: number;
  rate: number;
}

export interface ImageJob {
  id: number;
  status: "running" | "done" | "failed" | "cancelled";
  phase: string;
  label: string;
  progress: ImageProgress | null;
  log: string[];
  next: number;
  report: ImageReport | null;
  error: string | null;
  source: string;
  target: string;
  startedMs: number;
  finishedMs: number | null;
  pipeline: { agent?: boolean; process?: string | null; processingJob?: number; processingError?: string; image?: string };
  /** `verify`: re-verification of an existing image (IMG-5); otherwise an acquisition. */
  kind?: "image" | "verify";
  /** Result of a re-verification. */
  verify?: VerifyOutcome | null;
}

/** Result of "Verify image" (`flown6_acquire::reverify::Outcome`). */
export interface VerifyOutcome {
  image: string;
  kind: "block" | "logical";
  report: string | null;
  size: number;
  hashes: { md5?: string | null; sha1?: string | null; sha256: string };
  expected: { md5?: string | null; sha1?: string | null; sha256: string };
  stored: { md5: string | null; sha1: string | null; sha256: string | null } | null;
  compared: string[];
  mismatches: string[];
  damaged: boolean;
  badBytes: number;
  damage: string[];
  logical: { files: number; bytes: number; list: string | null; matched: number; mismatched: string[]; missing: string[]; unlisted: string[]; unreadable: string[]; list_sha256: string; stored_checked: number | null; stored_mismatched: string[] } | null;
  overallMatch: boolean | null;
  ok: boolean;
}

/**
 * Interface of the areas. `base` empty: this machine; `/api/net/n/<node>`: a node in
 * network mode (ADR 0034) – the same requests, the orchestrator forwards them.
 */
export function makeLauncher(base = "", node: string | null = null) {
  const api = {
  /** Id of the node the requests go to; `null`: this machine. */
  node,
  /** `catalog`: a catalog directory typed in a form; its platforms instead of the default catalog's. */
  // No reload on an ended session: the caller shows the sign-in page itself (`code === "login"`).
  status: (catalog?: string) => call<LauncherStatus>("GET", base + "/api/launcher/status" + (catalog?.trim() ? `?${new URLSearchParams({ catalog: catalog.trim() })}` : ""), undefined, { loginReload: false }),
  /** What every page needs on loading, without catalog, recently opened cases and drives (`light=1`, fast).
   *  No reload on an ended session either: the boot shows the sign-in page itself. */
  bootStatus: () => call<LauncherBootStatus>("GET", base + "/api/launcher/status?light=1", undefined, { loginReload: false }),
  list: (path: string, hidden = false) => call<FsListing>("GET", `${base}/api/launcher/fs?${new URLSearchParams({ path, hidden: hidden ? "true" : "false" })}`),
  mkdir: (parent: string, name: string) => call<{ path: string }>("POST", base + "/api/launcher/mkdir", { parent, name }),
  /** POST: detection opens the image (never on a GET). Aborting (`signal`) also stops the opening
   *  on the server (another image was chosen). */
  detect: (image: string, unlock?: string[], signal?: AbortSignal) => call<DetectResult>("POST", base + "/api/launcher/detect", { image, unlock: unlock ?? [] }, { signal }),
  run: (r: RunRequest) => call<{ id: number; case: string }>("POST", base + "/api/launcher/run", r),
  job: (id: number, since: number) => call<JobState>("GET", `${base}/api/launcher/jobs/${id}?since=${since}`),
  runBatch: (r: BatchRequest) => call<{ batch: string; fall: string; name: string; jobs: Array<{ id: number; exhibitId: string; exhibitName: string; image: string }> }>("POST", base + "/api/launcher/run-batch", r),
  batch: (id: string) => call<BatchState>("GET", `${base}/api/launcher/batch/${encodeURIComponent(id)}`),
  cancelBatch: (id: string) => call<void>("POST", `${base}/api/launcher/batch/${encodeURIComponent(id)}/cancel`),
  cancel: (id: number) => call<void>("POST", `${base}/api/launcher/jobs/${id}/cancel`),
  /** `rebuildIndex`: the user confirmed rebuilding the case index (server answers `409` otherwise). */
  open: (path: string, image?: string | null, rebuildIndex = false) => call<{ name: string; warning: string | null }>("POST", base + "/api/launcher/open", { case: path, image: image ?? null, rebuildIndex }),
  close: () => call<void>("POST", base + "/api/launcher/close"),
  indexBuild: () => call<IndexBuild | null>("GET", base + "/api/launcher/index-build"),
  /** Cancels the background build of the case index; its state turns `cancelled` once it has stopped. */
  cancelIndexBuild: () => call<IndexBuild | null>("POST", base + "/api/launcher/index-build/cancel"),
  /** `reused`: a viewer started from here is already running for this case (`starting`: no address yet). */
  /** `rebuildIndex`: the user confirmed rebuilding the case index (server answers `409` otherwise). */
  openViewer: (path: string, image?: string | null, rebuildIndex = false) => call<{ reused: boolean; state: "started" | "starting" | "running"; url: string | null }>("POST", base + "/api/launcher/open-viewer", { case: path, image: image ?? null, rebuildIndex }),
  analyseCheck: () => call<AnalyseCheck>("GET", base + "/api/launcher/analyse/check"),
  analyseStart: (r: AnalyseRequest) => call<{ id: number }>("POST", base + "/api/launcher/analyse", r),
  analyseState: (id: number, since: number) => call<AnalyseState>("GET", `${base}/api/launcher/analyse/${id}?since=${since}`),
  analyseAnswer: (id: number, text: string) => call<void>("POST", `${base}/api/launcher/analyse/${id}/answer`, { text }),
  analyseCancel: (id: number) => call<void>("POST", `${base}/api/launcher/analyse/${id}/cancel`),
  /** "Share on GitHub" for a round (ADR 0060): `flowN6 pr` as a session like the analysis. */
  analyseTest: (r: Pick<AnalyseRequest, "provider" | "model" | "apiKey" | "baseUrl">) => call<AnalyseTest>("POST", base + "/api/launcher/analyse/test", r),
  analyseCase: (path: string) => call<{ exhibits: AnalyseCaseExhibit[] }>("GET", `${base}/api/launcher/analyse/case?path=${encodeURIComponent(path)}`),
  analyseForgetKey: (provider: AnalyseProvider) => call<void>("POST", base + "/api/launcher/analyse/forget-key", { provider }),
  analyseShare: (fall: string, round: number, issue: boolean) => call<{ id: number }>("POST", base + "/api/launcher/analyse/share", { fall, round, issue }),
  programs: () => call<ProgramsInfo>("GET", base + "/api/launcher/programs"),
  cases: (q: { q?: string; sort?: CaseSort; order?: "asc" | "desc"; limit?: number }) =>
    call<Page<CaseEntry>>("GET", `${base}/api/launcher/cases?${new URLSearchParams({ q: q.q ?? "", sort: q.sort ?? "opened", order: q.order ?? "desc", limit: String(q.limit ?? 500) })}`),
  /** Case with several exhibits (ADR 0033): add a finished case file as an exhibit; the case index is updated in the background (`job`). */
  /** Takes a case out of the list of FLOW (recently opened); the case itself is not changed. */
  removeCase: (path: string) => call<{ removed: boolean }>("POST", base + "/api/launcher/cases/remove", { path }),
  fallAdd: (fall: string, caseFile: string, id?: string, name?: string) => call<{ exhibit: FallExhibit; job: FallJob }>("POST", base + "/api/launcher/fall/add", { fall, case: caseFile, id: id || null, name: name || null }),
  fallRemove: (fall: string, id: string) => call<{ exhibit: FallExhibit; job: FallJob }>("POST", base + "/api/launcher/fall/remove", { fall, id }),
  fallIndex: (fall: string) => call<{ job: FallJob }>("POST", base + "/api/launcher/fall/index", { fall }),
  fallJob: (id: number) => call<FallJob>("GET", `${base}/api/launcher/fall/jobs/${id}`),
  fallJobCancel: (id: number) => call<FallJob>("POST", `${base}/api/launcher/fall/jobs/${id}/cancel`),
  processingSettings: () => call<ProcessingSettings>("GET", base + "/api/launcher/processing-settings"),
  /** `null`: back to the organisation's default (or automatic). */
  saveProcessingSettings: (parallelRuns: number | "auto" | null) => call<ProcessingSettings>("POST", base + "/api/launcher/processing-settings", { parallelRuns }),
  /** Switch the content index on or off (ADR 0067); it is built or removed in the background. */
  fallContentIndex: (fall: string, on: boolean) => call<{ contentIndex: FallInfo["contentIndex"] }>("POST", base + "/api/launcher/fall/content-index", { fall, on }),
  /** Switches folding of German spellings in the case's full-text search; `job`: the index update that rebuilds it. */
  fallFtsFold: (fall: string, on: boolean) => call<{ ftsFold: boolean; job: FallJob | null }>("POST", base + "/api/launcher/fall/fts-fold", { fall, on }),
  reveal: (path: string) => call<void>("POST", base + "/api/launcher/reveal", { path }),
  portableInfo: (path: string) => call<PortableInfo>("GET", `${base}/api/launcher/portable/info?${new URLSearchParams({ case: path })}`),
  portableScan: (image: string, unlock: string[] = []) => call<{ volumes: EncryptedVolume[] }>("POST", base + "/api/launcher/portable/scan", { image, unlock }),
  portableStart: (r: PortableRequest) => call<{ id: number }>("POST", base + "/api/launcher/portable", r),
  portableJob: (id: number, since: number) => call<PortableJob>("GET", `${base}/api/launcher/jobs/${id}?since=${since}`),
  start: (program: "processing" | "analyse", image?: string | null) => call<void>("POST", base + "/api/launcher/start", { program, image: image ?? null }),
  imageDevices: (refresh = false) => call<DeviceList>("GET", base + "/api/launcher/image/devices" + (refresh ? "?refresh=1" : "")),
  imageStart: (r: ImageRequest) => call<{ id: number }>("POST", base + "/api/launcher/image", r),
  imageJobs: () => call<{ rows: Array<{ id: number; status: string; source: string; target: string }> }>("GET", base + "/api/launcher/image"),
  imageJob: (id: number, since: number) => call<ImageJob>("GET", `${base}/api/launcher/image/${id}?since=${since}`),
  imageCancel: (id: number) => call<void>("POST", `${base}/api/launcher/image/${id}/cancel`),
  /** Re-verify an existing image or logical container (IMG-5); a job like an acquisition. */
  imageVerify: (image: string, report?: string) => call<{ id: number }>("POST", base + "/api/launcher/image/verify", { image, report: report?.trim() || null }),
  elevate: () => call<void>("POST", base + "/api/launcher/image/elevate"),
  imageWriteBlock: () => call<WriteBlockPolicy>("GET", base + "/api/launcher/image/writeblock"),
  imageSetWriteBlock: (active: boolean) => call<WriteBlockPolicy>("POST", base + "/api/launcher/image/writeblock", { active }),
  liveVolatile: (outDir: string) => call<{ id: number }>("POST", base + "/api/launcher/live/volatile", { outDir }),
  liveMemory: (target: string, format: "lime" | "raw") => call<{ id: number }>("POST", base + "/api/launcher/live/memory", { target, format }),
  liveCancel: (id: number) => call<void>("POST", `${base}/api/launcher/live/${id}/cancel`),
  /** Acquisitions of the running system in this server process, newest first. */
  liveJobs: () => call<{ rows: Array<{ id: number; kind: string; status: string; target: string; startedMs: number }> }>("GET", base + "/api/launcher/live"),
  liveJob: (id: number) =>
    call<{ id: number; kind: string; status: string; label?: string; progress?: { done?: number; total?: number } | null; error?: string | null; target?: string }>("GET", `${base}/api/launcher/live/${id}`),
  imageBrowse: (r: { source: string; dir: string; mount?: string | null; mode?: string | null; unlock?: string[]; refresh?: boolean }) =>
    call<BrowseResult>("POST", base + "/api/launcher/image/browse", r),
  imageVersions: (r: { source: string; dir: string; mount?: string | null; mode?: string | null; unlock?: string[] }) =>
    call<{ versions: FileVersion[] }>("POST", base + "/api/launcher/image/versions", r),
  /** Existing image/report files under a target name and the first free name (`<target>-2`, …). */
  imageCheckTarget: (r: { target: string; format: string; segmentSize?: number | null; logical?: boolean; decrypt?: string }) =>
    call<{ conflicts: string[]; suggestion: string | null }>("POST", base + "/api/launcher/image/check-target", r),
  imageScan: (source: string, unlock: string[] = []) => call<{ volumes: EncryptedVolume[] }>("POST", base + "/api/launcher/image/scan", { source, unlock }),
  runs: () => call<Page<RunInfo> & { running: number; now: number; viewerFailures?: ViewerFailure[] }>("GET", base + "/api/launcher/runs?limit=200")
};
  if (node) {
    // FLOW Explore runs on this machine: the node's path is translated via the shared share.
    api.openViewer = (path: string, image?: string | null, rebuildIndex = false) => call<{ reused: boolean; state: "started" | "starting" | "running"; url: string | null }>("POST", "/api/net/open-viewer", { node, case: path, image: image ?? null, rebuildIndex });
  }
  return api;
}

export type Launcher = ReturnType<typeof makeLauncher>;
export const launcher = makeLauncher();
/** Target of the areas (this machine or a node); see `NodePicker` in Network.tsx. */
export const LauncherContext = createContext<Launcher>(launcher);
export const useLauncher = () => useContext(LauncherContext);

// ------------------------------------------------------------------ Network mode (ADR 0034)

export type NodeRole = "imager" | "processor" | "agent" | "case" | "ai";

export interface NetShare {
  name: string;
  path: string;
}

export interface NetNode {
  id: string;
  name: string;
  addr: string;
  fingerprint: string;
  roles: NodeRole[];
  pairedMs: number;
}

export interface NetPeer {
  id: string;
  name: string;
  fingerprint: string;
  pairedMs: number;
}

export interface NetConfig {
  enabled: boolean;
  name: string;
  serve: boolean;
  port: number;
  roles: NodeRole[];
  /** Processing slots as a node; 0 = automatic. */
  processSlots: number;
  /** What "automatic" means on this computer now (older programs: missing). */
  processSlotsAuto?: number;
  shares: NetShare[];
  /** Paired orchestrators may image the node's system disk (default off). */
  allowRemoteSystemDisk: boolean;
  nodes: NetNode[];
  peers: NetPeer[];
  adopted: string[];
  identity: { id: string; fingerprint: string; short: string } | null;
  pairingCode: string | null;
  server: { running: boolean; addr: string | null; error: string | null };
  allRoles: NodeRole[];
  configDir: string | null;
}

export interface ShareCheck {
  name: string;
  path: string;
  ok: boolean;
  error?: string;
  free?: number | null;
  total?: number | null;
}

/** Entry in a node's queue. */
export interface QueueEntry {
  id: number;
  status: JobState["status"];
  image: string;
  case: string;
  priority: Priority;
  queuedMs: number;
  startedMs: number | null;
  finishedMs: number | null;
  submittedBy: { orchestrator?: string; user?: string } | null;
  runId: string | null;
  phase: string;
  percent: number | null;
  error: string | null;
  position?: number;
  /** Priority changes (`from`/`to`) and the cancellation (`action: "cancel"`), each with who and when. */
  history: Array<{ ms: number; by: { orchestrator?: string; user?: string }; from?: Priority; to?: Priority; action?: "cancel" }>;
}

/** State of a machine (this one or a node). */
export interface NodeStatus {
  id: string | null;
  name: string;
  host: string;
  enabled: boolean;
  serve: boolean;
  roles: NodeRole[];
  versions: { program: string; engine: string; protocol: number; catalog: { hash: string | null; version?: string; descriptions?: number; error?: string } };
  resources: { cpus: number; memTotal: number | null; memAvailable: number | null; load1: number | null };
  shares: ShareCheck[];
  /** Processing slots that apply now (0 = not a node). */
  slots: number;
  /** `slots` decided by the node's cores and free memory (older nodes: missing). */
  slotsAuto?: boolean;
  /** At most 200 waiting jobs (in start order) plus the last started ones. */
  queue: QueueEntry[];
  /** Number of all waiting jobs (older nodes: missing, then the queue is complete). */
  queueWaiting?: number;
  runs: RunInfo[];
  controls: Array<{ runId: string | null; kind: "image" | "analyse" | "live"; id: number }>;
  /** Enrichment of runs on that computer (older nodes: missing; without AI services: null). */
  enrich?: { active: boolean; after: boolean; cloudHosts: string[] } | null;
  /** The same for embeddings (search by meaning). */
  embed?: { active: boolean; after: boolean; cloudHosts: string[] } | null;
  falls: Array<{ path: string; share: string | null; name?: string; reference?: string | null; exhibits?: number; pending?: Array<{ id: string; name: string; error?: string | null }>; error?: string }>;
  server: { running: boolean; addr: string | null; error: string | null };
  now: number;
}

export interface NodeOverview {
  id: string;
  name: string;
  addr: string;
  roles: NodeRole[];
  online: boolean;
  compatible?: boolean;
  incompatible?: string | null;
  error?: string;
  status?: NodeStatus;
}

export interface Overview {
  enabled: boolean;
  self: NodeStatus;
  nodes: NodeOverview[];
  now: number;
}

export const net = {
  config: () => call<NetConfig>("GET", "/api/net/config"),
  save: (patch: Partial<Pick<NetConfig, "enabled" | "name" | "serve" | "port" | "roles" | "processSlots" | "shares" | "allowRemoteSystemDisk">>) => call<NetConfig>("POST", "/api/net/config", patch),
  checkShares: (shares: NetShare[]) => call<{ rows: ShareCheck[] }>("POST", "/api/net/shares/check", { shares }),
  newCode: () => call<{ pairingCode: string }>("POST", "/api/net/pairing-code", {}),
  removePeer: (id: string) => call<NetConfig>("DELETE", `/api/net/peers/${encodeURIComponent(id)}`),
  pair: (addr: string, code: string) => call<{ node: NetNode; short: string }>("POST", "/api/net/nodes", { addr, code }),
  removeNode: (id: string) => call<{ rows: NetNode[] }>("DELETE", `/api/net/nodes/${encodeURIComponent(id)}`),
  overview: () => call<Overview>("GET", "/api/net/overview"),
  setCaseNode: (fall: string, node: string, force = false) => call<{ caseNode: { id: string; name: string }; previous: { name: string } | null }>("POST", "/api/net/falls/case-node", { fall, node, force }),
  /** Base path for requests to a node (empty: this machine). */
  base: (node: string | null) => (node ? `/api/net/n/${encodeURIComponent(node)}` : ""),
  setPriority: (node: string | null, id: number, priority: Priority) => call<QueueEntry>("POST", `${net.base(node)}/api/launcher/jobs/${id}/priority`, { priority }),
  cancelJob: (node: string | null, id: number) => call<void>("POST", `${net.base(node)}/api/launcher/jobs/${id}/cancel`),
  cancelImage: (node: string | null, id: number) => call<void>("POST", `${net.base(node)}/api/launcher/image/${id}/cancel`),
  cancelAnalyse: (node: string | null, id: number) => call<void>("POST", `${net.base(node)}/api/launcher/analyse/${id}/cancel`),
  cancelLive: (node: string | null, id: number) => call<void>("POST", `${net.base(node)}/api/launcher/live/${id}/cancel`)
};

// ------------------------------------------------------------------ Browser access (ADR 0079)

/** Who is signed in at a case server. */
export interface ServerUser {
  login: string;
  name: string;
  admin: boolean;
}

export interface ServerCase {
  handle: string;
  name: string;
  reference?: string | null;
  exhibits?: number;
  url: string;
  missing?: boolean;
}

/** For the browser of a person working on a case server. */
export const server = {
  login: (user: string, password: string) => call<{ user: ServerUser }>("POST", "/api/auth/login", { user, password }, { root: true }),
  logout: () => call<void>("POST", "/api/auth/logout", {}, { root: true }),
  cases: () => call<{ cases: ServerCase[] }>("GET", "/api/cases", undefined, { root: true })
};

export interface LdapSettings {
  url: string;
  startTls: boolean;
  caFile: string;
  userBind: string;
  bindDn: string;
  baseDn: string;
  userFilter: string;
  groupFilter: string;
  nestedGroups: boolean;
  hasBindPassword?: boolean;
}

export interface BrowserGrant {
  case: string;
  /** May work on the case. */
  principals: string[];
  /** May only view it. */
  readers?: string[];
}

export interface BrowserAccess {
  config: {
    enabled: boolean;
    port: number;
    certFile: string;
    keyFile: string;
    sessionHours: number;
    ldap: LdapSettings | null;
    admin: { name: string } | null;
    admins: string[];
    grants: BrowserGrant[];
  };
  cases: Array<{ path: string; name: string; maintained: boolean; principals: string[]; readers: string[] }>;
  /** Who signed in, who opened which case (JSON lines, on the server). */
  auditFile?: string | null;
  server: { running: boolean; addr: string | null; error: string | null };
  /** Listening: switched on and this computer is a case node. */
  active: boolean;
  sessions: number;
}

export interface BrowserAccessPatch {
  enabled?: boolean;
  port?: number;
  certFile?: string;
  keyFile?: string;
  sessionHours?: number;
  ldap?: (Omit<LdapSettings, "hasBindPassword"> & { bindPassword?: string; keepBindPassword?: boolean }) | null;
  admin?: { name: string; password?: string } | null;
  admins?: string[];
  grants?: BrowserGrant[];
}

export interface SignInTest {
  ok: boolean;
  error?: string;
  login?: string;
  name?: string;
  dn?: string;
  groups?: string[];
  admin?: boolean;
  localAdmin?: boolean;
  cases?: Array<{ case: string; viewOnly: boolean }>;
}

/** Settings of the browser access, on the case node itself. */
export const browserAccess = {
  get: () => call<BrowserAccess>("GET", "/api/net/browser"),
  save: (patch: BrowserAccessPatch) => call<BrowserAccess>("POST", "/api/net/browser", patch),
  test: (user: string, password: string) => call<SignInTest>("POST", "/api/net/browser/test", { user, password }),
  /** Newest entries of the audit log, newest first. */
  audit: () => call<{ events: AuditEvent[] }>("GET", "/api/net/browser/audit")
};

export interface AuditEvent {
  /** UTC, `2026-11-23T14:05:09Z`. */
  at: string;
  event: string;
  user: string;
  address: string | null;
  case: string | null;
  /** Refused change: method and area of the request (`POST api/tags`). */
  request?: string;
  /** Line that sums up repeats of a refusal: their number and the time of the first and last. */
  repeats?: number;
  first?: string;
  last?: string;
}

/** View of FLOW: areas ("apps") or dashboard. */
export type FlowView = "apps" | "dashboard";
