// FLOW › Settings › AI services (ADR 0071): transcription of voice messages and translation of
// texts. Off by default; when switched on, each task chooses where it runs: an existing service
// (LAN or cloud), a FLOW machine with the role "AI" in network mode, or this computer with
// downloaded models. This computer can offer its models to other machines.

import { Busy } from "../components/Busy";
import { useEffect, useRef, useState } from "react";
import { formatBytes } from "../format";
import { getLang, t, useLang } from "../i18n";
import { aiApi, languageName, type AiConfig, type CatalogModel, type DownloadState, type Provider, type SettingsChange } from "./api";
import { KeySaveNote } from "../components/KeySaveNote";
import { useDialog } from "../launcher/useDialog";

const TRANSCRIBE_PRESETS: Array<{ label: string; url: string }> = [
  { label: "Speaches / faster-whisper-server", url: "http://localhost:8000/v1" },
  { label: "LocalAI", url: "http://localhost:8080/v1" },
  { label: "whisper.cpp server", url: "http://localhost:8080/v1" },
  { label: "OpenAI", url: "https://api.openai.com/v1" }
];

const TRANSLATE_PRESETS: Array<{ label: string; url: string; api: "libretranslate" | "openai-chat" }> = [
  { label: "LibreTranslate", url: "http://localhost:5000", api: "libretranslate" },
  { label: "LM Studio", url: "http://localhost:1234/v1", api: "openai-chat" },
  { label: "Ollama", url: "http://localhost:11434/v1", api: "openai-chat" },
  { label: "OpenAI", url: "https://api.openai.com/v1", api: "openai-chat" }
];

/** Target languages offered first; any ISO 639-1 code can be typed. */
const TARGETS = ["de", "en", "fr", "it", "es", "pt", "nl", "pl", "ru", "uk", "tr", "ar", "fa", "zh", "ja"];

function isLocalUrl(u: string): boolean | null {
  try {
    const h = new URL(u).hostname.replace(/^\[|\]$/g, "");
    return h === "localhost" || h.endsWith(".localhost") || h.endsWith(".local") || h === "::1" || /^127\./.test(h) || /^10\./.test(h) || /^192\.168\./.test(h) || /^172\.(1[6-9]|2\d|3[01])\./.test(h) || /^169\.254\./.test(h) || /^f[cd]/i.test(h) || /^fe[89ab]/i.test(h);
  } catch {
    return null;
  }
}

type Draft = {
  enabled: boolean;
  afterProcessing: boolean;
  device: AiConfig["settings"]["device"];
  modelsDir: string;
  modelSource: string;
  serve: { enabled: boolean; parallel: number };
  em: { on: boolean; baseUrl: string; model: string; key: string; dimensions: number; images: boolean; afterProcessing: boolean };
  tr: { provider: Provider; baseUrl: string; model: string; key: string; node: string; localModel: string; language: string; scope: "voice" | "all"; maxMinutes: number };
  tl: { provider: Provider; api: "libretranslate" | "openai-chat"; baseUrl: string; model: string; key: string; node: string; localModel: string; target: string; messages: boolean; transcripts: boolean; minChars: number };
};

/** Translation target proposed at the first setup: the UI language as ISO 639-1 code
 *  ("zh-Hans" → "zh"), English when it has none. */
export function firstSetupTarget(ui: string): string {
  const code = ui.split("-")[0].toLowerCase();
  return /^[a-z]{2}$/.test(code) ? code : "en";
}

function draftOf(c: AiConfig, ui: string): Draft {
  const s = c.settings;
  return {
    enabled: s.enabled,
    afterProcessing: s.afterProcessing,
    device: s.device,
    modelsDir: s.modelsDir,
    modelSource: s.modelSource,
    serve: { ...s.serve },
    em: { on: s.embeddings.provider === "endpoint", baseUrl: s.embeddings.endpoint.baseUrl, model: s.embeddings.endpoint.model, key: "", dimensions: s.embeddings.dimensions, images: s.embeddings.images, afterProcessing: s.embeddings.afterProcessing },
    tr: { provider: s.transcription.provider, baseUrl: s.transcription.endpoint.baseUrl, model: s.transcription.endpoint.model, key: "", node: s.transcription.node, localModel: s.transcription.localModel, language: s.transcription.language, scope: s.transcription.scope, maxMinutes: s.transcription.maxMinutes },
    tl: { provider: s.translation.provider, api: s.translation.api, baseUrl: s.translation.endpoint.baseUrl, model: s.translation.endpoint.model, key: "", node: s.translation.node, localModel: s.translation.localModel, target: c.firstSetup ? firstSetupTarget(ui) : s.translation.target, messages: s.translation.messages, transcripts: s.translation.transcripts, minChars: s.translation.minChars }
  };
}

function changeOf(d: Draft): SettingsChange {
  return {
    enabled: d.enabled,
    afterProcessing: d.afterProcessing,
    device: d.device,
    modelsDir: d.modelsDir.trim(),
    modelSource: d.modelSource.trim(),
    serve: d.serve,
    embeddings: {
      provider: d.em.on ? "endpoint" : "off",
      endpoint: { baseUrl: d.em.baseUrl.trim(), model: d.em.model.trim(), ...(d.em.key ? { apiKey: d.em.key } : {}) },
      dimensions: d.em.dimensions,
      images: d.em.images,
      afterProcessing: d.em.afterProcessing
    },
    transcription: {
      provider: d.tr.provider,
      endpoint: { baseUrl: d.tr.baseUrl.trim(), model: d.tr.model.trim(), ...(d.tr.key ? { apiKey: d.tr.key } : {}) },
      node: d.tr.node,
      localModel: d.tr.localModel,
      language: d.tr.language.trim().toLowerCase(),
      scope: d.tr.scope,
      maxMinutes: d.tr.maxMinutes
    },
    translation: {
      provider: d.tl.provider,
      api: d.tl.api,
      endpoint: { baseUrl: d.tl.baseUrl.trim(), model: d.tl.model.trim(), ...(d.tl.key ? { apiKey: d.tl.key } : {}) },
      node: d.tl.node,
      localModel: d.tl.localModel,
      target: d.tl.target.trim().toLowerCase(),
      messages: d.tl.messages,
      transcripts: d.tl.transcripts,
      minChars: d.tl.minChars
    }
  };
}

function ProviderChoice({ value, onChange, name, nodes, local }: { value: Provider; onChange: (p: Provider) => void; name: string; nodes: number; local: boolean }) {
  const opts: Array<{ v: Provider; label: string; hint: string; disabled?: boolean }> = [
    { v: "off", label: t("Off"), hint: "" },
    { v: "endpoint", label: t("Connect an existing service"), hint: t("A server in the local network or a cloud service, via its address.") },
    { v: "node", label: t("AI machine in the FLOW network"), hint: nodes ? t("A paired computer with the role “AI services”, e.g. the one with a graphics card.") : t("No paired computer with the role “AI services” yet (Network mode …)."), disabled: nodes === 0 && value !== "node" },
    { v: "local", label: t("Install on this computer"), hint: local ? t("Models are downloaded once and run here; nothing leaves this computer.") : t("This build has no local engine."), disabled: !local && value !== "local" }
  ];
  return (
    <div className="ai-providers" role="radiogroup">
      {opts.map((o) => (
        <label key={o.v} className={`ai-provider${value === o.v ? " ai-provider--on" : ""}`} title={o.hint || undefined}>
          <input type="radio" name={name} checked={value === o.v} disabled={o.disabled} onChange={() => onChange(o.v)} />
          <span>
            <strong>{o.label}</strong>
            {o.hint && value === o.v ? <span className="reports-hint">{o.hint}</span> : null}
          </span>
        </label>
      ))}
    </div>
  );
}

function ModelRow({ m, dl, active, busy, onAction }: { m: CatalogModel; dl: DownloadState | undefined; active: boolean; busy: boolean; onAction: (a: "download" | "cancel" | "delete" | "use" | "export") => void }) {
  const running = dl?.status === "running";
  const pct = running && dl.total ? Math.round((dl.done / dl.total) * 100) : null;
  return (
    <tr>
      <td>
        <strong>{m.title}</strong>
        {active ? <span className="wb-badge ai-badge">{t("in use")}</span> : null}
        {m.imported ? <span className="wb-badge">{t("imported")}</span> : null}
        {m.note ? <div className="reports-hint">{m.note}</div> : null}
        {m.modelSha256 ? (
          <div className="reports-hint" title={t("SHA-256 over all files of the model; recorded with every result")}>
            <code>{m.modelSha256.slice(0, 16)}…</code>
          </div>
        ) : null}
      </td>
      <td>{m.task === "transcribe" ? t("Transcription") : t("Translation")}</td>
      <td className="ai-nowrap">{m.sizeMb ? formatBytes(m.sizeMb * 1024 * 1024) : ""}</td>
      <td>{m.license}</td>
      <td>
        <div className="ai-model-actions">
          {running ? (
            <>
              <span className="reports-hint">
                {pct === null ? t("Starting …") : t("{pct} % of {size}", { pct, size: formatBytes(dl.total) })}
              </span>
              <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => onAction("cancel")}>
                {t("Cancel")}
              </button>
            </>
          ) : m.installed ? (
            <>
              {!active ? (
                <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={busy} onClick={() => onAction("use")}>
                  {t("Use")}
                </button>
              ) : null}
              <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={busy} title={t("Write the model as a package for computers without internet")} onClick={() => onAction("export")}>
                {t("Export …")}
              </button>
              <button type="button" className="ui-button ui-button--ghost ui-button--sm" disabled={busy} onClick={() => onAction("delete")}>
                {t("Delete")}
              </button>
            </>
          ) : (
            <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={busy} title={m.partialBytes ? t("Continues the interrupted download") : undefined} onClick={() => onAction("download")}>
              {m.partialBytes ? t("Resume download") : t("Download")}
            </button>
          )}
          {dl?.status === "failed" ? <div className="net-err">{dl.error}</div> : null}
    </div>
      </td>
    </tr>
  );
}

export function AiSettingsDialog({ onClose }: { onClose: () => void }) {
  const lang = useLang();
  const [cfg, setCfg] = useState<AiConfig | null>(null);
  const [d, setD] = useState<Draft | null>(null);
  const [models, setModels] = useState<CatalogModel[]>([]);
  const [downloads, setDownloads] = useState<Record<string, DownloadState>>({});
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [importPath, setImportPath] = useState("");
  const [exportFor, setExportFor] = useState<string | null>(null);
  const [exportPath, setExportPath] = useState("");
  const ref = useRef<HTMLDivElement>(null);

  const loadModels = () =>
    aiApi
      .models()
      .then((r) => {
        setModels(r.models);
        setDownloads(r.downloads);
      })
      .catch(() => undefined);

  useEffect(() => {
    aiApi
      .config()
      .then((c) => {
        setCfg(c);
        setD(draftOf(c, getLang()));
      })
      .catch((e: Error) => setMsg({ ok: false, text: e.message }));
    void loadModels();
  }, []);

  // Progress of running downloads.
  const running = Object.values(downloads).some((x) => x.status === "running");
  useEffect(() => {
    if (!running) return;
    const timer = window.setInterval(() => void loadModels(), 1000);
    return () => window.clearInterval(timer);
  }, [running]);

  // Escape (only when this dialog is in front) and focus like every dialog.
  useDialog(ref, onClose);

  const act = async <T,>(f: () => Promise<T>, ok?: string): Promise<T | null> => {
    setBusy(true);
    setMsg(null);
    try {
      const r = await f();
      if (ok) setMsg({ ok: true, text: ok });
      return r;
    } catch (e) {
      setMsg({ ok: false, text: (e as Error).message });
      return null;
    } finally {
      setBusy(false);
    }
  };

  const save = async (draft = d) => {
    if (!draft) return null;
    const c = await act(() => aiApi.save(changeOf(draft)));
    if (c) {
      setCfg(c);
      setD(draftOf(c, getLang()));
    }
    return c;
  };

  const test = async (task: "transcription" | "translation") => {
    if (!(await save())) return;
    const r = await act(() => aiApi.test(task));
    if (r) {
      setMsg({
        ok: true,
        text:
          r.loadedMs !== undefined
            ? t("Model loaded in {s} s", { s: (r.loadedMs / 1000).toFixed(1) })
            : r.models?.length
              ? t("Connected · {n} models", { n: r.models.length })
              : t("Connected · no models reported")
      });
    }
  };

  const modelAction = async (m: CatalogModel, a: "download" | "cancel" | "delete" | "use" | "export") => {
    if (!d) return;
    if (a === "download") await act(() => aiApi.download(m.id));
    else if (a === "cancel") await act(() => aiApi.cancel(m.id));
    else if (a === "delete") {
      if (!window.confirm(t("Delete the model “{name}”? It can be downloaded again.", { name: m.title }))) return;
      await act(() => aiApi.remove(m.id));
    } else if (a === "export") {
      setExportFor(m.id);
      return;
    } else if (a === "use") {
      const next = m.task === "transcribe" ? { ...d, tr: { ...d.tr, localModel: m.id } } : { ...d, tl: { ...d.tl, localModel: m.id } };
      setD(next);
      await save(next);
    }
    await loadModels();
  };

  const nodes = cfg?.nodes ?? [];
  const local = !!cfg?.capabilities.local;
  const consentMissing = cfg?.missingConsent ?? [];

  const body = !cfg || !d ? (
    msg ? <p className="wb-error">{msg.text}</p> : <Busy variant="block" />
  ) : (
    <>
      <label className="net-switch">
        <input type="checkbox" checked={d.enabled} disabled={busy} onChange={(e) => setD({ ...d, enabled: (e.target as HTMLInputElement).checked })} />
        <span>
          <strong>{t("Turn on AI services")}</strong>
          <span className="reports-hint">{t("Transcribe voice messages and recordings, translate chat texts and transcripts. Results are enriched values: they are marked as such, stored in the case sidecar with model and service, and never change the case file.")}</span>
        </span>
      </label>

      {d.enabled ? (
        <>
          <section className="net-section">
            <h4>{t("Transcription")}</h4>
            <ProviderChoice name="ai-tr" value={d.tr.provider} nodes={nodes.length} local={local} onChange={(p) => setD({ ...d, tr: { ...d.tr, provider: p } })} />
            {d.tr.provider === "endpoint" ? (
              <div className="agent-settings__grid">
                <label htmlFor="ai-tr-url">{t("Address")}</label>
                <div className="agent-settings__row">
                  <input id="ai-tr-url" type="url" placeholder="http://gpu-pc:8000/v1" value={d.tr.baseUrl} spellcheck={false} onInput={(e) => setD({ ...d, tr: { ...d.tr, baseUrl: (e.target as HTMLInputElement).value } })} />
                  <select aria-label={t("Preset")} value="" onChange={(e) => {
                    const v = (e.target as HTMLSelectElement).value;
                    if (v) setD({ ...d, tr: { ...d.tr, baseUrl: v } });
                  }}>
                    <option value="">{t("Preset …")}</option>
                    {TRANSCRIBE_PRESETS.map((p) => (
                      <option key={p.label} value={p.url}>
                        {p.label}
                      </option>
                    ))}
                  </select>
                </div>
                <span />
                <span className={isLocalUrl(d.tr.baseUrl) === false ? "agent-settings__note agent-settings__note--cloud" : "agent-settings__note"}>
                  {isLocalUrl(d.tr.baseUrl) === null ? t("OpenAI-compatible interface: POST …/audio/transcriptions") : isLocalUrl(d.tr.baseUrl) ? t("Local: case data stays on this computer or in the local network.") : t("Cloud: voice messages are sent to a third-party service. This needs your explicit approval below.")}
                </span>
                <label htmlFor="ai-tr-model">{t("Model")}</label>
                <input id="ai-tr-model" placeholder="whisper-1 · Systran/faster-whisper-large-v3" value={d.tr.model} spellcheck={false} onInput={(e) => setD({ ...d, tr: { ...d.tr, model: (e.target as HTMLInputElement).value } })} />
                <label htmlFor="ai-tr-key">{t("API key")}</label>
                <input id="ai-tr-key" type="password" autoComplete="off" placeholder={cfg.settings.transcription.endpoint.keySet ? t("saved – leave empty to keep it") : t("optional (local models do not need one)")} value={d.tr.key} onInput={(e) => setD({ ...d, tr: { ...d.tr, key: (e.target as HTMLInputElement).value } })} />
                <span />
                <KeySaveNote store={cfg.keyStore} platform={cfg.platform} saving={!!d.tr.key || !!cfg.settings.transcription.endpoint.keySet} unattended />
              </div>
            ) : null}
            {d.tr.provider === "node" ? (
              <div className="agent-settings__grid">
                <label htmlFor="ai-tr-node">{t("Computer")}</label>
                <select id="ai-tr-node" value={d.tr.node} onChange={(e) => setD({ ...d, tr: { ...d.tr, node: (e.target as HTMLSelectElement).value } })}>
                  <option value="">{t("Choose …")}</option>
                  {nodes.map((n) => (
                    <option key={n.id} value={n.id}>
                      {n.name} ({n.addr})
                    </option>
                  ))}
                </select>
              </div>
            ) : null}
            {d.tr.provider === "local" ? (
              <p className="reports-hint">
                {t("Model: {name}", { name: models.find((m) => m.id === d.tr.localModel)?.title ?? d.tr.localModel })}
                {models.find((m) => m.id === d.tr.localModel)?.installed ? "" : ` · ${t("not installed yet – download it below")}`}
              </p>
            ) : null}
            {d.tr.provider !== "off" ? (
              <div className="agent-settings__grid">
                <label htmlFor="ai-tr-scope">{t("Recordings")}</label>
                <select id="ai-tr-scope" value={d.tr.scope} onChange={(e) => setD({ ...d, tr: { ...d.tr, scope: (e.target as HTMLSelectElement).value as "voice" | "all" } })}>
                  <option value="voice">{t("Voice messages and recordings (no music, ringtones, system sounds)")}</option>
                  <option value="all">{t("All audio files")}</option>
                </select>
                <label htmlFor="ai-tr-lang">{t("Spoken language")}</label>
                <div className="agent-settings__row">
                  <input id="ai-tr-lang" className="ai-short" placeholder="auto" value={d.tr.language} maxLength={3} onInput={(e) => setD({ ...d, tr: { ...d.tr, language: (e.target as HTMLInputElement).value } })} />
                  <span className="agent-settings__note">{t("empty = detect per recording (recommended); a code like “de” only if every recording is in that language")}</span>
                </div>
                <label htmlFor="ai-tr-max">{t("Longest recording")}</label>
                <div className="agent-settings__row">
                  <input id="ai-tr-max" type="number" min={1} max={600} className="ai-short" value={d.tr.maxMinutes} onInput={(e) => setD({ ...d, tr: { ...d.tr, maxMinutes: Math.max(1, Math.min(600, Number((e.target as HTMLInputElement).value) || 30)) } })} />
                  <span className="agent-settings__note">{t("minutes")}</span>
                </div>
                <span />
                <div className="agent-settings__row">
                  <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={busy} onClick={() => void test("transcription")}>
                    {d.tr.provider === "local" ? t("Load model") : t("Test connection")}
                  </button>
                </div>
              </div>
            ) : null}
          </section>

          <section className="net-section">
            <h4>{t("Translation")}</h4>
            <ProviderChoice name="ai-tl" value={d.tl.provider} nodes={nodes.length} local={local} onChange={(p) => setD({ ...d, tl: { ...d.tl, provider: p } })} />
            {d.tl.provider === "endpoint" ? (
              <div className="agent-settings__grid">
                <label htmlFor="ai-tl-api">{t("Interface")}</label>
                <select id="ai-tl-api" value={d.tl.api} onChange={(e) => setD({ ...d, tl: { ...d.tl, api: (e.target as HTMLSelectElement).value as Draft["tl"]["api"] } })}>
                  <option value="libretranslate">{t("LibreTranslate-compatible (POST /translate)")}</option>
                  <option value="openai-chat">{t("Language model, OpenAI-compatible (LM Studio, Ollama, vLLM, cloud)")}</option>
                </select>
                <label htmlFor="ai-tl-url">{t("Address")}</label>
                <div className="agent-settings__row">
                  <input id="ai-tl-url" type="url" placeholder={d.tl.api === "libretranslate" ? "http://localhost:5000" : "http://localhost:1234/v1"} value={d.tl.baseUrl} spellcheck={false} onInput={(e) => setD({ ...d, tl: { ...d.tl, baseUrl: (e.target as HTMLInputElement).value } })} />
                  <select aria-label={t("Preset")} value="" onChange={(e) => {
                    const p = TRANSLATE_PRESETS.find((x) => x.label === (e.target as HTMLSelectElement).value);
                    if (p) setD({ ...d, tl: { ...d.tl, baseUrl: p.url, api: p.api } });
                  }}>
                    <option value="">{t("Preset …")}</option>
                    {TRANSLATE_PRESETS.map((p) => (
                      <option key={p.label} value={p.label}>
                        {p.label}
                      </option>
                    ))}
                  </select>
                </div>
                <span />
                <span className={isLocalUrl(d.tl.baseUrl) === false ? "agent-settings__note agent-settings__note--cloud" : "agent-settings__note"}>
                  {isLocalUrl(d.tl.baseUrl) === false ? t("Cloud: chat texts are sent to a third-party service. This needs your explicit approval below.") : t("Local: case data stays on this computer or in the local network.")}
                </span>
                <label htmlFor="ai-tl-model">{t("Model")}</label>
                <input id="ai-tl-model" placeholder={d.tl.api === "libretranslate" ? t("optional") : "qwen3-30b-a3b · gpt-4.1"} value={d.tl.model} spellcheck={false} onInput={(e) => setD({ ...d, tl: { ...d.tl, model: (e.target as HTMLInputElement).value } })} />
                <label htmlFor="ai-tl-key">{t("API key")}</label>
                <input id="ai-tl-key" type="password" autoComplete="off" placeholder={cfg.settings.translation.endpoint.keySet ? t("saved – leave empty to keep it") : t("optional (local models do not need one)")} value={d.tl.key} onInput={(e) => setD({ ...d, tl: { ...d.tl, key: (e.target as HTMLInputElement).value } })} />
                <span />
                <KeySaveNote store={cfg.keyStore} platform={cfg.platform} saving={!!d.tl.key || !!cfg.settings.translation.endpoint.keySet} unattended />
              </div>
            ) : null}
            {d.tl.provider === "node" ? (
              <div className="agent-settings__grid">
                <label htmlFor="ai-tl-node">{t("Computer")}</label>
                <select id="ai-tl-node" value={d.tl.node} onChange={(e) => setD({ ...d, tl: { ...d.tl, node: (e.target as HTMLSelectElement).value } })}>
                  <option value="">{t("Choose …")}</option>
                  {nodes.map((n) => (
                    <option key={n.id} value={n.id}>
                      {n.name} ({n.addr})
                    </option>
                  ))}
                </select>
              </div>
            ) : null}
            {d.tl.provider === "local" ? (
              <p className="reports-hint">
                {t("Model: {name}", { name: models.find((m) => m.id === d.tl.localModel)?.title ?? d.tl.localModel })}
                {models.find((m) => m.id === d.tl.localModel)?.installed ? "" : ` · ${t("not installed yet – download it below")}`}
              </p>
            ) : null}
            {d.tl.provider !== "off" ? (
              <div className="agent-settings__grid">
                <label htmlFor="ai-tl-target">{t("Into")}</label>
                <div className="agent-settings__row">
                  <input id="ai-tl-target" list="ai-targets" className="ai-short" value={d.tl.target} maxLength={3} onInput={(e) => setD({ ...d, tl: { ...d.tl, target: (e.target as HTMLInputElement).value } })} />
                  <datalist id="ai-targets">
                    {TARGETS.map((c) => (
                      <option key={c} value={c}>
                        {languageName(c, lang)}
                      </option>
                    ))}
                  </datalist>
                  <span className="agent-settings__note">{languageName(d.tl.target, lang)}</span>
                </div>
                <span>{t("Translate")}</span>
                <div className="agent-settings__row">
                  <label className="agent-settings__check">
                    <input type="checkbox" checked={d.tl.messages} onChange={(e) => setD({ ...d, tl: { ...d.tl, messages: (e.target as HTMLInputElement).checked } })} />
                    <span>{t("chat messages")}</span>
                  </label>
                  <label className="agent-settings__check">
                    <input type="checkbox" checked={d.tl.transcripts} onChange={(e) => setD({ ...d, tl: { ...d.tl, transcripts: (e.target as HTMLInputElement).checked } })} />
                    <span>{t("transcripts")}</span>
                  </label>
                </div>
                <span />
                <span className="agent-settings__note">{t("Texts already in the target language and texts with fewer than {n} letters are left out; each distinct text is translated once.", { n: d.tl.minChars })}</span>
                <span />
                <div className="agent-settings__row">
                  <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={busy} onClick={() => void test("translation")}>
                    {d.tl.provider === "local" ? t("Load model") : t("Test connection")}
                  </button>
                </div>
              </div>
            ) : null}
          </section>

          <section className="net-section">
            <h4>{t("Search by meaning (embeddings)")}</h4>
            <label className="net-switch">
              <input type="checkbox" checked={d.em.on} onChange={(e) => setD({ ...d, em: { ...d.em, on: (e.target as HTMLInputElement).checked } })} />
              <span>
                <strong>{t("Create embeddings with an embedding service")}</strong>
                <span className="reports-hint">{t("Texts of the records and thumbnails of the images are turned into vectors by a service with the OpenAI embeddings interface (e.g. vLLM with Qwen3-VL-Embedding). They are stored in a file next to the case (case.vectors) that can be created again at any time; the case file stays unchanged.")}</span>
              </span>
            </label>
            {d.em.on ? (
              <div className="agent-settings__grid">
                <label htmlFor="ai-em-url">{t("Address")}</label>
                <input id="ai-em-url" placeholder="http://gpu-pc:8000/v1" value={d.em.baseUrl} spellcheck={false} onInput={(e) => setD({ ...d, em: { ...d.em, baseUrl: (e.target as HTMLInputElement).value } })} />
                <span />
                <span className={isLocalUrl(d.em.baseUrl) === false ? "agent-settings__note agent-settings__note--cloud" : "agent-settings__note"}>
                  {isLocalUrl(d.em.baseUrl) === false ? t("Cloud: texts and thumbnails of the case are sent to a third-party service. This needs your explicit approval below.") : t("Local: case data stays on this computer or in the local network.")}
                </span>
                <label htmlFor="ai-em-model">{t("Model")}</label>
                <input id="ai-em-model" placeholder="Qwen/Qwen3-VL-Embedding-2B" value={d.em.model} spellcheck={false} onInput={(e) => setD({ ...d, em: { ...d.em, model: (e.target as HTMLInputElement).value } })} />
                <label htmlFor="ai-em-key">{t("API key")}</label>
                <input id="ai-em-key" type="password" autoComplete="off" placeholder={cfg.settings.embeddings.endpoint.keySet ? t("saved – leave empty to keep it") : t("optional (local models do not need one)")} value={d.em.key} onInput={(e) => setD({ ...d, em: { ...d.em, key: (e.target as HTMLInputElement).value } })} />
                <label htmlFor="ai-em-dim">{t("Vector length")}</label>
                <select id="ai-em-dim" value={String(d.em.dimensions)} onChange={(e) => setD({ ...d, em: { ...d.em, dimensions: Number((e.target as HTMLSelectElement).value) } })}>
                  <option value="256">256</option>
                  <option value="512">512</option>
                  <option value="1024">1024</option>
                  <option value="0">{t("as the model gives them")}</option>
                </select>
                <span />
                <span className="agent-settings__note">{t("Shorter vectors need less space and search faster; they only keep their quality with models trained for it (Matryoshka, e.g. Qwen3 embedding models). Changing the length means creating the embeddings of a case again.")}</span>
                <span />
                <label className="reports-check">
                  <input type="checkbox" checked={d.em.images} onChange={(e) => setD({ ...d, em: { ...d.em, images: (e.target as HTMLInputElement).checked } })} />
                  {t("Also images (needs a model that takes images)")}
                </label>
                <span />
                <label className="reports-check">
                  <input type="checkbox" checked={d.em.afterProcessing} onChange={(e) => setD({ ...d, em: { ...d.em, afterProcessing: (e.target as HTMLInputElement).checked } })} />
                  {t("Create embeddings for new cases after FLOW Process (default, can be changed for each run)")}
                </label>
              </div>
            ) : null}
          </section>

          {cfg.cloudHosts.length ? (
            <section className="net-section">
              <h4>{t("Approval for cloud services")}</h4>
              {cfg.cloudHosts.map((h) => {
                const c = cfg.settings.cloudConsent.find((x) => x.host === h);
                return (
                  <label key={h} className="net-switch net-switch--warn">
                    <input type="checkbox" checked={!!c} disabled={busy} onChange={(e) => void act(() => aiApi.consent(h, (e.target as HTMLInputElement).checked)).then((x) => x && setCfg(x))} />
                    <span>
                      <strong>{t("Case data may be sent to {host}", { host: h })}</strong>
                      <span className="reports-hint">{c ? t("Approved by {author}", { author: c.author }) : t("Voice messages and texts of every enriched case leave the organisation. Every run is recorded in the activity log of the case.")}</span>
                    </span>
                  </label>
                );
              })}
            </section>
          ) : null}

          <section className="net-section">
            <h4>{t("Processing")}</h4>
            <label className="net-switch">
              <input type="checkbox" checked={d.afterProcessing} onChange={(e) => setD({ ...d, afterProcessing: (e.target as HTMLInputElement).checked })} />
              <span>
                <strong>{t("Enrich new cases after FLOW Process")}</strong>
                <span className="reports-hint">{t("Default for the option in FLOW Process; can be changed for each run. Already processed cases are enriched in FLOW Explore (menu › AI enrichment …).")}</span>
              </span>
            </label>
          </section>

          <section className="net-section">
            <h4>{t("Models on this computer")}</h4>
            <p className="reports-hint">
              {t("Downloaded from {source} into {dir}. Every file is checked against its SHA-256.", { source: d.modelSource || "https://huggingface.co", dir: cfg.modelsDir ?? "–" })}{" "}
              {cfg.capabilities.whisperCpp?.gpu
                ? t("Transcription uses the graphics card: {name}.", { name: cfg.capabilities.whisperCpp.gpu })
                : cfg.capabilities.whisperCpp
                  ? t("Transcription computes on the CPU: no usable graphics card was found.")
                  : t("The Whisper helper (folder “whisper” next to the program) is missing: only Whisper models in safetensors format run locally.")}{" "}
              {cfg.capabilities.cuda ? t("Graphics card (CUDA) available.") : cfg.gpu.nvidia ? t("A graphics card was found, but this build computes on the CPU; a CUDA build uses it.") : t("Computed on the CPU ({n} threads).", { n: cfg.capabilities.threads ?? 0 })}
              {cfg.capabilities.ffmpeg ? "" : ` ${t("ffmpeg was not found: only WAV recordings can be decoded locally (Opus, AMR, M4A need ffmpeg).")}`}
            </p>
            <table className="net-table ai-models">
              <thead>
                <tr>
                  <th>{t("Model")}</th>
                  <th>{t("Task")}</th>
                  <th>{t("Size")}</th>
                  <th>{t("License")}</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {models.map((m) => (
                  <ModelRow key={m.id} m={m} dl={downloads[m.id]} busy={busy} active={(m.task === "transcribe" ? d.tr.localModel : d.tl.localModel) === m.id} onAction={(a) => void modelAction(m, a)} />
                ))}
              </tbody>
            </table>
            {exportFor ? (
              <div className="wb-row">
                <input className="wb-input" style={{ flex: 1 }} placeholder={t("Folder or file for the package (.flowmodel)")} value={exportPath} onInput={(e) => setExportPath((e.target as HTMLInputElement).value)} />
                <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={busy || !exportPath.trim()} onClick={() => void act(() => aiApi.exportModel(exportFor, exportPath.trim())).then((r) => { if (r) { setMsg({ ok: true, text: t("Package written: {path}", { path: r.path }) }); setExportFor(null); } })}>
                  {t("Export")}
                </button>
                <button type="button" className="ui-button ui-button--ghost ui-button--sm" onClick={() => setExportFor(null)}>
                  {t("Cancel")}
                </button>
              </div>
            ) : null}
            <div className="wb-row">
              <input className="wb-input" style={{ flex: 1 }} placeholder={t("Model package (.flowmodel) or folder with flow-model.json")} value={importPath} onInput={(e) => setImportPath((e.target as HTMLInputElement).value)} />
              <button type="button" className="ui-button ui-button--tonal ui-button--sm" disabled={busy || !importPath.trim()} title={t("For computers without internet: import a package exported on another computer")} onClick={() => void act(() => aiApi.importModel(importPath.trim())).then((r) => { if (r) { setMsg({ ok: true, text: t("Model imported: {id}", { id: r.id }) }); setImportPath(""); void loadModels(); } })}>
                {t("Import")}
              </button>
            </div>
            <details>
              <summary className="reports-hint">{t("More")}</summary>
              <div className="agent-settings__grid">
                <label htmlFor="ai-device">{t("Device")}</label>
                <select id="ai-device" value={d.device} onChange={(e) => setD({ ...d, device: (e.target as HTMLSelectElement).value as Draft["device"] })}>
                  <option value="auto">{t("Automatic (graphics card if available)")}</option>
                  <option value="cpu">CPU</option>
                  <option value="cuda">CUDA</option>
                  <option value="metal">Metal</option>
                </select>
                <label htmlFor="ai-dir">{t("Models folder")}</label>
                <input id="ai-dir" placeholder={cfg.modelsDir ?? ""} value={d.modelsDir} onInput={(e) => setD({ ...d, modelsDir: (e.target as HTMLInputElement).value })} />
                <label htmlFor="ai-src">{t("Download from")}</label>
                <input id="ai-src" type="url" placeholder="https://huggingface.co" value={d.modelSource} onInput={(e) => setD({ ...d, modelSource: (e.target as HTMLInputElement).value })} />
              </div>
            </details>
          </section>

          <section className="net-section">
            <h4>{t("Offer to other computers")}</h4>
            <label className="net-switch">
              <input type="checkbox" checked={d.serve.enabled} disabled={!local} onChange={(e) => setD({ ...d, serve: { ...d.serve, enabled: (e.target as HTMLInputElement).checked } })} />
              <span>
                <strong>{t("This computer transcribes and translates for other FLOW computers")}</strong>
                <span className="reports-hint">
                  {t("Uses the models chosen above. Other computers pair with this one in network mode and choose it as “AI machine in the FLOW network”.")}{" "}
                  {!cfg.netEnabled ? t("Network mode is off.") : !cfg.roleAi ? t("Turn on the role “AI services” for this computer in Network mode …") : cfg.serving ? t("Active · {n} jobs running", { n: cfg.busy }) : ""}
                </span>
              </span>
            </label>
            {d.serve.enabled ? (
              <div className="wb-row">
                <label className="wb-inline-label">
                  {t("Jobs at the same time")}
                  <input className="wb-input" type="number" min={1} max={16} style={{ width: 70 }} value={d.serve.parallel} onInput={(e) => setD({ ...d, serve: { ...d.serve, parallel: Math.max(1, Math.min(16, Number((e.target as HTMLInputElement).value) || 1)) } })} />
                </label>
              </div>
            ) : null}
          </section>
        </>
      ) : null}

      {consentMissing.length && d.enabled ? <p className="net-err">{t("Not approved yet: {hosts}. Runs with these services are refused.", { hosts: consentMissing.join(", ") })}</p> : null}
      <p className="agent-settings__note">{cfg.persistent ? t("Settings are stored in the configuration folder (ai.json), keys of the services in the key store named at the key field. Keys never leave this computer except to the configured service.") : t("No configuration folder: settings cannot be saved.")}</p>
    </>
  );

  return (
    <div className="wb-picker" role="presentation" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div ref={ref} className="wb-picker__dialog net-dialog ai-dialog" role="dialog" aria-modal="true" aria-label={t("AI services")}>
        <header className="wb-picker__head">
          <h3>{t("AI services")}</h3>
          <button type="button" className="wb-source__close" aria-label={t("Close")} onClick={onClose}>
            ×
          </button>
        </header>
        <div className="net-dialog__body">{body}</div>
        {msg ? <p className={msg.ok ? "agent-settings__msg ai-dialog__msg" : "agent-settings__msg agent-settings__msg--error ai-dialog__msg"} role="status">{msg.text}</p> : null}
        <footer className="wb-row net-save ai-dialog__foot">
          <button type="button" className="ui-button ui-button--ghost ui-button--md" onClick={onClose}>
            {t("Close")}
          </button>
          <button type="button" className="ui-button ui-button--primary ui-button--md" disabled={busy || !d} onClick={() => void save().then((c) => c && onClose())}>
            {t("Save")}
          </button>
        </footer>
      </div>
    </div>
  );
}
