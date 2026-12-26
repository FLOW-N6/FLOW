// Agent search (ADR 0045): conversations on the left, chat in the middle, cited record on the right.
// The agent only reads; the user can tag evidence with a button.

import { LoadError, Spinner } from "../components/Busy";
import { useEffect, useMemo, useRef, useState } from "react";
import { ALL_NAV } from "../model";
import { formatClock, formatCount, formatTime } from "../format";
import { displaySummary } from "../model";
import { t, tn } from "../i18n";
import { useApp } from "../state";
import { TagIcon } from "../icons";
import { RecordViewer } from "../components/RecordViewer";
import { api, type ArtifactDetail, type Query } from "../adapter";
import { AgentSetupPage } from "../agent/AgentSettings";
import { agentApi, openAgentSettings, setAgentConfig, setConversationSearch, useAgentConfig, useConversationSearch, type ConversationInfo } from "../agent/api";
import { citedKeys, type Step, type Turn } from "../agent/loop";
import { Markdown } from "../agent/Markdown";
import { serverUser } from "../launcher/Server";
import { pageVisible, pollWait } from "../poll";

const TAG_COLOR = "#8b5cf6";
/** Pause between two questions about a running search. The server holds each question until
 *  something changes (`LONG_POLL_S`), so this only bundles steps that come in a burst. */
const POLL_MS = 250;
/** Seconds the server may wait for a change before it answers (visible page only: a background
 *  tab asks at most every 10 s anyway and catches up when it becomes visible). */
const LONG_POLL_S = 20;

function newId(): string {
  return `c_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 8)}`;
}

function asTurn(v: unknown): Turn | null {
  const x = v as Turn | null;
  if (!x || typeof x !== "object" || typeof x.question !== "string") return null;
  return { ...x, steps: Array.isArray(x.steps) ? x.steps : [] };
}

const examples = () => [
  t("Which contacts appear most often in the chats?"),
  t("Are there signs of cryptocurrencies (wallets, addresses, exchanges)?"),
  t("What happened on the day with the most activity?"),
  t("Which deleted messages are there and what are they about?")
];

export function AgentView() {
  const app = useApp();
  const { meta, baseQuery, readOnly } = app;
  const config = useAgentConfig();
  const convSearch = useConversationSearch();
  const [list, setList] = useState<ConversationInfo[]>([]);
  const [convId, setConvId] = useState<string | null>(null);
  const [turns, setTurns] = useState<Turn[]>([]);
  const [input, setInput] = useState("");
  const [applyFilters, setApplyFilters] = useState(false);
  const [open, setOpen] = useState<{ keys: string[]; at: number; id: number | null; missing: boolean; error?: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  // The search this page follows. It runs on the server: the page only asks how far it got.
  const follow = useRef<{ runId: string; stop: AbortController } | null>(null);
  const bottom = useRef<HTMLDivElement>(null);
  const running = turns.some((x) => x.status === "running");
  // Counters against stale responses: conversation list, loaded conversation, opened evidence.
  const listSeq = useRef(0);
  const loadSeq = useRef(0);
  const pickSeq = useRef(0);
  const openSeq = useRef(0);
  const searchRef = useRef(convSearch);
  searchRef.current = convSearch;

  const reloadList = () => {
    const seq = ++listSeq.current;
    return agentApi
      .conversations(searchRef.current)
      .then((r) => seq === listSeq.current && setList(r.conversations))
      .catch((e: Error) => seq === listSeq.current && setError(e.message));
  };

  // Typing in the search asks once the user pauses, not per key (the server searches all conversations).
  useEffect(() => {
    const timer = window.setTimeout(() => void reloadList(), convSearch ? 250 : 0);
    return () => window.clearTimeout(timer);
  }, [convSearch]);

  // Leaving the view only stops following: the search finishes on the server.
  useEffect(() => () => follow.current?.stop.abort(), []);

  useEffect(() => {
    bottom.current?.scrollIntoView({ block: "end" });
  }, [turns.length, turns[turns.length - 1]?.steps.length, turns[turns.length - 1]?.status]);

  const scope = useMemo(() => {
    const q: Query = { ...baseQuery, q: undefined };
    // "Merge duplicates" is a default and not a filter in the sense of the search scope.
    const n = Object.entries(q).filter(([k, v]) => k !== "dedupe" && v !== undefined && v !== null && v !== "").length;
    return { query: q, n };
  }, [baseQuery]);
  const scopeLabel = applyFilters && scope.n > 0 ? t("active filters of the data view ({n})", { n: scope.n }) : null;

  /** Stop following the running search (it goes on, and its conversation shows the result). */
  const detach = () => {
    follow.current?.stop.abort();
    follow.current = null;
  };

  /** Follows a search on the server until it is done; `before` are the turns in front of it. */
  const followRun = async (runId: string, before: Turn[]) => {
    const stop = new AbortController();
    follow.current = { runId, stop };
    let misses = 0;
    // The turn as far as the page has it: the server sends only the steps after it.
    let have = null as Turn | null;
    while (!stop.signal.aborted) {
      try {
        const r = await agentApi.run(runId, stop.signal, have?.steps.length ?? 0, pageVisible() ? LONG_POLL_S : 0);
        if (stop.signal.aborted) return;
        misses = 0;
        const part = asTurn(r.turn);
        const turn: Turn | null = part && typeof r.stepsFrom === "number" ? { ...part, steps: [...(have?.steps.slice(0, r.stepsFrom) ?? []), ...part.steps] } : part;
        if (turn) {
          have = turn;
          setTurns([...before, turn]);
        }
        if (r.done) {
          follow.current = null;
          // Consent missing or withdrawn meanwhile: reload the state.
          if (turn?.status === "failed") void agentApi.config().then(setAgentConfig).catch(() => undefined);
          void reloadList();
          return;
        }
      } catch (e) {
        if (stop.signal.aborted) return;
        // The connection may be gone for a moment; the search itself is not affected.
        misses += 1;
        if ((e as { status?: number }).status === 404 || misses > 20) {
          follow.current = null;
          setTurns((all) => all.map((x) => (x.status === "running" ? { ...x, status: "failed", error: (e as Error).message, finishedAt: Date.now() } : x)));
          return;
        }
      }
      // After a failed request a little longer: the connection may be gone for a moment.
      await pollWait(misses ? 1000 : POLL_MS, stop.signal);
    }
  };

  const cancelRun = () => {
    const f = follow.current;
    if (f) void agentApi.cancelRun(f.runId).catch((e: Error) => setError(e.message));
  };

  const load = async (id: string) => {
    // The running search is followed until the other conversation is there: after a failed load it
    // would otherwise stand still as "searching …".
    const pick = ++pickSeq.current;
    const at = loadSeq.current;
    const current = () => pick === pickSeq.current && at === loadSeq.current;
    try {
      const r = await agentApi.conversation(id);
      if (!current()) return;
      loadSeq.current += 1;
      detach();
      setError(null);
      const body = r.body as { turns?: unknown[] } | null;
      const loaded = (Array.isArray(body?.turns) ? body.turns : []).map(asTurn).filter((x): x is Turn => x !== null);
      // A conversation someone else shared is read here; asking further starts an own one.
      const me = serverUser();
      const mine = !me || r.conversation.author === me.login;
      setConvId(mine ? id : null);
      setOpen(null);
      if (r.run && mine && loaded.length) {
        // Its search still runs on the server: show it live.
        setTurns(loaded);
        void followRun(r.run, loaded.slice(0, -1));
      } else {
        // "running" without a search behind it: the server ended before the answer came.
        setTurns(loaded.map((x) => (x.status === "running" ? { ...x, status: "cancelled" } : x)));
      }
    } catch (e) {
      if (current()) setError((e as Error).message);
    }
  };

  const fresh = () => {
    detach();
    loadSeq.current += 1;
    setConvId(null);
    setTurns([]);
    setOpen(null);
    setInput("");
  };

  const remove = async (c: ConversationInfo) => {
    if (!window.confirm(t("Delete conversation “{title}”?", { title: c.title }))) return;
    try {
      await agentApi.deleteConversation(c.id);
      if (c.id === convId) fresh();
      void reloadList();
    } catch (e) {
      setError((e as Error).message);
    }
  };

  const ask = async (question: string) => {
    const q = question.trim();
    if (!q || running || !config) return;
    const id = convId ?? newId();
    const before = turns;
    const turn: Turn = { question: q, answer: null, scope: scopeLabel, steps: [], error: null, status: "running", model: null, tokens: null, startedAt: Date.now(), finishedAt: null };
    const seq = ++loadSeq.current;
    detach();
    setTurns([...before, turn]);
    setInput("");
    try {
      const r = await agentApi.startRun(id, q, applyFilters ? scope.query : {}, scopeLabel);
      if (seq !== loadSeq.current) return;
      if (!convId) setConvId(id);
      void reloadList();
      await followRun(r.runId, before);
    } catch (e) {
      if (seq !== loadSeq.current) return;
      const err = e as Error & { status?: number };
      setTurns([...before, { ...turn, status: "failed", error: err.message, finishedAt: Date.now() }]);
      // Consent missing or disabled: reload state.
      if (err.status === 403) void agentApi.config().then(setAgentConfig).catch(() => undefined);
    }
  };

  const openRecord = async (keys: string[], at: number) => {
    const key = keys[at];
    if (!key) return;
    const seq = ++openSeq.current;
    setOpen({ keys, at, id: null, missing: false });
    try {
      const r = await agentApi.records([key]);
      if (seq !== openSeq.current) return;
      const id = r.records[0]?.id ?? null;
      setOpen({ keys, at, id, missing: id === null });
    } catch (e) {
      // Not "does not exist": the record could not be looked up.
      if (seq === openSeq.current) setOpen({ keys, at, id: null, missing: false, error: (e as Error).message });
    }
  };

  const openInData = async (id: number) => {
    let row: ArtifactDetail;
    try {
      row = await api.artifact(id);
    } catch (e) {
      setError((e as Error).message);
      return;
    }
    const d = meta.descriptions.find((x) => x.id === row.descriptionId);
    app.setSearch("");
    app.setNav(d ? { group: d.group, category: d.category, description: d.id } : ALL_NAV);
    if (row.ts !== null) app.setPendingFilter({ key: "ts", value: `@${row.ts}..${row.ts + 1}` });
    app.setView("data");
  };

  if (!config) return <div className="agent-empty">{t("Agent search is not available in this program.")}</div>;

  const configured = config.configured;
  const needsConsent = configured && config.local === false && !config.consent;
  // The cloud providers do not answer without a key; one that was not saved is gone after a restart.
  const needsKey = configured && config.provider !== "local" && !config.keySet;
  // First opening (ADR 0077): the model is chosen here, in place of the conversation.
  if (!configured || needsKey) return <AgentSetupPage config={config} needsKey={needsKey} />;

  return (
    <div className="agent-view">
      <aside className="agent-convs" aria-label={t("Conversations")}>
        <div className="agent-convs__head">
          <strong>{t("Conversations")}</strong>
          <button type="button" className="st-btn agent-convs__new" title={t("New conversation")} onClick={fresh}>
            + {t("New")}
          </button>
        </div>
        <input type="search" className="agent-convs__search" aria-label={t("Search conversations …")} placeholder={t("Search conversations …")} value={convSearch} onInput={(e) => setConversationSearch((e.target as HTMLInputElement).value)} />
        <ul className="agent-convs__list">
          {list.map((c) => (
            <li key={c.id} className={c.id === convId ? "agent-conv agent-conv--active" : "agent-conv"}>
              <button type="button" className="agent-conv__open" onClick={() => void load(c.id)} title={c.title}>
                <span className="agent-conv__title">{c.title || t("(untitled)")}</span>
                <span className="agent-conv__meta">
                  <span>{tn(c.turns, "{n} question", "{n} questions")}</span>
                  <span className="agent-conv__time">{formatTime(c.updatedAt)}</span>
                  {c.author ? <span>{c.author}</span> : null}
                  {c.shared && !(serverUser() && c.author === serverUser()?.login) ? <span className="st-pill">{t("shared")}</span> : null}
                </span>
              </button>
              {serverUser() && c.author === serverUser()?.login ? (
                <button
                  type="button"
                  className={c.shared ? "agent-conv__share agent-conv__share--on" : "agent-conv__share"}
                  aria-pressed={!!c.shared}
                  title={c.shared ? t("Shared: everyone who may open this case can read this conversation. Click to stop sharing.") : t("Only you see this conversation. Click to share it with everyone who may open this case.")}
                  onClick={() => void agentApi.shareConversation(c.id, !c.shared).then(reloadList, (e: Error) => setError(e.message))}
                >
                  {c.shared ? t("Shared") : t("Share conversation")}
                </button>
              ) : null}
              {!api.readOnly && (!serverUser() || c.author === serverUser()?.login) ? (
                <button type="button" className="agent-conv__delete" aria-label={t("Delete conversation")} title={t("Delete conversation")} onClick={() => void remove(c)}>
                  ×
                </button>
              ) : null}
            </li>
          ))}
          {!list.length ? <li className="agent-convs__none">{convSearch ? t("No conversations found.") : t("No conversations yet.")}</li> : null}
        </ul>
      </aside>

      <section className="agent-chat" aria-label={t("Agent search")}>
        <div className="agent-chat__scroll">
          {!turns.length ? (
            <div className="agent-intro">
              <h3>{t("Agent search")}</h3>
              <p>{t("Ask a question about the case. The agent searches the data with tools (full text, conversations, SQL) and answers with clickable evidence. Answers are AI-generated and must be checked against the evidence.")}</p>
              <div className="agent-intro__examples">
                {examples().map((ex) => (
                  <button key={ex} type="button" className="agent-example" onClick={() => setInput(ex)}>
                    {ex}
                  </button>
                ))}
              </div>
            </div>
          ) : null}
          {turns.map((turn, i) => (
            <TurnView
              key={i}
              turn={turn}
              onCancel={cancelRun}
              onRecord={(keys, at) => void openRecord(keys, at)}
              onOpenInData={(id) => void openInData(id)}
              // The last question ended without an answer (cancelled, failed, or the server restarted mid-search): ask it again.
              onRetry={i === turns.length - 1 && !running && config && (turn.status === "cancelled" || turn.status === "failed") ? () => void ask(turn.question) : undefined}
            />
          ))}
          {error ? (
            <div className="agent-error" role="alert">
              {error}{" "}
              <button type="button" className="list-match__link" onClick={() => setError(null)}>
                {t("Close")}
              </button>
            </div>
          ) : null}
          <div ref={bottom} />
        </div>

        {needsConsent ? (
          <div className="agent-notice agent-notice--warn" role="alert">
            <p>
              <strong>{t("Cloud endpoint: {host}", { host: config.host ?? "" })}</strong>
            </p>
            <p>{t("To answer, the agent search sends excerpts of the case data (messages, names, paths, times) to this service. This has not yet been approved for this case. The approval is recorded with your name in the activity log.")}</p>
            <button type="button" className="ui-button ui-button--primary ui-button--sm" disabled={readOnly || (!!serverUser() && !serverUser()?.admin)} onClick={() => void agentApi.consent(true).then(setAgentConfig).catch((e: Error) => setError(e.message))}>
              {t("Approve for this case")}
            </button>{" "}
            <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => openAgentSettings()}>
              {t("Settings")}
            </button>
          </div>
        ) : null}

        <form
          className="agent-compose"
          onSubmit={(e) => {
            e.preventDefault();
            void ask(input);
          }}
        >
          <textarea
            className="agent-compose__input"
            rows={3}
            placeholder={t("Question about the case … (Ctrl+Enter sends)")}
            value={input}
            disabled={running || !configured || needsConsent}
            onInput={(e) => setInput((e.target as HTMLTextAreaElement).value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
                e.preventDefault();
                void ask(input);
              }
            }}
          />
          <div className="agent-compose__bar">
            <label className="agent-compose__scope" title={t("Restrict the agent’s search to the filters of the data view (tags, deleted, lists, sources …)")}>
              <input type="checkbox" checked={applyFilters} disabled={scope.n === 0} onChange={(e) => setApplyFilters((e.target as HTMLInputElement).checked)} />
              <span>{scope.n > 0 ? t("Apply current filters ({n})", { n: scope.n }) : t("Scope: whole case")}</span>
            </label>
            <button type="button" className="agent-compose__model" title={t("Change the language model …")} onClick={() => openAgentSettings()}>
              {config.model} · {config.local ? t("local") : config.host}
            </button>
            {running ? (
              <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={cancelRun}>
                {t("Cancel")}
              </button>
            ) : (
              <button type="submit" className="ui-button ui-button--primary ui-button--sm" disabled={!input.trim() || !configured || needsConsent}>
                {t("Ask")}
              </button>
            )}
          </div>
        </form>
      </section>

      {open ? (
        <aside className="agent-record">
          <div className="rel-record">
            <div className="rel-record__bar">
              <span className="rel-record__where">{t("Evidence {i} of {n}", { i: open.at + 1, n: open.keys.length })}</span>
              {open.id !== null ? (
                <button type="button" className="ui-button ui-button--tonal ui-button--sm" onClick={() => void openInData(open.id!)}>
                  {t("Open in data")}
                </button>
              ) : null}
            </div>
            <div className="rel-record__viewer">
              {open.id !== null ? (
                <RecordViewer
                  key={open.id}
                  id={open.id}
                  onPrev={open.at > 0 ? () => void openRecord(open.keys, open.at - 1) : undefined}
                  onNext={open.at < open.keys.length - 1 ? () => void openRecord(open.keys, open.at + 1) : undefined}
                  onCollapse={() => setOpen(null)}
                />
              ) : open.error !== undefined ? (
                <LoadError variant="block" message={open.error} onRetry={() => void openRecord(open.keys, open.at)} />
              ) : open.missing ? (
                <div className="agent-empty">
                  {t("This record does not exist in the case – the model may have invented the key.")}
                  <br />
                  <code>{open.keys[open.at]}</code>
                </div>
              ) : (
                <div className="agent-empty">{t("Loading …")}</div>
              )}
            </div>
          </div>
        </aside>
      ) : null}
    </div>
  );
}

type Cited = { ts: number | null; group: string; text: string };

/** The cited records as numbered rows below the answer; keys that do not exist in the case are marked. */
function EvidenceRows({ keys, ids, onRecord, onOpenInData }: { keys: string[]; ids: Map<string, number>; onRecord: (at: number) => void; onOpenInData: (id: number) => void }) {
  const { meta } = useApp();
  const [rows, setRows] = useState<Map<string, Cited>>(new Map());
  useEffect(() => {
    let alive = true;
    // The first rows are enough to read along; every row still opens its record.
    const wanted = keys.filter((k) => ids.has(k)).slice(0, 40);
    void Promise.all(
      wanted.map((k) =>
        api
          .artifact(ids.get(k)!)
          .then((r): [string, Cited] => {
            const d = meta.descriptions.find((x) => x.id === r.descriptionId);
            const text = displaySummary(d, r.data);
            return [k, { ts: r.ts, group: d?.group ?? "", text: [d?.title ?? r.descriptionId, text].filter(Boolean).join(" · ") + (r.deleted ? ` · ${t("deleted")}` : "") }];
          })
          .catch(() => null)
      )
    ).then((all) => alive && setRows(new Map(all.filter((x): x is [string, Cited] => x !== null))));
    return () => {
      alive = false;
    };
  }, [keys, ids, meta]);
  return (
    <ol className="agent-evidence" aria-label={t("Evidence")}>
      {keys.map((k, i) => {
        const id = ids.get(k);
        const row = rows.get(k);
        if (id === undefined)
          return (
            <li key={k} className="agent-evidence__row agent-evidence__row--missing">
              <span className="st-pill st-pill--del">{i + 1}</span>
              <span className="agent-evidence__time st-mono">–</span>
              <span className="st-dot" />
              <span className="agent-evidence__text" title={`record:${k}`}>
                {t("Not in the case – possibly invented by the model")}
              </span>
            </li>
          );
        return (
          <li key={k} className="agent-evidence__row">
            <button type="button" className="agent-evidence__open" onClick={() => onRecord(i)}>
              <span className="st-pill st-pill--acc">{i + 1}</span>
              <span className="agent-evidence__time st-mono">{row ? (row.ts === null ? t("no time") : formatTime(row.ts)) : "…"}</span>
              <span className="st-dot" data-group={row?.group} />
              <span className="agent-evidence__text">{row?.text ?? `record:${k}`}</span>
            </button>
            <button type="button" className="st-link agent-evidence__jump" onClick={() => onOpenInData(id)}>
              {t("Open in data")}
            </button>
          </li>
        );
      })}
    </ol>
  );
}

function TurnView({ turn, onCancel, onRecord, onOpenInData, onRetry }: { turn: Turn; onCancel: () => void; onRecord: (keys: string[], at: number) => void; onOpenInData: (id: number) => void; onRetry?: () => void }) {
  const [showSteps, setShowSteps] = useState(false);
  const keys = useMemo(() => (turn.answer ? citedKeys(turn.answer) : []), [turn.answer]);
  // Check cited keys: made-up ones are marked, not counted and not tagged.
  const [existing, setExisting] = useState<Set<string> | null>(null);
  const [checkError, setCheckError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [ids, setIds] = useState<Map<string, number>>(new Map());
  useEffect(() => {
    if (!keys.length) return;
    let alive = true;
    setCheckError(null);
    agentApi
      .records(keys)
      .then((r) => {
        if (!alive) return;
        setExisting(new Set(r.records.map((x) => x.recordKey)));
        setIds(new Map(r.records.map((x) => [x.recordKey, x.id])));
      })
      .catch((e: Error) => alive && setCheckError(e.message));
    return () => {
      alive = false;
    };
  }, [keys, attempt]);
  const missing = useMemo(() => new Set(existing ? keys.filter((k) => !existing.has(k)) : []), [keys, existing]);
  const found = keys.filter((k) => !missing.has(k));
  const calls = turn.steps.filter((s) => s.kind === "tool_call").length;
  // Re-parse the answer only when it changes – not on every keystroke in the input field
  // or every step of a later question.
  const recordRef = useRef(onRecord);
  recordRef.current = onRecord;
  const answer = useMemo(
    () => (turn.answer ? <Markdown text={turn.answer} missing={missing} onRecord={(key) => recordRef.current(keys, Math.max(0, keys.indexOf(key)))} /> : null),
    [turn.answer, missing, keys]
  );
  return (
    <div className="agent-turn">
      <div className="agent-bubble agent-bubble--user">
        <div className="agent-bubble__text">{turn.question}</div>
        {turn.scope ? <div className="agent-bubble__scope">{t("Scope: {scope}", { scope: turn.scope })}</div> : null}
      </div>
      <div className="agent-bubble agent-bubble--agent">
        <div className="agent-bubble__head">
          <span className="agent-badge" title={t("AI-generated, enriched – check against the evidence")}>
            {t("AI answer")}
          </span>
          <span className="agent-bubble__caution">{t("generated – check against the evidence")}</span>
          {turn.model ? <span className="agent-bubble__model">{turn.model}</span> : null}
          {turn.attested === false ? (
            <span className="agent-bubble__status agent-bubble__status--error" title={t("This server has no record of a model call that returned exactly this answer in this conversation. The text was changed or did not come from the model.")}>
              {t("unattested")}
            </span>
          ) : turn.attested && turn.attestation ? (
            <span className="agent-bubble__model" title={t("Model call recorded by the server: {at}, {model} at {host}, response SHA-256 {sha}", { at: turn.attestation.atUtc, model: turn.attestation.model ?? "?", host: turn.attestation.host, sha: turn.attestation.responseSha256 })}>
              {t("attested")}
            </span>
          ) : null}
          {turn.status === "running" ? (
            <>
              <Spinner />
              <span>{t("searching …")}</span>
              <button type="button" className="list-match__link" onClick={onCancel}>
                {t("cancel")}
              </button>
            </>
          ) : turn.status === "cancelled" ? (
            <span className="agent-bubble__status">{t("cancelled")}</span>
          ) : turn.status === "failed" ? (
            <span className="agent-bubble__status agent-bubble__status--error">{t("failed")}</span>
          ) : null}
          {onRetry ? (
            <button type="button" className="list-match__link" onClick={onRetry}>
              {t("Try again")}
            </button>
          ) : null}
          {turn.steps.length ? (
            <button type="button" className="agent-steps__toggle" aria-expanded={showSteps} onClick={() => setShowSteps(!showSteps)}>
              {showSteps ? "▾" : "▸"} {t("Steps ({n})", { n: calls })}
            </button>
          ) : null}
        </div>
        {showSteps || (turn.status === "running" && turn.steps.length) ? <Steps steps={showSteps ? turn.steps : turn.steps.slice(-4)} /> : null}
        {answer}
        {existing && keys.length ? <EvidenceRows keys={keys} ids={ids} onRecord={(at) => onRecord(keys, at)} onOpenInData={onOpenInData} /> : null}
        {checkError !== null ? (
          <div className="agent-error" role="alert">
            {t("The cited records could not be checked: {error}", { error: checkError })}{" "}
            <button type="button" className="list-match__link" onClick={() => setAttempt((n) => n + 1)}>
              {t("Try again")}
            </button>
          </div>
        ) : null}
        {turn.error ? (
          <div className="agent-error" role="alert">
            <strong>{t("Error")}</strong> {turn.error}
          </div>
        ) : null}
        {turn.status === "done" ? (
          <div className="agent-bubble__foot">
            <span>
              {/* Counted only once checked: a key the model invented is no supporting record. */}
              {keys.length && !existing ? (checkError !== null ? t("evidence not checked") : t("Checking …")) : found.length ? tn(found.length, "{n} supporting record", "{n} supporting records") : t("no evidence")}
              {missing.size ? ` · ${t("{n} not in the case", { n: missing.size })}` : ""}
              {turn.finishedAt ? ` · ${Math.round((turn.finishedAt - turn.startedAt) / 1000)} s` : ""}
              {turn.tokens ? ` · ${t("{n} tokens", { n: formatCount(turn.tokens) })}` : ""}
            </span>
            {existing && found.length ? <TagCited keys={found} /> : null}
          </div>
        ) : null}
      </div>
    </div>
  );
}

function Steps({ steps }: { steps: Step[] }) {
  return (
    <ol className="agent-steps">
      {steps.map((s, i) => (
        <li key={i} className={`agent-step agent-step--${s.kind}`}>
          <span className="agent-step__ts">{formatClock(s.at)}</span>
          <span className="agent-step__icon" aria-hidden="true">
            {s.kind === "tool_call" ? "🔧" : s.kind === "tool_result" ? "↳" : s.kind === "llm_text" ? "💬" : s.kind === "error" ? "⛔" : "·"}
          </span>
          {s.kind === "tool_call" ? (
            <span>
              <code>{s.name}</code> <span className="agent-step__args">{s.args}</span>
            </span>
          ) : s.kind === "tool_result" ? (
            <span className="agent-step__args">{s.preview}</span>
          ) : (
            <span>{s.content}</span>
          )}
        </li>
      ))}
    </ol>
  );
}

/** Tag cited records (user action, with undo). */
function TagCited({ keys }: { keys: string[] }) {
  const { tags, reloadTags, applyTag, readOnly, toast } = useApp();
  const [open, setOpen] = useState(false);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  if (readOnly) return null;
  const run = async () => {
    const n = name.trim();
    if (!n) return;
    setBusy(true);
    try {
      let tag = tags.find((x) => x.name.toLowerCase() === n.toLowerCase());
      if (!tag) {
        tag = await api.createTag(n, TAG_COLOR);
        await reloadTags();
      }
      await applyTag(
        keys.map((k) => `r:${k}`),
        tag.id,
        true
      );
      setOpen(false);
    } catch (e) {
      toast((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  if (!open)
    return (
      <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setOpen(true)} title={t("Tag the cited records")}>
        <TagIcon /> {t("Tag evidence …")}
      </button>
    );
  return (
    <form
      className="agent-tagform"
      onSubmit={(e) => {
        e.preventDefault();
        void run();
      }}
    >
      <input list="agent-tag-names" autoFocus placeholder={t("Choose a tag or enter a new one")} value={name} onInput={(e) => setName((e.target as HTMLInputElement).value)} />
      <datalist id="agent-tag-names">
        {tags.map((x) => (
          <option key={x.id} value={x.name} />
        ))}
      </datalist>
      <button type="submit" className="ui-button ui-button--primary ui-button--sm" disabled={busy || !name.trim()}>
        {t("Tag {n}", { n: keys.length })}
      </button>
      <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setOpen(false)}>
        {t("Cancel")}
      </button>
    </form>
  );
}
