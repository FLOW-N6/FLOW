// One-line notice when no installed font covers the script of the UI language (decision
// uiglobal F11, `fontCheck.ts`). In English on purpose: a translated notice would show as the very
// boxes it explains. Closed with ×, for the rest of the browser session.
import { useEffect, useState } from "react";
import { LANGS, useLang } from "../i18n";
import { uncoveredForLang } from "../fontCheck";

const DISMISS_KEY = "flown6.fontNotice";

function dismissedFor(): string | null {
  try {
    return sessionStorage.getItem(DISMISS_KEY);
  } catch {
    return null;
  }
}

/** English name of a language ("Japanese"), for a notice the user can read without the font. */
function englishName(code: string): string {
  try {
    return new Intl.DisplayNames(["en"], { type: "language" }).of(code) ?? code;
  } catch {
    return code;
  }
}

export function FontNotice() {
  const lang = useLang();
  const [missing, setMissing] = useState<string[]>([]);
  const [dismissed, setDismissed] = useState(dismissedFor);
  useEffect(() => {
    let alive = true;
    // After the page fonts are loaded: before, the fallback font would be measured.
    const fonts = (document as Document & { fonts?: { ready: Promise<unknown> } }).fonts;
    void (fonts?.ready ?? Promise.resolve()).then(() => alive && setMissing(uncoveredForLang(LANGS.find((l) => l.code === lang)?.label ?? "")));
    return () => {
      alive = false;
    };
  }, [lang]);
  if (!missing.length || dismissed === lang) return null;
  const close = () => {
    try {
      sessionStorage.setItem(DISMISS_KEY, lang);
    } catch {
      // closed until the page is reloaded
    }
    setDismissed(lang);
  };
  return (
    <div className="font-notice" role="status" lang="en" dir="ltr" data-missing={missing.join("")}>
      <span>
        No font for {englishName(lang)} is installed on this computer, so its letters show as empty boxes. Install a font for this script (for example from the Noto family) and reload the page; PDF reports need it too.
      </span>
      <button type="button" className="font-notice__close" aria-label="Close" onClick={close}>
        ×
      </button>
    </div>
  );
}
