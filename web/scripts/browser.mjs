// Browser and program paths for the test scripts, on Linux, macOS and Windows.
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

/** Installed Chrome/Chromium: `CHROME=…`, else the Playwright cache and the usual places. */
export function findChrome() {
  const win = [process.env.PROGRAMFILES, process.env["PROGRAMFILES(X86)"], process.env.LOCALAPPDATA].filter(Boolean);
  return [
    process.env.CHROME,
    join(homedir(), ".cache/ms-playwright/chromium-1248/chrome-linux64/chrome"),
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ...win.map((d) => join(d, "Google/Chrome/Application/chrome.exe")),
    ...win.map((d) => join(d, "Microsoft/Edge/Application/msedge.exe")),
  ]
    .filter(Boolean)
    .find((p) => existsSync(p));
}

/** File name of a built program (`flowN6` → `flowN6.exe` on Windows). */
export const exe = (path) => (process.platform === "win32" && !/\.exe$/i.test(path) ? `${path}.exe` : path);
