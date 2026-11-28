// Entry of a case server in the browser (ADR 0079): sign in, then the cases this person may open.
// A case opens under `/c/<handle>/` with the same FLOW Explore as on a single computer.

import { useEffect, useState } from "react";
import { Icon } from "../icons";
import { Busy } from "../components/Busy";
import { formatCount } from "../format";
import { t, tn } from "../i18n";
import { Frame } from "./Frame";
import { server, type ServerCase, type ServerUser } from "./api";

let current: ServerUser | null = null;
let viewOnly = false;

/** The case of this page is shared for viewing only. */
export function serverViewOnly(): boolean {
  return viewOnly;
}

export function setServerViewOnly(v: boolean) {
  viewOnly = v;
}

/** Who is signed in, when this page comes from a case server. */
export function serverUser(): ServerUser | null {
  return current;
}

export function setServerUser(u: ServerUser | null) {
  current = u;
}

/** Ends the session and returns to the sign-in page. */
export function signOut() {
  void server
    .logout()
    .catch(() => undefined)
    .then(() => window.location.assign("/"));
}

export function Login({ onDone }: { onDone: () => void }) {
  const [user, setUser] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  const submit = async (e: Event) => {
    e.preventDefault();
    setBusy(true);
    setErr(null);
    try {
      await server.login(user, password);
      onDone();
    } catch (e) {
      setErr((e as Error).message);
      setPassword("");
      setBusy(false);
    }
  };

  return (
    <Frame title="FLOW" sub={t("Sign in to open cases")}>
      <section className="reports-builder wb-launch__pane">
        <form className="reports-builder__scroll wb-login" onSubmit={(e) => void submit(e)}>
          <header className="reports-builder__head">
            <h3>{t("Sign in")}</h3>
            <p>{t("Use the account of your organisation.")}</p>
          </header>
          <label className="wb-inline-label">
            {t("Sign-in name")}
            <input className="wb-input" name="username" autoComplete="username" autoFocus value={user} disabled={busy} onInput={(e) => setUser((e.target as HTMLInputElement).value)} />
          </label>
          <label className="wb-inline-label">
            {t("Password")}
            <input className="wb-input" type="password" name="password" autoComplete="current-password" value={password} disabled={busy} onInput={(e) => setPassword((e.target as HTMLInputElement).value)} />
          </label>
          {err ? (
            <p className="wb-error" role="alert">
              {err}
            </p>
          ) : null}
          <div className="wb-row">
            <button type="submit" className="ui-button ui-button--primary ui-button--md" disabled={busy || !user.trim() || !password}>
              {t("Sign in")}
            </button>
          </div>
        </form>
      </section>
    </Frame>
  );
}

/** The cases of this server the signed-in person may open. */
export function ServerStart({ user, name }: { user: ServerUser; name: string }) {
  const [cases, setCases] = useState<ServerCase[] | null>(null);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    server
      .cases()
      .then((r) => setCases(r.cases))
      .catch((e: Error) => setErr(e.message));
  }, []);

  return (
    <Frame title="FLOW" sub={name}>
      <section className="reports-builder wb-launch__pane">
        <div className="reports-builder__scroll">
          <header className="reports-builder__head">
            <h3>{t("Cases")}</h3>
            <p>{t("Signed in as {name}.", { name: user.name || user.login })}</p>
          </header>
          {err ? <p className="wb-error">{err}</p> : null}
          {cases === null && !err ? <Busy variant="inline" /> : null}
          {cases && !cases.length ? <p className="reports-hint">{t("No case is shared with you yet. Ask the administrator of this server.")}</p> : null}
          {cases?.length ? (
            <ul className="reports-job-list">
              {cases.map((c) => (
                <li key={c.handle} className="reports-job">
                  <a className="wb-recent" href={c.url} aria-disabled={c.missing ? "true" : undefined}>
                    <span className="wb-recent__icon" aria-hidden="true">
                      <Icon name="case" size={18} />
                    </span>
                    <span className="wb-recent__main">
                      <strong>{c.name}</strong>
                      <span className="reports-job__meta">
                        {c.reference ? `${c.reference} · ` : null}
                        {c.exhibits != null ? tn(c.exhibits, "1 exhibit", "{n} exhibits", { n: formatCount(c.exhibits) }) : null}
                        {c.missing ? t("not found · ") : null}
                      </span>
                    </span>
                  </a>
                </li>
              ))}
            </ul>
          ) : null}
        </div>
        <footer className="reports-builder__footer">
          <div className="reports-builder__summary" />
          <button type="button" className="ui-button ui-button--md" onClick={signOut}>
            {t("Sign out")}
          </button>
        </footer>
      </section>
    </Frame>
  );
}
