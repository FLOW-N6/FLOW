// ADR 0060: if FLOW Identify has attached new descriptions to the case (round `pending`), verification
// on the device starts by itself when the case is opened – as a dialog. „Later“ postpones it for
// this page load; the button in the bar remains.
import { useEffect, useRef, useState } from "react";
import { t } from "../i18n";
import { useApp } from "../state";
import { contrib, requestVerificationSource, type Round } from "../verify/contrib";

let dismissed = false;

export function ContribPrompt() {
  const { meta, readOnly, setView } = useApp();
  const [round, setRound] = useState<Round | null>(null);
  const first = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (meta.mode !== "server" || readOnly || dismissed) return;
    let alive = true;
    contrib
      .rounds()
      .then((r) => {
        if (!alive || dismissed) return;
        const next = r.rounds.find((x) => x.needsVerification && x.source);
        if (next) setRound(next);
      })
      // Older server or no case folder: no dialog.
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, [meta.mode, readOnly]);

  useEffect(() => {
    if (round) first.current?.focus();
  }, [round]);

  if (!round) return null;
  const later = () => {
    dismissed = true;
    setRound(null);
  };
  const now = () => {
    dismissed = true;
    if (round.source) requestVerificationSource(round.source);
    setRound(null);
    setView("verify");
  };
  const resume = round.session?.status === "open";
  return (
    <div className="wb-shortcuts-backdrop" onMouseDown={(e) => e.target === e.currentTarget && later()} onKeyDown={(e) => e.key === "Escape" && later()}>
      <div className="wb-shortcuts contrib-prompt" role="dialog" aria-modal="true" aria-labelledby="contrib-prompt-title">
        <h3 id="contrib-prompt-title">{t("Verify new descriptions")}</h3>
        <p>{t("FLOW Identify created new descriptions for {package} (round {n}). Please verify them on the device before they are shared.", { package: round.package, n: round.round })}</p>
        <p className="verify-muted">{t("Only the new descriptions are checked; the existing case file stays unchanged.")}</p>
        <div className="verify-actions contrib-prompt__actions">
          <button ref={first} type="button" className="ui-button ui-button--primary ui-button--md" onClick={now}>
            {resume ? t("Continue verification") : t("Verify now")}
          </button>
          <button type="button" className="ui-button ui-button--ghost ui-button--md" onClick={later}>
            {t("Later")}
          </button>
        </div>
      </div>
    </div>
  );
}
