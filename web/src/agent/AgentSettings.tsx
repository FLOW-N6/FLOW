// Setting up the agent search (ADR 0045, 0077): the same choice of models as in FLOW Identify –
// Anthropic, OpenAI or an own server (OpenAI-compatible, local or in the network). Shown in the
// view itself as long as no model is set up, and as a dialog from the settings menu.

import { useEffect, useState } from "react";
import { t } from "../i18n";
import { ts } from "../i18n/server";
import { Spinner } from "../components/Busy";
import { KeySaveNote } from "../components/KeySaveNote";
import { agentApi, openAgentSettings, setAgentConfig, useAgentConfig, useAgentSettingsOpen, type AgentConfig, type AgentProvider, type AgentTest } from "./api";

const LOCAL_URL = "http://localhost:11434/v1";
const CLOUD_HOST = { anthropic: "api.anthropic.com", openai: "api.openai.com" } as const;
const PRESETS: Array<{ label: string; url: string }> = [
  { label: "Ollama", url: LOCAL_URL },
  { label: "LM Studio", url: "http://localhost:1234/v1" }
];

function hostOf(url: string): string | null {
  try {
    return new URL(url).host.toLowerCase();
  } catch {
    return null;
  }
}

/** Where the address lies, as the server sees it (flown6-net `Endpoint::is_local`): this computer, the local network, or elsewhere. */
function placeOf(host: string): "here" | "network" | "cloud" {
  const h = host.replace(/:\d+$/, "").replace(/^\[|\]$/g, "");
  if (h === "localhost" || h === "::1" || /^127(\.\d{1,3}){3}$/.test(h)) return "here";
  if (h.endsWith(".localhost") || h.endsWith(".local") || /^10\./.test(h) || /^192\.168\./.test(h) || /^172\.(1[6-9]|2\d|3[01])\./.test(h) || /^169\.254\./.test(h) || /^f[cd]/i.test(h) || /^fe[89ab]/i.test(h)) return "network";
  return "cloud";
}

/** The form. `onDone` after a successful save, `onClose` for the dialog. */
export function AgentSetup({ config, onDone, onClose }: { config: AgentConfig; onDone?: () => void; onClose?: () => void }) {
  const [provider, setProvider] = useState<AgentProvider>(config.provider || "anthropic");
  const [baseUrl, setBaseUrl] = useState(config.baseUrl);
  const [model, setModel] = useState(config.models[config.provider || "anthropic"] ?? "");
  const [apiKey, setApiKey] = useState("");
  const [saveKey, setSaveKey] = useState(!!config.savedKeys[config.provider || "anthropic"]);
  const [maxSteps, setMaxSteps] = useState(config.maxSteps);
  const [models, setModels] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState(false);
  const [test, setTest] = useState<AgentTest | null>(null);
  const [error, setError] = useState<string | null>(null);

  const cloud = provider !== "local";
  const url = baseUrl.trim() || LOCAL_URL;
  const host = cloud ? CLOUD_HOST[provider] : baseUrl.trim() ? hostOf(baseUrl.trim()) : config.env.localHost || hostOf(LOCAL_URL);
  const place = host ? placeOf(host) : null;
  const envKey = !!config.env[provider];
  // A saved key of the own server belongs to its address (model_access.rs never sends it elsewhere).
  const savedKey = !!config.savedKeys[provider] && (cloud || url === config.keyUrls.local);
  // Typed earlier in this run and still in the server's memory.
  const sessionKey = config.configured && config.provider === provider && config.keySource === "session" && (cloud || baseUrl.trim() === config.baseUrl);
  const haveKey = !!apiKey.trim() || savedKey || sessionKey || envKey;
  const defaultModel = cloud ? config.defaults[provider] : undefined;
  const canStore = config.keyStore !== "none" && config.persistent;
  const form = () => ({ provider, baseUrl: cloud ? undefined : baseUrl.trim(), model: model.trim(), apiKey: apiKey.trim() || undefined });

  const chooseProvider = (p: AgentProvider) => {
    setProvider(p);
    setApiKey("");
    setModel(config.models[p] ?? "");
    setSaveKey(!!config.savedKeys[p]);
    setModels([]);
  };

  // A test result belongs to the values it was made with.
  useEffect(() => setTest(null), [provider, model, baseUrl, apiKey]);

  const canTest = !busy && !testing && (cloud ? haveKey : !!host);
  const testModel = async () => {
    setTesting(true);
    setTest(null);
    setError(null);
    try {
      const r = await agentApi.test(form());
      setTest(r);
      if (r.models?.length) {
        setModels(r.models);
        if (!cloud && !model.trim() && r.models.length === 1) setModel(r.models[0]!);
      }
    } catch (e) {
      setTest({ ok: false, error: (e as Error).message });
    } finally {
      setTesting(false);
    }
  };

  const blocked = !config.persistent
    ? t("No configuration folder: settings cannot be saved.")
    : cloud && !haveKey
      ? t("An API key is required for this provider.")
      : !cloud && !model.trim()
        ? t("Enter the name of the model on your server.")
        : null;

  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      const c = await agentApi.saveConfig({ ...form(), saveKey: canStore && saveKey, maxSteps });
      setAgentConfig(c);
      setApiKey("");
      onDone?.();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const act = async (f: () => Promise<AgentConfig>) => {
    setBusy(true);
    setError(null);
    try {
      setAgentConfig(await f());
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="agent-setup">
      <div className="im-seg agent-setup__seg" role="radiogroup" aria-label={t("Provider")}>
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
      <div className="agent-settings__grid">
        {provider === "local" ? (
          <>
            <label htmlFor="agent-base">{t("Base URL")}</label>
            <div className="agent-settings__row">
              <input id="agent-base" className="wb-input" type="url" placeholder={config.env.localHost ?? LOCAL_URL} value={baseUrl} onInput={(e) => setBaseUrl(e.currentTarget.value)} spellcheck={false} autoComplete="off" />
              <select
                className="wb-input wb-input--select agent-setup__preset"
                aria-label={t("Preset")}
                value=""
                onChange={(e) => {
                  if (e.currentTarget.value) setBaseUrl(e.currentTarget.value);
                }}
              >
                <option value="">{t("Preset …")}</option>
                {PRESETS.map((p) => (
                  <option key={p.url} value={p.url}>
                    {p.label}
                  </option>
                ))}
              </select>
            </div>
          </>
        ) : null}
        <label htmlFor="agent-model">
          {t("Model name")}
          {cloud ? <span className="wb-field__opt">{t("optional")}</span> : null}
        </label>
        <div className="agent-settings__row">
          <input id="agent-model" className="wb-input" list="agent-models" placeholder={defaultModel ?? ""} value={model} onInput={(e) => setModel(e.currentTarget.value)} spellcheck={false} autoComplete="off" />
          <datalist id="agent-models">
            {models.map((m) => (
              <option key={m} value={m} />
            ))}
          </datalist>
        </div>
        <label htmlFor="agent-key">
          {t("API key")}
          {!cloud || envKey ? <span className="wb-field__opt">{t("optional")}</span> : null}
        </label>
        <div className="agent-settings__row">
          <input id="agent-key" className="wb-input" type="password" name="flown6-model-key" autoComplete="off" spellcheck={false} value={apiKey} onInput={(e) => setApiKey(e.currentTarget.value)} />
        </div>
        {!apiKey.trim() && (savedKey || sessionKey || (envKey && cloud)) ? (
          <>
            <span />
            <span className="wb-field__ok">{savedKey ? t("A saved key is in use.") : sessionKey ? t("The key typed in this session is in use.") : t("Key available from environment variable")}</span>
          </>
        ) : null}
        {canStore ? (
          <>
            <span />
            <div className="agent-settings__row">
              <label className="agent-setup__check">
                <input type="checkbox" checked={saveKey} onChange={(e) => setSaveKey(e.currentTarget.checked)} />
                <span>{t("Save key on this computer")}</span>
              </label>
              {savedKey ? (
                <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={busy} onClick={() => void act(() => agentApi.forgetKey(provider)).then(() => setSaveKey(false))}>
                  {t("Forget key")}
                </button>
              ) : null}
            </div>
          </>
        ) : null}
      </div>
      <KeySaveNote store={canStore ? config.keyStore : "none"} platform={config.platform} saving={saveKey || savedKey} />
      {place === "here" ? (
        <p className="tl-note tl-note--ok" role="status">
          <span>
            <strong>{t("Stays on this computer")}</strong>
            <br />
            {t("The model runs on this computer; nothing is sent elsewhere.")}
          </span>
        </p>
      ) : place ? (
        <p className="tl-note tl-note--warn" role="status">
          <span>
            <strong>{t("Leaves this computer: {host}", { host: host ?? "" })}</strong>
            <br />
            {place === "network" ? t("Local: case data stays on this computer or in the local network.") : t("Cloud: case data goes to a third-party service. Explicit approval is required per case.")}
          </span>
        </p>
      ) : null}
      <div className="agent-settings__row">
        <button type="button" className="ui-button ui-button--tonal ui-button--md" disabled={!canTest} onClick={() => void testModel()}>
          {t("Test model")}
        </button>
        {testing ? (
          <span className="agent-setup__testing" role="status">
            <Spinner /> {t("Waiting for the model's answer …")}
          </span>
        ) : null}
      </div>
      {test?.ok && test.ms == null ? (
        <p className="tl-note tl-note--ok" role="status">
          <span>{test.models?.length ? t("Connected · {n} models", { n: test.models.length }) : t("Connected · no models reported")}</span>
        </p>
      ) : test?.ok && test.tools ? (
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
                <code>{ts(test.toolsError)}</code>
              </>
            ) : null}
          </span>
        </p>
      ) : test ? (
        <p className="agent-settings__msg agent-settings__msg--error" role="alert">
          <strong>{t("The model does not answer.")}</strong> {test.error ? ts(test.error) : null}
        </p>
      ) : null}
      <div className="agent-settings__grid">
        <label htmlFor="agent-steps">{t("Max. steps")}</label>
        <div className="agent-settings__row">
          <input id="agent-steps" className="wb-input agent-setup__steps" type="number" min={1} max={50} value={maxSteps} onInput={(e) => setMaxSteps(Math.max(1, Math.min(50, Number(e.currentTarget.value) || 12)))} />
          <span className="agent-settings__note">{t("tool rounds per question")}</span>
        </div>
      </div>
      {config.consent ? (
        <p className="agent-settings__note">
          {t("Approved for this case: {host} (by {author})", { host: config.consent.host, author: config.consent.author })}{" "}
          <button type="button" className="list-match__link" onClick={() => void act(() => agentApi.consent(false))}>
            {t("Revoke approval")}
          </button>
        </p>
      ) : null}
      <p className="agent-settings__note">{t("Provider and model are stored in the configuration folder (agent.json), saved keys are shared with FLOW Identify. Conversations are kept in the case sidecar.")}</p>
      {error || blocked ? (
        <p className={error ? "agent-settings__msg agent-settings__msg--error" : "agent-settings__note"} role={error ? "alert" : "status"}>
          {error ?? blocked}
        </p>
      ) : null}
      <div className="agent-settings__actions">
        {config.configured ? (
          <button type="button" className="ui-button ui-button--ghost ui-button--md agent-setup__reset" disabled={busy} title={t("Afterwards no connection to a model is opened until one is set up again. Saved keys stay.")} onClick={() => void act(() => agentApi.reset())}>
            {t("Remove setup")}
          </button>
        ) : null}
        {onClose ? (
          <button type="button" className="ui-button ui-button--ghost ui-button--md" onClick={onClose}>
            {t("Close")}
          </button>
        ) : null}
        <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy || !!blocked} onClick={() => void save()}>
          {t("Save")}
        </button>
      </div>
    </div>
  );
}

const intro = () => t("A language model searches the case with tools and answers with evidence. Excerpts of the case data are sent to the model for this. The agent does not write anything into the case.");

/** First opening of the agent search: the form in place of the conversation. */
export function AgentSetupPage({ config, needsKey }: { config: AgentConfig; needsKey?: boolean }) {
  return (
    <div className="agent-setup-page">
      <div className="agent-setup-page__card">
        <h3>{t("Set up agent search")}</h3>
        <p className="agent-settings__intro">{intro()}</p>
        <p className="agent-settings__intro">{needsKey ? t("No API key is available for the chosen provider in this session. Enter it again or choose another model.") : t("Choose the language model once. Until then FLOW Explore opens no connection.")}</p>
        <AgentSetup config={config} />
      </div>
    </div>
  );
}

export function AgentSettingsDialog() {
  const open = useAgentSettingsOpen();
  const config = useAgentConfig();

  useEffect(() => {
    if (!open) return;
    const k = (e: KeyboardEvent) => e.key === "Escape" && openAgentSettings(false);
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, [open]);

  if (!open || !config) return null;

  return (
    <div className="wb-shortcuts-backdrop" onMouseDown={(e) => e.target === e.currentTarget && openAgentSettings(false)}>
      <div className="wb-shortcuts agent-settings" role="dialog" aria-label={t("Agent search")}>
        <h3>{t("Agent search")}</h3>
        <p className="agent-settings__intro">{intro()}</p>
        <AgentSetup config={config} onDone={() => openAgentSettings(false)} onClose={() => openAgentSettings(false)} />
      </div>
    </div>
  );
}
