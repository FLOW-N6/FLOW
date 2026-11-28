import { useEffect, useState } from "react";
import { t } from "../i18n";
import { AnalyseView } from "./Analyse";
import { ToolFrame } from "./Tool";
import { launcher, type LauncherStatus } from "./api";

/** Entry point of FLOW Identify (internal package name: analyse). */
export function AnalyseApp() {
  const [st, setSt] = useState<LauncherStatus | null>(null);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    launcher
      .status()
      .then(setSt)
      .catch((e: Error) => setErr(e.message));
  }, []);

  return (
    <ToolFrame ffmpeg={false} title="FLOW Identify" sub={t("Explore artifacts – network only to the model")}>
      <section className="reports-builder wb-launch__pane tl">
        {st ? <AnalyseView st={st} active /> : null}
        {err ? <p className="wb-error">{err}</p> : null}
      </section>
    </ToolFrame>
  );
}
