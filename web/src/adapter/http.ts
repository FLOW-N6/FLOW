import { ApiError, CommentLossError, TagInUseError, type DataAdapter, type Query } from "./types";
import { normData, parseJson } from "./json";
import { decodeGeoColumns } from "./geocolumns";
import type { GeoColumns } from "./generated/GeoColumns";
import { ts } from "../i18n/server";
import { url as caseUrl } from "../base";
import { streamDownload } from "../download";

export function qs(q: Query): string {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries(q)) {
    if (v !== undefined && v !== null && v !== "") p.set(k, String(v));
  }
  const s = p.toString();
  return s ? `?${s}` : "";
}

async function request<T>(method: string, url: string, body?: unknown, signal?: AbortSignal): Promise<T> {
  const res = await fetch(caseUrl(url), {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal
  });
  if (!res.ok) {
    let msg = `${res.status}`;
    let code: string | undefined;
    try {
      const j = (await res.json()) as { error?: string; code?: string; targets?: number; comments?: number; assignments?: number };
      msg = j.error ?? msg;
      code = j.code;
      // Case server (ADR 0079): the session ended. The page starts over with the sign-in.
      if (res.status === 401 && j.code === "login") window.location.reload();
      if ((j.code === "comments" || j.code === "assignments") && typeof j.assignments === "number") throw new TagInUseError(ts(msg), j.assignments, j.targets ?? 0, j.comments ?? 0);
      if (j.code === "comments") throw new CommentLossError(ts(msg), j.targets ?? 0, j.comments ?? 0);
    } catch (e) {
      if (e instanceof CommentLossError) throw e;
      // response without JSON
    }
    // Fixed server messages are in the dictionary (`backend`) and translated via `ts()`; unknown ones stay as delivered.
    throw new ApiError(ts(msg), res.status, code);
  }
  if (res.status === 204) return undefined as T;
  // Not `res.json()`: large integers (raw values of time fields, 64-bit identifiers) would not stay exact.
  return parseJson(await res.text()) as T;
}

const get = <T>(url: string, signal?: AbortSignal) => request<T>("GET", url, undefined, signal);

/** Hardening: a record from a damaged case file may carry NULL or wrongly typed values.
 *  The UI relies on the shape of `ArtifactRow`; missing texts become "", missing
 *  lists [], `data` without an object becomes `{}` (text stays text, as the server delivers it). */
export function normRow<R>(r: R): R {
  if (!r || typeof r !== "object") return r;
  const o = r as Record<string, unknown>;
  const str = (k: string) => {
    if (k in o && typeof o[k] !== "string") o[k] = o[k] === null || o[k] === undefined ? "" : String(o[k]);
  };
  for (const k of ["descriptionId", "sourceRef", "path", "sourceSha256", "recordKey"]) str(k);
  if ("data" in o) o.data = normData(o.data);
  for (const k of ["tags", "media", "lists"]) if (k in o && !Array.isArray(o[k])) o[k] = [];
  if ("ts" in o && typeof o.ts !== "number") o.ts = null;
  if ("timeRaw" in o && (typeof o.timeRaw !== "object" || Array.isArray(o.timeRaw))) o.timeRaw = null;
  if ("comments" in o && typeof o.comments !== "number") o.comments = 0;
  return r;
}

function normRows<P extends { rows?: unknown }>(p: P): P {
  if (p && Array.isArray(p.rows)) p.rows.forEach(normRow);
  return p;
}

/** Adapter for the axum server of `flowN6 view`. */
export function httpAdapter(): DataAdapter {
  return {
    mode: "server",
    readOnly: false,
    meta: () => get("/api/meta"),
    tree: (q, signal) => get(`/api/tree${qs(q)}`, signal),
    artifacts: (q, signal) => get<Awaited<ReturnType<DataAdapter["artifacts"]>>>(`/api/artifacts${qs(q)}`, signal).then(normRows),
    folded: (q, signal) => get(`/api/artifacts/folded${qs(q)}`, signal),
    histogram: (q, signal) => get(`/api/artifacts/histogram${qs(q)}`, signal),
    values: (q, signal) => get(`/api/artifacts/values${qs(q)}`, signal),
    artifact: (id, signal) => get<Awaited<ReturnType<DataAdapter["artifact"]>>>(`/api/artifacts/${id}`, signal).then(normRow),
    embedStatus: () => get("/api/embed/status"),
    embedRun: (redo = false) => request("POST", "/api/embed/run", { redo }),
    embedCancel: () => request("POST", "/api/embed/cancel"),
    embedConsent: (on) => request("POST", "/api/embed/consent", { on }),
    caseChanged: () => get("/api/case-changed"),
    verifyStatus: () => get("/api/verify"),
    verifyStart: (kind) => request("POST", `/api/verify/${kind}`),
    verifyCancel: (kind) => request("POST", `/api/verify/${kind}/cancel`),
    embedSearch: (q, kind, limit = 30, signal) => get(`/api/embed/search?q=${encodeURIComponent(q)}&kind=${kind}&limit=${limit}`, signal),
    embedSimilar: (key, kind, limit = 30, signal) => get(`/api/embed/similar?key=${encodeURIComponent(key)}&kind=${kind}&limit=${limit}`, signal),
    recordByKey: (key) =>
      // Only "not found" means the record is not in the case; other errors (network, server) are reported.
      get<{ id: number }>(`/api/records/by-key?key=${encodeURIComponent(key)}`).then(
        (r) => r.id,
        (e: unknown) => {
          if (e instanceof ApiError && e.status === 404) return null;
          throw e;
        }
      ),
    artifactRaw: (id, signal) => get<Awaited<ReturnType<NonNullable<DataAdapter["artifactRaw"]>>>>(`/api/artifacts/${id}/raw`, signal),
    duplicates: (id, signal) =>
      get<Awaited<ReturnType<DataAdapter["duplicates"]>>>(`/api/artifacts/${id}/duplicates`, signal).then((d) => {
        d.rows.forEach(normRow);
        return d;
      }),
    threads: (q, signal) => get(`/api/threads${qs(q)}`, signal),
    thread: (key, signal) => get(`/api/thread${qs({ key })}`, signal),
    messages: (key, page, signal) =>
      get<Awaited<ReturnType<DataAdapter["messages"]>>>(`/api/thread/messages${qs({ key, ...page })}`, signal).then((m) => {
        if (m && Array.isArray(m.messages)) m.messages.forEach(normRow);
        return m;
      }),
    attachments: (key, page, signal) => get(`/api/thread/attachments${qs({ key, ...page })}`, signal),
    locations: (q, signal) => get<GeoColumns>(`/api/locations${qs(q)}`, signal).then(decodeGeoColumns),
    position: (q, id, signal) => get<{ index: number | null }>(`/api/artifacts/position${qs({ ...q, id, offset: undefined, limit: undefined })}`, signal).then((r) => r.index),
    mapStatus: () => get("/api/map/status"),
    setMapFile: (path) => request("POST", "/api/map/config", { pmtiles: path }),
    setNeverOnline: (on) => request("POST", "/api/map/config", { neverOnline: on }),
    mapOnline: () => get("/api/map/online"),
    events: (q, signal) => get<Awaited<ReturnType<DataAdapter["events"]>>>(`/api/timeline/events${qs(q)}`, signal).then(normRows),
    lanes: (q, signal) => get(`/api/timeline/lanes${qs(q)}`, signal),
    timeline: (q, signal) => get(`/api/timeline${qs(q)}`, signal),
    tags: () => get("/api/tags"),
    createTag: (name, color) => request("POST", "/api/tags", { name, color }),
    deleteTag: (id, confirmed) => request("DELETE", `/api/tags/${id}${confirmed ? "?confirm=true" : ""}`),
    updateTag: (id, change) => request("PATCH", `/api/tags/${id}`, change),
    setTag: (targets, tagId, on, deleteComments, duplicates) =>
      request("POST", "/api/tags", { targets, tagId, on, changed: true, ...(deleteComments ? { deleteComments: true } : {}), ...(duplicates ? { duplicates: true } : {}) }),
    notes: (target) => get(`/api/notes${qs({ target })}`),
    addNote: (target, text, tagId) => request("POST", "/api/notes", { target, text, ...(tagId ? { tagId } : {}) }),
    addNotes: (targets, text, tagId) => request("POST", "/api/notes", { targets, text, ...(tagId ? { tagId } : {}) }),
    annotateQuery: (q, action) => request("POST", "/api/annotate/query", { query: q, ...action }),
    annotateJob: (id) => get(`/api/annotate/query/${id}`),
    annotateCurrent: () => get("/api/annotate/query"),
    annotateStart: (id, deleteComments) => request("POST", `/api/annotate/query/${id}/start`, { deleteComments: !!deleteComments }),
    annotateCancel: (id) => request("POST", `/api/annotate/query/${id}/cancel`, {}),
    annotateRuns: (limit, before) => get(`/api/annotate/runs${qs({ limit, before })}`),
    annotateUndo: (run) => request("POST", `/api/annotate/runs/${run}/undo`, {}),
    deleteNote: (id) => request("DELETE", `/api/notes/${id}`),
    setBookmark: (target, on) => request("POST", "/api/bookmarks", { target, on }),
    unblur: () => get("/api/settings/unblur"),
    setUnblur: (change) => request("POST", "/api/settings/unblur", change),
    reports: () => get("/api/reports"),
    createReport: (tagIds, formats, provenance, options) => request("POST", "/api/reports", { tagIds, formats, provenance, ...options }),
    deleteReport: (id) => request("DELETE", `/api/reports/${id}`),
    reportOutline: (tagId) => get(`/api/reports/outline?tag=${tagId}`),
    reportUrl: (id, format) => caseUrl(`/api/reports/${id}/file?format=${format}`),
    activity: (limit, before) => get(`/api/activity${qs({ limit, before })}`),
    activityGrouped: (limit, before) => get(`/api/activity/grouped${qs({ limit, before })}`),
    activityRun: (run, after, limit) => get(`/api/activity/runs/${run}${qs({ after, limit })}`),
    activityCsvUrl: () => caseUrl("/api/activity/export.csv"),
    files: (dir, q, p, signal) => get(`/api/files${qs({ dir, q, recursive: p?.recursive ? "true" : undefined, offset: p?.offset || undefined, limit: p?.limit, sort: p?.sort })}`, signal),
    fileVersions: (path) => get(`/api/files/versions${qs({ path })}`),
    folderCounts: (parent, q, signal) => get(`/api/folders/counts${qs({ ...q, parent })}`, signal),
    fileContentUrl: (path) => caseUrl(`/api/files/content${qs({ path })}`),
    oneNote: (path, signal) => get(`/api/files/onenote${qs({ path })}`, signal),
    relations: (q, r, signal) => request("POST", "/api/relations", { query: q, ...r }, signal),
    warmRelations: (q) => request("POST", "/api/relations/warm", { query: q }),
    relationEvidence: (q, r, signal) => request("POST", "/api/relations/evidence", { query: q, ...r }, signal),
    relationCuration: () => get("/api/relations/curation"),
    curateRelation: (change) => request("POST", "/api/relations/curation", change),
    lists: () => get("/api/lists"),
    createList: (l) => request("POST", "/api/lists", l),
    updateList: (id, change) => request("PATCH", `/api/lists/${id}`, change),
    deleteList: (id) => request("DELETE", `/api/lists/${id}`),
    replaceListEntries: (id, src) => request("POST", `/api/lists/${id}/entries`, src),
    matchList: (id) => request("POST", `/api/lists/${id}/match`),
    listMatches: (id, limit) => get(`/api/lists/${id}/matches${qs({ limit })}`),
    similarity: () => get("/api/similarity"),
    computeSimilarity: () => request("POST", "/api/similarity/compute"),
    copies: (sha) => get(`/api/media/${sha}/copies`),
    stackCounts: (q, mode, keys, signal) => get(`/api/stacks${qs({ ...q, mode, keys: keys.join(",") })}`, signal),
    downloadCsv: async (q, columns) => {
      const query = qs({ ...q, offset: undefined, limit: undefined, columns: columns.map((c) => c.key).join(","), labels: columns.map((c) => c.label).join("\u001f") });
      if (!q.ids) {
        streamDownload(caseUrl(`/api/artifacts/export.csv${query}`));
        return;
      }
      // Selected rows (`ids`): the list does not fit into an address, so the parameters go in the
      // body. The page allows no form submission (CSP `form-action 'none'`), hence fetch and a
      // local link; a selection is small enough to hold in memory.
      const res = await fetch(caseUrl("/api/artifacts/export.csv"), { method: "POST", body: new URLSearchParams(query.slice(1)) });
      if (!res.ok) {
        const j = (await res.json().catch(() => null)) as { error?: string } | null;
        throw new Error(ts(j?.error ?? `${res.status}`));
      }
      const a = document.createElement("a");
      a.href = URL.createObjectURL(await res.blob());
      a.download = "flown6-export.csv";
      a.click();
      window.setTimeout(() => URL.revokeObjectURL(a.href), 5000);
    },
    mediaUrl: (m) => (m.blocked || m.available === null ? null : caseUrl(`/media/${m.sha256}`)),
    mediaDownloadUrl: (m, name) => (m.blocked || m.available === null ? null : caseUrl(`/media/${m.sha256}${qs({ download: "1", name })}`)),
    thumbUrl: async (m) => (m.blocked || !m.hasThumb ? null : caseUrl(`/media/${m.sha256}/thumb`)),
    frameUrl: async (m, i) => (m.blocked || !(m.frames && i < m.frames.length) ? null : caseUrl(`/media/${m.sha256}/frame/${i}`))
  };
}
