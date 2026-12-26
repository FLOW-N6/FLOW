// Server texts for `i18n-check.mjs`: reads the string literals from the Rust code and checks
// that every one that can end up in the UI is in the dictionary (in full or as a pattern with
// placeholders) – or is excluded with a reason in `i18n-server-ignore.mjs`.
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { basename, dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { IGNORE, IGNORE_FILES } from "./i18n-server-ignore.mjs";

const crates = fileURLToPath(new URL("../../crates/", import.meta.url));

/** Paths with `/` on every platform: IGNORE_FILES and the messages use this form. */
const posix = (p) => p.replaceAll("\\", "/");

const walk = (dir) =>
  readdirSync(dir).flatMap((n) => {
    const p = join(dir, n);
    return statSync(p).isDirectory() ? walk(p) : n.endsWith(".rs") ? [p] : [];
  });

/** String literals of a Rust file without comments and without the test part: `{ text, line, ctx }`. */
export function rustStrings(file) {
  let src = readFileSync(file, "utf8");
  // Only an inline `mod tests { … }` ends the file's code; `#[cfg(test)] mod x;` points to another
  // file (skipped as a whole, see testModuleFiles) and must not hide the code after it.
  const cut = src.search(/^#\[cfg\(test\)\]\s*\n(\s*#\[[^\n]*\]\s*\n)*\s*(pub )?mod \w+\s*\{/m);
  if (cut >= 0) src = src.slice(0, cut);
  const out = [];
  const n = src.length;
  const ctx = (i) => src.slice(Math.max(0, i - 80), i).replace(/\s+/g, " ");
  let i = 0;
  let line = 1;
  while (i < n) {
    const c = src[i];
    if (c === "\n") {
      line++;
      i++;
    } else if (c === "/" && src[i + 1] === "/") {
      while (i < n && src[i] !== "\n") i++;
    } else if (c === "/" && src[i + 1] === "*") {
      let depth = 1;
      i += 2;
      while (i < n && depth) {
        if (src[i] === "\n") line++;
        if (src[i] === "/" && src[i + 1] === "*") (depth++, (i += 2));
        else if (src[i] === "*" && src[i + 1] === "/") (depth--, (i += 2));
        else i++;
      }
    } else if (c === "'") {
      // Skip a character literal; a lifetime is just the apostrophe.
      const m = /^'(\\.[^']*|[^'\\])'/.exec(src.slice(i, i + 12));
      i += m ? m[0].length : 1;
    } else if ((c === "r" || c === "b") && !/[A-Za-z0-9_]/.test(src[i - 1] ?? "") && /^b?r#*"/.test(src.slice(i, i + 12))) {
      const open = /^b?r(#*)"/.exec(src.slice(i, i + 12));
      const start = i + open[0].length;
      let end = src.indexOf('"' + open[1], start);
      if (end < 0) end = n;
      const text = src.slice(start, end);
      out.push({ text, line, ctx: ctx(i) });
      line += text.split("\n").length - 1;
      i = end + 1 + open[1].length;
    } else if (c === '"') {
      const at = line;
      let j = i + 1;
      let text = "";
      while (j < n && src[j] !== '"') {
        if (src[j] !== "\\") {
          if (src[j] === "\n") line++;
          text += src[j++];
          continue;
        }
        const e = src[j + 1];
        if (e === "\n") {
          // Line continuation: the line break and indentation are not part of the text.
          j += 2;
          line++;
          while (j < n && /\s/.test(src[j])) {
            if (src[j] === "\n") line++;
            j++;
          }
        } else if (e === "x") {
          text += String.fromCharCode(parseInt(src.slice(j + 2, j + 4), 16));
          j += 4;
        } else if (e === "u") {
          const k = src.indexOf("}", j);
          text += String.fromCodePoint(parseInt(src.slice(j + 3, k), 16));
          j = k + 1;
        } else {
          text += { n: "\n", t: "\t", r: "\r", 0: "\0" }[e] ?? e;
          j += 2;
        }
      }
      out.push({ text, line: at, ctx: ctx(i) });
      i = j + 1;
    } else i++;
  }
  return out;
}

/** Does the string look like a sentence or a label (not like an identifier, path, SQL)? */
const prose = (s) =>
  /[A-Za-zÄÖÜäöü]{3,}/.test(s) && (/[äöüÄÖÜ]/.test(s) || /(^|[^\w.:/\\-])[A-ZÄÖÜ][a-zäöü]{2,}(?![\w.:/\\]*[.:/\\_][\w])/.test(s) || /[a-zäöü]{2,} [a-zäöü]{2,}/.test(s));

const SQL = /\b(SELECT|INSERT (OR \w+ )?INTO|CREATE (TABLE|INDEX|TEMP|VIRTUAL|UNIQUE)|DELETE FROM|PRAGMA|ATTACH|JOIN|WHERE|ORDER BY|GROUP BY|UPDATE \w+ SET|AND \w+\.|LIKE|IS NOT NULL)\b|\b[a-z]{1,4}\.[a-z_]+ (=|<|>|IN|AS)\b|^[\w., ()|'*/]+ AS \w+$/;
// Never for the UI: console output (also `flown6_log::say`), program errors, comparisons with text, serde attributes.
const CODE_CTX = /((e?println|e?print|unreachable|panic|todo|unimplemented|debug_assert\w*|assert\w*)!\(\s*|flown6_log::say\(\s*(&format!\(\s*)?|\.(expect|starts_with|ends_with|strip_prefix|strip_suffix|contains|split|split_once|find|trim_start_matches|trim_end_matches|eq_ignore_ascii_case|join|args?|env|var|var_os|header|route|nest|get|insert|remove|pointer|prepare|prepare_cached|execute|execute_batch|query_row|pragma_update)\(\s*&?|(skip_serializing_if|rename|rename_all|tag|with|default|feature|target_os|type) = |[!=]=\s*)$/;

/** Sources whose messages reach the UI unchanged (checked like the viewer's own texts): the
 *  viewer, and the device listing of the acquisition (hints and notes on the Acquire page). */
const UI_SOURCES = ["flown6-view/src", "flown6-acquire/src/source.rs", "flown6-acquire/src/source_macos.rs"];

/** Rust format string and dictionary key in one form: every placeholder becomes `{}`. */
export const shape = (s) => s.replace(/\{\{/g, "\u0001").replace(/\}\}/g, "\u0002").replace(/\{[^{}]*\}/g, "{}").replace(/\u0001/g, "{").replace(/\u0002/g, "}");

/** Files of modules declared as `#[cfg(test)] mod name;` – test code, never shown in the UI. */
function testModuleFiles(files) {
  const out = new Set();
  for (const f of files) {
    const src = readFileSync(f, "utf8");
    // `mod.rs`, `lib.rs` and `main.rs` own their directory; any other `x.rs` owns `x/`.
    const base = /^(mod|lib|main)\.rs$/.test(basename(f)) ? dirname(f) : f.slice(0, -3);
    for (const m of src.matchAll(/^\s*#\[cfg\(test\)\]\s*\n(?:\s*#\[[^\n]*\]\s*\n)*\s*(?:pub(?:\([^)]*\))? )?mod (\w+);/gm)) {
      out.add(join(base, `${m[1]}.rs`));
      out.add(join(base, m[1], "mod.rs"));
    }
  }
  return out;
}

function literals(dir, all) {
  const out = [];
  const files = statSync(dir).isDirectory() ? walk(dir).sort() : [dir];
  const tests = testModuleFiles(files);
  for (const f of files) {
    // Whole files without UI texts (see IGNORE_FILES) and test modules.
    if (tests.has(f) || Object.values(IGNORE_FILES).flat().some((x) => posix(f).endsWith(`/${x}`))) continue;
    for (const s of rustStrings(f)) {
      all.add(shape(s.text));
      if (!prose(s.text) || SQL.test(s.text) || /^\s*</.test(s.text) || CODE_CTX.test(s.ctx)) continue;
      out.push({ ...s, file: posix(relative(crates, f)), shape: shape(s.text) });
    }
  }
  return out;
}

/**
 * Checks the server texts. `dict`: map key → { file, part, … } of all dictionaries.
 * Returns `{ errors, warnings, stats }`.
 */
export function checkServer(dict) {
  const errors = [];
  const warnings = [];
  if (!existsSync(join(crates, "flown6-view/src"))) {
    warnings.push("Server texts not checked: crates/flown6-view/src is missing");
    return { errors, warnings, stats: null };
  }
  const shapes = new Map();
  for (const [k, e] of dict) {
    const s = shape(k);
    if (!shapes.has(s)) shapes.set(s, []);
    shapes.get(s).push({ key: k, ...e });
  }
  const exact = new Map();
  const prefixes = [];
  for (const [reason, list] of Object.entries(IGNORE)) {
    for (const raw of list) {
      if (raw.endsWith("…*")) prefixes.push({ prefix: shape(raw.slice(0, -2)), reason, raw, used: false });
      else exact.set(shape(raw), { reason, raw, used: false });
    }
  }
  const ignored = (s) => {
    const e = exact.get(s);
    if (e) return (e.used = true);
    const p = prefixes.find((p) => s.startsWith(p.prefix));
    return p ? (p.used = true) : false;
  };

  // 1. Every message from the UI sources (UI_SOURCES) is translated or excluded with a reason.
  const usedShapes = new Set();
  const view = UI_SOURCES.flatMap((c) => (existsSync(join(crates, c)) ? literals(join(crates, c), usedShapes) : []));
  const seen = new Set();
  const stats = { found: 0, translated: 0, ignored: 0, missing: 0, deep: 0 };
  for (const l of view) {
    if (seen.has(l.shape)) continue;
    seen.add(l.shape);
    stats.found++;
    if (shapes.has(l.shape)) stats.translated++;
    else if (ignored(l.shape)) stats.ignored++;
    else {
      stats.missing++;
      errors.push(`Server text without translation (${l.file}:${l.line}): ${JSON.stringify(l.text)}`);
    }
  }
  for (const e of [...exact.values(), ...prefixes]) if (!e.used) warnings.push(`Exception without server text (i18n-server-ignore.mjs): ${JSON.stringify(e.raw)}`);

  // 1b. Steps and reasons of the case index build (flown6-case/src/fall.rs): FLOW and FLOW Explore
  // show them while the index is built (`step`, `reason`), so each one needs a translation too.
  const fallFile = join(crates, "flown6-case/src/fall.rs");
  if (existsSync(fallFile)) {
    for (const s of rustStrings(fallFile)) {
      if (!/(\bprogress\(|\bRebuild\()[^;]*$/.test(s.ctx) || !prose(s.text)) continue;
      const sh = shape(s.text);
      if (!shapes.has(sh)) errors.push(`Case index step without translation (flown6-case/src/fall.rs:${s.line}): ${JSON.stringify(s.text)}`);
    }
  }

  // 2. Entries of the server dictionary for which there is no text any more (message changed?).
  const other = new Set();
  for (const d of readdirSync(crates)) {
    const src = join(crates, d, "src");
    if (d === "flown6-view" || !existsSync(src)) continue;
    for (const f of walk(src)) for (const s of rustStrings(f)) other.add(shape(s.text));
  }
  for (const [k, e] of dict) {
    if (e.file !== "server.ts") continue;
    const s = shape(k);
    if (e.part === "deep") {
      stats.deep++;
      if (!other.has(s) && !usedShapes.has(s)) warnings.push(`Server text no longer in the code (server.ts, deep): ${k}`);
    } else if (e.part === "server" && !usedShapes.has(s)) warnings.push(`Server text no longer in the code (server.ts): ${k}`);
    // Patterns without fixed text would match any message; `src/i18n/server.ts` therefore leaves them out.
    if (k.includes("{") && k.replace(/\{\w+\}/g, "").length < 3) errors.push(`Pattern without fixed text (server.ts): ${k}`);
  }
  return { errors, warnings, stats };
}
