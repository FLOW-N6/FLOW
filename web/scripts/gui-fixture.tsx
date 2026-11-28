// Browser fixtures for gui-check.mjs; only loaded by the Vite dev server.
import { render } from "preact";
import { useState } from "react";
import { DataTable } from "../src/components/DataTable";
import { FilesView } from "../src/views/FilesView";
import { AppProvider } from "../src/state";
import { setAdapter, type CaseMeta, type DataAdapter, type Query } from "../src/adapter";
import { usePaged } from "../src/hooks";
import "../src/styles/app.css";
import "../src/styles/density-tokens.css";
import "../src/styles/flown6.css";
import "../src/styles/layout.css";

const root = document.getElementById("root")!;
const mode = new URLSearchParams(location.search).get("mode");
const noop = () => {};
const meta = { meta: {}, image: { available: false }, descriptions: [], groups: [] } as unknown as CaseMeta;
const requests: Query[] = [];
const pending: Array<{ resolve: (value: unknown) => void; signal?: AbortSignal }> = [];
const fileRequests: number[] = [];
setAdapter({
  readOnly: true,
  tags: async () => ({ tags: [] }),
  lists: async () => ({ lists: [] }),
  unblur: async () => ({ all: true, images: [] }),
  files: async (_dir, _q, page) => {
    const offset = page?.offset ?? 0;
    fileRequests.push(offset);
    if (mode === "files-error" && fileRequests.length === 1) throw new Error("Directory unavailable");
    const end = Math.min(240, offset + 200);
    return {
      dir: "", dirs: [], files: Array.from({ length: end - offset }, (_, i) => ({
        path: `file-${offset + i}`, name: `file-${offset + i}`, kind: "file", size: 1, records: 0, inCase: false
      })), source: "case", caseFiles: 240, totalFiles: 240, truncated: end < 240
    };
  }
} as DataAdapter);
function Paged() {
  const [query, change] = useState("a");
  const page = usePaged<{ id: number }>((q, signal) => {
    requests.push(q);
    return new Promise((resolve) => pending.push({ resolve, signal }));
  }, { q: query }, 0, 2);
  Object.assign(window, { paging: { ...page, change, requests, pending } });
  return <div>{page.rows.map((r) => <span key={r.id} data-id={r.id}>{r.id}</span>)}</div>;
}
function Table() {
  const [selected, select] = useState<string | null>(null);
  return <DataTable rows={Array.from({ length: 10000 }, (_, id) => ({ id }))} total={10000}
    columns={[{ key: "id", label: "ID", width: 1600, value: (r) => String(r.id) }]}
    rowKey={(r) => String(r.id)} selectedKey={selected} onSelect={(r) => select(String(r.id))}
    sort={null} onSort={noop} filters={{}} onFilter={noop} showFilters={false} />;
}
Object.assign(window, { fileRequests });
render(<AppProvider meta={meta}>{mode?.startsWith("files") ? <FilesView /> : mode === "paged" ? <Paged /> : <Table />}</AppProvider>, root);
