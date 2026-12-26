import { useState } from "react";
import { formatBytes } from "../format";
import { t } from "../i18n";
import type { EncryptedVolume } from "./api";
import { useForget } from "./area";
import { ts } from "../i18n/server";

// Encrypted volumes (ADR 0023): display and key input, shared by the Imager and
// Processing. The keys stay in the page's memory and only go to the server with the
// request; they are never stored.

type Kind = "password" | "recovery" | "keyfile" | "key";

function kindsFor(v: EncryptedVolume): Array<{ id: Kind; label: () => string }> {
  const bitlocker = v.scheme === "bitlocker";
  return [
    { id: "password", label: () => t("Password") },
    ...(bitlocker ? [{ id: "recovery" as Kind, label: () => t("Recovery key") }] : []),
    { id: "keyfile", label: () => (bitlocker ? t("Startup key (.BEK)") : t("Key file")) },
    { id: "key", label: () => (bitlocker ? t("FVEK (hex)") : t("Master key (hex)")) }
  ];
}

export function kindLabel(k: string): string {
  const [head, ...rest] = k.split(" ");
  const l =
    ({
      password: t("Password"),
      recovery: t("Recovery key"),
      keyfile: t("Key file"),
      "startup-key": t("Startup key (.BEK)"),
      "volume-key": t("Volume key"),
      "clear-key": t("suspended protection"),
      tpm: "TPM",
      "tpm-pin": "TPM + PIN"
    } as Record<string, string>)[head] ?? head;
  return [l, ...rest].join(" ");
}

interface Entry {
  kind: Kind;
  value: string;
}

/** From the inputs, the data for the server: `p1=password:…`. */
export function unlockSpecs(entries: Record<string, Entry>): string[] {
  return Object.entries(entries)
    .filter(([, e]) => e.value.trim())
    .map(([loc, e]) => `${loc}=${e.kind === "keyfile" ? "keyfile" : e.kind}:${e.kind === "password" ? e.value : e.value.trim()}`);
}

/**
 * List of encrypted volumes with an input per blocked volume. `onUnlock` gets all
 * data and checks it (re-detect); `checking` shows that.
 */
export function UnlockPanel({ volumes, checking, onUnlock }: { volumes: EncryptedVolume[]; checking: boolean; onUnlock: (specs: string[]) => void }) {
  const [entries, setEntries] = useState<Record<string, Entry>>({});
  const [show, setShow] = useState(false);
  useForget(() => setEntries({}));
  if (!volumes.length) return null;
  const set = (loc: string, e: Partial<Entry>) => setEntries((prev) => ({ ...prev, [loc]: { ...(prev[loc] ?? { kind: "password", value: "" }), ...e } }));
  const locked = volumes.filter((v) => !v.unlocked && v.supported);
  const any = Object.values(entries).some((e) => e.value.trim());
  return (
    <div className="un-panel">
      {volumes.map((v) => {
        const e = entries[v.location] ?? { kind: "password", value: "" };
        return (
          <div key={v.location} className={v.unlocked ? "un-vol un-vol--open" : "un-vol"}>
            <div className="un-vol__head">
              <strong>{v.name}</strong>
              <span>{v.location === "whole" ? t("whole device") : t("Partition {n}", { n: v.location.replace(/^p/, "") })}</span>
              <span className="reports-hint">{formatBytes(v.len)}</span>
              {v.cipher ? <span className="reports-hint">{v.cipher}</span> : null}
              <span className={v.unlocked ? "wb-badge wb-badge--ok" : v.supported ? "wb-badge hx3-badge--warn" : "wb-badge"}>
                {v.unlocked ? t("unlocked ({how})", { how: kindLabel(v.unlockedWith ?? "") }) : v.supported ? t("locked") : t("not supported")}
              </span>
            </div>
            {v.protectors.length ? <p className="reports-hint un-vol__prot">{t("Protectors: {list}", { list: v.protectors.map(kindLabel).join(", ") })}</p> : null}
            {!v.unlocked && v.supported ? (
              <div className="un-vol__input">
                <select className="wb-input un-kind" aria-label={t("Key type")} value={e.kind} onChange={(ev) => set(v.location, { kind: ev.currentTarget.value as Kind, value: "" })}>
                  {kindsFor(v).map((k) => (
                    <option key={k.id} value={k.id}>
                      {k.label()}
                    </option>
                  ))}
                </select>
                <input
                  className="wb-input un-value"
                  // Preact 11 types the input props per `type`; a value that switches needs the cast.
                  type={(e.kind === "password" && !show ? "password" : "text") as "text"}
                  aria-label={t("Key")}
                  placeholder={e.kind === "recovery" ? "000000-000000-000000-000000-000000-000000-000000-000000" : e.kind === "keyfile" ? t("Path of the file") : e.kind === "key" ? t("Hex") : t("Password")}
                  autoComplete="off"
                  spellcheck={false}
                  value={e.value}
                  onInput={(ev) => set(v.location, { value: (ev.target as HTMLInputElement).value })}
                  onKeyDown={(ev) => {
                    if (ev.key === "Enter" && any && !checking) onUnlock(unlockSpecs(entries));
                  }}
                />
                {e.kind === "password" ? (
                  <label className="reports-check un-show">
                    <input type="checkbox" checked={show} onChange={(ev) => setShow(ev.currentTarget.checked)} /> {t("show")}
                  </label>
                ) : null}
              </div>
            ) : null}
            {!v.unlocked && v.error && (entries[v.location]?.value || !v.supported) ? <p className="reports-hint wb-hint--warn">{v.error.includes("passt nicht") || v.error.includes("does not match") ? t("The key does not match.") : ts(v.error)}</p> : null}
          </div>
        );
      })}
      {locked.length ? (
        <div className="im-row">
          <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={!any || checking} onClick={() => onUnlock(unlockSpecs(entries))}>
            {checking ? t("Checking …") : t("Unlock")}
          </button>
          <span className="reports-hint">{t("Keys are not stored.")}</span>
        </div>
      ) : null}
    </div>
  );
}
