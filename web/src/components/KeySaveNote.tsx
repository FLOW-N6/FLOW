// The note below "Save key on this computer" (ADR 0077), shared by FLOW Identify and the agent
// search: where a saved API key goes and what that means. Saving is never silent.

import { t } from "../i18n";

/** Where a saved key goes: the key store of the system, an unencrypted file, or nowhere. */
export type KeyStoreKind = "os" | "file" | "none";

function storeName(platform: string): string {
  return platform === "windows" ? t("Windows Credential Manager") : platform === "macos" ? t("macOS Keychain") : t("key ring of this system (Secret Service)");
}

/** `unattended`: keys of services that run without the user (AI services) are always saved, there is no "this session only". */
export function KeySaveNote({ store, platform, saving, unattended }: { store: KeyStoreKind; platform: string; saving: boolean; unattended?: boolean }) {
  if (unattended && store === "none") return <span className="reports-hint">{t("Keys cannot be saved here: portable mode on a computer without a system key store. Use a service that needs no key.")}</span>;
  if (unattended && !saving) return null;
  if (store === "none") return <span className="reports-hint">{t("Keys cannot be saved here: portable mode on a computer without a system key store. The key stays in the memory of this session.")}</span>;
  if (!saving) return <span className="reports-hint">{t("Not saved, the key stays in the memory of this session and is asked for again after a restart.")}</span>;
  return store === "file" ? (
    <p className="tl-note tl-note--warn key-save-note" role="alert">
      <span>
        <strong>{t("Warning: the key is saved unencrypted.")}</strong>
        <br />
        {t("This computer offers no system key store. The key is written as plain text to the file keys.json in your user profile. Anyone with access to your account or to a backup of it can read the key and use the model at your expense. Do not save keys on a computer or account that several people share.")}
      </span>
    </p>
  ) : (
    <p className="tl-note tl-note--warn key-save-note" role="status">
      <span>
        <strong>{t("Warning: the key is saved in the {store} of your user account.", { store: storeName(platform) })}</strong>
        <br />
        {t("It is protected by your login and lies in no file of FLOW. Programs running under your account can still read it, and whoever has the key can use the model at your expense. Do not save keys on an account that several people share.")}
      </span>
    </p>
  );
}
