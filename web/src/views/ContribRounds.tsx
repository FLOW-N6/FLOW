// ADR 0060 in "Verify results": analysis rounds of FLOW Identify, result of verifying a
// supplement source and the next steps (share, new round, cancel).
//
// Sharing is started by the viewer itself as `flowN6 pr --ui json` (session with dialog); whatever goes online
// is done by the CLI, the viewer stays without network code (ADR 0006/0007). A new analysis round needs
// a model and API key and therefore runs in FLOW Identify; the viewer shows what to enter there.
import { useCallback, useEffect, useRef, useState } from "react";
import { t } from "../i18n";
import { useApp } from "../state";
import { launcher } from "../launcher/api";
import { verificationChanged, type Session } from "../verify/api";
import { contrib, roundStatusLabel, type ApplyResult, type Round, type Rounds, type ShareState } from "../verify/contrib";
import { ts } from "../i18n/server";

type Next = { kind: "share"; issue: boolean } | { kind: "round" };

/** Reopen the case (the case index has changed), otherwise reload the page. */
async function reopenCase() {
  try {
    const s = await launcher.status();
    if (s.open) await launcher.open(s.open.path, s.open.image);
  } catch {
    // Reloading is enough: the server reads the case index on the next access.
  }
  window.location.reload();
}

function Copy({ text }: { text: string }) {
  const [done, setDone] = useState(false);
  return (
    <button
      type="button"
      className="ui-button ui-button--ghost ui-button--sm"
      onClick={() =>
        void navigator.clipboard
          ?.writeText(text)
          .then(() => {
            setDone(true);
            window.setTimeout(() => setDone(false), 1500);
          })
          .catch(() => undefined)
      }
    >
      {done ? t("Copied") : t("Copy")}
    </button>
  );
}

/** Continue in FLOW Identify: share or new round with case and round prefilled. */
function AgentHint({ fall, round, next, onClose }: { fall: string; round: Round; next: Next; onClose: () => void }) {
  const link = next.kind === "share" ? `#share=${encodeURIComponent(fall)}|${round.round}${next.issue ? "&issue=1" : ""}` : `#case=${encodeURIComponent(fall)}&previous=${round.round}`;
  return (
    <div className="contrib-hint" role="region" aria-label={t("Continue in FLOW Identify")}>
      <p>
        <strong>{t("Continue in FLOW Identify")}</strong>
      </p>
      <p>
        {next.kind === "share"
          ? next.issue
            ? t("Sharing happens in FLOW Identify: under “Share round”, enter the case and round {n} and choose “Share as draft”. Nothing is published until you type yes there.", { n: round.round })
            : t("Sharing happens in FLOW Identify: under “Share round”, enter the case and round {n} and choose “Share on GitHub”. Nothing is published until you type yes there.", { n: round.round })
          : t("The new round starts in FLOW Identify: enter the case there and put {n} under “New analysis round after round”. The deviations are passed on as context (without values).", { n: round.round })}
      </p>
      <dl className="contrib-hint__facts">
        <dt>{t("Case")}</dt>
        <dd>
          <code className="wb-select">{fall}</code>
          <Copy text={fall} />
        </dd>
        <dt>{t("Round")}</dt>
        <dd>
          <code>{round.round}</code>
        </dd>
        <dt>{t("Direct link suffix")}</dt>
        <dd>
          <code className="wb-select">{link}</code>
          <Copy text={link} />
        </dd>
      </dl>
      <p className="verify-muted">{t("Append the suffix to the address of FLOW Identify or FLOW and the fields are prefilled.")}</p>
      <div className="verify-actions">
        <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={onClose}>
          {t("Close")}
        </button>
      </div>
    </div>
  );
}

/**
 * Share directly in the viewer: `flowN6 pr --ui json` shows the diff and asks for a literal `yes`;
 * only then does anything go to GitHub. If the start fails (no CLI), the route via FLOW Identify remains.
 */
function ShareDialog({ fall, round, issue, onClose, onDone }: { fall: string; round: Round; issue: boolean; onClose: () => void; onDone: () => void }) {
  const [id, setId] = useState<number | null>(null);
  const [state, setState] = useState<ShareState | null>(null);
  const [events, setEvents] = useState<Array<{ t: string; text: string }>>([]);
  const [answer, setAnswer] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const [fallback, setFallback] = useState(false);
  const [lost, setLost] = useState(false);
  const next = useRef(0);
  const started = useRef(false);
  /** The CLI session is still running (for cleanup on close). */
  const live = useRef(false);
  const answered = useRef(false);

  useEffect(() => {
    if (started.current) return;
    started.current = true;
    contrib
      .share(round.round, issue)
      .then((r) => setId(r.id))
      .catch((e: Error) => {
        setErr(e.message);
        setFallback(true);
      });
  }, []);

  useEffect(() => {
    if (id == null) return;
    let stop = false;
    let timer = 0;
    let failures = 0;
    live.current = true;
    const poll = async () => {
      try {
        const s = await contrib.shareState(id, next.current);
        if (stop) return;
        failures = 0;
        next.current = s.next;
        if (s.events.length) setEvents((e) => [...e, ...s.events].slice(-400));
        setState(s);
        live.current = s.status === "running" || s.status === "asking";
        if (s.status === "done") onDone();
        if (live.current) timer = window.setTimeout(poll, s.status === "asking" ? 1000 : 400);
      } catch (e) {
        if (stop) return;
        // A single failure does not end following along; after several the session counts as
        // lost, and the dialog can be closed (instead of hanging with "Cancel").
        failures += 1;
        if (failures < 5) timer = window.setTimeout(poll, 2000);
        else {
          setErr((e as Error).message);
          setLost(true);
        }
      }
    };
    void poll();
    return () => {
      stop = true;
      window.clearTimeout(timer);
      // Dialog disappears (view changed) while the CLI is still preparing or waiting for the "yes":
      // end the session, otherwise the process would linger. After an answer it runs to completion
      // (a publish already begun is not aborted midway).
      if (live.current && !answered.current) void contrib.shareCancel(id).catch(() => undefined);
    };
  }, [id]);

  const send = async () => {
    if (id == null) return;
    try {
      answered.current = true;
      await contrib.shareAnswer(id, answer.trim());
      setAnswer("");
    } catch (e) {
      setErr((e as Error).message);
    }
  };
  const running = !lost && (state?.status === "running" || state?.status === "asking" || (id == null && !err));

  if (fallback) return <AgentHint fall={fall} round={round} next={{ kind: "share", issue }} onClose={onClose} />;
  return (
    <div className="contrib-hint" role="region" aria-label={issue ? t("Share as draft") : t("Share on GitHub")}>
      <p>
        <strong>{issue ? t("Share as draft") : t("Share on GitHub")}</strong>
      </p>
      <p className="verify-muted">{t("Nothing is published until you type yes below. Real values from private/ are not included.")}</p>
      <pre className="contrib-share__log" aria-live="polite">
        {events
          .filter((e) => e.t !== "answer")
          .map((e) => ts(e.text))
          .join("\n") || t("Preparing …")}
      </pre>
      {state?.status === "asking" ? (
        <form
          className="contrib-share__ask"
          onSubmit={(e) => {
            e.preventDefault();
            void send();
          }}
        >
          <label>
            <span>{state.ask}</span>
            <input className="wb-input" value={answer} spellcheck={false} autoComplete="off" onInput={(e) => setAnswer(e.currentTarget.value)} />
          </label>
          <button type="submit" className="ui-button ui-button--primary ui-button--sm">
            {t("Send")}
          </button>
        </form>
      ) : null}
      {state?.status === "done" && state.result?.url ? (
        <p role="status">
          {state.result.kind === "issue" ? t("Issue created:") : t("Pull request created:")} <code className="wb-select">{state.result.url}</code> <Copy text={state.result.url} />
        </p>
      ) : null}
      {state?.status === "failed" && state.error !== events.filter((e) => e.t !== "answer").at(-1)?.text ? <div className="verify-error">{state.error ? ts(state.error) : t("Sharing failed")}</div> : null}
      {state?.status === "cancelled" ? <p role="status">{t("Not shared.")}</p> : null}
      {err ? <div className="verify-error">{err}</div> : null}
      <div className="verify-actions">
        {running && id != null ? (
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => void contrib.shareCancel(id).catch((e: Error) => setErr(e.message))}>
            {t("Cancel")}
          </button>
        ) : (
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={onClose}>
            {t("Close")}
          </button>
        )}
      </div>
    </div>
  );
}

function ResultCard({ round, fall, result, applying, err, onApply, onReject, onShared }: { round: Round; fall: string; result: ApplyResult | null; applying: boolean; err: string | null; onApply: (() => void) | null; onReject: () => void; onShared: () => void }) {
  const [next, setNext] = useState<Next | null>(null);
  const [kept, setKept] = useState(false);
  const v = round.verification;
  const ok = result?.ok ?? v?.ok ?? 0;
  const dev = result?.deviation ?? v?.deviation ?? 0;
  // "pending" with result: confirmed on the device, but the check against the ground truth fails.
  const state = applying ? "applying" : round.status === "pending" ? (v || result ? "failedTruth" : "waiting") : round.status;
  const gt = result?.groundTruth ?? v?.groundTruth ?? null;

  const roundButtons = (
    <>
      <button type="button" className="ui-button ui-button--primary ui-button--sm" onClick={() => setNext({ kind: "round" })}>
        {t("New analysis round")}
      </button>
      <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={onReject}>
        {t("Cancel")}
      </button>
    </>
  );

  return (
    <div className="verify-card contrib-result" aria-live="polite">
      <h3>
        {t("Round {n} · {package}", { n: round.round, package: round.package })} <span className={round.status === "verified" || round.status === "shared" ? "wb-badge wb-badge--ok" : "wb-badge"}>{roundStatusLabel(round.status)}</span>
      </h3>
      {state === "applying" ? <p role="status">{t("Applying the verification result …")}</p> : null}
      {state === "waiting" ? <p>{t("Once the verification is finished (or marked “not possible”), the result is applied here.")}</p> : null}
      {state === "verified" ? (
        <>
          <p>
            <strong>{t("Verified on the device ({ok} ok). Sharing on GitHub is recommended.", { ok })}</strong>
          </p>
          {gt ? <p className="verify-muted">{t("Ground truth from the device: {matched} of {entries} confirmed.", { matched: gt.matched, entries: gt.entries })}</p> : null}
          <div className="verify-actions">
            <button type="button" className="ui-button ui-button--primary ui-button--sm" onClick={() => setNext({ kind: "share", issue: false })}>
              {t("Share on GitHub")}
            </button>
          </div>
        </>
      ) : null}
      {state === "failedTruth" ? (
        <>
          <p>
            <strong>{t("Confirmed on the device, but the full check against the device ground truth failed.")}</strong>
          </p>
          {gt ? <p className="verify-muted">{t("Ground truth from the device: {matched} of {entries} confirmed.", { matched: gt.matched, entries: gt.entries })}</p> : null}
          <div className="verify-actions">{roundButtons}</div>
        </>
      ) : null}
      {state === "deviation" ? (
        <>
          <p>
            <strong>{t("Deviation found")}</strong> · {t("{n} deviation(s) during verification", { n: dev })}
          </p>
          <p className="verify-muted">{t("“New analysis round” improves the description using the deviations as context; “Cancel” discards the round and detaches the supplement source.")}</p>
          <div className="verify-actions">{roundButtons}</div>
        </>
      ) : null}
      {state === "not_possible" ? (
        <>
          <p>
            <strong>{t("Not verified on the device")}</strong>
            {result?.reason || v?.reason ? ` · ${ts(result?.reason ?? v?.reason)}` : ""}
          </p>
          <p className="verify-muted">{t("The description file stays in the local catalog. Sharing is possible but not recommended; it then goes out as a draft (“not verified on the device”).")}</p>
          {kept ? <p role="status">{t("Stays local.")}</p> : null}
          <div className="verify-actions">
            <button type="button" className="ui-button ui-button--primary ui-button--sm" onClick={() => setKept(true)}>
              {t("Keep local")}
            </button>
            <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setNext({ kind: "share", issue: true })}>
              {t("Share as draft anyway")}
            </button>
          </div>
        </>
      ) : null}
      {state === "shared" ? <p>{t("This round has been shared.")}</p> : null}
      {state === "rejected" ? <p>{t("This round was cancelled; its working folder stays in the case for traceability.")}</p> : null}
      {state === "failed" ? <p>{t("This round failed.")}</p> : null}
      {err ? <div className="verify-error">{err}</div> : null}
      {onApply && !applying && (state !== "waiting" || err) ? (
        <div className="verify-actions">
          <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={onApply}>
            {t("Apply result again")}
          </button>
        </div>
      ) : null}
      {next?.kind === "share" ? <ShareDialog fall={fall} round={round} issue={next.issue} onClose={() => setNext(null)} onDone={onShared} /> : null}
      {next?.kind === "round" ? <AgentHint fall={fall} round={round} next={next} onClose={() => setNext(null)} /> : null}
    </div>
  );
}

/**
 * Rounds of the case and result for the selected source. `session` is the displayed session of the source;
 * if it is finished and the round still `pending`, the result is taken over automatically.
 */
export function ContribRounds({ source, session, onSelect }: { source: string; session: Session | null; onSelect: (source: string) => void }) {
  const { toast } = useApp();
  const [data, setData] = useState<Rounds | null>(null);
  const [results, setResults] = useState<Record<number, ApplyResult>>({});
  const [applying, setApplying] = useState<number | null>(null);
  const [err, setErr] = useState<Record<number, string>>({});
  const tried = useRef(new Set<string>());

  const load = useCallback(async () => {
    try {
      setData(await contrib.rounds());
    } catch {
      setData(null);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load, session?.id, session?.status]);

  const apply = useCallback(
    async (r: Round, sessionId: number) => {
      setApplying(r.round);
      setErr((e) => ({ ...e, [r.round]: "" }));
      try {
        const res = await contrib.apply(r.round, sessionId);
        setResults((x) => ({ ...x, [r.round]: res }));
        verificationChanged();
      } catch (e) {
        setErr((x) => ({ ...x, [r.round]: (e as Error).message }));
      } finally {
        setApplying(null);
        await load();
      }
    },
    [load]
  );

  const mine = data?.rounds.filter((r) => r.source === source) ?? [];
  // Take over automatically: source session finished or "not possible", round still without result.
  useEffect(() => {
    if (!session || session.status === "open") return;
    for (const r of mine) {
      if (r.status !== "pending" || r.verification) continue;
      const key = `${r.round}:${session.id}:${session.status}`;
      if (tried.current.has(key)) continue;
      tried.current.add(key);
      void apply(r, session.id);
    }
  }, [session?.id, session?.status, data]);

  if (!data || !data.rounds.length || !data.fall) return null;
  const fall = data.fall;

  const reject = async (r: Round) => {
    if (!window.confirm(t("Cancel round {n}? The supplement source is removed from the case and the local description file is dropped. The working folder stays in the case.", { n: r.round }))) return;
    try {
      await contrib.reject(r.round);
      toast(t("Round {n} cancelled. Reopening the case …", { n: r.round }));
      await reopenCase();
    } catch (e) {
      setErr((x) => ({ ...x, [r.round]: (e as Error).message }));
    }
  };

  return (
    <>
      {mine.map((r) => {
        const closed = session && session.status !== "open" && r.session?.id === session.id ? session.id : null;
        return (
          <ResultCard
            key={r.round}
            round={r}
            fall={fall}
            result={results[r.round] ?? null}
            applying={applying === r.round}
            err={err[r.round] || null}
            onApply={closed != null && r.status !== "shared" && r.status !== "rejected" ? () => void apply(r, closed) : null}
            onReject={() => void reject(r)}
            onShared={() => void load()}
          />
        );
      })}
      <section className="verify-card contrib-rounds" aria-labelledby="contrib-rounds-title">
        <h3 id="contrib-rounds-title">{t("New descriptions (FLOW Identify)")}</h3>
        <div className="contrib-rounds__scroll">
          <table className="verify-table">
            <thead>
              <tr>
                <th>{t("Round")}</th>
                <th>{t("Package")}</th>
                <th>{t("Descriptions")}</th>
                <th>{t("Status")}</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {data.rounds.map((r) => (
                <tr key={r.round} aria-current={r.source === source ? "true" : undefined}>
                  <td>{r.round}</td>
                  <td>{r.package}</td>
                  <td>{r.descriptions.map((d) => d.id).join(", ") || "–"}</td>
                  <td>{roundStatusLabel(r.status)}</td>
                  <td>
                    {r.source && r.source !== source ? (
                      <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => onSelect(r.source!)}>
                        {r.needsVerification ? t("Verifying") : t("Show")}
                      </button>
                    ) : r.source ? (
                      <span className="verify-muted">{t("shown")}</span>
                    ) : (
                      <span className="verify-muted">{t("not in the case")}</span>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
    </>
  );
}
