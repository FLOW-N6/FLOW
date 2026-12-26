// Verification on the device (ADR 0024): the flow walks through a sample of artifacts that
// are compared with the original device. Times appear in the device's time zone and
// to the minute, as the device shows them. Notes and everything shown stay local; the
// submission contains only results (preview at completion).

import { Busy, Spinner } from "../components/Busy";
import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { api, type ArtifactRow, type DescriptionInfo, type ThreadRow } from "../adapter";
import { useApp } from "../state";
import { fieldValue, messageDirection } from "../model";
import { MediaThumb } from "../components/Media";
import { canonicalZone, formatCount, isoTime, zoneList } from "../format";
import { t, tn } from "../i18n";
import { onVerificationSourceRequest, takeVerificationSource } from "../verify/contrib";
import { ContribRounds } from "./ContribRounds";
import { verificationChanged, verify, type CheckKind, type Deviation, type Outcome, type Overview, type PlannedCheck, type Session, type SourceState } from "../verify/api";
import { ts } from "../i18n/server";
import { serverUser } from "../launcher/Server";

/** The reviewer identity, its signing key and the sync belong to the machine: at the browser access
 *  of a server (ADR 0079) only its administrators change them (ADR 0024 addendum 2026-11-27). */
function mayManageReviewer(): boolean {
  const me = serverUser();
  return !me || me.admin;
}

const PLATFORMS = ["android", "ios", "macos", "windows", "linux", "chromeos"];
/** Example OS version per platform (placeholder only). */
const OS_EXAMPLE: Record<string, string> = { ios: "17.4", android: "14", windows: "10.0.19045", macos: "14.4", linux: "6.6", chromeos: "120.0" };
/** Zone of this computer: the default for the device zone. */
function ownZone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
}

/** Time as on the device: local time of the device zone, to the minute. */
function deviceTime(ms: number | null | undefined, zone: string): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) return "–";
  try {
    return new Intl.DateTimeFormat("de-CH", { timeZone: zone, year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hour12: false }).format(new Date(ms));
  } catch {
    const iso = isoTime(ms);
    return iso ? iso.slice(0, 16).replace("T", " ") + " UTC" : `${ms} ms`;
  }
}

function checkTitle(c: CheckKind): string {
  switch (c) {
    case "apps_complete":
      return t("Are all chat apps decoded?");
    case "thread_present":
      return t("Does this conversation exist on the device?");
    case "thread_count":
      return t("Is the number of messages correct?");
    case "thread_bounds":
      return t("Are the oldest and newest messages correct?");
    case "message":
      return t("Is this message correct?");
    case "message_lookup":
      return t("Can a message from the device be found here?");
    case "record":
      return t("Is this record correct?");
    default:
      return c;
  }
}

function checkHelp(c: CheckKind): string {
  switch (c) {
    case "apps_complete":
      return t("Open the list of installed apps on the device. If a chat or messenger app that holds messages on the device is missing below, enter it.");
    case "thread_present":
      return t("Find the conversation in the app on the device, using the participants and the last message.");
    case "thread_count":
      return t("Count the messages of the conversation on the device. System notices of the app do not count.");
    case "thread_bounds":
      return t("Scroll to the start and the end of the conversation on the device and compare both messages.");
    case "message":
      return t("Compare the marked message on the device: time, sender, direction, text and attachment.");
    case "message_lookup":
      return t("Pick any message of this app on the device, preferably from another conversation, and search for it here with a few words.");
    case "record":
      return t("Find the entry in the app on the device and compare the values shown.");
    default:
      return "";
  }
}

function deviationLabel(d: Deviation): string {
  switch (d) {
    case "missing":
      return t("Missing on the device or here");
    case "time":
      return t("Time differs");
    case "sender":
      return t("Sender differs");
    case "direction":
      return t("Direction differs");
    case "content":
      return t("Content differs");
    case "attachment":
      return t("Attachment differs");
    case "count":
      return t("Count differs");
    default:
      return t("Other deviation");
  }
}

const DEVIATIONS: Deviation[] = ["missing", "time", "sender", "direction", "content", "attachment", "count", "other"];

function outcomeLabel(o: Outcome | undefined): string {
  if (o === "ok") return t("Correct");
  if (o === "deviation") return t("Mismatch");
  if (o === "not_checkable") return t("Not checkable");
  return t("Pending");
}

const str = (v: unknown) => (v === null || v === undefined ? "" : typeof v === "string" ? v : JSON.stringify(v));

// ------------------------------------------------------------------ Evidence items

function Bubble({ m, d, zone, marked }: { m: ArtifactRow; d: DescriptionInfo | undefined; zone: string; marked?: boolean }) {
  const chat = d?.views?.chat;
  const direction = chat?.direction ? messageDirection(m.data[chat.direction]) : "unknown";
  return (
    <article className={`message-viewer__bubble message-viewer__bubble--${direction}${marked ? " verify-marked" : ""}`} aria-current={marked ? "true" : undefined}>
      <header>
        <strong>{chat ? str(m.data[chat.sender]) || "–" : "–"}</strong>
        <span>{direction === "outgoing" ? t("Outgoing") : direction === "incoming" ? t("Incoming") : ""}</span>
      </header>
      <p>{chat ? str(m.data[chat.body]) : ""}</p>
      {m.media.length ? (
        <div className="verify-media">
          {m.media.map((f) => (
            <MediaThumb key={`${f.field}-${f.sha256}`} m={f} title={f.path ?? f.field} />
          ))}
        </div>
      ) : null}
      <footer>
        <span>{deviceTime(m.ts, zone)}</span>
      </footer>
    </article>
  );
}

function useThread(key: string | null, onError?: (message: string) => void, attempt = 0) {
  const [thread, setThread] = useState<ThreadRow | null>(null);
  useEffect(() => {
    if (!key) return;
    let alive = true;
    api
      .thread(key)
      .then((x) => alive && setThread(x))
      .catch((e: Error) => {
        if (!alive) return;
        setThread(null);
        onError?.(e.message);
      });
    return () => {
      alive = false;
    };
  }, [key, attempt]);
  return thread;
}

/** Evidence item could not be loaded: say so instead of showing „Loading …“ forever, or nothing –
 *  missing evidence would be answered as "missing here". */
function EvidenceError({ message, onRetry }: { message: string; onRetry?: () => void }) {
  return (
    <div className="verify-evidence">
      <div className="verify-error" role="alert">
        {t("Could not load entry: {error}", { error: message })}{" "}
        {onRetry ? (
          <button type="button" className="list-match__link" onClick={onRetry}>
            {t("Try again")}
          </button>
        ) : null}
      </div>
    </div>
  );
}

function ThreadEvidence({ c, zone, d }: { c: PlannedCheck; zone: string; d: DescriptionInfo | undefined }) {
  const [failed, setFailed] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const thread = useThread(c.thread, setFailed, attempt);
  const [endsFailed, setEndsFailed] = useState<string | null>(null);
  const [ends, setEnds] = useState<{ newest: ArtifactRow | null; oldest: ArtifactRow | null }>({ newest: null, oldest: null });
  useEffect(() => {
    if (!c.thread || !thread) return;
    let alive = true;
    const key = c.thread;
    setEndsFailed(null);
    Promise.all([api.messages(key, { offset: 0, limit: 1 }), api.messages(key, { offset: Math.max(0, thread.messageCount - 1), limit: 1 })])
      .then(([a, b]) => alive && setEnds({ newest: a.messages[0] ?? null, oldest: b.messages[0] ?? null }))
      .catch((e: Error) => {
        if (!alive) return;
        setEnds({ newest: null, oldest: null });
        setEndsFailed(e.message);
      });
    return () => {
      alive = false;
    };
  }, [c.thread, thread]);
  const retry = () => {
    setFailed(null);
    setAttempt((n) => n + 1);
  };
  if (!thread && failed !== null) return <EvidenceError message={failed} onRetry={retry} />;
  if (!thread) return <div className="verify-evidence verify-evidence--loading"><Busy variant="inline" /></div>;
  return (
    <div className="verify-evidence">
      <dl className="verify-facts">
        <dt>{t("Conversation")}</dt>
        <dd>{thread.thread || t("(no conversation)")}</dd>
        {thread.participants ? (
          <>
            <dt>{t("Participants")}</dt>
            <dd>{thread.participants}</dd>
          </>
        ) : null}
        <dt>{t("Messages")}</dt>
        <dd className={c.check === "thread_count" ? "verify-marked-text" : undefined}>{formatCount(thread.messageCount)}</dd>
        <dt>{t("Last activity")}</dt>
        <dd>{deviceTime(thread.lastActivity, zone)}</dd>
      </dl>
      {c.check !== "thread_count" && endsFailed !== null ? <EvidenceError message={endsFailed} onRetry={retry} /> : null}
      {c.check !== "thread_count" ? (
        <div className="verify-ends">
          {ends.oldest && c.check === "thread_bounds" ? (
            <div>
              <div className="verify-label">{t("Oldest message")}</div>
              <Bubble m={ends.oldest} d={d} zone={zone} marked />
            </div>
          ) : null}
          {ends.newest ? (
            <div>
              <div className="verify-label">{t("Newest message")}</div>
              <Bubble m={ends.newest} d={d} zone={zone} marked={c.check === "thread_bounds"} />
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

function MessageEvidence({ c, zone, d }: { c: PlannedCheck; zone: string; d: DescriptionInfo | undefined }) {
  const [attempt, setAttempt] = useState(0);
  const thread = useThread(c.thread, undefined, attempt);
  const [rows, setRows] = useState<ArtifactRow[] | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  useEffect(() => {
    // Never show the bubbles of the previous check while the next one loads.
    setRows(null);
    setFailed(null);
    if (!c.thread) return;
    let alive = true;
    const offset = Math.max(0, (c.hint?.offset ?? 0) - 2);
    api
      .messages(c.thread, { offset, limit: 5 })
      .then((r) => alive && setRows([...r.messages].reverse()))
      .catch((e: Error) => alive && setFailed(e.message));
    return () => {
      alive = false;
    };
  }, [c.thread, c.hint?.offset, attempt]);
  useEffect(() => {
    document.querySelector(".verify-marked")?.scrollIntoView({ block: "nearest" });
  }, [rows]);
  if (failed !== null) return <EvidenceError message={failed} onRetry={() => setAttempt((n) => n + 1)} />;
  if (!rows) return <div className="verify-evidence verify-evidence--loading"><Busy variant="inline" /></div>;
  return (
    <div className="verify-evidence">
      <dl className="verify-facts">
        <dt>{t("Conversation")}</dt>
        <dd>{thread?.thread || "–"}</dd>
        {thread?.participants ? (
          <>
            <dt>{t("Participants")}</dt>
            <dd>{thread.participants}</dd>
          </>
        ) : null}
      </dl>
      <div className="verify-conversation">
        {rows.map((m) => (
          <Bubble key={m.id} m={m} d={d} zone={zone} marked={m.id === c.artifactId} />
        ))}
      </div>
    </div>
  );
}

function RecordEvidence({ c, zone, d }: { c: PlannedCheck; zone: string; d: DescriptionInfo | undefined }) {
  const [rec, setRec] = useState<ArtifactRow | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  useEffect(() => {
    // Never show the record of the previous check while the next one loads.
    setRec(null);
    setFailed(null);
    if (c.artifactId === null) return;
    let alive = true;
    api
      .artifact(c.artifactId)
      .then((r) => alive && setRec(r))
      .catch((e: Error) => {
        if (!alive) return;
        setRec(null);
        setFailed(e.message);
      });
    return () => {
      alive = false;
    };
  }, [c.artifactId]);
  if (!rec && failed !== null) return <EvidenceError message={failed} />;
  if (!rec) return <div className="verify-evidence verify-evidence--loading"><Busy variant="inline" /></div>;
  const rows: Array<[string, ReactNode]> = (d?.fields ?? [])
    .filter((f) => !f.key && rec.data[f.name] !== null && rec.data[f.name] !== undefined && rec.data[f.name] !== "")
    .map((f) => {
      const v = rec.data[f.name];
      if (f.type === "datetime" && typeof v === "string") return [f.label ?? f.name, deviceTime(Date.parse(v), zone)];
      return [f.label ?? f.name, fieldValue(f.type, v)];
    });
  return (
    <div className="verify-evidence verify-marked">
      <dl className="verify-facts">
        {rows.map(([k, v]) => (
          <Fragment key={k}>
            <dt>{k}</dt>
            <dd>{v}</dd>
          </Fragment>
        ))}
      </dl>
      {rec.media.length ? (
        <div className="verify-media">
          {rec.media.map((f) => (
            <MediaThumb key={`${f.field}-${f.sha256}`} m={f} title={f.path ?? f.field} />
          ))}
        </div>
      ) : null}
    </div>
  );
}

function LookupEvidence({ c, zone, d }: { c: PlannedCheck; zone: string; d: DescriptionInfo | undefined }) {
  const [q, setQ] = useState("");
  const [rows, setRows] = useState<ArtifactRow[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  const search = async () => {
    if (!q.trim() || !c.descriptionId) return;
    setBusy(true);
    try {
      const r = await api.artifacts({ description: c.descriptionId, q: q.trim(), limit: 10, includeTotal: "false" });
      setRows(r.rows);
      setFailed(null);
    } catch (e) {
      // Not "no hits": the reviewer would record the message as missing.
      setRows(null);
      setFailed((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="verify-evidence">
      <form
        className="verify-search"
        onSubmit={(e) => {
          e.preventDefault();
          void search();
        }}
      >
        <input value={q} placeholder={t("A few words of the message on the device …")} aria-label={t("Search in this app")} onChange={(e) => setQ(e.currentTarget.value)} />
        <button type="submit" className="ui-button ui-button--tonal ui-button--sm" disabled={busy || !q.trim()}>
          {t("Search")}
        </button>
      </form>
      {failed !== null ? <EvidenceError message={failed} onRetry={() => void search()} /> : null}
      {rows === null ? null : rows.length === 0 ? (
        <p className="verify-muted">{t("No hits in this app.")}</p>
      ) : (
        <div className="verify-conversation">
          {rows.map((m) => (
            <Bubble key={m.id} m={m} d={d} zone={zone} />
          ))}
        </div>
      )}
    </div>
  );
}

function AppsEvidence({ c, session, onSession }: { c: PlannedCheck; session: Session; onSession: (s: Session) => void }) {
  const current = session.results.filter((r) => r.checkId.startsWith("missing:")).map((r) => r.appName ?? "");
  const [text, setText] = useState(current.join("\n"));
  const [saved, setSaved] = useState(true);
  const [err, setErr] = useState<string | null>(null);
  const apps = c.hint?.apps ?? [];
  const save = async () => {
    if (saved) return;
    try {
      const s = await verify.missingApps(session.id, text.split(/[\n,;]/).map((x) => x.trim()).filter(Boolean));
      onSession(s);
      setSaved(true);
      setErr(null);
    } catch (e) {
      setErr((e as Error).message);
    }
  };
  return (
    <div className="verify-evidence">
      <div className="verify-label">{t("Decoded here")}</div>
      {apps.length === 0 ? (
        <p className="verify-muted">{t("No chat app with data in this case.")}</p>
      ) : (
        <ul className="verify-apps">
          {apps.map((a) => (
            <li key={a.package}>
              <strong>{a.name}</strong> <span className="verify-muted">{tn(a.count, "1 record", "{n} records")}</span>
            </li>
          ))}
        </ul>
      )}
      <label className="verify-field">
        <span>{t("Present on the device, not listed here (one app per line)")}</span>
        <textarea
          rows={3}
          value={text}
          onChange={(e) => {
            setText(e.currentTarget.value);
            setSaved(false);
          }}
          onBlur={() => void save()}
        />
      </label>
      {!saved ? <span className="verify-muted">{t("Saved when you leave the field.")}</span> : null}
      {err ? <div className="verify-error">{err}</div> : null}
    </div>
  );
}

// ------------------------------------------------------------------ Flow

function AppVersion({ c, session, onSession }: { c: PlannedCheck; session: Session; onSession: (s: Session) => void }) {
  const app = c.app;
  const [v, setV] = useState(app ? session.appVersions[app] ?? "" : "");
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => setV(app ? session.appVersions[app] ?? "" : ""), [app]);
  if (!app) return null;
  const save = async () => {
    if ((session.appVersions[app] ?? "") === v.trim()) return;
    try {
      onSession(await verify.appVersion(session.id, app, v));
      setErr(null);
    } catch (e) {
      setErr((e as Error).message);
    }
  };
  return (
    <label className="verify-field verify-field--inline">
      <span>{t("Version of {app} on the device (Settings › Apps), if readable", { app: c.appLabel ?? app })}</span>
      <input value={v} placeholder="2.24.20" onChange={(e) => setV(e.currentTarget.value)} onBlur={() => void save()} />
      {err ? <span className="verify-error">{err}</span> : null}
    </label>
  );
}

/** After the flow moved on by itself, clicks this early still belong to the previous check. */
const ANSWER_GRACE_MS = 400;

/** One per check (`key`): nothing of the previous one is left over. `moved`: when the flow last
 *  moved on by itself. */
function AnswerBar({ c, session, moved, onAnswered }: { c: PlannedCheck; session: Session; moved: number; onAnswered: (s: Session, advance: boolean) => void }) {
  const r = session.results.find((x) => x.checkId === c.id);
  const [deviation, setDeviation] = useState<Deviation>(r?.deviation ?? (c.check === "message_lookup" || c.check === "thread_present" ? "missing" : "other"));
  const [note, setNote] = useState(r?.note ?? "");
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /** One request after the other: a note saved on leaving the field must not overtake the answer. */
  const queue = useRef<Promise<void>>(Promise.resolve());
  const sending = useRef(false);
  const store = (o: Outcome | null, dev: Deviation | null, advance: boolean) => {
    const run = queue.current.then(async () => {
      try {
        const s = await verify.answer(session.id, c.id, o, dev, note);
        setErr(null);
        onAnswered(s, advance);
      } catch (e) {
        setErr((e as Error).message);
      }
    });
    queue.current = run;
    return run;
  };
  const send = async (o: Outcome | null) => {
    // A double click would answer the next check too.
    if (sending.current || Date.now() - moved < ANSWER_GRACE_MS) return;
    sending.current = true;
    setBusy(true);
    await store(o, o === "deviation" ? deviation : null, o !== null);
    sending.current = false;
    setBusy(false);
  };
  /** The note of an answered check, changed afterwards: saved with the answer as it is. */
  const saveNote = () => {
    if (r && !sending.current && note !== (r.note ?? "")) void store(r.outcome, r.deviation ?? null, false);
  };
  const okLabel = c.check === "message_lookup" ? t("Found, correct") : c.check === "apps_complete" ? t("All present") : t("Correct");
  return (
    <div className="verify-answer">
      <div className="verify-answer__buttons" role="group" aria-label={t("Result")}>
        <button type="button" className={`ui-button ui-button--sm ${r?.outcome === "ok" ? "ui-button--primary" : "ui-button--tonal"}`} disabled={busy} onClick={() => void send("ok")}>
          {okLabel}
        </button>
        <span className="verify-answer__deviation">
          <select value={deviation} aria-label={t("Kind of deviation")} onChange={(e) => setDeviation(e.currentTarget.value as Deviation)}>
            {DEVIATIONS.map((d) => (
              <option key={d} value={d}>
                {deviationLabel(d)}
              </option>
            ))}
          </select>
          <button type="button" className={`ui-button ui-button--sm ${r?.outcome === "deviation" ? "ui-button--primary" : "ui-button--tonal"}`} disabled={busy} onClick={() => void send("deviation")}>
            {t("Mismatch")}
          </button>
        </span>
        <button type="button" className={`ui-button ui-button--sm ${r?.outcome === "not_checkable" ? "ui-button--primary" : "ui-button--ghost"}`} disabled={busy} title={t("No longer on the device or not viewable")} onClick={() => void send("not_checkable")}>
          {t("Not checkable")}
        </button>
        {r ? (
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={busy} onClick={() => void send(null)}>
            {t("Withdraw answer")}
          </button>
        ) : null}
      </div>
      <label className="verify-field">
        <span>{t("Note (stays local, never transmitted)")}</span>
        <textarea rows={2} value={note} onInput={(e) => setNote(e.currentTarget.value)} onBlur={saveNote} />
      </label>
      {note !== (r?.note ?? "") ? <span className="verify-muted">{r ? t("Saved when you leave the field.") : t("Saved with the answer.")}</span> : null}
      {err ? <div className="verify-error">{err}</div> : null}
    </div>
  );
}

function ReviewerForm({ ov, onSaved }: { ov: Overview; onSaved: () => void }) {
  const r = ov.reviewer;
  const [alias, setAlias] = useState(r?.alias ?? "");
  const [name, setName] = useState(r?.name ?? "");
  const [organisation, setOrganisation] = useState(r?.organisation ?? "");
  const [contact, setContact] = useState(r?.contact ?? "");
  const [err, setErr] = useState<string | null>(null);
  const save = async () => {
    try {
      await verify.setReviewer({ alias, name, organisation, contact });
      setErr(null);
      onSaved();
    } catch (e) {
      setErr((e as Error).message);
    }
  };
  return (
    <form
      className="verify-card verify-reviewer"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <h3>{t("Reviewer")}</h3>
      <p className="verify-muted">{t("Only the alias is public. Name, organisation and contact are known only to the operator of the central DB, so that a verification carries weight. The submission is signed with a key that stays on this computer.")}</p>
      <label className="verify-field">
        <span>{t("Alias (public; letters, digits, . _ -)")}</span>
        <input value={alias} required minLength={2} maxLength={40} pattern="[A-Za-z0-9._\-]{2,40}" onChange={(e) => setAlias(e.currentTarget.value)} />
      </label>
      <label className="verify-field">
        <span>{t("Name")}</span>
        <input value={name} required maxLength={120} onChange={(e) => setName(e.currentTarget.value)} />
      </label>
      <label className="verify-field">
        <span>{t("Organisation")}</span>
        <input value={organisation} maxLength={120} onChange={(e) => setOrganisation(e.currentTarget.value)} />
      </label>
      <label className="verify-field">
        <span>{t("Contact (email or phone)")}</span>
        <input value={contact} maxLength={120} onChange={(e) => setContact(e.currentTarget.value)} />
      </label>
      {err ? <div className="verify-error">{err}</div> : null}
      <div className="verify-actions">
        <button type="submit" className="ui-button ui-button--primary ui-button--sm">
          {t("Save reviewer")}
        </button>
      </div>
    </form>
  );
}

function RunPanel({ ov, session, onSession, reload }: { ov: Overview; session: Session; onSession: (s: Session) => void; reload: () => Promise<void> }) {
  const { meta } = useApp();
  const firstOpen = () => Math.max(0, session.plan.findIndex((c) => !session.results.some((r) => r.checkId === c.id)));
  const [step, setStep] = useState(firstOpen);
  const [moved, setMoved] = useState(0);
  const [finishing, setFinishing] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const c = session.plan[step];
  const zone = session.timezone ?? "UTC";
  const d = c?.descriptionId ? meta.descriptions.find((x) => x.id === c.descriptionId) : undefined;
  const answered = (id: string) => session.results.find((r) => r.checkId === id);

  const [preview, setPreview] = useState<string | null>(null);
  useEffect(() => {
    if (!finishing || !ov.reviewer) return;
    let alive = true;
    verify
      .preview(session.id)
      .then((p) => alive && setPreview(p.submission))
      .catch((e) => alive && setErr((e as Error).message));
    return () => {
      alive = false;
    };
  }, [finishing, ov.reviewer?.publicKey, session]);
  const [closing, setClosing] = useState(false);
  const finish = async () => {
    setClosing(true);
    try {
      await verify.finish(session.id);
      setErr(null);
      await reload();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setClosing(false);
    }
  };

  return (
    <div className="verify-run">
      <nav className="verify-steps" aria-label={t("Checks")}>
        <ol>
          {session.plan.map((p, i) => {
            const r = answered(p.id);
            const pd = p.descriptionId ? meta.descriptions.find((x) => x.id === p.descriptionId) : undefined;
            return (
              <li key={p.id}>
                <button type="button" className={`verify-step${i === step ? " verify-step--active" : ""}${r ? ` verify-step--${r.outcome}` : ""}`} aria-current={i === step ? "step" : undefined} onClick={() => setStep(i)}>
                  <span className="verify-step__num">{i + 1}</span>
                  <span className="verify-step__text">
                    <strong>{checkTitle(p.check)}</strong>
                    <span>{pd?.title ?? p.appLabel ?? (p.check === "apps_complete" ? t("All apps") : "")}</span>
                  </span>
                  <span className="verify-step__state">{outcomeLabel(r?.outcome)}</span>
                </button>
              </li>
            );
          })}
        </ol>
        <div className="verify-steps__footer">
          <span>{t("{a} of {n} answered", { a: session.summary.answered, n: session.summary.checks })}</span>
          <button type="button" className="ui-button ui-button--primary ui-button--sm" disabled={session.summary.answered === 0} onClick={() => setFinishing(true)}>
            {t("Finish …")}
          </button>
          <button
            type="button"
            className="ui-button ui-button--ghost ui-button--sm"
            onClick={() => {
              if (window.confirm(t("Cancel verification? The answers of this session will be deleted."))) void verify.discard(session.id).then(reload).catch((e: Error) => setErr(e.message));
            }}
          >
            {t("Cancel")}
          </button>
        </div>
      </nav>
      <section className="verify-main" aria-live="polite">
        {finishing ? (
          <div className="verify-finish">
            <div className="verify-card">
              <h3>{t("Finish")}</h3>
              <p>
                {t("{ok} correct, {dev} deviations, {nc} not checkable, {open} open.", {
                  ok: session.summary.ok,
                  dev: session.summary.deviations,
                  nc: session.summary.notCheckable,
                  open: session.summary.checks - session.summary.answered
                })}{" "}
                {session.summary.missingApps ? tn(session.summary.missingApps, "1 missing app.", "{n} missing apps.") : null}
              </p>
              <p className="verify-muted">{t("Open checks are left out of the submission. Afterwards the session can only be reopened, not silently changed.")}</p>
            </div>
            {ov.reviewer ? (
              <div className="verify-card">
                <p>
                  {t("Reviewer: {alias}", { alias: ov.reviewer.alias })} <span className="verify-muted">({ov.reviewer.name})</span>
                </p>
              </div>
            ) : null}
            {!ov.reviewer && mayManageReviewer() ? <ReviewerForm ov={ov} onSaved={() => void reload()} /> : null}
            {!ov.reviewer && !mayManageReviewer() ? <div className="verify-card verify-muted">{t("No reviewer is set up on this server yet. Only its administrators can set one up; please ask them.")}</div> : null}
            {ov.reviewer && preview ? (
              <div className="verify-card">
                <h3>{t("This file is sent")}</h3>
                <p className="verify-muted">{t("Exactly this content is signed, placed in the outbox and uploaded at the next sync. Notes and contents of the case are not included.")}</p>
                <pre className="json-preview verify-json">{preview}</pre>
              </div>
            ) : null}
            {err ? <div className="verify-error">{err}</div> : null}
            <div className="verify-actions">
              <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => {
                setFinishing(false);
                setErr(null);
              }}>
                {t("Back")}
              </button>
              <button type="button" className="ui-button ui-button--primary ui-button--sm" disabled={!ov.reviewer || closing} onClick={() => void finish()}>
                {t("Finish and sign")}
              </button>
            </div>
          </div>
        ) : c ? (
          <div className="verify-card verify-check">
            {err ? <div className="verify-error">{err}</div> : null}
            <div className="verify-check__head">
              <span className="verify-muted">{t("Step {i} of {n}", { i: step + 1, n: session.plan.length })}</span>
              <h3>{checkTitle(c.check)}</h3>
              {d ? (
                <span className="verify-muted">
                  {d.title} · {d.id}
                  {c.variant ? ` · ${t("Variant {v}", { v: c.variant })}` : ""}
                  {typeof c.hint?.reviewers === "number" ? ` · ${tn(c.hint.reviewers, "1 reviewer so far", "{n} reviewers so far")}` : ""}
                </span>
              ) : null}
            </div>
            <p className="verify-help">{checkHelp(c.check)}</p>
            <p className="verify-muted verify-zone">{t("Times in the device’s zone ({zone}), to the minute.", { zone })}</p>
            <AppVersion c={c} session={session} onSession={onSession} />
            {/* `key`: rebuild per check, otherwise search term, hits and messages of the
                previous check (other app, other conversation) would remain. */}
            {c.check === "apps_complete" ? (
              <AppsEvidence key={c.id} c={c} session={session} onSession={onSession} />
            ) : c.check === "message" ? (
              <MessageEvidence key={c.id} c={c} zone={zone} d={d} />
            ) : c.check === "record" ? (
              <RecordEvidence key={c.id} c={c} zone={zone} d={d} />
            ) : c.check === "message_lookup" ? (
              <LookupEvidence key={c.id} c={c} zone={zone} d={d} />
            ) : (
              <ThreadEvidence key={c.id} c={c} zone={zone} d={d} />
            )}
            <AnswerBar
              key={`answer:${c.id}`}
              c={c}
              session={session}
              moved={moved}
              onAnswered={(s, advance) => {
                onSession(s);
                if (advance) {
                  setMoved(Date.now());
                  const next = s.plan.findIndex((p, i) => i > step && !s.results.some((r) => r.checkId === p.id));
                  if (next >= 0) setStep(next);
                  else if (s.plan.every((p) => s.results.some((r) => r.checkId === p.id))) setFinishing(true);
                }
              }}
            />
            <div className="verify-actions">
              <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={step === 0} onClick={() => setStep(step - 1)}>
                {t("Back")}
              </button>
              <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={step >= session.plan.length - 1} onClick={() => setStep(step + 1)}>
                {t("Skip")}
              </button>
            </div>
          </div>
        ) : null}
      </section>
    </div>
  );
}

// ------------------------------------------------------------------ Start, status, log

function CoverageLine({ ov, reload }: { ov: Overview; reload: () => Promise<void> }) {
  const { toast } = useApp();
  const [busy, setBusy] = useState(false);
  const importFile = async (f: File) => {
    try {
      const r = await verify.importCoverage(await f.text());
      toast(t("Coverage imported: {n} entries, as of {at}", { n: r.entries, at: r.generatedAt }));
      await reload();
    } catch (e) {
      toast(t("Import failed: {error}", { error: (e as Error).message }));
    }
  };
  const sync = async () => {
    setBusy(true);
    try {
      const r = await verify.sync();
      toast(t("Sync: {up} uploaded, {rej} rejected; coverage {cov}", { up: r.uploaded, rej: r.rejected.length, cov: r.coverage ? r.coverage.entries : "–" }));
      await reload();
    } catch (e) {
      toast(t("Sync failed: {error}", { error: (e as Error).message }));
    } finally {
      setBusy(false);
    }
  };
  const manage = mayManageReviewer();
  return (
    <div className="verify-coverage">
      <span>
        {ov.coverage
          ? t("Coverage of the central DB: as of {at}, {n} entries.", { at: ov.coverage.generatedAt, n: ov.coverage.entries })
          : t("No coverage snapshot: the sample depends on the case only.")}{" "}
        {ov.outbox ? tn(ov.outbox, "1 submission is waiting to be uploaded.", "{n} submissions are waiting to be uploaded.") : null}
      </span>
      <span className="verify-actions">
        {manage ? (
        <label className="ui-button ui-button--ghost ui-button--sm">
          {t("Import snapshot …")}
          <input
            type="file"
            accept="application/json,.json"
            hidden
            onChange={(e) => {
              const f = e.currentTarget.files?.[0];
              if (f) void importFile(f);
              e.currentTarget.value = "";
            }}
          />
        </label>
        ) : null}
        {ov.server && manage ? (
          <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={busy || !ov.cli} title={ov.server} onClick={() => void sync()}>
            {busy ? <><Spinner />{t("Syncing …")}</> : t("Sync with central DB")}
          </button>
        ) : null}
      </span>
    </div>
  );
}

const REASONS = () => [t("Device not available"), t("Device locked"), t("Device defective"), t("Device returned"), t("Other reason")];

function StartPanel({ src, reload }: { src: SourceState; reload: () => Promise<void> }) {
  const [platform, setPlatform] = useState(src.platform ?? "android");
  const [osVersion, setOsVersion] = useState(src.osVersion ?? "");
  const zones = useMemo(zoneList, []);
  const [zone, setZone] = useState(ownZone);
  const [reason, setReason] = useState(REASONS()[0]);
  const [other, setOther] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const start = async () => {
    // An unknown name would be taken as UTC: every time shown would be shifted, and real records
    // would be reported as wrong. An offset has no daylight saving time.
    const name = /^\s*[+-]/.test(zone) ? null : canonicalZone(zone);
    if (!name) {
      setErr(t("Choose the time zone from the list, e.g. Europe/Zurich."));
      return;
    }
    setBusy(true);
    try {
      await verify.start({ source: src.source, platform, osVersion: osVersion.trim(), timezone: name });
      setErr(null);
      await reload();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const notPossible = async () => {
    const text = reason === t("Other reason") ? other.trim() : other.trim() ? `${reason}: ${other.trim()}` : reason;
    try {
      await verify.notPossible(src.source, text);
      await reload();
    } catch (e) {
      setErr((e as Error).message);
    }
  };
  return (
    <div className="verify-start">
      <div className="verify-card">
        <h3>{t("Verify results on the device")}</h3>
        <p>{t("FLOW picks a small sample: first artifacts that others have rarely checked with this software version. You compare each marked artifact with the original device. Takes about a quarter of an hour.")}</p>
        <p className="verify-muted">{t("Only results, OS and app version, time and reviewer go to the central DB, never contents of the case. You see the file before it is saved.")}</p>
        <div className="verify-form">
          <label className="verify-field">
            <span>{t("Platform")}</span>
            <select value={platform} onChange={(e) => setPlatform(e.currentTarget.value)}>
              {PLATFORMS.map((p) => (
                <option key={p} value={p}>
                  {p}
                </option>
              ))}
            </select>
          </label>
          <label className="verify-field">
            <span>{t("OS version on the device")}</span>
            <input value={osVersion} placeholder={OS_EXAMPLE[platform] ?? ""} required onChange={(e) => setOsVersion(e.currentTarget.value)} />
          </label>
          <label className="verify-field">
            <span>{t("Device time zone")}</span>
            <input list="verify-zones" value={zone} onChange={(e) => setZone(e.currentTarget.value)} />
            <datalist id="verify-zones">
              {zones.map((z) => (
                <option key={z} value={z} />
              ))}
            </datalist>
          </label>
        </div>
        {err ? <div className="verify-error">{err}</div> : null}
        <div className="verify-actions">
          <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy || !osVersion.trim()} onClick={() => void start()}>
            {busy ? <><Spinner />{t("Drawing sample …")}</> : t("Start verification")}
          </button>
        </div>
      </div>
      <div className="verify-card">
        <h3>{t("Verification not possible")}</h3>
        <div className="verify-form">
          <label className="verify-field">
            <span>{t("Reason")}</span>
            <select value={reason} onChange={(e) => setReason(e.currentTarget.value)}>
              {REASONS().map((r) => (
                <option key={r} value={r}>
                  {r}
                </option>
              ))}
            </select>
          </label>
          <label className="verify-field">
            <span>{t("Addition (stays local)")}</span>
            <input value={other} onChange={(e) => setOther(e.currentTarget.value)} />
          </label>
        </div>
        <div className="verify-actions">
          <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={reason === t("Other reason") && !other.trim()} onClick={() => void notPossible()}>
            {t("Record as not possible")}
          </button>
        </div>
      </div>
    </div>
  );
}

function ProtocolPanel({ session, reload }: { session: Session; reload: () => Promise<void> }) {
  const { meta, toast } = useApp();
  const [preview, setPreview] = useState(false);
  const zone = session.timezone ?? "UTC";
  return (
    <div className="verify-protocol">
      <div className="verify-card">
        <h3>{t("Verified: {ok} of {n} correct", { ok: session.summary.ok, n: session.summary.answered })}</h3>
        <p className="verify-muted">
          {t("{platform} {os}, finished {at} by {author}", {
            platform: session.platform ?? "",
            os: session.osVersion ?? "",
            at: deviceTime(session.finishedAt, zone),
            author: session.author
          })}
        </p>
        <p>
          {session.submissionState === "sent"
            ? t("The submission has been sent to the central DB.")
            : session.submissionState === "outbox"
              ? t("The submission is in the outbox and will be uploaded at the next sync. Without network: save the file and import it via the website of the central DB.")
              : t("The submission is only in the sidecar. Save the file and import it via the website of the central DB.")}
        </p>
        <div className="verify-actions">
          <a className="ui-button ui-button--primary ui-button--sm" href={verify.submissionUrl(session.id)} download>
            {t("Save submission as file")}
          </a>
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" aria-expanded={preview} onClick={() => setPreview(!preview)}>
            {preview ? t("Hide preview") : t("Preview of the submission")}
          </button>
          <button
            type="button"
            className="ui-button ui-button--ghost ui-button--sm"
            onClick={() => {
              if (window.confirm(t("Reopen the session? The answers remain; the submission is signed again at the next finish."))) void verify.reopen(session.id).then(reload).catch((e: Error) => toast(e.message));
            }}
          >
            {t("Reopen")}
          </button>
        </div>
        {preview && session.submission ? <pre className="json-preview verify-json">{session.submission}</pre> : null}
      </div>
      <div className="verify-card">
        <h3>{t("Log")}</h3>
        <table className="verify-table">
          <thead>
            <tr>
              <th>#</th>
              <th>{t("Check")}</th>
              <th>{t("Description")}</th>
              <th>{t("Result")}</th>
              <th>{t("Note")}</th>
            </tr>
          </thead>
          <tbody>
            {session.plan.map((p, i) => {
              const r = session.results.find((x) => x.checkId === p.id);
              const d = p.descriptionId ? meta.descriptions.find((x) => x.id === p.descriptionId) : undefined;
              return (
                <tr key={p.id} className={r ? `verify-row--${r.outcome}` : undefined}>
                  <td>{i + 1}</td>
                  <td>{checkTitle(p.check)}</td>
                  <td>{d?.title ?? p.descriptionId ?? "–"}</td>
                  <td>
                    {outcomeLabel(r?.outcome)}
                    {r?.deviation ? ` · ${deviationLabel(r.deviation)}` : ""}
                  </td>
                  <td>{r?.note ?? ""}</td>
                </tr>
              );
            })}
            {session.results
              .filter((r) => r.checkId.startsWith("missing:"))
              .map((r) => (
                <tr key={r.checkId} className="verify-row--deviation">
                  <td>–</td>
                  <td>{t("App missing")}</td>
                  <td>{r.appName}</td>
                  <td>{outcomeLabel("deviation")}</td>
                  <td />
                </tr>
              ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

export function VerifyView() {
  const { meta, toast } = useApp();
  const [ov, setOv] = useState<Overview | null>(null);
  const [err, setErr] = useState<string | null>(null);
  // Preselected source, e.g. the supplement source of an analysis round (ADR 0060).
  const [source, setSource] = useState<string | null>(takeVerificationSource);
  const [session, setSession] = useState<Session | null>(null);
  useEffect(() => onVerificationSourceRequest((s) => setSource(takeVerificationSource() ?? s)), []);

  const reload = useCallback(async () => {
    try {
      const o = await verify.overview();
      setOv(o);
      setErr(null);
      verificationChanged();
    } catch (e) {
      setErr((e as Error).message);
    }
  }, []);
  useEffect(() => {
    void reload();
  }, [reload]);

  const src = ov ? ov.sources.find((s) => s.source === source) ?? ov.sources.find((s) => s.status === "none" || s.status === "open") ?? ov.sources[0] : undefined;
  useEffect(() => setSession(src?.session ?? null), [src?.session?.id, src?.status, ov]);

  if (meta.mode !== "server") return <div className="verify-page"><div className="verify-card">{t("Verification is only available in FLOW Explore, not in the HTML export.")}</div></div>;
  if (err)
    return (
      <div className="verify-page">
        <div className="verify-error">{err}</div>
        <div className="verify-actions">
          <button type="button" className="ui-button ui-button--tonal ui-button--sm" onClick={() => void reload()}>
            {t("Try again")}
          </button>
        </div>
      </div>
    );
  if (!ov || !src) return <div className="verify-page">{t("Loading …")}</div>;

  return (
    <div className="verify-page">
      <header className="verify-header">
        <h2>{t("Verify results")}</h2>
        {ov.sources.length > 1 ? (
          <div className="verify-sources" role="tablist" aria-label={t("Source")}>
            {ov.sources.map((s) => (
              <button key={s.source} type="button" role="tab" aria-selected={s.source === src.source} className={`ui-button ui-button--sm ${s.source === src.source ? "ui-button--primary" : "ui-button--ghost"}`} onClick={() => setSource(s.source)}>
                {s.label}
              </button>
            ))}
          </div>
        ) : null}
      </header>
      {!ov.available ? <div className="verify-error">{t("Verification not available: {reason}", { reason: ts(ov.reason ?? "") })}</div> : null}
      <CoverageLine ov={ov} reload={reload} />
      <ContribRounds source={src.source} session={session} onSelect={setSource} />
      {src.status === "none" ? (
        <StartPanel key={src.source} src={src} reload={reload} />
      ) : src.status === "open" && session ? (
        <RunPanel key={session.id} ov={ov} session={session} onSession={(s) => {
          setSession(s);
          verificationChanged();
        }} reload={reload} />
      ) : src.status === "done" && session ? (
        <ProtocolPanel session={session} reload={reload} />
      ) : src.status === "not_possible" && session ? (
        <div className="verify-card">
          <h3>{t("Verification not possible")}</h3>
          <p>{session.reason}</p>
          <p className="verify-muted">{t("Recorded by {author}.", { author: session.author })}</p>
          <div className="verify-actions">
            <button type="button" className="ui-button ui-button--tonal ui-button--sm" onClick={() => void verify.reopen(session.id).then(reload).catch((e: Error) => toast(e.message))}>
              {t("Verify after all")}
            </button>
          </div>
        </div>
      ) : null}
    </div>
  );
}
