#!/usr/bin/env python3
"""Generates THIRD_PARTY_LICENSES from Cargo metadata, npm lockfiles and the sources in licenses/third-party/

Run from the repo root:
  python3 tools/third_party_licenses.py           # writes THIRD_PARTY_LICENSES
  python3 tools/third_party_licenses.py --check   # CI: difference → exit 1
  python3 tools/third_party_licenses.py --desktop [--check]   # desktop/THIRD_PARTY_LICENSES (Tauri app)

The portable ZIP extends desktop/THIRD_PARTY_LICENSES by the agent (agent/dist/LICENSES.json,
npm packages in the bundle) and the Node.js runtime: `portable_text()`, called from
tools/package_portable.py. Same allow list.

Every licence must be in ALLOWED (compatible with AGPL-3.0); otherwise exit 2 with the package name.
Full texts: SPDX texts from licenses/spdx/; catalog sources, format sources and fonts from licenses/third-party/.
"""
import json
import os
import re
import subprocess
import sys

ALLOWED = {
    "MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "CC0-1.0", "MPL-2.0",
    "0BSD", "Unlicense", "BSL-1.0", "Unicode-3.0", "Unicode-DFS-2016", "CDLA-Permissive-2.0",
    "AGPL-3.0-or-later", "AGPL-3.0", "LLVM-exception", "Apache-2.0 WITH LLVM-exception", "blessing",
    "MIT-0", "BlueOak-1.0.0", "Python-2.0",
}
OWN_CRATES_PREFIX = "flown6-"


def spdx_ids(expr):
    """Splits an SPDX expression into alternatives (OR) of conjunctions (AND).

    Parentheses are multiplied out: `(MIT OR Apache-2.0) AND BSD-3-Clause` yields
    `[[MIT, BSD-3-Clause], [Apache-2.0, BSD-3-Clause]]` – the AND part applies to every alternative.
    An unreadable expression yields `[]` (no allowed alternative).
    """
    tokens = re.findall(r"\(|\)|[^\s()]+", (expr or "").replace("/", " OR "))
    pos = 0

    def peek():
        return tokens[pos] if pos < len(tokens) else None

    def atom():
        nonlocal pos
        tok = peek()
        if tok is None or tok in (")", "AND", "OR", "WITH"):
            raise ValueError(expr)
        pos += 1
        if tok == "(":
            alts = either()
            if peek() != ")":
                raise ValueError(expr)
            pos += 1
            return alts
        if peek() == "WITH":
            if pos + 1 >= len(tokens) or tokens[pos + 1] in ("(", ")", "AND", "OR", "WITH"):
                raise ValueError(expr)
            tok = f"{tok} WITH {tokens[pos + 1]}"
            pos += 2
        return [[tok]]

    def both():
        nonlocal pos
        alts = atom()
        while peek() == "AND":
            pos += 1
            right = atom()
            alts = [a + b for a in alts for b in right]
        return alts

    def either():
        nonlocal pos
        alts = both()
        while peek() == "OR":
            pos += 1
            alts = alts + both()
        return alts

    if not tokens:
        return []
    try:
        alts = either()
    except ValueError:
        return []
    return alts if pos == len(tokens) else []


def chosen(expr):
    """Picks the first alternative whose parts are all allowed."""
    for alt in spdx_ids(expr):
        if all(p in ALLOWED or p.replace(" WITH LLVM-exception", "") in ALLOWED for p in alt):
            return alt
    return None


def cargo_packages(manifest=None):
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked"]
    if manifest:
        cmd += ["--manifest-path", manifest]
    meta = json.loads(subprocess.check_output(cmd, encoding="utf-8"))
    out = []
    for p in meta["packages"]:
        if p["name"].startswith(OWN_CRATES_PREFIX):
            continue
        out.append(("crate", p["name"], p["version"], p.get("license") or "", p.get("repository") or ""))
    return out


def npm_packages(lock):
    if not os.path.exists(lock):
        return []
    data = json.load(open(lock))
    out = []
    for path, p in sorted(data.get("packages", {}).items()):
        if not path or p.get("dev"):
            continue
        name = path.split("node_modules/")[-1]
        out.append(("npm", name, p.get("version", ""), p.get("license") or "", p.get("resolved") or ""))
    return out


def bundle_packages(path):
    """npm packages from agent/dist/LICENSES.json (written by the bundle step).

    Accepts a list of objects ({name, version, license, repository, licenseText?}),
    an object {"packages": [...]} or the license-checker form ({"name@ver": {licenses, …}}).
    """
    data = json.load(open(path, encoding="utf-8"))
    if isinstance(data, dict) and isinstance(data.get("packages"), list):
        data = data["packages"]
    if isinstance(data, dict):
        items = []
        for key, p in data.items():
            name, _, ver = key.rpartition("@") if key.rfind("@") > 0 else (key, "", "")
            items.append({"name": p.get("name", name), "version": p.get("version", ver), **p})
        data = items
    if not isinstance(data, list):
        sys.exit(f"{path}: unknown format")
    out = []
    for p in data:
        lic = p.get("license") or p.get("licenses") or ""
        if isinstance(lic, list):
            lic = " OR ".join(x.get("type", "") if isinstance(x, dict) else str(x) for x in lic)
        elif isinstance(lic, dict):
            lic = lic.get("type", "")
        src = p.get("repository") or p.get("url") or p.get("homepage") or ""
        if isinstance(src, dict):
            src = src.get("url", "")
        text = p.get("licenseText") or p.get("text") or ""
        out.append((p.get("name", "?"), str(p.get("version", "")), lic, src, text))
    return out


def portable_text(base, agent_dist, node_license, node_version):
    """Licence file for the portable ZIP: `base` (desktop/THIRD_PARTY_LICENSES) + agent + Node.js."""
    have = set(re.findall(r"^--- (.+) ---$", base.split("== Licence texts ==", 1)[-1], re.M))
    bad, used, lines, texts = [], set(), [], []
    for name, ver, lic, src, text in sorted(bundle_packages(os.path.join(agent_dist, "LICENSES.json"))):
        alt = chosen(lic)
        if alt is None:
            bad.append(f"npm {name} {ver} (agent bundle): licence `{lic or 'unknown'}` not in the allow list")
            continue
        used.update(a.replace(" WITH LLVM-exception", "") for a in alt)
        lines.append(f"npm     {name} {ver} — {lic} (chosen: {' AND '.join(alt)}) {src}")
        if text.strip():
            texts += [f"--- {name} {ver} ---", text.rstrip(), ""]
    if bad:
        print("\n".join(bad), file=sys.stderr)
        sys.exit(2)
    doc = [base.rstrip(), "", "== Agent (agent/runner/run-step.mjs, npm packages in the bundle) ==", ""] + lines + [""]
    doc += texts
    doc += [f"== Node.js {node_version} (agent/node.exe) ==", "",
            "Official Windows x64 runtime from https://nodejs.org/ (unchanged). The following licence text",
            "of this version covers Node.js and the bundled components (V8, libuv, OpenSSL, ICU, …).", "",
            open(node_license, encoding="utf-8").read().rstrip(), ""]
    extra = sorted(lic for lic in used if lic not in have and not lic.startswith("AGPL"))
    if extra:
        doc += ["== Further licence texts (agent) ==", ""]
        for lic in extra:
            path = f"licenses/spdx/{lic}.txt"
            if not os.path.exists(path):
                print(f"Full text missing: {path}", file=sys.stderr)
                sys.exit(2)
            doc += [f"--- {lic} ---", open(path, encoding="utf-8").read().rstrip(), ""]
    return "\n".join(doc) + "\n"


def main():
    check = "--check" in sys.argv
    desktop = "--desktop" in sys.argv
    target = "desktop/THIRD_PARTY_LICENSES" if desktop else "THIRD_PARTY_LICENSES"
    if desktop:
        pkgs = cargo_packages("desktop/Cargo.toml") + npm_packages("web/package-lock.json")
    else:
        pkgs = cargo_packages() + npm_packages("web/package-lock.json") + npm_packages("agent/package-lock.json")
    pkgs.append(("bundled", "SQLite", "via rusqlite/libsqlite3-sys", "blessing", "https://sqlite.org/copyright.html"))
    bad = []
    used = set()
    lines = []
    for kind, name, ver, lic, src in sorted(set(pkgs)):
        alt = chosen(lic)
        if alt is None:
            bad.append(f"{kind} {name} {ver}: licence `{lic or 'unknown'}` not in the allow list")
            continue
        used.update(a.replace(" WITH LLVM-exception", "") for a in alt)
        lines.append(f"{kind:7} {name} {ver} — {lic} (chosen: {' AND '.join(alt)}) {src}")
    if bad:
        print("\n".join(bad), file=sys.stderr)
        sys.exit(2)

    doc = ["THIRD_PARTY_LICENSES – generated by tools/third_party_licenses.py, do not edit by hand.", ""]
    doc += ["FLOW (code and catalog): AGPL-3.0-or-later, see LICENSE.", ""]
    doc += ["== Sources: catalog, format knowledge, fonts (licenses/third-party/) ==", ""]
    tp = "licenses/third-party"
    sources = sorted(f for f in os.listdir(tp) if f.endswith(".txt")) if os.path.isdir(tp) else []
    for f in sources:
        doc.append(f"--- {f[:-4]} ---")
        doc.append(open(os.path.join(tp, f), encoding="utf-8").read().rstrip())
        doc.append("")
    doc += ["== Dependencies ==", ""] + lines + [""]
    if desktop:
        doc += ["== Microsoft WebView2 ==", "",
                "Windows builds contain the WebView2 loader from the Microsoft WebView2 SDK (via webview2-com-sys):",
                "statically linked in the MSVC build, as WebView2Loader.dll next to the program in the MinGW build.",
                "Licence: Microsoft WebView2 SDK, https://www.nuget.org/packages/Microsoft.Web.WebView2/ (License).",
                "The WebView2 runtime itself belongs to the operating system or is shipped separately as a fixed version.", ""]
    doc += ["== Licence texts ==", ""]
    for lic in sorted(used):
        path = f"licenses/spdx/{lic}.txt"
        if lic.startswith("AGPL"):
            continue
        if not os.path.exists(path):
            print(f"Full text missing: {path}", file=sys.stderr)
            sys.exit(2)
        doc.append(f"--- {lic} ---")
        doc.append(open(path, encoding="utf-8").read().rstrip())
        doc.append("")
    text = "\n".join(doc) + "\n"
    if check:
        old = open(target, encoding="utf-8").read() if os.path.exists(target) else ""
        if old != text:
            print(f"{target} is out of date: python3 tools/third_party_licenses.py{' --desktop' if desktop else ''}", file=sys.stderr)
            sys.exit(1)
        return
    open(target, "w", encoding="utf-8").write(text)
    print(f"{len(lines)} packages, {len(sources)} sources (licenses/third-party), {len(used)} licences")


if __name__ == "__main__":
    main()
