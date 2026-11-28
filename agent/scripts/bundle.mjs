// Agent as one ESM bundle for the portable app: `npm run bundle` → agent/dist/.
// dist/runner/run-step.mjs (everything included, no node_modules needed), dist/package.json, dist/prompts/,
// dist/LICENSES.json. Aborts if a bundled package has no permissive license.
// As a module: `bundle(entry, outfile, opts)` is also used by bundle-test.mjs.
import { build } from "esbuild";
import { cpSync, existsSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

export const AGENT = resolve(dirname(fileURLToPath(import.meta.url)), "..");

// Providers that FLOW does not offer, and optional native modules: replace them with a stub
// that only throws when used. Anthropic, OpenAI and OpenAI-compatible (local) stay.
const STUB = /^(@mistralai\/mistralai|@google\/genai|@aws-sdk\/.*|@smithy\/.*|@opentelemetry\/api|koffi|extract-zip|proxy-agent)(\/.*)?$/;
const stub = {
  name: "stub",
  setup(b) {
    b.onResolve({ filter: STUB }, (a) => ({ path: a.path, namespace: "stub" }));
    b.onLoad({ filter: /.*/, namespace: "stub" }, (a) => ({
      contents: `const fail = () => { throw new Error(${JSON.stringify(a.path + " is not included in the portable app")}); };
        module.exports = new Proxy(fail, { get: (_t, k) => (k === "__esModule" ? false : k === "default" ? module.exports : fail) });`,
      loader: "js",
    }));
  },
};

export async function bundle(entry, outfile, { minify = false } = {}) {
  return build({
    entryPoints: [entry],
    outfile,
    bundle: true,
    platform: "node",
    format: "esm",
    target: "node22",
    minify,
    plugins: [stub],
    // CommonJS dependencies use require() for Node builtins and __dirname; the ESM bundle lacks both.
    // __dirname via define (replaces only free references, does not collide with local declarations).
    // photon (image downscaling) does not find its .wasm this way and stays off – the runner passes only text through.
    banner: {
      js: "import{createRequire as __cr}from'module';import{fileURLToPath as __fu}from'url';import{dirname as __dn}from'path';const require=__cr(import.meta.url),__bundle_filename=__fu(import.meta.url),__bundle_dirname=__dn(__bundle_filename);",
    },
    define: { __dirname: "__bundle_dirname", __filename: "__bundle_filename" },
    logLevel: "warning",
    metafile: true,
  });
}

/** pi reads its own package.json when loading (getPackageDir walks upwards from the bundle, or PI_PACKAGE_DIR). */
export function piPackageJson() {
  const v = JSON.parse(readFileSync(join(AGENT, "node_modules/@earendil-works/pi-coding-agent/package.json"), "utf8")).version;
  return JSON.stringify({ name: "@earendil-works/pi-coding-agent", version: v, type: "module", private: true }, null, 2) + "\n";
}

const PERMISSIVE = new Set(["MIT", "ISC", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "0BSD", "BlueOak-1.0.0", "Unlicense", "CC0-1.0", "Python-2.0"]);

function licenseOf(pkg) {
  if (typeof pkg.license === "string") return pkg.license;
  if (pkg.license?.type) return pkg.license.type;
  if (Array.isArray(pkg.licenses)) return pkg.licenses.map((l) => l.type ?? l).join(" OR ");
  return "UNKNOWN";
}

/**
 * Is the SPDX expression permissive? OR: one alternative suffices, AND: all; parentheses are evaluated
 * (`(MIT OR Apache-2.0) AND GPL-3.0-only` is not permissive). `WITH` exceptions and unreadable
 * expressions count as not permissive.
 */
export function permissive(expr) {
  const t = String(expr).match(/\(|\)|[^\s()]+/g) ?? [];
  let i = 0;
  let bad = false;
  const atom = () => {
    const tok = t[i++];
    if (tok === "(") {
      const v = or();
      if (t[i++] !== ")") bad = true;
      return v;
    }
    if (tok === undefined || tok === ")" || tok === "AND" || tok === "OR" || tok === "WITH") {
      bad = true;
      return false;
    }
    if (t[i] === "WITH") {
      i += 2;
      return false;
    }
    return PERMISSIVE.has(tok);
  };
  const and = () => {
    let v = atom();
    while (t[i] === "AND") {
      i++;
      const r = atom();
      v = v && r;
    }
    return v;
  };
  const or = () => {
    let v = and();
    while (t[i] === "OR") {
      i++;
      const r = and();
      v = v || r;
    }
    return v;
  };
  const v = or();
  return v && !bad && i === t.length;
}

/** Packages in the bundle: metafile inputs → nearest package.json with a name. */
export function licenses(metafile) {
  const pkgs = new Map();
  for (const f of Object.keys(metafile.inputs)) {
    if (!f.includes("node_modules/") || f.startsWith("stub:")) continue;
    let dir = dirname(resolve(f)); // metafile paths relative to the cwd
    while (dir.includes("node_modules")) {
      const p = join(dir, "package.json");
      if (existsSync(p)) {
        const pkg = JSON.parse(readFileSync(p, "utf8"));
        if (pkg.name && pkg.version) {
          pkgs.set(`${pkg.name}@${pkg.version}`, { name: pkg.name, version: pkg.version, license: licenseOf(pkg) });
          break;
        }
      }
      dir = dirname(dir);
    }
  }
  return [...pkgs.values()].sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
}

async function main() {
  const dist = join(AGENT, "dist");
  rmSync(dist, { recursive: true, force: true });
  const out = join(dist, "runner/run-step.mjs");
  const r = await bundle(join(AGENT, "runner/run-step.ts"), out, { minify: true });
  writeFileSync(join(dist, "package.json"), piPackageJson());
  cpSync(join(AGENT, "prompts"), join(dist, "prompts"), { recursive: true });

  const lic = licenses(r.metafile);
  const bad = lic.filter((p) => !permissive(p.license));
  writeFileSync(join(dist, "LICENSES.json"), JSON.stringify(lic, null, 2) + "\n");
  if (bad.length) {
    console.error("non-permissive licenses in the bundle:");
    for (const p of bad) console.error(`  ${p.name}@${p.version}: ${p.license}`);
    process.exit(1);
  }
  console.log(`dist/runner/run-step.mjs: ${(statSync(out).size / 1024 / 1024).toFixed(2)} MB, ${lic.length} packages (dist/LICENSES.json)`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  await main();
}
