// Provider/model from environment variables – the same rules as in the Rust part (`flowN6 truth extract`).
// Keys are never printed; `secretValues()` returns them only so that they can be removed from transcripts.

export type Provider = "anthropic" | "openai" | "local";

export interface ModelConfig {
  provider: Provider;
  model: string;
  baseUrl?: string;
  /** Name of the environment variable holding the key (never the value itself). */
  keyEnv?: string;
}

export function modelConfig(env: NodeJS.ProcessEnv = process.env): ModelConfig | null {
  let provider = env.FLOWN6_PROVIDER as Provider | undefined;
  if (!provider) {
    if (env.ANTHROPIC_API_KEY) provider = "anthropic";
    else if (env.OPENAI_API_KEY) provider = "openai";
    else if (env.FLOWN6_BASE_URL) provider = "local";
    else return null;
  }
  switch (provider) {
    case "anthropic": {
      // As in the Rust part, FLOWN6_BASE_URL also applies to Anthropic (there with `/v1`, e.g.
      // `https://proxy.example/v1`); the Anthropic SDK appends `/v1/messages` itself.
      const base = env.FLOWN6_BASE_URL?.trim().replace(/\/+$/, "").replace(/\/v1$/, "");
      return {
        provider,
        model: env.FLOWN6_MODEL || "claude-opus-5-5",
        keyEnv: "ANTHROPIC_API_KEY",
        ...(base ? { baseUrl: base } : {}),
      };
    }
    case "openai":
      return { provider, model: env.FLOWN6_MODEL || "gpt-4.1", keyEnv: "OPENAI_API_KEY", baseUrl: env.FLOWN6_BASE_URL || undefined };
    case "local":
      return {
        provider,
        model: env.FLOWN6_MODEL || "llama3.2-vision",
        baseUrl: env.FLOWN6_BASE_URL || "http://localhost:11434/v1",
        keyEnv: env.FLOWN6_API_KEY ? "FLOWN6_API_KEY" : undefined,
      };
    default:
      throw new Error(`FLOWN6_PROVIDER must be anthropic, openai or local (is: ${String(provider)})`);
  }
}

const SECRET_ENV = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "FLOWN6_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

export function secretValues(env: NodeJS.ProcessEnv = process.env): string[] {
  return SECRET_ENV.map((k) => env[k]).filter((v): v is string => typeof v === "string" && v.length >= 8);
}

/** Replaces every occurrence of a key with `[redacted]` (rule 9). */
export function scrub(text: string, secrets: string[] = secretValues()): string {
  let out = text;
  for (const s of secrets) out = out.split(s).join("[redacted]");
  return out;
}
