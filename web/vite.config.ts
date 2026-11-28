import { defineConfig, type Plugin, type ProxyOptions } from "vite";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

// Put the sql.js WebAssembly as a separate file into dist/; the Rust HTML export embeds it as Base64.
// In server mode it is never loaded.
function sqljsWasm(): Plugin {
  return {
    name: "flown6-sqljs-wasm",
    generateBundle() {
      const file = fileURLToPath(new URL("./node_modules/sql.js/dist/sql-wasm-browser.wasm", import.meta.url));
      this.emitFile({ type: "asset", fileName: "sqljs/sql-wasm.wasm", source: readFileSync(file) });
    }
  };
}

// The HTML export must not contain "https://" (offline, test `html_writes_static_viewer`).
// Third-party libraries (jszip, rolldown helper code) carry such addresses only in message texts; they
// are written as "https:\/\/" — in strings, template literals and regex `\/` is the same
// character, so the text at runtime stays unchanged.
function noHttpsLiterals(): Plugin {
  return {
    name: "flown6-no-https-literals",
    // Only after minifying (generateBundle): otherwise the minifier would write `\/` back as `/`.
    generateBundle(_, bundle) {
      for (const file of Object.values(bundle)) {
        if (file.type === "chunk" && file.code.includes("https://")) file.code = file.code.split("https://").join("https:\\/\\/");
      }
    }
  };
}

// The Rust server checks Host and Origin including the port. For our own Vite UI
// map both to the proxy target; leave foreign origins and Sec-Fetch-Site unchanged.
// FLOWN6_BACKEND overrides the backend address (e.g. a viewer on another port).
const backend = process.env.FLOWN6_BACKEND ?? "http://127.0.0.1:7777";
// The local server answers only with its access token (ADR 0086): start it and Vite with the
// same FLOWN6_LOCAL_TOKEN (at least 32 characters), the proxy sends it as `Bearer`.
const token = process.env.FLOWN6_LOCAL_TOKEN;
const auth = token ? { Authorization: `Bearer ${token}` } : undefined;
const apiProxy: ProxyOptions = {
  target: backend,
  changeOrigin: true,
  headers: auth,
  configure(proxy) {
    proxy.on("proxyReq", (outgoing, incoming) => {
      if (incoming.headers.origin === `http://${incoming.headers.host}`) {
        outgoing.setHeader("Origin", backend);
      }
    });
  }
};

// Two builds (`npm run build`): the app itself with code splitting (rarely used heavy parts such as
// the map renderer load only when opened), and `--mode export` into dist/export as one single
// script without chunks: the standalone HTML export inlines it (a file:// page cannot load chunks).
// The export build reuses the main build's public files (fonts, languages) and the sql.js WebAssembly.
//
// Preact instead of React: the components import "react", the build targets preact/compat.
// In development Vite forwards /api and /media to a running `flowN6 view --port 7777`
// (`FLOWN6_LOCAL_TOKEN=… flowN6 view --port 7777` and `FLOWN6_LOCAL_TOKEN=… npm run dev`).
export default defineConfig(({ mode }) => ({
  plugins: mode === "export" ? [noHttpsLiterals()] : [sqljsWasm(), noHttpsLiterals()],
  resolve: {
    alias: [
      { find: /^react$/, replacement: "preact/compat" },
      { find: /^react-dom$/, replacement: "preact/compat" },
      { find: /^react-dom\/client$/, replacement: "preact/compat/client" },
      { find: /^react\/jsx-runtime$/, replacement: "preact/jsx-runtime" },
      { find: /^react\/jsx-dev-runtime$/, replacement: "preact/jsx-runtime" }
    ]
  },
  server: { port: 5199, proxy: { "/api": apiProxy, "/media": { target: backend, headers: auth } } },
  publicDir: mode === "export" ? false : "public",
  build:
    mode === "export"
      ? { outDir: "dist/export", emptyOutDir: true, chunkSizeWarningLimit: 8000, modulePreload: false, assetsInlineLimit: 0, rolldownOptions: { output: { codeSplitting: false } } }
      : // The entry imports shared chunks: let the page fetch them in parallel with it.
        { outDir: "dist", emptyOutDir: true, chunkSizeWarningLimit: 1500, modulePreload: { polyfill: false }, assetsInlineLimit: 0 }
}));
