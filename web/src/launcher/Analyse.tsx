// FLOW Identify: guided `flowN6 contribute` flow in the browser. The agent looks for
// gaps in the catalog, writes a description file, checks it against the ground truth and prepares
// a PR. Publishing happens only after a literally typed `yes`.

import { Fragment, memo, useEffect, useRef, useState } from "react";
import { t, useLang } from "../i18n";
import { FilePicker } from "./FilePicker";
import { PathField } from "./PathField";
import { Side, Step, sideTitle } from "./Tool";
import { useLauncher, LauncherError, type AnalyseCaseExhibit, type AnalyseCheck, type AnalyseEvent, type AnalyseProvider, type AnalyseState, type AnalyseTest, type LauncherStatus } from "./api";
import { KeySaveNote } from "../components/KeySaveNote";
import { Spinner } from "../components/Busy";
import { useForget, usePaused } from "./area";
import { ts } from "../i18n/server";

/** Session shown by this window, per computer: the ids of a node mean nothing on another one. */
const sessionKey = (node: string | null) => (node ? `flown6-analyse-id:${node}` : "flown6-analyse-id");
const LOCAL_URL = "http://localhost:11434/v1";
const CLOUD_HOST: Record<"anthropic" | "openai", string> = { anthropic: "api.anthropic.com", openai: "api.openai.com" };
const STEP_RE = /^\[(\d+)\/(\d+)\]\s*(.*)$/;

/** Step names of `flowN6 contribute` (STEPS in contribute.rs); the German names come from older CLIs. */
function stepLabel(name: string): string {
  switch (name) {
    case "Start":
      return t("Start");
    case "Run":
    case "Lauf":
      return t("Run");
    case "Selection":
    case "Auswahl":
      return t("Selection");
    case "Ground Truth":
      return t("Ground Truth");
    case "Write and validate":
    case "Schreiben und Prüfen":
      return t("Write and validate");
    case "Diff":
      return t("Diff");
    case "Result":
    case "Ergebnis":
      return t("Result");
    default:
      return name;
  }
}
const STEP_NAMES = ["Start", "Run", "Selection", "Ground Truth", "Write and validate", "Diff", "Result"];

const stripAnsi = (s: string) => s.replace(/\x1b\[[0-9;]*m/g, "");

function hostOf(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url.replace(/^\w+:\/\//, "").split("/")[0] ?? url;
  }
}

/** Is `host[:port]` this computer? Decides whether the model's data stays here (as in analyse.rs). */
function isLoopbackHost(host: string): boolean {
  const h = host.toLowerCase().replace(/:\d+$/, "").replace(/^\[|\]$/g, "");
  return h === "localhost" || h === "::1" || /^127(\.\d{1,3}){3}$/.test(h);
}

/**
 * Where the model is: the network level is not a choice but follows from this address. On this
 * computer nothing leaves it; anything else – own server in the network or cloud – is marked.
 */
function Destination({ hosts }: { hosts: string[] }) {
  return hosts.length ? (
    <p className="tl-note tl-note--warn" role="status">
      <span>
        <strong>{t("Leaves this computer: {host}", { host: hosts.join(", ") })}</strong>
        <br />
        {t("What the agent reads from the image is sent to this address.")}
      </span>
    </p>
  ) : (
    <p className="tl-note tl-note--ok" role="status">
      <span>
        <strong>{t("Stays on this computer")}</strong>
        <br />
        {t("The model runs on this computer; nothing is sent elsewhere.")}
      </span>
    </p>
  );
}

/** Kind of session: search (`flowN6 contribute`) or sharing a round (`flowN6 pr`, ADR 0060). */
type SessionKind = "agent" | "share";
type Running = { id: number; kind: SessionKind };

function store(node: string | null, r: Running | null) {
  try {
    if (r == null) sessionStorage.removeItem(sessionKey(node));
    else sessionStorage.setItem(sessionKey(node), r.kind === "share" ? `share:${r.id}` : String(r.id));
  } catch {
    // without storage: the session is lost from the view on reload (but keeps running)
  }
}

function stored(node: string | null): Running | null {
  try {
    const raw = sessionStorage.getItem(sessionKey(node)) ?? "";
    const share = raw.startsWith("share:");
    const v = Number(share ? raw.slice(6) : raw);
    return Number.isInteger(v) && v > 0 ? { id: v, kind: share ? "share" : "agent" } : null;
  } catch {
    return null;
  }
}

/**
 * Prefill via the address (ADR 0060), e.g. copied from FLOW Explore:
 * `#case=<case>&previous=<n>` (new analysis round), `#share=<case>|<round>[&issue=1]` (share).
 */
export type AnalysePreset = { case?: string; previous?: number; exhibit?: string; share?: { fall: string; round: number; issue: boolean } };

export function readAnalysePreset(): AnalysePreset | null {
  try {
    const raw = window.location.hash.replace(/^#/, "") || window.location.search.replace(/^\?/, "");
    if (!raw) return null;
    const q = new URLSearchParams(raw);
    const p: AnalysePreset = {};
    const c = q.get("case");
    if (c) p.case = c;
    const prev = Number(q.get("previous"));
    if (Number.isInteger(prev) && prev > 0) p.previous = prev;
    const ex = q.get("exhibit");
    if (ex) p.exhibit = ex;
    const sh = q.get("share");
    if (sh) {
      const i = sh.lastIndexOf("|");
      const round = Number(sh.slice(i + 1));
      if (i > 0 && Number.isInteger(round) && round > 0) p.share = { fall: sh.slice(0, i), round, issue: q.get("issue") === "1" };
    }
    return p.case || p.share ? p : null;
  } catch {
    return null;
  }
}

/** Prefill consumed: remove it from the address so that a reload does not repeat it. */
function clearAnalysePreset() {
  try {
    history.replaceState(null, "", window.location.pathname);
  } catch {
    // ignore
  }
}

type Pick = "image" | "truth" | "staging" | "case" | "shareCase";

function Setup({ st, check, checkErr, onStarted, presetImage, preset }: { st: LauncherStatus; check: AnalyseCheck | null; checkErr: string | null; onStarted: (r: Running) => void; presetImage?: string | null; preset?: AnalysePreset | null }) {
  const launcher = useLauncher();
  // Started from FLOW with `--image` or handed over from image creation: the image is preselected.
  const [image, setImage] = useState(presetImage ?? st.startImage ?? "");
  useEffect(() => {
    if (!presetImage) return;
    setImage(presetImage);
    // Also when the form was last used with a case: the image that was handed over is the start.
    setMode("image");
  }, [presetImage]);
  // Existing case (ADR 0060): the image comes from the case; the currently open case is prefilled.
  const [fall, setFall] = useState(preset?.case ?? st.open?.path ?? "");
  const [exhibit, setExhibit] = useState(preset?.exhibit ?? "");
  const [previous, setPrevious] = useState(preset?.previous ? String(preset.previous) : "");
  const [shareFall, setShareFall] = useState(preset?.share?.fall ?? "");
  const [shareRound, setShareRound] = useState(preset?.share ? String(preset.share.round) : "");
  const [shareIssue, setShareIssue] = useState(preset?.share?.issue ?? false);
  const [shareErr, setShareErr] = useState<string | null>(null);
  // Sharing normally happens in the case after the verification (FLOW Explore). The section here is
  // the fallback for a round that could not be shared there: open only via its link or on request.
  const [shareOpen, setShareOpen] = useState(!!preset?.share);
  const shareRef = useRef<HTMLElement>(null);
  useEffect(() => {
    if (shareOpen) shareRef.current?.scrollIntoView({ block: "center" });
  }, [shareOpen]);
  // Either an image or an existing case: a switch, because only one of them is the starting point.
  const [mode, setMode] = useState<"image" | "case">(preset?.case || (st.open?.path && !presetImage && !st.startImage) ? "case" : "image");
  const caseMode = mode === "case";
  // What the case records: its exhibits and whether the image of each is still there. A case
  // alone is not enough – the search reads the image; if it is gone, it is asked for in addition.
  const [exhibits, setExhibits] = useState<AnalyseCaseExhibit[]>([]);
  const [caseErr, setCaseErr] = useState<string | null>(null);
  useEffect(() => {
    setExhibits([]);
    setCaseErr(null);
    const path = fall.trim();
    if (!caseMode || !path) return;
    let alive = true;
    const timer = window.setTimeout(() => {
      launcher
        .analyseCase(path)
        .then((r) => alive && setExhibits(r.exhibits))
        .catch((e: Error) => alive && setCaseErr(e.message));
    }, 300);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [fall, caseMode]);
  const chosen = exhibits.length === 1 ? exhibits[0] : exhibits.find((x) => x.id === exhibit.trim());
  const needImage = caseMode && !!chosen && !chosen.imageExists;
  const caseProblem = caseErr ? ts(caseErr) : exhibits.length > 1 && !chosen ? t("Choose an exhibit.") : needImage && !image.trim() ? t("Choose the image of the exhibit.") : null;
  const [foldersOpen, setFoldersOpen] = useState(false);
  const recentCase = st.recent.find((r) => r.exists);
  const [truth, setTruth] = useState("");
  const [staging, setStaging] = useState("");
  const [provider, setProvider] = useState<AnalyseProvider>("anthropic");
  const [apiKey, setApiKey] = useState("");
  useForget(() => setApiKey(""));
  const [model, setModel] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [saveKey, setSaveKey] = useState(false);
  /** Providers with a saved key (the key itself never reaches the page). */
  const [savedKeys, setSavedKeys] = useState<Record<string, boolean>>({});
  const [picker, setPicker] = useState<Pick | null>(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  // Saved configuration (provider, base URL, model names): taken over once when the check arrives.
  const saved = check?.saved;
  const applied = useRef(false);
  useEffect(() => {
    if (!saved || applied.current) return;
    applied.current = true;
    const p = saved.provider;
    if (p === "anthropic" || p === "openai" || p === "local") {
      setProvider(p);
      setModel(saved.models[p] ?? "");
    }
    setBaseUrl(saved.baseUrl);
    setSavedKeys(saved.keys);
    setSaveKey(Object.keys(saved.keys).length > 0);
  }, [saved]);

  const cloud = provider !== "local";
  const envKey = provider === "anthropic" ? !!check?.env.anthropic : provider === "openai" ? !!check?.env.openai : !!check?.env.local;
  const modelHost = cloud ? CLOUD_HOST[provider] : baseUrl.trim() ? hostOf(baseUrl.trim()) : check?.env.localHost || hostOf(LOCAL_URL);
  /** Hosts outside this computer the agent will talk to; empty: everything stays here. */
  const outside = !cloud && isLoopbackHost(modelHost) ? [] : [modelHost];
  const defaultModel = provider === "anthropic" ? check?.defaults.anthropic : provider === "openai" ? check?.defaults.openai : undefined;
  const unavailable = !check || !check.available;
  const keyStore = !!check && check.keyStore !== "none";
  // A saved key of the own server belongs to its address (model_access.rs never sends it elsewhere).
  const savedKey = !!savedKeys[provider] && (cloud || (baseUrl.trim() || LOCAL_URL) === saved?.keyUrls?.local);

  const chooseProvider = (p: AnalyseProvider) => {
    setProvider(p);
    setApiKey("");
    setModel(saved?.models[p] ?? "");
  };

  // "Test model": the same way to the model as a search, without an image. The result belongs to
  // the values it was made with and disappears when they change.
  const [test, setTest] = useState<AnalyseTest | null>(null);
  const [testing, setTesting] = useState(false);
  /** Increases when the values change: a test still running then no longer applies. */
  const testSeq = useRef(0);
  useEffect(() => {
    testSeq.current += 1;
    setTest(null);
  }, [provider, model, baseUrl, apiKey]);
  const canTest = !unavailable && !testing && (cloud ? envKey || savedKey || !!apiKey.trim() : !!model.trim());
  const testModel = async () => {
    const seq = testSeq.current;
    setTest(null);
    setTesting(true);
    try {
      const r = await launcher.analyseTest({ provider, model: model.trim() || undefined, apiKey: apiKey.trim() || undefined, baseUrl: provider === "local" ? baseUrl.trim() || undefined : undefined });
      if (seq === testSeq.current) setTest(r);
    } catch (e) {
      if (seq === testSeq.current) setTest({ ok: false, error: (e as Error).message });
    } finally {
      setTesting(false);
    }
  };

  const forgetKey = async () => {
    setErr(null);
    try {
      await launcher.analyseForgetKey(provider);
      setSavedKeys((k) => ({ ...k, [provider]: false }));
    } catch (e) {
      setErr((e as Error).message);
    }
  };

  const prevNum = Number(previous.trim());
  const prevBad = caseMode && previous.trim() !== "" && !(Number.isInteger(prevNum) && prevNum > 0);
  const missing = caseMode && !fall.trim()
    ? t("Choose a case.")
    : !caseMode && !image.trim()
    ? t("Choose an image.")
    : caseMode && caseProblem
    ? caseProblem
    : prevBad
      ? t("Enter the round as a number.")
      : cloud && !envKey && !savedKey && !apiKey.trim()
      ? t("Enter an API key.")
      : !cloud && !model.trim()
        ? t("Enter a model name.")
        : null;

  const start = async () => {
    setErr(null);
    setBusy(true);
    try {
      const r = await launcher.analyseStart({
        image: caseMode ? (needImage ? image.trim() : "") : image.trim(),
        case: caseMode ? fall.trim() : undefined,
        exhibit: caseMode ? chosen?.id ?? (exhibit.trim() || undefined) : undefined,
        previous: caseMode && previous.trim() ? prevNum : undefined,
        catalog: st.catalog.path ?? undefined,
        truth: caseMode ? undefined : truth.trim() || undefined,
        staging: caseMode ? undefined : staging.trim() || undefined,
        provider,
        model: model.trim() || undefined,
        apiKey: apiKey.trim() || undefined,
        baseUrl: provider === "local" ? baseUrl.trim() || undefined : undefined,
        saveKey: keyStore && saveKey
      });
      setApiKey("");
      onStarted({ id: r.id, kind: "agent" });
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const shareNum = Number(shareRound.trim());
  const shareOk = !!shareFall.trim() && Number.isInteger(shareNum) && shareNum > 0;
  const share = async () => {
    setShareErr(null);
    setBusy(true);
    try {
      const r = await launcher.analyseShare(shareFall.trim(), shareNum, shareIssue);
      onStarted({ id: r.id, kind: "share" });
    } catch (e) {
      setShareErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <div className="reports-builder__scroll">
        <header className="reports-builder__head">
          <h3>{t("FLOW Identify – new artifacts")}</h3>
          <p>{t("An agent looks for data in the image that the catalog does not read yet and writes a description file for it.")}</p>
        </header>
        {checkErr ? <p className="wb-error">{checkErr}</p> : null}
        {check && !check.available ? (
          <div className="wb-notice" role="alert">
            <p>
              <strong>{t("FLOW Identify is not available on this computer.")}</strong>
            </p>
            <p>{check.reason ? ts(check.reason) : t("Agent or Node.js is missing.")}</p>
          </div>
        ) : null}
        <fieldset className="wb-fieldset" disabled={unavailable}>
          <Step n={1} done={caseMode ? !!fall.trim() && !caseProblem : !!image.trim()} title={t("Image or case")}>
            <div className="im-seg tl-seg" role="radiogroup" aria-label={t("Image or case")}>
              {(
                [
                  ["image", t("Image")],
                  ["case", t("Existing case")]
                ] as const
              ).map(([id, label]) => (
                <button key={id} type="button" role="radio" aria-checked={mode === id} className={mode === id ? "im-seg__btn im-seg__btn--on" : "im-seg__btn"} onClick={() => setMode(id)}>
                  {label}
                </button>
              ))}
            </div>
            {caseMode ? (
              <>
                <div className="wb-field">
                  <span className="wb-field__label">{t("Case")}</span>
                  <PathField label={t("Case")} value={fall} placeholder={t("Case folder, fall.json or case.db")} onChange={setFall} onBrowse={() => setPicker("case")} />
                  {!fall.trim() && recentCase ? (
                    <button type="button" className="ui-button ui-button--ghost ui-button--sm wb-analyse__recent" title={recentCase.path} onClick={() => setFall(recentCase.path)}>
                      {t("Recently opened: {name}", { name: recentCase.name })}
                    </button>
                  ) : null}
                  <span className="reports-hint">{t("The image comes from the case. New descriptions are attached to the case as a supplement source and verified on the device there before they are shared.")}</span>
                </div>
                {caseErr ? <p className="wb-error">{ts(caseErr)}</p> : null}
                {exhibits.length > 1 ? (
                  <label className="wb-field">
                    <span className="wb-field__label">{t("Exhibit")}</span>
                    <select className="wb-input" value={exhibit} onChange={(e) => setExhibit(e.currentTarget.value)}>
                      <option value="">–</option>
                      {exhibits.map((x) => (
                        <option key={x.id} value={x.id}>
                          {x.name && x.name !== x.id ? `${x.id} – ${x.name}` : x.id}
                        </option>
                      ))}
                    </select>
                  </label>
                ) : null}
                {chosen && chosen.imageExists ? (
                  <span className="wb-field__ok">{t("Image recorded in the case: {path}", { path: chosen.image ?? "" })}</span>
                ) : chosen ? (
                  <>
                    <p className="tl-note tl-note--warn" role="status">
                      <span>
                        <strong>{chosen.image ? t("The image is not where the case records it: {path}", { path: chosen.image }) : t("The case records no image for this exhibit.")}</strong>
                        <br />
                        {t("A search reads the image, the case alone is not enough – also for a case passed on without its image. Give the image's current location.")}
                      </span>
                    </p>
                    <PathField label={t("Image")} value={image} placeholder={t("E01, FFS as tar/zip, raw/dd, AFF4, VMDK/VHD(X)/QCOW2, iTunes or adb backup, folder")} onChange={setImage} onBrowse={() => setPicker("image")} />
                  </>
                ) : null}
                <label className="wb-field">
                  <span className="wb-field__label">
                    {t("New analysis round after round")}
                    <span className="wb-field__opt">{t("optional")}</span>
                  </span>
                  <input className="wb-input" inputMode="numeric" value={previous} spellcheck={false} autoComplete="off" aria-invalid={prevBad} onInput={(e) => setPrevious(e.currentTarget.value)} />
                  <span className="reports-hint">{t("After a deviation: the deviations of this round are passed on as context (without values).")}</span>
                </label>
              </>
            ) : (
              <PathField label={t("Image")} value={image} placeholder={t("E01, FFS as tar/zip, raw/dd, AFF4, VMDK/VHD(X)/QCOW2, iTunes or adb backup, folder")} onChange={setImage} onBrowse={() => setPicker("image")} />
            )}
          </Step>
          <Step n={2} done={cloud ? envKey || savedKey || !!apiKey.trim() : !!model.trim()} title={t("Model")} meta={t("FLOW Process opens no network connection; FLOW Explore only connects to services you set up (agent search, AI services, online maps).")}>
            <div className="im-seg tl-seg" role="radiogroup" aria-label={t("Provider")}>
              {(
                [
                  ["anthropic", "Anthropic"],
                  ["openai", "OpenAI"],
                  ["local", t("Own server")]
                ] as const
              ).map(([id, label]) => (
                <button key={id} type="button" role="radio" aria-checked={provider === id} title={id === "local" ? t("Own server (OpenAI-compatible)") : undefined} className={provider === id ? "im-seg__btn im-seg__btn--on" : "im-seg__btn"} onClick={() => chooseProvider(id)}>
                  {label}
                </button>
              ))}
            </div>
            {provider === "local" ? (
              <label className="wb-field">
                <span className="wb-field__label">{t("Base URL")}</span>
                <input className="wb-input" value={baseUrl} placeholder={check?.env.localHost ?? LOCAL_URL} spellcheck={false} autoComplete="off" onInput={(e) => setBaseUrl(e.currentTarget.value)} />
              </label>
            ) : null}
            <div className="tl-pair">
              <label className="wb-field">
                <span className="wb-field__label">
                  {t("Model name")}
                  {cloud ? <span className="wb-field__opt">{t("optional")}</span> : null}
                </span>
                <input className="wb-input" value={model} placeholder={defaultModel ?? ""} spellcheck={false} autoComplete="off" onInput={(e) => setModel(e.currentTarget.value)} />
              </label>
              <label className="wb-field">
                <span className="wb-field__label">
                  {t("API key")}
                  {!cloud || envKey ? <span className="wb-field__opt">{t("optional")}</span> : null}
                </span>
                <input className="wb-input" type="password" name="flown6-model-key" value={apiKey} autoComplete="off" spellcheck={false} onInput={(e) => setApiKey(e.currentTarget.value)} />
                {savedKey && !apiKey.trim() ? <span className="wb-field__ok">{t("A saved key is in use.")}</span> : envKey && cloud ? <span className="wb-field__ok">{t("Key available from environment variable")}</span> : null}
              </label>
            </div>
            {keyStore ? (
              <div className="verify-actions">
                <label className="wb-field wb-analyse__check">
                  <input type="checkbox" checked={saveKey} onChange={(e) => setSaveKey(e.currentTarget.checked)} />
                  <span>{t("Save key on this computer")}</span>
                </label>
                {savedKey ? (
                  <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => void forgetKey()}>
                    {t("Forget key")}
                  </button>
                ) : null}
              </div>
            ) : null}
            <KeySaveNote store={check?.keyStore ?? "none"} platform={check?.platform ?? ""} saving={keyStore && (saveKey || savedKey)} />
            <Destination hosts={outside} />
            <div className="verify-actions">
              <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={!canTest} onClick={() => void testModel()}>
                {t("Test model")}
              </button>
              {testing ? (
                <span className="wb-analyse__testing" role="status">
                  <Spinner /> {t("Waiting for the model's answer …")}
                </span>
              ) : null}
            </div>
            {test?.ok && test.tools ? (
              <p className="tl-note tl-note--ok" role="status">
                <span>{t("The model answers ({ms} ms) and calls tools.", { ms: test.ms ?? 0 })}</span>
              </p>
            ) : test?.ok ? (
              <p className="tl-note tl-note--warn" role="status">
                <span>
                  <strong>{t("The model answers ({ms} ms) but did not call the test tool.", { ms: test.ms ?? 0 })}</strong>
                  <br />
                  {t("The agent works only with a model that supports tool calls.")}
                  {test.toolsError ? (
                    <>
                      <br />
                      <code>{test.toolsError}</code>
                    </>
                  ) : null}
                </span>
              </p>
            ) : test ? (
              <p className="wb-error" role="alert">
                <strong>{t("The model does not answer.")}</strong> {test.error ? ts(test.error) : null}
              </p>
            ) : null}
            {test?.ok && test.context != null ? (
              test.context < (test.contextMin ?? 0) ? (
                <p className="tl-note tl-note--warn" role="status">
                  <span>
                    <strong>{t("The model is loaded with a context window of only {n} tokens – too small for the search.", { n: test.context })}</strong>
                    <br />
                    {t("Load the model with a context length of at least {min} tokens in its server (32 000 or more is sensible), then test again.", { min: test.contextMin ?? 0 })}
                  </span>
                </p>
              ) : (
                <span className="reports-hint">{t("Context window of the model: {n} tokens.", { n: test.context })}</span>
              )
            ) : null}
          </Step>
          {caseMode ? null : (
            // Collapsed: the defaults next to the image are what is normally used.
            <details className="wb-more" open={foldersOpen} onToggle={(e) => setFoldersOpen((e.currentTarget as HTMLDetailsElement).open)}>
              <summary>
                {t("Ground Truth and working folder")}
                <span className="reports-hint">
                  {" · "}
                  {[truth.trim() || t("truth/ next to the image"), staging.trim() || t("staging/ next to the image")].join(" · ")}
                </span>
              </summary>
              <label className="wb-field">
                <span className="wb-field__label">{t("Ground Truth folder")}</span>
                <PathField label={t("Ground Truth folder")} value={truth} placeholder={t("truth/ next to the image")} onChange={setTruth} onBrowse={() => setPicker("truth")} />
              </label>
              <label className="wb-field">
                <span className="wb-field__label">{t("Working folder")}</span>
                <PathField label={t("Working folder")} value={staging} placeholder={t("staging/ next to the image")} onChange={setStaging} onBrowse={() => setPicker("staging")} />
                <span className="reports-hint">{t("The agent writes its draft of the description file and its log here. Nothing in it is published without your confirmation.")}</span>
              </label>
            </details>
          )}
          {err ? <p className="wb-error">{err}</p> : null}
        </fieldset>
        {shareOpen ? (
        <section ref={shareRef} className="reports-step wb-analyse__share" aria-labelledby="wb-share-title">
          <div className="reports-step__head">
            <h4 id="wb-share-title">{t("Share round")}</h4>
            <span className="reports-hint">{t("after the verification in the case")}</span>
          </div>
          <p className="reports-hint">{t("Share an analysis round from a case as a pull request on GitHub. You see everything before anything goes out; nothing is published until you type yes.")}</p>
          <div className="wb-field">
            <span className="wb-field__label">{t("Case")}</span>
            <PathField label={t("Case of the round")} value={shareFall} placeholder={fall || t("Case folder")} onChange={setShareFall} onBrowse={() => setPicker("shareCase")} />
          </div>
          <div className="tl-pair">
            <label className="wb-field">
              <span className="wb-field__label">{t("Round")}</span>
              <input className="wb-input" inputMode="numeric" value={shareRound} spellcheck={false} autoComplete="off" onInput={(e) => setShareRound(e.currentTarget.value)} />
            </label>
            <label className="wb-field wb-analyse__check">
              <input type="checkbox" checked={shareIssue} onChange={(e) => setShareIssue(e.currentTarget.checked)} />
              <span>{t("As draft (not verified on the device)")}</span>
            </label>
          </div>
          {shareErr ? <p className="wb-error">{shareErr}</p> : null}
          <div className="verify-actions">
            <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={!shareOk || busy} onClick={() => void share()}>
              {shareIssue ? t("Share as draft") : t("Share on GitHub")}
            </button>
            {!shareFall.trim() && fall.trim() ? (
              <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setShareFall(fall)}>
                {t("Use case from above")}
              </button>
            ) : null}
          </div>
        </section>
        ) : (
          <div className="verify-actions wb-analyse__share">
            <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setShareOpen(true)}>
              {t("Share round")} …
            </button>
          </div>
        )}
      </div>
      <footer className="reports-builder__footer">
        <Side title={sideTitle()}>
          <ol className="tl-flow">
            <li>
              <strong>{t("Search")}</strong>
              <span>{t("Data in the image that the catalog does not read yet")}</span>
            </li>
            <li>
              <strong>{t("Describe")}</strong>
              <span>{t("Description file in the working folder")}</span>
            </li>
            <li>
              <strong>{t("Review")}</strong>
              <span>{t("against the ground truth, if present")}</span>
            </li>
            <li>
              <strong>{t("Prepare pull request")}</strong>
              <span>{t("You see everything before anything leaves")}</span>
            </li>
          </ol>
          <p className="tl-note tl-note--warn">
            <span>
              <strong>{t("Nothing is published without explicit confirmation.")}</strong>
            </span>
          </p>
          <p className={outside.length ? "tl-note tl-note--warn" : "tl-note tl-note--ok"}>
            <span>{outside.length ? t("Leaves this computer: {host}", { host: outside.join(", ") }) : t("Stays on this computer")}</span>
          </p>
        </Side>
        <div className="reports-builder__summary" role="status">
          {unavailable ? (check ? t("Not available.") : t("Checking requirements …")) : missing ?? t("Ready: {image}", { image: caseMode ? fall.trim() : image.trim() })}
        </div>
        <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={unavailable || !!missing || busy} onClick={() => void start()}>
          {t("Start search")}
        </button>
      </footer>
      {picker ? (
        <FilePicker
          mode={picker === "image" ? "image" : picker === "case" ? "case" : picker === "shareCase" ? "fall" : "dir"}
          heading={picker === "truth" ? t("Choose Ground Truth folder") : picker === "staging" ? t("Choose working folder") : picker === "case" || picker === "shareCase" ? t("Choose case") : undefined}
          roots={st.roots}
          start={picker === "image" ? image : picker === "case" ? fall || st.defaultCaseDir : picker === "shareCase" ? shareFall || fall || st.defaultCaseDir : picker === "truth" ? truth || image : staging || image}
          onCancel={() => setPicker(null)}
          onPick={(p) => {
            const m = picker;
            setPicker(null);
            if (m === "image") setImage(p);
            else if (m === "case") setFall(p);
            else if (m === "shareCase") setShareFall(p);
            else if (m === "truth") setTruth(p);
            else setStaging(p);
          }}
        />
      ) : null}
    </>
  );
}

/** Current step from the `[n/7] Name` lines. */
function currentStep(events: AnalyseEvent[]): { n: number; total: number; name: string } | null {
  for (let i = events.length - 1; i >= 0; i--) {
    const e = events[i];
    if (e.t !== "say") continue;
    const m = STEP_RE.exec(stripAnsi(e.text).trim());
    if (m) return { n: Number(m[1]), total: Number(m[2]), name: m[3] };
  }
  return null;
}

function Stepper({ step, finished }: { step: { n: number; total: number; name: string } | null; finished: boolean }) {
  const n = step?.n ?? 0;
  return (
    <ol className="wb-stepper" aria-label={t("Steps")}>
      {STEP_NAMES.map((name, i) => {
        const k = i + 1;
        const state = k < n || (finished && k === n) ? "done" : k === n ? "active" : "todo";
        return (
          <li key={name} className={`wb-stepper__item wb-stepper__item--${state}`} aria-current={state === "active" ? "step" : undefined}>
            <span className="wb-stepper__dot">{state === "done" ? "✓" : k}</span>
            <span className="wb-stepper__name">{stepLabel(name)}</span>
          </li>
        );
      })}
    </ol>
  );
}

// `memo`: the session redraws on every status poll (700 ms); the history (up to 5000 lines)
// only when events are added.
const Conversation = memo(function Conversation({ events, hideLastAsk, active }: { events: AnalyseEvent[]; hideLastAsk: boolean; active: boolean }) {
  const ref = useRef<HTMLDivElement>(null);
  useLang(); // redraw on a language change despite `memo`
  useEffect(() => {
    const el = ref.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [events.length, active]);
  const lastAsk = hideLastAsk ? events.map((e) => e.t).lastIndexOf("ask") : -1;
  return (
    <div ref={ref} className="wb-convo" aria-live="polite">
      {events.length === 0 ? <p className="reports-hint">{t("The agent is starting …")}</p> : null}
      {events.map((e, i) => {
        if (i === lastAsk) return null;
        const text = stripAnsi(e.text);
        if (e.t === "answer")
          return (
            <div key={i} className="wb-convo__answer">
              {text.trim() ? text : <em>{t("(empty)")}</em>}
            </div>
          );
        if (e.t === "ask")
          return (
            <div key={i} className="wb-convo__ask">
              {text}
            </div>
          );
        const m = STEP_RE.exec(text.trim());
        if (m)
          return (
            <div key={i} className="wb-convo__step">
              {t("Step {n}/{total} · {name}", { n: m[1], total: m[2], name: stepLabel(m[3]) })}
            </div>
          );
        return (
          <div key={i} className="wb-convo__say">
            {text}
          </div>
        );
      })}
    </div>
  );
});

function AskBox({ prompt, choices, onSend }: { prompt: string; choices?: AnalyseState["askOptions"]; onSend: (text: string) => Promise<void> }) {
  const [value, setValue] = useState("");
  // Options to tick (e.g. the proposed packages): the answer is their numbers, or what is typed instead.
  const [picked, setPicked] = useState<number[]>([]);
  const options = choices?.options ?? [];
  const multi = !!choices?.multi;
  const toggle = (i: number) => {
    setValue("");
    setPicked((p) => (multi ? (p.includes(i) ? p.filter((x) => x !== i) : [...p, i].sort((a, b) => a - b)) : [i]));
  };
  const [sending, setSending] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const text = stripAnsi(prompt);
  const publish = text.includes("`yes`");
  const allowEmpty = /Enter\s*=\s*(don.t know|weiss nicht)/i.test(text);
  const canSend = !sending && (allowEmpty || value.trim() !== "" || picked.length > 0);
  useEffect(() => {
    setValue("");
    setPicked([]);
    if (!options.length) input.current?.focus();
  }, [prompt]);
  const send = async () => {
    if (!canSend) return;
    setSending(true);
    try {
      await onSend(publish ? value : value.trim() || picked.map((i) => i + 1).join(","));
      setValue("");
      setPicked([]);
    } catch {
      // Not sent (the caller shows the error): the answer stays in the field.
    } finally {
      setSending(false);
    }
  };
  return (
    <form
      className={publish ? "wb-ask wb-ask--publish" : "wb-ask"}
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
    >
      {publish ? (
        <div className="wb-ask__warn" role="alert">
          <strong>{t("These files will become public")}</strong>
          <span>{t("Typing yes publishes the description file and the files listed above as a pull request on GitHub. This cannot be undone. Any other input publishes nothing.")}</span>
        </div>
      ) : null}
      <label className="wb-ask__prompt" htmlFor="wb-ask-input">
        {text}
      </label>
      {options.length ? (
        <div className="wb-ask__options" role={multi ? "group" : "radiogroup"} aria-label={text}>
          {options.map((o, i) => (
            <label key={i} className={picked.includes(i) ? "wb-ask__option wb-ask__option--on" : "wb-ask__option"}>
              <input type={multi ? "checkbox" : "radio"} name="wb-ask-option" checked={picked.includes(i)} onChange={() => toggle(i)} />
              <span>
                <strong>{o.label}</strong>
                {o.detail ? <span>{o.detail}</span> : null}
              </span>
            </label>
          ))}
        </div>
      ) : null}
      <div className="wb-path">
        <input
          id="wb-ask-input"
          ref={input}
          className="wb-input"
          value={value}
          autoComplete="off"
          spellcheck={false}
          placeholder={publish ? t("type yes to publish") : options.length ? t("or type something else") : allowEmpty ? t("Answer (empty = don't know)") : t("Answer")}
          onInput={(e) => {
            setValue(e.currentTarget.value);
            if (e.currentTarget.value.trim()) setPicked([]);
          }}
        />
        <button type="submit" className={publish ? "ui-button ui-button--md wb-button-danger" : "ui-button ui-button--primary ui-button--md"} disabled={!canSend}>
          {t("Send")}
        </button>
      </div>
    </form>
  );
}

function Session({ id, kind, active, onNew, onOpenFall }: { id: number; kind: SessionKind; active: boolean; onNew: () => void; /** `false`: not opened (the caller has said why). */ onOpenFall?: (fall: string) => Promise<boolean> }) {
  const launcher = useLauncher();
  const [s, setS] = useState<AnalyseState | null>(null);
  const [events, setEvents] = useState<AnalyseEvent[]>([]);
  const [err, setErr] = useState<string | null>(null);

  // Status and new events every 700 ms until the session ends; not while the area is hidden.
  const paused = usePaused();
  useEffect(() => {
    let alive = true;
    let since = 0;
    let all: AnalyseEvent[] = [];
    void (async () => {
      while (alive) {
        if (paused()) {
          await new Promise((r) => setTimeout(r, 300));
          continue;
        }
        try {
          const r = await launcher.analyseState(id, since);
          if (!alive) return;
          since = r.next;
          if (r.events.length) {
            all = [...all, ...r.events].slice(-5000);
            setEvents(all);
          }
          setS(r);
          setErr(null);
          if (r.status !== "running" && r.status !== "asking") return;
        } catch (e) {
          if (!alive) return;
          // Session unknown (server restarted): back to setup.
          if (e instanceof LauncherError && e.status === 404) return onNew();
          setErr((e as Error).message);
        }
        await new Promise((r) => setTimeout(r, 700));
      }
    })();
    return () => {
      alive = false;
    };
  }, [id]);

  const live = !s || s.status === "running" || s.status === "asking";
  const step = currentStep(events);
  const asking = s?.status === "asking" && s.ask != null;
  // The level in force as the agent reports it: no hosts = loopback only.
  const outside = !!s?.net.hosts.length;
  const netLabel = s ? (outside ? t("Leaves this computer: {host}", { host: s.net.hosts.join(", ") }) : t("Stays on this computer")) : null;
  const r = s?.result;
  const sharing = kind === "share";
  const [opening, setOpening] = useState(false);
  const [opened, setOpened] = useState<string | null>(null);
  const openFall = async (fall: string) => {
    if (!onOpenFall) return;
    setOpening(true);
    setOpened(null);
    try {
      if (await onOpenFall(fall)) setOpened(t("FLOW Explore opens the case; the verification on the device starts there."));
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setOpening(false);
    }
  };
  const title = sharing
    ? !s || s.status === "running"
      ? t("Preparing the round for sharing …")
      : s.status === "asking"
        ? t("FLOW Identify is waiting for an answer")
        : s.status === "done"
          ? t("Sharing finished")
          : s.status === "cancelled"
            ? t("Sharing cancelled")
            : t("Sharing failed")
    : !s || s.status === "running"
      ? t("FLOW Identify is searching …")
      : s.status === "asking"
        ? t("FLOW Identify is waiting for an answer")
        : s.status === "done"
          ? t("Search complete")
          : s.status === "cancelled"
            ? t("Search cancelled")
            : t("Search failed");

  return (
    <>
      <div className="reports-builder__scroll">
        <header className="reports-builder__head wb-session__head">
          <div>
            <h3>{title}</h3>
            {sharing ? null : <p>{step ? t("Step {n}/{total} · {name}", { n: step.n, total: step.total, name: stepLabel(step.name) }) : t("Preparation")}</p>}
          </div>
          {netLabel ? (
            <span className={outside ? "wb-badge wb-badge--net wb-badge--out" : "wb-badge wb-badge--net"} title={s?.net.level}>
              {netLabel}
            </span>
          ) : null}
        </header>
        {sharing ? null : <Stepper step={step} finished={!live && s?.status === "done"} />}
        {live && !asking ? <div className="wb-progress" role="progressbar" aria-label={t("FLOW Identify is searching")} /> : null}
        <Conversation events={events} hideLastAsk={asking} active={active} />
        {asking && s?.ask != null ? (
          <AskBox
            prompt={s.ask}
            choices={s.askOptions}
            onSend={async (text) => {
              try {
                await launcher.analyseAnswer(id, text);
                setS({ ...s, status: "running", ask: null });
              } catch (e) {
                setErr((e as Error).message);
                // AskBox keeps what was typed only when the send fails.
                throw e;
              }
            }}
          />
        ) : null}
        {r && r.fall && r.status === "pending_verification" ? (
          <section className="reports-step wb-analyse__fall" aria-live="polite">
            <div className="reports-step__head">
              <h4>{t("Result")}</h4>
              <span className="wb-badge">{t("awaiting verification")}</span>
            </div>
            <p>
              <strong>{t("New descriptions in the case. Open the case – the verification on the device then starts automatically.")}</strong>
            </p>
            <dl className="wb-result">
              <dt>{t("Case")}</dt>
              <dd>
                <code className="wb-select">{r.fall}</code>
              </dd>
              {(r.rounds ?? []).map((x) => (
                <Fragment key={x.round}>
                  <dt>{t("Round {n}", { n: x.round })}</dt>
                  <dd>
                    {x.package} · {x.descriptions.map((d) => d.id).join(", ")}
                    {x.supplement ? ` · ${t("Supplement source {id}", { id: x.supplement })}` : ""}
                  </dd>
                </Fragment>
              ))}
            </dl>
            {onOpenFall ? (
              <div className="verify-actions">
                <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={opening} onClick={() => void openFall(r.fall!)}>
                  {t("Open case")}
                </button>
              </div>
            ) : (
              <p className="reports-hint">{t("Open the case in FLOW Explore (FLOW → Open case).")}</p>
            )}
            {opened ? <p role="status">{opened}</p> : null}
          </section>
        ) : r && r.fall && r.status === "failed" ? (
          <section className="reports-step">
            <div className="reports-step__head">
              <h4>{t("Result")}</h4>
              <span className="wb-badge">{t("failed")}</span>
            </div>
            <p>{t("No description passed the check; issue drafts are in the rounds in the case.")}</p>
            <dl className="wb-result">
              <dt>{t("Working folder")}</dt>
              <dd>
                <code className="wb-select">{r.staging}</code>
              </dd>
            </dl>
          </section>
        ) : r ? (
          <section className="reports-step">
            <div className="reports-step__head">
              <h4>{t("Result")}</h4>
              {sharing ? null : <span className={r.passed ? "wb-badge wb-badge--ok" : "wb-badge"}>{r.passed ? t("Ground Truth passed") : t("Ground Truth not passed")}</span>}
            </div>
            <dl className="wb-result">
              <dt>{t("Status")}</dt>
              <dd>{r.status}</dd>
              <dt>{t("Attempts")}</dt>
              <dd>{r.attempts}</dd>
              {r.url ? (
                <>
                  <dt>{t("PR/Issue")}</dt>
                  <dd>
                    <code className="wb-select">{r.url}</code>
                  </dd>
                </>
              ) : null}
              <dt>{t("Working folder")}</dt>
              <dd>
                <code className="wb-select">{r.staging}</code>
              </dd>
            </dl>
          </section>
        ) : null}
        {s?.error ? <p className="wb-error">{ts(s.error)}</p> : null}
        {err ? <p className="wb-error">{err}</p> : null}
      </div>
      <footer className="reports-builder__footer">
        <Side title={t("Job")} rows={netLabel ? [{ label: t("Network"), value: netLabel }] : []} />
        <div className="reports-builder__summary" role="status">
          {live ? (sharing ? t("Keep this window open.") : t("Keep this window open during the search.")) : null}
        </div>
        {live ? (
          <button type="button" className="ui-button ui-button--md wb-button-secondary" onClick={() => void launcher.analyseCancel(id).catch((e: Error) => setErr(e.message))}>
            {t("Cancel")}
          </button>
        ) : (
          <button type="button" className="ui-button ui-button--primary ui-button--md" onClick={onNew}>
            {sharing ? t("Back") : t("New search")}
          </button>
        )}
      </footer>
    </>
  );
}

/** FLOW Identify: setup or running session. */
export function AnalyseView({ st, active, presetImage, onOpenFall }: { st: LauncherStatus; active: boolean; presetImage?: string | null; /** `false`: not opened (the caller has said why). */ onOpenFall?: (fall: string) => Promise<boolean> }) {
  const launcher = useLauncher();
  const [check, setCheck] = useState<AnalyseCheck | null>(null);
  const [checkErr, setCheckErr] = useState<string | null>(null);
  // Prefill from the address (ADR 0060); a running session takes precedence.
  const [preset] = useState(readAnalysePreset);
  const [run, setRun] = useState<Running | null>(() => (preset ? null : stored(launcher.node)));
  useEffect(() => {
    if (preset) clearAnalysePreset();
  }, []);

  useEffect(() => {
    launcher
      .analyseCheck()
      .then(setCheck)
      .catch((e: Error) => setCheckErr(e.message));
  }, []);

  if (run != null)
    return (
      <Session
        key={`${run.kind}:${run.id}`}
        id={run.id}
        kind={run.kind}
        active={active}
        onOpenFall={onOpenFall}
        onNew={() => {
          store(launcher.node, null);
          setRun(null);
        }}
      />
    );
  return (
    <Setup
      presetImage={presetImage}
      preset={preset}
      st={st}
      check={check}
      checkErr={checkErr}
      onStarted={(r) => {
        store(launcher.node, r);
        setRun(r);
      }}
    />
  );
}
