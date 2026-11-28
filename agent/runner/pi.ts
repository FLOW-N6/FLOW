// PiRunner: the chosen agent base (ADR 0001) – @earendil-works/pi-coding-agent in SDK mode.
//
// Hard tool restriction: `tools` is an allowlist of exactly the MCP tools of the step; the
// built-in tools (read, bash, edit, write, grep, find, ls) are not on it and are therefore never
// activated. Extensions, skills, prompt templates and context files are not loaded, so that no
// local pi configuration can slip in tools. Sessions stay in memory; the history goes
// completely to staging/transcript.jsonl (own format, see transcript.ts).
// Credentials, model catalog and settings live in memory only; nothing under ~/.pi is read or written.
// Automatic network activity of pi (model catalog refresh, prompt cache warming, attribution headers,
// tool downloads) is switched off, see quietPi().
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { InMemoryCredentialStore, InMemoryModelsStore, type Model, type Provider } from "@earendil-works/pi-ai";
import { getBuiltinModel } from "@earendil-works/pi-ai/providers/all";
import { Agent, setGlobalDispatcher } from "undici";
import {
  createAgentSession,
  DefaultResourceLoader,
  defineTool,
  ModelRuntime,
  SessionManager,
  SettingsManager,
} from "@earendil-works/pi-coding-agent";
import { modelConfig, type ModelConfig } from "./config.ts";
import { blockedHosts, netPolicy } from "./net-guard.ts";
import { parseStepResult } from "./prompts.ts";
import type { AgentRunner, StepContext, StepName, StepResult, ToolBridge } from "./types.ts";

/** Model from the configuration; unknown IDs are mapped to a known model of the same API. */
export function piModel(cfg: ModelConfig): Model<any> {
  if (cfg.provider === "local") {
    return {
      id: cfg.model,
      name: cfg.model,
      api: "openai-completions",
      provider: "flown6-local",
      baseUrl: cfg.baseUrl ?? "http://localhost:11434/v1",
      reasoning: false,
      input: ["text", "image"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      contextWindow: 128000,
      // Thinking local models need more than 8k output tokens per answer.
      maxTokens: Number(process.env.FLOWN6_MAX_TOKENS) || 32768,
    } as Model<any>;
  }
  const known = getBuiltinModel(cfg.provider as any, cfg.model as any) as Model<any> | undefined;
  // Models newer than the pinned pi-ai version knows: template of the same API with a different ID.
  const template = (cfg.provider === "anthropic" ? getBuiltinModel("anthropic", "claude-opus-4-7") : getBuiltinModel("openai", "gpt-4.1")) as Model<any>;
  const base = known ?? { ...template, id: cfg.model, name: cfg.model, ...(cfg.provider === "anthropic" ? { reasoning: false } : {}) };
  const m = cfg.baseUrl ? { ...base, baseUrl: cfg.baseUrl } : base;
  return m.api === "anthropic-messages" ? anthropicPlain(m) : m;
}

/**
 * Anthropic requests without pi's thinking and tool-change machinery, as with pi 0.73:
 * - A model unknown to pi-ai gets `reasoning: false` (above): with `reasoning: true` and thinking switched
 *   off (thinkingLevel "off") pi-ai sends `thinking: {type: "disabled"}`, and the newer models reject
 *   that with HTTP 400.
 * - A known model that cannot switch thinking off (`thinkingLevelMap.off === null`, e.g. the default
 *   `claude-opus-5-5`) would get adaptive thinking with effort "low" from pi-ai 1.x (thinkingLevel "off"
 *   is clamped to "low"). `reasoning: false` and no effort markers keep the request without `thinking`
 *   and `output_config`: the model decides itself, at the API's default effort.
 * - No native mid-conversation tool changes: the tools of a step are fixed, and the model is to see
 *   exactly them (pi-ai would otherwise add a deferred placeholder tool).
 */
function anthropicPlain(m: Model<any>): Model<any> {
  const offUnsupported = m.thinkingLevelMap?.off === null;
  return {
    ...m,
    ...(offUnsupported ? { reasoning: false } : {}),
    compat: { ...m.compat, supportsMidConvoToolChanges: false, ...(offUnsupported ? { supportsMidConvoEffort: false } : {}) },
  };
}

/**
 * Limits per step: duration (FLOWN6_STEP_TIMEOUT_S, default 60 min), tool calls (FLOWN6_STEP_MAX_TOOL_CALLS,
 * default 200) and the sum of all tool results in characters (FLOWN6_STEP_MAX_TOOL_CHARS, default 240 000 ≈
 * 60–100k tokens). The last one keeps a step inside the context window: the conversation is not compacted,
 * so every tool result stays in every later request.
 */
export function stepLimits(env: NodeJS.ProcessEnv = process.env): { timeoutMs: number; maxToolCalls: number; maxToolChars: number } {
  const pos = (v: string | undefined, d: number) => {
    const n = Number(v);
    return Number.isFinite(n) && n > 0 ? n : d;
  };
  return { timeoutMs: pos(env.FLOWN6_STEP_TIMEOUT_S, 3600) * 1000, maxToolCalls: Math.floor(pos(env.FLOWN6_STEP_MAX_TOOL_CALLS, 200)), maxToolChars: Math.floor(pos(env.FLOWN6_STEP_MAX_TOOL_CHARS, 240_000)) };
}

/** Context window assumed for an own server that does not tell its own: what small local setups load. */
const ASSUMED_LOCAL_CONTEXT = 32_768;

/**
 * Context window of the model in tokens: FLOWN6_MODEL_CONTEXT (`flowN6 contribute` asks the model's
 * server and sets it), else a cautious assumption for an own server. Undefined for cloud models.
 */
export function contextTokens(env: NodeJS.ProcessEnv = process.env, local = false): number | undefined {
  const n = Number(env.FLOWN6_MODEL_CONTEXT);
  if (Number.isFinite(n) && n > 0) return Math.floor(n);
  return local ? ASSUMED_LOCAL_CONTEXT : undefined;
}

/**
 * What fits into a context window of `tokens` next to a prompt of `promptChars` characters: a quarter stays
 * free for the answer (`maxTokens`), the rest is the budget for tool results – at about three characters
 * per token, since file paths tokenise badly. One result may take a third of it.
 */
export function contextBudget(tokens: number, promptChars: number): { maxTokens: number; maxToolChars: number; maxResultChars: number } {
  const maxTokens = Math.min(32_768, Math.floor(tokens / 4));
  const room = tokens - maxTokens - Math.ceil(promptChars / 3) - 1500; // 1500: the tool definitions
  const maxToolChars = Math.max(0, room * 3);
  return { maxTokens, maxToolChars, maxResultChars: Math.floor(maxToolChars / 3) };
}

/**
 * Settings of the in-memory SettingsManager. Besides the step's limits: no compaction, no prompt cache
 * warming (pi would otherwise send extra requests during and up to 30 min after a run), no install
 * telemetry / provider attribution headers, nothing of the user's pi configuration.
 */
export function piSettings(timeoutMs: number): Record<string, unknown> {
  return {
    compaction: { enabled: false },
    cacheWarming: "off",
    enableInstallTelemetry: false,
    enableAnalytics: false,
    retry: { provider: { timeoutMs } },
  };
}

/**
 * pi's process-wide switches, set before any session: PI_OFFLINE stops automatic network activity
 * (model catalog refresh, downloads of helper tools), PI_TELEMETRY=0 overrides a user's setting that
 * would turn on install telemetry and attribution headers, PI_SKIP_VERSION_CHECK the latest-version request.
 */
export function quietPi(env: NodeJS.ProcessEnv = process.env): void {
  env.PI_OFFLINE = "1";
  env.PI_TELEMETRY = "0";
  env.PI_SKIP_VERSION_CHECK = "1";
}

/**
 * Model runtime without files and without network: credentials and model catalog in memory, no
 * catalog refresh. A model whose provider pi does not know (own server, test provider) is registered.
 */
export async function piModelRuntime(model: Model<any>, apiKey: string | undefined, provider?: Provider): Promise<ModelRuntime> {
  quietPi();
  const runtime = await ModelRuntime.create({
    credentials: new InMemoryCredentialStore(),
    modelsPath: null,
    modelsStore: new InMemoryModelsStore(),
    allowModelNetwork: false,
    refreshOnCreate: false,
  });
  if (provider) runtime.registerNativeProvider(provider);
  else if (!runtime.getProvider(model.provider)) {
    runtime.registerProvider(model.provider, {
      name: model.provider,
      baseUrl: model.baseUrl,
      api: model.api,
      models: [{ id: model.id, name: model.name, api: model.api, reasoning: model.reasoning, input: model.input, cost: model.cost, contextWindow: model.contextWindow, maxTokens: model.maxTokens, ...(model.compat ? { compat: model.compat } : {}) }],
    });
  }
  if (apiKey) await runtime.setRuntimeApiKey(model.provider, apiKey);
  return runtime;
}

let patientNetwork = false;
/**
 * Node's fetch gives up after 300 s without response headers or without a further chunk. A local model
 * reads a long prompt at well under 100 tokens per second and sends nothing meanwhile – the request was
 * cut and repeated, again and again. The time limit of the step stays the only deadline.
 */
function waitForSlowModels(): void {
  if (patientNetwork) return;
  patientNetwork = true;
  setGlobalDispatcher(new Agent({ headersTimeout: 0, bodyTimeout: 0 }));
}

function textOf(message: any): string {
  if (!message || !Array.isArray(message.content)) return typeof message?.content === "string" ? message.content : "";
  return message.content
    .filter((c: any) => c.type === "text")
    .map((c: any) => c.text)
    .join("");
}

export class PiRunner implements AgentRunner {
  readonly name = "pi";
  private model?: Model<any>;
  private apiKey?: string;
  private provider?: Provider;

  /** `model`/`apiKey`/`provider` only for tests (faux provider); otherwise from the environment. */
  constructor(model?: Model<any>, apiKey?: string, provider?: Provider) {
    if (model) {
      this.model = model;
      this.apiKey = apiKey;
      this.provider = provider;
      return;
    }
    const cfg = modelConfig();
    if (!cfg) throw new Error("no model configured: set ANTHROPIC_API_KEY, OPENAI_API_KEY or FLOWN6_BASE_URL (agent/README.md)");
    this.model = piModel(cfg);
    this.apiKey = cfg.keyEnv ? process.env[cfg.keyEnv] : cfg.provider === "local" ? "local" : undefined;
  }

  async run(_step: StepName, bridge: ToolBridge, ctx: StepContext): Promise<StepResult> {
    let model = this.model!;
    const limits = stepLimits();
    // Budgets by the context window, where it is known: nothing is compacted, so prompt, tool results
    // and answer of the step must fit into it together. FLOWN6_STEP_MAX_TOOL_CHARS, if set, wins.
    const window = contextTokens(process.env, model.provider === "flown6-local");
    let maxResultChars = Infinity;
    if (window) {
      const b = contextBudget(window, ctx.systemPrompt.length + ctx.userPrompt.length);
      if (b.maxToolChars < 6000) {
        const need = Math.ceil((ctx.systemPrompt.length + ctx.userPrompt.length) / 3 / 0.6 / 1000) * 1000;
        return { ok: false, summary: `the model's context window (${window} tokens) is too small for this step: load the model with a context length of at least ${Math.max(need, 16000)} tokens (FLOWN6_MODEL_CONTEXT overrides the detected size)`, data: {} };
      }
      if (!process.env.FLOWN6_STEP_MAX_TOOL_CHARS) {
        limits.maxToolChars = Math.min(limits.maxToolChars, b.maxToolChars);
        maxResultChars = b.maxResultChars;
      }
      model = { ...model, contextWindow: window, maxTokens: process.env.FLOWN6_MAX_TOKENS ? model.maxTokens : Math.min(model.maxTokens, b.maxTokens) };
    }
    waitForSlowModels();
    const scratch = mkdtempSync(join(tmpdir(), "flown6-pi-"));
    try {
      // In-memory storage only: nothing from ~/.pi is read or written.
      const modelRuntime = await piModelRuntime(model, this.apiKey, this.provider);
      // The step's time limit is also the limit of one request (the SDK's default is 5 minutes idle).
      const settingsManager = SettingsManager.inMemory(piSettings(limits.timeoutMs) as any);
      const resourceLoader = new DefaultResourceLoader({
        cwd: scratch,
        agentDir: scratch,
        settingsManager,
        noExtensions: true,
        noSkills: true,
        noPromptTemplates: true,
        noThemes: true,
        noContextFiles: true,
        systemPromptOverride: () => ctx.systemPrompt,
        appendSystemPromptOverride: () => [],
      });
      await resourceLoader.reload();

      let toolCalls = 0;
      let toolChars = 0;
      const customTools = bridge.tools.map((t) =>
        defineTool({
          name: t.name,
          label: t.name,
          description: t.description ?? t.name,
          parameters: t.inputSchema as any,
          execute: async (_id: string, params: any) => {
            // A derailed model (or one redirected by data) must not call tools endlessly.
            if (++toolCalls > limits.maxToolCalls) {
              throw new Error(`tool budget of this step exhausted (${limits.maxToolCalls} calls) – deliver the result now`);
            }
            // Nothing is compacted: once the tool results of this step fill the budget, further ones
            // would only push the request over the model's context window.
            if (toolChars >= limits.maxToolChars) {
              throw new Error(`context budget of this step exhausted (${limits.maxToolChars} characters of tool results) – deliver the result now with what you have`);
            }
            const r = await bridge.call(t.name, (params ?? {}) as Record<string, unknown>);
            if (r.isError) throw new Error(r.text);
            const room = limits.maxToolChars - toolChars;
            // The per-result limit applies too when the rest of the step budget is larger than it.
            const text =
              r.text.length > room && room <= maxResultChars
                ? `${r.text.slice(0, room)}\n… [truncated: context budget of this step reached; deliver the result now]`
                : r.text.length > maxResultChars
                  ? `${r.text.slice(0, maxResultChars)}\n… [truncated: ${r.text.length - maxResultChars} of ${r.text.length} characters missing – the model's context window is small; ask more narrowly]`
                  : r.text;
            toolChars += text.length;
            return { content: [{ type: "text", text }], details: {} };
          },
        }),
      );

      const { session } = await createAgentSession({
        cwd: scratch,
        agentDir: scratch,
        model,
        thinkingLevel: "off",
        modelRuntime,
        // Allowlist: exactly the MCP tools of this step, no built-in ones.
        tools: bridge.tools.map((t) => t.name),
        customTools,
        resourceLoader,
        sessionManager: SessionManager.inMemory(scratch),
        settingsManager,
      });

      const active = session.agent.state.tools.map((t: any) => t.name);
      const allowed = new Set(bridge.tools.map((t) => t.name));
      const extra = active.filter((n: string) => !allowed.has(n));
      if (extra.length) {
        // The session is not used: release it like after a step.
        session.dispose();
        throw new Error(`disallowed tools active: ${extra.join(", ")}`);
      }

      ctx.transcript({ role: "system", content: ctx.systemPrompt, model: `${model.provider}/${model.id}`, tools: active, ...(netPolicy() ? { net: netPolicy() } : {}) });
      session.subscribe((ev: any) => {
        if (ev.type === "message_end" && ev.message?.role === "assistant") {
          ctx.transcript({ role: "assistant", content: ev.message.content, ...(ev.message.stopReason ? { stopReason: ev.message.stopReason } : {}), ...(ev.message.errorMessage ? { error: ev.message.errorMessage } : {}) });
        } else if (ev.type === "tool_execution_end") {
          ctx.transcript({ role: "tool", tool: ev.toolName, is_error: ev.isError, content: ev.result?.content });
        }
      });
      ctx.transcript({ role: "user", content: ctx.userPrompt });
      // Time limit per step: otherwise a hanging endpoint or an endless loop of tool calls
      // would block `flowN6 contribute` (and the UI) forever.
      let timedOut = false;
      const timer = setTimeout(() => {
        timedOut = true;
        void session.abort().catch(() => {});
      }, limits.timeoutMs);
      let last: any;
      try {
        await session.prompt(ctx.userPrompt);
        await session.agent.waitForIdle();
      } catch (e) {
        if (!timedOut) throw e;
      } finally {
        clearTimeout(timer);
        last = [...session.messages].reverse().find((m: any) => m.role === "assistant");
        session.dispose();
      }
      if (timedOut) {
        return { ok: false, summary: `step time limit exceeded (${Math.round(limits.timeoutMs / 1000)} s, FLOWN6_STEP_TIMEOUT_S)`, data: {} };
      }
      if (last?.errorMessage) {
        // The SDK replaces the network guard's message with "Connection error." – add the cause.
        const blocked = blockedHosts();
        const why = blocked.length ? ` (network access blocked, FLOWN6_NET=${netPolicy()?.level}: ${blocked.join(", ")})` : "";
        // The usual cause with local models: the server's context window is smaller than what the step sent.
        const ctxHint = /context|token/i.test(String(last.errorMessage)) && !blocked.length ? " (the model's context window is too small for this step: load the model with a larger context length, or lower FLOWN6_STEP_MAX_TOOL_CHARS)" : "";
        return { ok: false, summary: `Model error: ${last.errorMessage}${why}${ctxHint}`, data: {} };
      }
      const parsed = parseStepResult(textOf(last));
      if (!parsed && last?.stopReason === "length") {
        return { ok: false, summary: `the model's answer was cut off: its context window${window ? ` (${window} tokens)` : ""} or its output limit was reached before the result. Load the model with a larger context length, or lower FLOWN6_STEP_MAX_TOOL_CHARS`, data: {} };
      }
      return parsed ?? { ok: false, summary: "model answer contained no StepResult JSON", data: {} };
    } finally {
      rmSync(scratch, { recursive: true, force: true });
    }
  }
}
