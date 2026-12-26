import { Busy } from "../components/Busy";
import { useEffect, useMemo, useRef, useState } from "react";
import { useDialog } from "./useDialog";
import { BrowserAccessSection } from "./BrowserAccess";
import { formatBytes, formatCount, formatShortTime } from "../format";
import { t, useLang } from "../i18n";
import { FilePicker } from "./FilePicker";
import { phaseLine } from "./phase";
import { priorityLabel } from "./Processing";
import { makeLauncher, net, type CaseEntry, type NetConfig, type NetShare, type NodeOverview, type NodeRole, type NodeStatus, type Overview, type Priority, type QueueEntry, type RunInfo, type ShareCheck } from "./api";
import { ts } from "../i18n/server";
import { sharedPoll, usePoll } from "./usePoll";

/** The network overview, asked once for FLOW and the dashboard together. */
export const netOverview = sharedPoll(() => net.overview());

// Network mode (ADR 0034): settings, dashboard, choice of the computer for a section and
// case node of a case. Without network mode only the dashboard shows something (this computer).

const PRIORITIES: Priority[] = ["low", "normal", "high", "urgent"];

export function roleLabel(r: NodeRole): string {
  const m: Record<NodeRole, string> = { imager: "FLOW Acquire", processor: "FLOW Process", agent: t("FLOW Identify"), case: t("Case node"), ai: t("AI services") };
  return m[r] ?? r;
}

function programLabel(p: string): string {
  const m: Record<string, string> = { processing: "FLOW Process", cli: "FLOW Process (CLI)", analyse: t("FLOW Identify"), image: t("Disk image"), "live-volatile": t("Volatile data"), "live-memory": t("Memory (RAM)") };
  return m[p] ?? p;
}

function stateLabel(s: string): string {
  const m: Record<string, string> = { running: t("running"), done: t("completed"), failed: t("failed"), cancelled: t("cancelled"), interrupted: t("interrupted"), queued: t("waiting") };
  return m[s] ?? s;
}

function baseName(p: string | null | undefined): string {
  if (!p) return "–";
  const parts = p.split(/[\\/]+/).filter(Boolean);
  return parts[parts.length - 1] ?? p;
}

/** Result of a run: `…/<fall>/case.db` → `<fall>`, `…/asservate/A1/case.db` → `<fall> · A1`. */
function resultName(p: string | null | undefined): string {
  if (!p) return "–";
  const parts = p.split(/[\\/]+/).filter(Boolean);
  const file = parts[parts.length - 1] ?? p;
  if (file !== "case.db" || parts.length < 2) return file;
  if (parts.length >= 4 && parts[parts.length - 3] === "asservate") return `${parts[parts.length - 4]} · ${parts[parts.length - 2]}`;
  return parts[parts.length - 2];
}

/** Time of day with its zone (the date on other days), in the display zone. */
const clock = (ms: number | null | undefined): string => (ms ? formatShortTime(ms) : "–");

function duration(from: number, to: number): string {
  const s = Math.max(0, Math.round((to - from) / 1000));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
}

function who(by: { orchestrator?: string; user?: string } | null | undefined): string {
  if (!by) return "";
  return [by.user, by.orchestrator].filter(Boolean).join(" @ ");
}

// ------------------------------------------------------------------ Settings

/** Dialog „Network mode“ (settings of FLOW). */
export function NetworkDialog({ roots, onClose, onChanged }: { roots: Array<{ label: string; path: string }>; onClose: () => void; onChanged: (c: NetConfig) => void }) {
  useLang();
  const [cfg, setCfg] = useState<NetConfig | null>(null);
  const [draft, setDraft] = useState<{ name: string; serve: boolean; port: string; roles: NodeRole[]; slots: string; shares: NetShare[]; systemDisk: boolean } | null>(null);
  const [checks, setChecks] = useState<Record<string, ShareCheck>>({});
  const [err, setErr] = useState<string | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [addr, setAddr] = useState("");
  const [code, setCode] = useState("");
  const [pick, setPick] = useState<number | null>(null);
  // The form as last loaded or saved: closing with other values asks first.
  const [saved, setSaved] = useState("");
  const savedNow = useRef(saved);
  const [browserDirty, setBrowserDirty] = useState(false);
  const dialog = useRef<HTMLDivElement>(null);
  // Escape goes the same way as the close button (asks first when something is unsaved).
  useDialog(dialog, () => close());

  /** `keep`: the answer to another action (pairing, removing, on/off) – input not saved yet stays. */
  const take = (c: NetConfig, keep = false) => {
    setCfg(c);
    const d = { name: c.name, serve: c.serve, port: String(c.port), roles: c.roles, slots: String(c.processSlots), shares: c.shares.length ? c.shares : [{ name: "cases", path: "" }], systemDisk: c.allowRemoteSystemDisk };
    const before = savedNow.current;
    setDraft((prev) => (keep && prev && JSON.stringify(prev) !== before ? prev : d));
    savedNow.current = JSON.stringify(d);
    setSaved(savedNow.current);
    onChanged(c);
  };
  const dirty = (!!draft && JSON.stringify(draft) !== saved) || browserDirty;
  const close = () => {
    if (dirty && !window.confirm(t("Close without saving the changes?"))) return;
    onClose();
  };

  useEffect(() => {
    net
      .config()
      .then(take)
      .catch((e: Error) => setErr(e.message));
  }, []);

  // Keep the pairing code and server state up to date while the dialog is open.
  usePoll(
    () =>
      !cfg?.enabled || !cfg.serve
        ? null
        : {
            fetch: () => net.config(),
            onData: (c) => setCfg((prev) => (prev ? { ...prev, pairingCode: c.pairingCode, server: c.server, peers: c.peers } : c)),
            // Errors are passing here: ask again in the next round.
            onError: () => 3000,
            interval: 3000
          },
    [cfg?.enabled, cfg?.serve]
  );

  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setErr(null);
    setMsg(null);
    try {
      await f();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const toggle = (enabled: boolean) => run(async () => take(await net.save({ enabled }), true));

  const save = () =>
    run(async () => {
      if (!draft) return;
      const shares = draft.shares.filter((s) => s.name.trim() || s.path.trim());
      take(await net.save({ name: draft.name, serve: draft.serve, port: Number(draft.port) || 7346, roles: draft.roles, processSlots: Number(draft.slots) || 0, shares, allowRemoteSystemDisk: draft.systemDisk }));
      setMsg(t("Saved."));
    });

  const check = () =>
    run(async () => {
      if (!draft) return;
      const r = await net.checkShares(draft.shares.filter((s) => s.path.trim()));
      setChecks(Object.fromEntries(r.rows.map((x) => [x.name, x])));
    });

  const pair = () =>
    run(async () => {
      const r = await net.pair(addr.trim(), code.trim());
      setAddr("");
      setCode("");
      setMsg(t("Node “{name}” paired (fingerprint {fp}).", { name: r.node.name, fp: r.short }));
      take(await net.config(), true);
    });

  const setShare = (i: number, patch: Partial<NetShare>) => draft && setDraft({ ...draft, shares: draft.shares.map((s, j) => (j === i ? { ...s, ...patch } : s)) });

  return (
    <div className="wb-picker" role="presentation" onMouseDown={(e) => e.target === e.currentTarget && close()}>
      <div ref={dialog} className="wb-picker__dialog net-dialog" role="dialog" aria-modal="true" aria-label={t("Network mode")}>
        <header className="wb-picker__head">
          <h3>{t("Network mode")}</h3>
          <button type="button" className="wb-source__close" aria-label={t("Close")} onClick={close}>
            ×
          </button>
        </header>
        <div className="net-dialog__body">
          {!cfg || !draft ? (
            err ? <p className="wb-error">{err}</p> : <Busy variant="block" />
          ) : (
            <>
              <label className="net-switch">
                <input type="checkbox" checked={cfg.enabled} disabled={busy} onChange={(e) => void toggle((e.target as HTMLInputElement).checked)} />
                <span>
                  <strong>{t("Turn on network mode")}</strong>
                  <span className="reports-hint">{t("Connect other computers on the same LAN as imager, processing, agent or case nodes. Without network mode everything runs on this computer and FLOW opens no network connection.")}</span>
                </span>
              </label>
              {cfg.enabled ? (
                <>
                  <section className="net-section">
                    <h4>{t("This computer")}</h4>
                    <div className="wb-row">
                      <label className="wb-inline-label">
                        {t("Name")}
                        <input className="wb-input" value={draft.name} onInput={(e) => setDraft({ ...draft, name: (e.target as HTMLInputElement).value })} />
                      </label>
                      {cfg.identity ? (
                        <span className="reports-hint" title={cfg.identity.fingerprint}>
                          {t("Fingerprint")} <code>{cfg.identity.short}</code>
                        </span>
                      ) : null}
                    </div>
                  </section>

                  <section className="net-section">
                    <h4>{t("Shared storage")}</h4>
                    <p className="reports-hint">{t("Images and cases that nodes work on live on shares. Every computer enters the same name with its own path (e.g. \\\\nas\\cases, Z:\\ or /mnt/cases).")}</p>
                    <table className="net-table">
                      <thead>
                        <tr>
                          <th>{t("Name")}</th>
                          <th>{t("Path on this computer")}</th>
                          <th>{t("Status")}</th>
                          <th />
                        </tr>
                      </thead>
                      <tbody>
                        {draft.shares.map((s, i) => {
                          // Only for the path that was checked, not for one typed since.
                          const c = checks[s.name]?.path === s.path ? checks[s.name] : undefined;
                          return (
                            <tr key={i}>
                              <td>
                                <input className="wb-input wb-input--short" aria-label={t("Share name")} value={s.name} onInput={(e) => setShare(i, { name: (e.target as HTMLInputElement).value })} />
                              </td>
                              <td>
                                <div className="wb-row">
                                  <input className="wb-input" aria-label={t("Share path")} value={s.path} onInput={(e) => setShare(i, { path: (e.target as HTMLInputElement).value })} />
                                  <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" onClick={() => setPick(i)}>
                                    {t("Choose …")}
                                  </button>
                                </div>
                              </td>
                              <td>{c ? c.ok ? <span className="wb-badge">{t("ok, {free} free", { free: formatBytes(c.free ?? null) })}</span> : <span className="wb-badge hx3-badge--warn" title={ts(c.error)}>{ts(c.error)}</span> : "–"}</td>
                              <td>
                                <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" aria-label={t("Remove share")} onClick={() => setDraft({ ...draft, shares: draft.shares.filter((_, j) => j !== i) })}>
                                  ×
                                </button>
                              </td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                    <div className="wb-row">
                      <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" onClick={() => setDraft({ ...draft, shares: [...draft.shares, { name: "", path: "" }] })}>
                        {t("Add share")}
                      </button>
                      <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" disabled={busy} onClick={() => void check()}>
                        {t("Check access")}
                      </button>
                    </div>
                  </section>

                  <section className="net-section">
                    <label className="net-switch">
                      <input type="checkbox" checked={draft.serve} onChange={(e) => setDraft({ ...draft, serve: (e.target as HTMLInputElement).checked })} />
                      <span>
                        <strong>{t("Share this computer as a node")}</strong>
                        <span className="reports-hint">{t("Paired orchestrators may create images, run processing and FLOW Identify or maintain cases here. Connections are encrypted only (TLS).")}</span>
                      </span>
                    </label>
                    {draft.serve ? (
                      <>
                        <div className="wb-row">
                          <label className="wb-inline-label">
                            {t("Port")}
                            <input className="wb-input wb-input--short" inputMode="numeric" value={draft.port} onInput={(e) => setDraft({ ...draft, port: (e.target as HTMLInputElement).value })} />
                          </label>
                          <label className="wb-inline-label">
                            {t("Concurrent processing")}
                            {/* "0": automatic, from cores and free memory like the local "Concurrent runs". */}
                            <select className="wb-input wb-input--short" value={draft.slots} onChange={(e) => setDraft({ ...draft, slots: (e.target as HTMLSelectElement).value })}>
                              <option value="0">{t("Automatic ({n})", { n: cfg.processSlotsAuto ?? 1 })}</option>
                              {Array.from({ length: 16 }, (_, i) => i + 1).map((n) => (
                                <option key={n} value={String(n)}>
                                  {n}
                                </option>
                              ))}
                            </select>
                          </label>
                        </div>
                        <fieldset className="net-roles">
                          <legend>{t("Roles")}</legend>
                          {cfg.allRoles.map((r) => (
                            <label key={r}>
                              <input
                                type="checkbox"
                                checked={draft.roles.includes(r)}
                                onChange={(e) => setDraft({ ...draft, roles: (e.target as HTMLInputElement).checked ? [...draft.roles, r] : draft.roles.filter((x) => x !== r) })}
                              />{" "}
                              {roleLabel(r)}
                            </label>
                          ))}
                        </fieldset>
                        {draft.roles.includes("imager") ? (
                          <label className="net-switch">
                            <input type="checkbox" checked={draft.systemDisk} onChange={(e) => setDraft({ ...draft, systemDisk: (e.target as HTMLInputElement).checked })} />
                            <span>
                              <strong>{t("Orchestrators may image this computer's system disk")}</strong>
                              <span className="reports-hint">{t("Off: paired orchestrators can only image and browse drives from this computer's device list that FLOW does not run from. On: also the system disk – with it the whole file system of this computer, including other users' files.")}</span>
                            </span>
                          </label>
                        ) : null}
                        {cfg.serve ? (
                          <div className="net-serve">
                            {cfg.server.running ? (
                              <p>
                                {t("Node is running on port {port}.", { port: cfg.port })} {t("Pairing code for an orchestrator:")} <code className="net-code">{cfg.pairingCode ?? "–"}</code>{" "}
                                <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" disabled={busy} onClick={() => void run(async () => setCfg({ ...cfg, pairingCode: (await net.newCode()).pairingCode }))}>
                                  {t("New code")}
                                </button>
                              </p>
                            ) : cfg.server.error ? (
                              <p className="wb-error">{ts(cfg.server.error)}</p>
                            ) : cfg.pairingCode ? (
                              <p>
                                {t("The node runs in another program on this computer. Pairing code:")} <code className="net-code">{cfg.pairingCode}</code>
                              </p>
                            ) : null}
                            <h5>{t("Paired orchestrators")}</h5>
                            {cfg.peers.length ? (
                              <ul className="net-list">
                                {cfg.peers.map((p) => (
                                  <li key={p.id}>
                                    <strong>{p.name}</strong> <code title={p.fingerprint}>{p.id}</code>
                                    <span className="reports-hint"> · {clock(p.pairedMs)}</span>
                                    <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" disabled={busy} onClick={() => window.confirm(t("Remove orchestrator “{name}”? It will no longer be able to submit jobs.", { name: p.name })) && void run(async () => take(await net.removePeer(p.id), true))}>
                                      {t("Remove")}
                                    </button>
                                  </li>
                                ))}
                              </ul>
                            ) : (
                              <p className="reports-hint">{t("None yet.")}</p>
                            )}
                          </div>
                        ) : null}
                      </>
                    ) : null}
                  </section>

                  <div className="wb-row net-save">
                    <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy} onClick={() => void save()}>
                      {t("Save")}
                    </button>
                  </div>

                  <BrowserAccessSection serving={cfg.serve && cfg.roles.includes("case")} onDirty={setBrowserDirty} />

                  <section className="net-section">
                    <h4>{t("Nodes")}</h4>
                    {cfg.nodes.length ? (
                      <ul className="net-list">
                        {cfg.nodes.map((n) => (
                          <li key={n.id}>
                            <strong>{n.name}</strong> <span className="reports-hint">{n.addr}</span> {n.roles.map((r) => <span key={r} className="wb-badge">{roleLabel(r)}</span>)}
                            <code title={n.fingerprint}>{n.id}</code>
                            <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" disabled={busy} onClick={() => window.confirm(t("Remove node “{name}”?", { name: n.name })) && void run(async () => {
                              await net.removeNode(n.id);
                              take(await net.config(), true);
                            })}>
                              {t("Remove")}
                            </button>
                          </li>
                        ))}
                      </ul>
                    ) : (
                      <p className="reports-hint">{t("No nodes yet. On the node, start FLOW with “Share this computer as a node” (or `flowN6 node`), then enter its address and the displayed code here.")}</p>
                    )}
                    <div className="wb-row">
                      <input className="wb-input" aria-label={t("Node address")} placeholder={t("Address, e.g. 192.168.1.20 or lab-pc2:7346")} value={addr} onInput={(e) => setAddr((e.target as HTMLInputElement).value)} />
                      <input className="wb-input wb-input--short" aria-label={t("Pairing code")} placeholder="XXXX-XXXX-XXXX" value={code} onInput={(e) => setCode((e.target as HTMLInputElement).value)} />
                      <button type="button" className="hx3-btn hx3-btn--sm" disabled={busy || !addr.trim() || !code.trim()} onClick={() => void pair()}>
                        {t("Add node")}
                      </button>
                    </div>
                  </section>
                </>
              ) : null}
              {msg ? <p role="status">{msg}</p> : null}
              {err ? <p className="wb-error">{err}</p> : null}
            </>
          )}
        </div>
      </div>
      {pick !== null && draft ? (
        <FilePicker
          mode="dir"
          heading={t("Choose share folder")}
          roots={roots}
          start={draft.shares[pick]?.path ?? ""}
          onCancel={() => setPick(null)}
          onPick={(p) => {
            setShare(pick, { path: p });
            setPick(null);
          }}
        />
      ) : null}
    </div>
  );
}

// ------------------------------------------------------------------ Choice of the computer

/** A computer a section can run on: this one (`null`) or a node. */
export interface Target {
  id: string | null;
  name: string;
  ok: boolean;
  why?: string;
  queued: number;
}

/** Waiting jobs of a machine: the node's count (its status lists at most 200), else the list. */
function waitingOf(st: { queue: QueueEntry[]; queueWaiting?: number }): number {
  return st.queueWaiting ?? st.queue.filter((q) => q.status === "queued").length;
}

/** Computers for a role; compatible, reachable nodes first, by queue length. */
export function targetsFor(ov: Overview | null, role: NodeRole): Target[] {
  const local: Target = { id: null, name: t("This computer"), ok: true, queued: 0 };
  if (!ov?.enabled) return [local];
  const nodes: Target[] = ov.nodes
    .filter((n) => n.roles.includes(role) || n.status?.roles.includes(role))
    .map((n) => ({
      id: n.id,
      name: n.name,
      ok: n.online && n.compatible === true && !!n.status?.roles.includes(role),
      why: !n.online ? t("not reachable") : n.compatible === false ? (n.incompatible ?? t("not compatible")) : !n.status?.roles.includes(role) ? t("role missing") : undefined,
      queued: n.status ? waitingOf(n.status) : 0
    }));
  return [local, ...nodes];
}

/** Best node for a role (shortest queue); `null` = this computer. */
export function autoTarget(ov: Overview | null, role: NodeRole): string | null {
  const ok = targetsFor(ov, role).filter((x) => x.id && x.ok);
  ok.sort((a, b) => a.queued - b.queued);
  return ok[0]?.id ?? null;
}

export function NodePicker({ ov, role, value, onChange }: { ov: Overview | null; role: NodeRole; value: string | null; onChange: (id: string | null) => void }) {
  const list = targetsFor(ov, role);
  if (list.length < 2) return null;
  const best = autoTarget(ov, role);
  return (
    <label className="net-picker" title={t("Which computer this area works on. You then choose files in that computer's file system; results belong on a share.")}>
      <span>{t("Run on")}</span>
      <select value={value ?? ""} onChange={(e) => onChange((e.target as HTMLSelectElement).value || null)}>
        {list.map((x) => (
          <option key={x.id ?? "local"} value={x.id ?? ""} disabled={!x.ok}>
            {x.name}
            {x.id && x.id === best ? ` (${t("recommended")})` : ""}
            {x.queued ? ` · ${t("{n} waiting", { n: x.queued })}` : ""}
            {x.why ? ` · ${ts(x.why)}` : ""}
          </option>
        ))}
      </select>
    </label>
  );
}

/** Interface for a section on the selected computer. */
export function useTargetLauncher(node: string | null) {
  return useMemo(() => makeLauncher(net.base(node), node), [node]);
}

// ------------------------------------------------------------------ Dashboard

interface Machine {
  key: string;
  node: string | null;
  name: string;
  addr?: string;
  online: boolean;
  compatible: boolean;
  why?: string | null;
  error?: string;
  status?: NodeStatus;
}

function machines(ov: Overview): Machine[] {
  const self: Machine = { key: "self", node: null, name: ov.self.name ? `${ov.self.name} (${t("this computer")})` : t("This computer"), online: true, compatible: true, status: ov.self };
  return [
    self,
    ...ov.nodes.map((n: NodeOverview) => ({ key: n.id, node: n.id, name: n.name, addr: n.addr, online: n.online, compatible: n.compatible !== false, why: n.incompatible, error: n.error, status: n.status }))
  ];
}

interface RunRow {
  m: Machine;
  r: RunInfo;
  q?: QueueEntry;
}

function Bar({ percent }: { percent: number | null | undefined }) {
  if (percent === null || percent === undefined) return <div className="wb-progress net-bar" role="progressbar" aria-label={t("Progress")} />;
  return (
    <div className="net-bar net-bar--known" role="progressbar" aria-label={t("Progress")} aria-valuenow={Math.round(percent)} aria-valuemin={0} aria-valuemax={100}>
      <span style={{ width: `${Math.max(2, Math.min(100, percent))}%` }} />
    </div>
  );
}

/** Dashboard: running and waiting jobs, recently finished, computers, cases of the case nodes. */
export function Dashboard({ cases, onOpenCase, onNetwork, toast }: { cases: CaseEntry[] | null; onOpenCase: (path: string, image: string | null, name: string, node: string | null) => void; onNetwork: () => void; toast: (text: string, error?: boolean) => void }) {
  useLang();
  const [ov, setOv] = useState<Overview | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [now, setNow] = useState(Date.now());
  netOverview.use(
    true,
    2000,
    (o) => {
      setOv(o);
      setErr(null);
      setNow(o.now);
    },
    (e) => setErr((e as Error).message),
    []
  );
  const load = netOverview.refresh;

  const act = async (f: () => Promise<unknown>, done?: string) => {
    try {
      await f();
      if (done) toast(done);
      void load();
    } catch (e) {
      toast((e as Error).message, true);
    }
  };

  if (!ov) return <section className="net-dash">{err ? <p className="wb-error">{err}</p> : <Busy variant="block" />}</section>;

  const ms = machines(ov);
  const running: RunRow[] = [];
  const finished: RunRow[] = [];
  const queued: Array<{ m: Machine; q: QueueEntry }> = [];
  // Waiting jobs a node did not list (its status carries at most 200), per machine.
  const more: Array<{ m: Machine; n: number }> = [];
  let waitingTotal = 0;
  for (const m of ms) {
    const st = m.status;
    if (!st) continue;
    const listed = st.queue.filter((q) => q.status === "queued");
    for (const q of listed) queued.push({ m, q });
    const all = waitingOf(st);
    waitingTotal += all;
    if (all > listed.length) more.push({ m, n: all - listed.length });
    for (const r of st.runs) {
      const q = st.queue.find((x) => x.runId === r.id);
      (r.state === "running" ? running : finished).push({ m, r, q });
    }
  }
  finished.sort((a, b) => (b.r.finishedMs ?? b.r.updatedMs) - (a.r.finishedMs ?? a.r.updatedMs));
  const prioOrder = (p: Priority) => PRIORITIES.indexOf(p);
  // Priority, then the node's start order (submitters take turns within a priority, ADR 0034).
  queued.sort((a, b) => prioOrder(b.q.priority) - prioOrder(a.q.priority) || (a.q.position ?? Infinity) - (b.q.position ?? Infinity) || a.q.queuedMs - b.q.queuedMs);
  const online = ms.filter((m) => m.online).length;
  const failedToday = finished.filter((f) => f.r.state === "failed" && now - (f.r.finishedMs ?? 0) < 86_400_000).length;
  const falls = ms.flatMap((m) => (m.status?.falls ?? []).map((f) => ({ m, f })));

  const cancel = (row: RunRow) => {
    const st = row.m.status;
    if (row.q) return act(() => net.cancelJob(row.m.node, row.q!.id), t("Cancellation requested."));
    const c = st?.controls.find((x) => x.runId === row.r.id);
    if (!c) return toast(t("This run cannot be cancelled here (e.g. `flowN6 run` in a console)."), true);
    return act(() => (c.kind === "image" ? net.cancelImage(row.m.node, c.id) : c.kind === "live" ? net.cancelLive(row.m.node, c.id) : net.cancelAnalyse(row.m.node, c.id)), t("Cancellation requested."));
  };

  return (
    <section className="net-dash" aria-label={t("Dashboard")}>
      <div className="wb-tiles net-dash__tiles">
        <div className="wb-tile">
          <strong>{formatCount(running.length)}</strong>
          <span>{t("running jobs")}</span>
        </div>
        <div className="wb-tile">
          <strong>{formatCount(waitingTotal)}</strong>
          <span>{t("in queues")}</span>
        </div>
        <div className={online < ms.length ? "wb-tile wb-tile--warn" : "wb-tile"}>
          <strong>
            {online}/{ms.length}
          </strong>
          <span>{t("computers reachable")}</span>
        </div>
        <div className={failedToday ? "wb-tile wb-tile--warn" : "wb-tile"}>
          <strong>{formatCount(failedToday)}</strong>
          <span>{t("failed (24 h)")}</span>
        </div>
      </div>
      {!ov.enabled ? (
        <p className="reports-hint">
          {t("Network mode off: the dashboard shows this computer.")}{" "}
          <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" onClick={onNetwork}>
            {t("Network mode …")}
          </button>
        </p>
      ) : null}

      <div className="net-dash__grid">
        <section className="net-card net-card--wide">
          <h3>{t("Running jobs")}</h3>
          {running.length ? (
            <table className="net-table">
              <thead>
                <tr>
                  <th>{t("Type")}</th>
                  <th>{t("Source → target")}</th>
                  <th>{t("Computers")}</th>
                  <th>{t("Progress")}</th>
                  <th>{t("Duration")}</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {running.map((row) => (
                  <tr key={`${row.m.key}:${row.r.id}`}>
                    <td>{programLabel(row.r.program)}</td>
                    <td title={`${row.r.image}\n→ ${row.r.output ?? ""}`}>
                      {baseName(row.r.image)} → {resultName(row.r.output)}
                      {row.q?.submittedBy ? <span className="reports-hint"> · {who(row.q.submittedBy)}</span> : null}
                    </td>
                    <td>{row.m.name}</td>
                    <td className="net-progress">
                      <Bar percent={row.r.progress.percent} />
                      <span className="reports-hint">{phaseLine(row.r.phase, row.r.step, row.r.progress.percent) || row.r.phase}</span>
                    </td>
                    <td>{duration(row.r.startedMs, now)}</td>
                    <td>
                      <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" onClick={() => window.confirm(t("Cancel this job?")) && void cancel(row)}>
                        {t("Cancel")}
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          ) : (
            <p className="reports-hint">{t("Nothing is running right now.")}</p>
          )}
        </section>

        <section className="net-card net-card--wide">
          <h3>{t("Queue")}</h3>
          {queued.length ? (
            <table className="net-table">
              <thead>
                <tr>
                  <th>{t("Image")}</th>
                  <th>{t("Computers")}</th>
                  <th>{t("Submitted")}</th>
                  <th>{t("Priority")}</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {queued.map(({ m, q }) => (
                  <tr key={`${m.key}:${q.id}`}>
                    <td title={`${q.image}\n→ ${q.case}`}>{baseName(q.image)}</td>
                    <td>
                      {m.name}
                      {q.position ? <span className="reports-hint"> · #{q.position}</span> : null}
                    </td>
                    <td>
                      {clock(q.queuedMs)} <span className="reports-hint">{who(q.submittedBy)}</span>
                      {q.history.length ? (
                        <span className="reports-hint" title={q.history.filter((h) => h.from && h.to).map((h) => `${clock(h.ms)} ${who(h.by)}: ${priorityLabel(h.from ?? "normal")} → ${priorityLabel(h.to ?? "normal")}`).join("\n")}>
                          {" "}
                          · {t("priority changed")}
                        </span>
                      ) : null}
                    </td>
                    <td>
                      <select aria-label={t("Priority")} value={q.priority} onChange={(e) => void act(() => net.setPriority(m.node, q.id, (e.target as HTMLSelectElement).value as Priority))}>
                        {PRIORITIES.map((p) => (
                          <option key={p} value={p}>
                            {priorityLabel(p)}
                          </option>
                        ))}
                      </select>
                    </td>
                    <td>
                      <button type="button" className="hx3-btn hx3-btn--sm hx3-btn--quiet" onClick={() => window.confirm(t("Remove the job from the queue?")) && void act(() => net.cancelJob(m.node, q.id))}>
                        {t("Remove")}
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          ) : null}
          {more.map(({ m, n }) => (
            <p key={m.key} className="reports-hint">
              {t("+ {n} more waiting on {name}", { n: formatCount(n), name: m.name })}
            </p>
          ))}
          {!queued.length && !more.length ? <p className="reports-hint">{t("No queued jobs.")}</p> : null}
        </section>

        <section className="net-card net-card--wide">
          <h3>{t("Recently finished")}</h3>
          {finished.length ? (
            <table className="net-table">
              <tbody>
                {finished.slice(0, 15).map((row) => {
                  const canOpen = row.r.state === "done" && row.r.output && row.r.outputExists !== false && row.r.program !== "analyse" && row.r.program !== "image";
                  return (
                    <tr key={`${row.m.key}:${row.r.id}`}>
                      <td>
                        <span className={row.r.state === "failed" || row.r.state === "interrupted" ? "wb-badge hx3-badge--warn" : "wb-badge"}>{stateLabel(row.r.state)}</span>
                        {row.r.state === "cancelled" && row.r.cancelledBy ? <span className="reports-hint"> {t("by {who}", { who: who(row.r.cancelledBy) })}</span> : null}
                      </td>
                      <td>{programLabel(row.r.program)}</td>
                      <td title={`${row.r.image}\n→ ${row.r.output ?? ""}${row.r.error ? `\n${ts(row.r.error)}` : ""}`}>
                        {baseName(row.r.image)} → {resultName(row.r.output)}
                        {row.r.artifacts != null ? <span className="reports-hint"> · {t("{n} artifacts", { n: formatCount(row.r.artifacts) })}</span> : null}
                        {row.r.error ? <span className="net-err"> · {ts(row.r.error)}</span> : null}
                      </td>
                      <td>{row.m.name}</td>
                      <td>{clock(row.r.finishedMs ?? row.r.updatedMs)}</td>
                      <td>
                        {canOpen ? (
                          <button type="button" className="hx3-btn hx3-btn--sm" onClick={() => onOpenCase(row.r.output ?? "", row.r.image, resultName(row.r.output), row.m.node)}>
                            {t("Open")}
                          </button>
                        ) : null}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          ) : (
            <p className="reports-hint">{t("Nothing finished yet.")}</p>
          )}
        </section>

        <section className="net-card">
          <h3>{t("Computers")}</h3>
          <ul className="net-machines">
            {ms.map((m) => {
              const r = m.status?.resources;
              return (
                <li key={m.key} className={!m.online ? "net-machine net-machine--off" : !m.compatible ? "net-machine net-machine--warn" : "net-machine"}>
                  <div>
                    <strong>{m.name}</strong> {m.addr ? <span className="reports-hint">{m.addr}</span> : null}
                  </div>
                  {!m.online ? (
                    <span className="net-err">{m.error ? ts(m.error) : t("not reachable")}</span>
                  ) : (
                    <>
                      {!m.compatible ? <span className="net-err">{t("Not compatible: {why}", { why: m.why ? ts(m.why) : "?" })}</span> : null}
                      <div className="net-machine__roles">{(m.status?.roles ?? []).map((x) => <span key={x} className="wb-badge">{roleLabel(x)}</span>)}</div>
                      {r ? (
                        <span className="reports-hint">
                          {t("{n} cores", { n: r.cpus })}
                          {r.load1 != null ? ` · ${t("Load {l}", { l: r.load1.toFixed(1) })}` : ""}
                          {r.memTotal ? ` · ${t("RAM {free} of {total} free", { free: formatBytes(r.memAvailable), total: formatBytes(r.memTotal) })}` : ""}
                        </span>
                      ) : null}
                      {(m.status?.shares ?? []).map((s) => (
                        <span key={s.name} className={s.ok ? "reports-hint" : "net-err"} title={s.path}>
                          {s.name}: {s.ok ? t("{free} free", { free: formatBytes(s.free ?? null) }) : ts(s.error)}
                        </span>
                      ))}
                      {m.status?.slots ? <span className="reports-hint">{t("Concurrent processing: {n}", { n: m.status.slotsAuto ? t("Automatic ({n})", { n: m.status.slots }) : m.status.slots })}</span> : null}
                      <span className="reports-hint">
                        FLOW {m.status?.versions.program} · {t("Engine")} {m.status?.versions.engine}
                      </span>
                    </>
                  )}
                </li>
              );
            })}
          </ul>
        </section>

        <section className="net-card">
          <h3>{t("Cases")}</h3>
          {falls.length ? (
            <ul className="net-list">
              {falls.map(({ m, f }) => (
                <li key={`${m.key}:${f.path}`}>
                  <strong>{f.name ?? baseName(f.path)}</strong>
                  {f.reference ? <span className="reports-hint"> · {f.reference}</span> : null}
                  <span className="reports-hint"> · {t("Case node {name}", { name: m.name })}</span>
                  {f.exhibits != null ? <span className="reports-hint"> · {t("{n} exhibits", { n: f.exhibits })}</span> : null}
                  {f.pending?.length ? <span className="wb-badge hx3-badge--warn" title={f.pending.map((p) => `${p.id} ${p.name}${p.error ? `: ${ts(p.error)}` : ""}`).join("\n")}>{t("{n} pending", { n: f.pending.length })}</span> : null}
                  {f.error ? <span className="net-err"> · {ts(f.error)}</span> : null}
                </li>
              ))}
            </ul>
          ) : (
            <p className="reports-hint">{t("No computer currently maintains a case as case node.")}</p>
          )}
          {cases?.length ? (
            <>
              <h4>{t("Recently opened")}</h4>
              <ul className="net-list">
                {cases
                  .filter((c) => c.state === "ok")
                  .slice(0, 6)
                  .map((c) => (
                    <li key={c.path}>
                      <button type="button" className="hx3-more__row" onClick={() => onOpenCase(c.path, c.image ?? c.facts?.image ?? null, c.name, null)}>
                        <span>{c.name}</span>
                        <span>{c.facts?.artifacts != null ? formatCount(c.facts.artifacts) : ""}</span>
                      </button>
                    </li>
                  ))}
              </ul>
            </>
          ) : null}
        </section>
      </div>
    </section>
  );
}

// ------------------------------------------------------------------ Case node of a case

export function CaseNodeDialog({ c, ov, onClose, onDone }: { c: CaseEntry; ov: Overview | null; onClose: () => void; onDone: () => void }) {
  useLang();
  const fall = c.fall;
  const options = useMemo(() => {
    const list: Array<{ id: string; name: string; ok: boolean }> = [];
    if (ov?.self.serve && ov.self.roles.includes("case") && ov.self.id) list.push({ id: "self", name: `${ov.self.name} (${t("this computer")})`, ok: true });
    for (const n of ov?.nodes ?? []) if (n.roles.includes("case") || n.status?.roles.includes("case")) list.push({ id: n.id, name: n.name, ok: n.online && n.compatible !== false });
    return list;
  }, [ov]);
  // Without an own choice the first reachable computer applies – even if the overview only arrives after
  // opening (the field already shows it then; "Set" would otherwise stay blocked).
  const [picked, setNode] = useState("");
  const node = picked || (options.find((o) => o.ok)?.id ?? "");
  const [force, setForce] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const current = fall?.caseNode;
  const dialog = useRef<HTMLDivElement>(null);
  useDialog(dialog, onClose);
  const save = async () => {
    setBusy(true);
    setErr(null);
    try {
      await net.setCaseNode(c.path, node, force);
      onDone();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="wb-picker" role="presentation" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div ref={dialog} className="wb-picker__dialog hx3-portable" role="dialog" aria-modal="true" aria-label={t("Set case node")}>
        <header className="wb-picker__head">
          <h3>{t("Case node for {name}", { name: c.name })}</h3>
          <button type="button" className="wb-source__close" aria-label={t("Close")} onClick={onClose}>
            ×
          </button>
        </header>
        <div className="hx3-portable__body">
          <p>{t("The case node alone maintains this case's index and notes; FLOW Explore queries it over the network. The case folder must be on a share.")}</p>
          <p className="reports-hint">
            {t("Share")}: <code>{fall?.share ?? t("none – set up shares first")}</code> · {t("Current case node")}: <strong>{current ? current.name : t("none")}</strong>
          </p>
          {options.length ? (
            <label className="wb-inline-label">
              {t("New case node")}
              <select className="wb-input" value={node} onChange={(e) => setNode((e.target as HTMLSelectElement).value)}>
                {options.map((o) => (
                  <option key={o.id} value={o.id} disabled={!o.ok}>
                    {o.name}
                    {o.ok ? "" : ` · ${t("not reachable")}`}
                  </option>
                ))}
              </select>
            </label>
          ) : (
            <p className="wb-error">{t("No computer with the case node role available.")}</p>
          )}
          {current ? (
            <label className="net-switch net-switch--warn">
              <input type="checkbox" checked={force} onChange={(e) => setForce((e.target as HTMLInputElement).checked)} />
              <span>
                <strong>{t("Take over although {name} maintains the case", { name: current.name })}</strong>
                <span className="reports-hint">{t("Only after a person has checked: the previous case node has failed permanently and is certainly no longer writing to the case. Otherwise the case index and notes may be damaged.")}</span>
              </span>
            </label>
          ) : null}
          {err ? <p className="wb-error">{err}</p> : null}
          <div className="wb-row net-save">
            <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={onClose}>
              {t("Cancel")}
            </button>
            <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy || !node || !fall?.share} onClick={() => void save()}>
              {t("Set")}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
