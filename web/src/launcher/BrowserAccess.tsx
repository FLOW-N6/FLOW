// Settings of the browser access of a case node (ADR 0079), part of the network mode dialog:
// people sign in with their directory account (LDAP, Active Directory) and open the cases shared
// with them in the browser.

import { useEffect, useState } from "react";
import { t } from "../i18n";
import { ts } from "../i18n/server";
import { formatCount, formatTime } from "../format";
import { browserAccess, type AuditEvent, type BrowserAccess, type BrowserAccessPatch, type LdapSettings, type SignInTest } from "./api";

type Directory = "none" | "ad" | "ldap";

interface Draft {
  enabled: boolean;
  port: string;
  certFile: string;
  keyFile: string;
  sessionHours: string;
  directory: Directory;
  ldap: Omit<LdapSettings, "hasBindPassword">;
  bindPassword: string;
  hasBindPassword: boolean;
  adminName: string;
  adminPassword: string;
  hasAdmin: boolean;
  admins: string;
  /** Case path → principals, one per line. */
  grants: Record<string, string>;
  /** Case path → principals that may only view. */
  readers: Record<string, string>;
  newCase: string;
}

const EMPTY_LDAP: Draft["ldap"] = { url: "", startTls: true, caFile: "", userBind: "", bindDn: "", baseDn: "", userFilter: "(sAMAccountName={user})", groupFilter: "", nestedGroups: false };

const lines = (s: string) =>
  s
    .split(/[\n;]/)
    .map((x) => x.trim())
    .filter(Boolean);

function draftOf(a: BrowserAccess): Draft {
  const l = a.config.ldap;
  return {
    enabled: a.config.enabled,
    port: String(a.config.port),
    certFile: a.config.certFile,
    keyFile: a.config.keyFile,
    sessionHours: String(a.config.sessionHours),
    // Active Directory signs in with the name pattern and knows nested groups.
    directory: !l ? "none" : l.nestedGroups || /samaccountname/i.test(l.userFilter) ? "ad" : "ldap",
    ldap: l ? { url: l.url, startTls: l.startTls, caFile: l.caFile, userBind: l.userBind, bindDn: l.bindDn, baseDn: l.baseDn, userFilter: l.userFilter, groupFilter: l.groupFilter, nestedGroups: l.nestedGroups } : EMPTY_LDAP,
    bindPassword: "",
    hasBindPassword: !!l?.hasBindPassword,
    adminName: a.config.admin?.name ?? "",
    adminPassword: "",
    hasAdmin: !!a.config.admin,
    admins: a.config.admins.join("\n"),
    grants: Object.fromEntries(a.cases.map((c) => [c.path, c.principals.join("\n")])),
    readers: Object.fromEntries(a.cases.map((c) => [c.path, (c.readers ?? []).join("\n")])),
    newCase: ""
  };
}

/** `serving`: this computer is shared as a node with the role Case (saved state). */
/** Name of an audit event in the language of the interface. */
function auditEvent(e: string): string {
  switch (e) {
    case "sign-in":
      return t("Signed in");
    case "sign-in refused":
      return t("Sign-in refused");
    case "sign-out":
      return t("Signed out");
    case "case opened":
      return t("Case opened");
    case "change refused (view only)":
      return t("Change refused (view only)");
    case "session ended (account removed or disabled)":
      return t("Session ended (account removed or disabled)");
    case "session ended (group removed)":
      return t("Session ended (group removed)");
    default:
      return e;
  }
}

export function BrowserAccessSection({ serving, onDirty }: { serving: boolean; /** The form differs from the saved settings. */ onDirty?: (dirty: boolean) => void }) {
  const [state, setState] = useState<BrowserAccess | null>(null);
  const [d, setD] = useState<Draft | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const [testUser, setTestUser] = useState("");
  const [testPassword, setTestPassword] = useState("");
  const [test, setTest] = useState<SignInTest | null>(null);
  const [audit, setAudit] = useState<AuditEvent[] | null>(null);
  const loadAudit = () =>
    void browserAccess
      .audit()
      .then((r) => setAudit(r.events))
      .catch((e: unknown) => setErr(e instanceof Error ? e.message : String(e)));

  const take = (a: BrowserAccess) => {
    setState(a);
    setD(draftOf(a));
  };

  useEffect(() => {
    browserAccess
      .get()
      .then((a) => {
        setState(a);
        // A reload (the node server started or stopped) only takes over the server state; unsaved
        // edits in the form stay. The first load fills the form.
        setD((prev) => prev ?? draftOf(a));
      })
      .catch((e: Error) => setErr(e.message));
  }, [serving]);

  const dirty = !!state && !!d && JSON.stringify(d) !== JSON.stringify(draftOf(state));
  useEffect(() => onDirty?.(dirty), [dirty]);
  if (!state || !d) return err ? <p className="wb-error">{err}</p> : null;
  const set = (patch: Partial<Draft>) => setD({ ...d, ...patch });
  const setLdap = (patch: Partial<Draft["ldap"]>) => setD({ ...d, ldap: { ...d.ldap, ...patch } });
  const text = (value: string, on: (v: string) => void, label: string, extra?: { placeholder?: string; type?: "password"; short?: boolean }) => (
    <label className="wb-inline-label">
      {label}
      <input className={extra?.short ? "wb-input wb-input--short" : "wb-input"} type={(extra?.type ?? "text") as "text"} placeholder={extra?.placeholder} autoComplete={extra?.type === "password" ? "new-password" : "off"} value={value} onInput={(e) => on((e.target as HTMLInputElement).value)} />
    </label>
  );

  const save = async () => {
    setBusy(true);
    setErr(null);
    setMsg(null);
    try {
      const patch: BrowserAccessPatch = {
        enabled: d.enabled,
        port: Number(d.port) || 7347,
        certFile: d.certFile,
        keyFile: d.keyFile,
        sessionHours: Number(d.sessionHours) || 12,
        ldap: d.directory === "none" ? null : { ...d.ldap, nestedGroups: d.directory === "ad" && d.ldap.nestedGroups, bindPassword: d.bindPassword, keepBindPassword: !d.bindPassword && d.hasBindPassword },
        admin: d.adminName.trim() ? { name: d.adminName, password: d.adminPassword } : null,
        admins: lines(d.admins),
        grants: [...Object.entries(d.grants).map(([c, p]) => ({ case: c, principals: lines(p), readers: lines(d.readers[c] ?? "") })), ...(d.newCase.trim() ? [{ case: d.newCase.trim(), principals: [], readers: [] }] : [])].filter((g) => g.principals.length || g.readers.length || state.cases.find((c) => c.path === g.case)?.maintained || g.case === d.newCase.trim())
      };
      take(await browserAccess.save(patch));
      setMsg(t("Saved."));
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const runTest = async () => {
    setBusy(true);
    setTest(null);
    try {
      setTest(await browserAccess.test(testUser, testPassword));
    } catch (e) {
      setTest({ ok: false, error: (e as Error).message });
    } finally {
      setTestPassword("");
      setBusy(false);
    }
  };

  const setDirectory = (directory: Directory) => {
    const ldap = { ...d.ldap };
    if (directory === "ad" && !/samaccountname/i.test(ldap.userFilter)) ldap.userFilter = "(sAMAccountName={user})";
    if (directory === "ad") ldap.nestedGroups = true;
    if (directory === "ldap") {
      ldap.nestedGroups = false;
      if (/samaccountname/i.test(ldap.userFilter)) ldap.userFilter = "(uid={user})";
      if (!ldap.groupFilter) ldap.groupFilter = "(member={dn})";
    }
    setD({ ...d, directory, ldap });
  };

  return (
    <section className="net-section">
      <label className="net-switch">
        <input type="checkbox" checked={d.enabled} onChange={(e) => set({ enabled: (e.target as HTMLInputElement).checked })} />
        <span>
          <strong>{t("Open cases in the browser (server mode)")}</strong>
          <span className="reports-hint">{t("People on the same network sign in with their directory account and work on the cases shared with them, at the same time, with the same FLOW Explore. Nothing else of this computer is reachable that way.")}</span>
        </span>
      </label>
      {d.enabled ? (
        <>
          {!serving ? <p className="wb-error">{t("Browser access needs this computer shared as a node with the role “Case”. Switch that on above and save.")}</p> : null}
          {state.active ? (
            state.server.running ? (
              <p>
                {t("Reachable at https://{host}:{port}/ – replace {host} with the name or address of this computer.", { host: "{host}", port: state.config.port })} <span className="reports-hint">{t("{n} signed in", { n: state.sessions })}</span>
              </p>
            ) : state.server.error ? (
              <p className="wb-error">{ts(state.server.error)}</p>
            ) : null
          ) : null}

          <div className="wb-row">
            {text(d.port, (port) => set({ port }), t("Port"), { short: true })}
            {text(d.sessionHours, (sessionHours) => set({ sessionHours }), t("Sign out after (hours)"), { short: true })}
          </div>
          <div className="wb-row">
            {text(d.certFile, (certFile) => set({ certFile }), t("Certificate (PEM file)"), { placeholder: t("empty: self-signed, browsers warn") })}
            {text(d.keyFile, (keyFile) => set({ keyFile }), t("Private key (PEM file)"))}
          </div>

          <h5>{t("Directory server")}</h5>
          <div className="wb-row">
            <label className="wb-inline-label">
              {t("Kind")}
              <select className="wb-input" value={d.directory} onChange={(e) => setDirectory(e.currentTarget.value as Directory)}>
                <option value="none">{t("None (local administrator only)")}</option>
                <option value="ad">Active Directory</option>
                <option value="ldap">LDAP</option>
              </select>
            </label>
            {d.directory !== "none" ? text(d.ldap.url, (url) => setLdap({ url }), t("Address"), { placeholder: "ldaps://dc.example.org" }) : null}
          </div>
          {d.directory !== "none" ? (
            <>
              <div className="wb-row">
                {text(d.ldap.baseDn, (baseDn) => setLdap({ baseDn }), t("Search base"), { placeholder: "DC=example,DC=org" })}
                {text(d.ldap.userFilter, (userFilter) => setLdap({ userFilter }), t("Filter for people"))}
              </div>
              <div className="wb-row">
                {text(d.ldap.userBind, (userBind) => setLdap({ userBind }), t("Sign-in name sent to the directory"), { placeholder: d.directory === "ad" ? "{user}@example.org" : t("empty: search with the service account") })}
                {text(d.ldap.caFile, (caFile) => setLdap({ caFile }), t("Certificate authority (PEM file)"), { placeholder: t("empty: those of the system") })}
              </div>
              <div className="wb-row">
                {text(d.ldap.bindDn, (bindDn) => setLdap({ bindDn }), t("Service account (DN)"), { placeholder: t("only without a sign-in name pattern") })}
                {text(d.bindPassword, (bindPassword) => set({ bindPassword }), t("Password of the service account"), { type: "password", placeholder: d.hasBindPassword ? t("saved – empty keeps it") : "" })}
              </div>
              <div className="wb-row">
                {d.directory === "ldap" ? text(d.ldap.groupFilter, (groupFilter) => setLdap({ groupFilter }), t("Filter for groups"), { placeholder: "(member={dn})" }) : null}
                {d.directory === "ad" ? (
                  <label>
                    <input type="checkbox" checked={d.ldap.nestedGroups} onChange={(e) => setLdap({ nestedGroups: (e.target as HTMLInputElement).checked })} /> {t("Include groups reached through other groups")}
                  </label>
                ) : null}
                {d.ldap.url.startsWith("ldap://") ? (
                  <label>
                    <input type="checkbox" checked={d.ldap.startTls} onChange={(e) => setLdap({ startTls: (e.target as HTMLInputElement).checked })} /> StartTLS
                  </label>
                ) : null}
              </div>
            </>
          ) : null}

          <h5>{t("Local administrator")}</h5>
          <p className="reports-hint">{t("An account of this computer for the day the directory server is not reachable. It may open every case.")}</p>
          <div className="wb-row">
            {text(d.adminName, (adminName) => set({ adminName }), t("Name"), { placeholder: t("empty: none") })}
            {text(d.adminPassword, (adminPassword) => set({ adminPassword }), t("Password (at least 12 characters)"), { type: "password", placeholder: d.hasAdmin ? t("saved – empty keeps it") : "" })}
          </div>

          <h5>{t("Who may open which case")}</h5>
          <p className="reports-hint">{t("One entry per line: user:<sign-in name> or group:<group name>. Without an entry only administrators open the case.")}</p>
          <label className="wb-inline-label">
            {t("Administrators (every case)")}
            <textarea className="wb-input" rows={2} value={d.admins} placeholder="group:FLOW-Admins" onInput={(e) => set({ admins: (e.target as HTMLTextAreaElement).value })} />
          </label>
          <table className="net-table">
            <thead>
              <tr>
                <th>{t("Case")}</th>
                <th>{t("May work on it")}</th>
                <th>{t("May only view")}</th>
              </tr>
            </thead>
            <tbody>
              {state.cases.map((c) => (
                <tr key={c.path}>
                  <td title={c.path}>
                    <strong>{c.name}</strong>
                    <div className="reports-hint">{c.path}</div>
                  </td>
                  <td>
                    <textarea className="wb-input" rows={2} aria-label={t("May work on {name}", { name: c.name })} value={d.grants[c.path] ?? ""} placeholder="group:…" onInput={(e) => set({ grants: { ...d.grants, [c.path]: (e.target as HTMLTextAreaElement).value } })} />
                  </td>
                  <td>
                    <textarea className="wb-input" rows={2} aria-label={t("May only view {name}", { name: c.name })} value={d.readers[c.path] ?? ""} placeholder="group:…" onInput={(e) => set({ readers: { ...d.readers, [c.path]: (e.target as HTMLTextAreaElement).value } })} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {text(d.newCase, (newCase) => set({ newCase }), t("Add a case (case folder or case.db on this computer)"))}
          <p className="reports-hint">{t("Cases this computer maintains as case node are listed by themselves.")}</p>
          {state.auditFile ? (
            <p className="reports-hint">
              {t("Sign-ins and opened cases are recorded in:")} <code>{state.auditFile}</code>{" "}
              <button type="button" className="ui-button ui-button--sm" onClick={audit ? () => setAudit(null) : loadAudit}>
                {audit ? t("Hide log") : t("Show log")}
              </button>
            </p>
          ) : null}
          {audit ? (
            audit.length ? (
              <div className="net-audit">
                <table className="wb-table">
                  <thead>
                    <tr>
                      <th>{t("Time")}</th>
                      <th>{t("Event")}</th>
                      <th>{t("Person")}</th>
                      <th>{t("Address")}</th>
                      <th>{t("Case")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {audit.map((e, i) => (
                      <tr key={i}>
                        <td>{formatTime(Date.parse(e.at))}</td>
                        <td title={e.request}>
                          {auditEvent(e.event)}
                          {e.repeats && e.first && e.last ? ` · ${t("{n} more times, {from} – {to}", { n: formatCount(e.repeats), from: formatTime(Date.parse(e.first)), to: formatTime(Date.parse(e.last)) })}` : ""}
                        </td>
                        <td>{e.user}</td>
                        <td>{e.address ?? ""}</td>
                        <td title={e.case ?? undefined}>{e.case ? e.case.replace(/[\\/]case\.db$/, "").split(/[\\/]/).pop() : ""}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : (
              <p className="reports-hint">{t("Nothing recorded yet.")}</p>
            )
          ) : null}
        </>
      ) : null}
      {d.enabled !== state.config.enabled ? <p className="reports-hint">{state.config.enabled ? t("Not saved yet: browser access is currently switched on.") : t("Not saved yet: browser access is currently switched off.")}</p> : null}
      <div className="wb-row net-save">
        <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy} onClick={() => void save()}>
          {t("Save browser access")}
        </button>
      </div>
      {d.enabled && state.config.enabled ? (
        <>
          <h5>{t("Test a sign-in")}</h5>
          <p className="reports-hint">{t("Shows what the directory says about a person and which cases they would see. Uses the saved settings.")}</p>
          <div className="wb-row">
            {text(testUser, setTestUser, t("Sign-in name"))}
            {text(testPassword, setTestPassword, t("Password"), { type: "password" })}
            <button type="button" className="hx3-btn hx3-btn--sm" disabled={busy || !testUser.trim() || !testPassword} onClick={() => void runTest()}>
              {t("Test")}
            </button>
          </div>
          {test ? (
            test.ok ? (
              <div role="status">
                <p>
                  <strong>{test.name}</strong> ({test.login}){test.admin ? ` · ${t("administrator")}` : ""} · {t("{n} cases", { n: test.cases?.length ?? 0 })}
                </p>
                {test.groups?.length ? (
                  <ul className="net-list">
                    {test.groups.map((g) => (
                      <li key={g}>
                        <code>{g}</code>
                      </li>
                    ))}
                  </ul>
                ) : null}
              </div>
            ) : (
              <p className="wb-error">{ts(test.error)}</p>
            )
          ) : null}
        </>
      ) : null}
      {msg ? <p role="status">{msg}</p> : null}
      {err ? <p className="wb-error">{err}</p> : null}
    </section>
  );
}
