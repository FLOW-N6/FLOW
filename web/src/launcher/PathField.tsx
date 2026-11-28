import { t } from "../i18n";

/** Path field with "Browse …" (opens the local server's FilePicker). */
export function PathField({ label, value, placeholder, onChange, onBrowse, disabled }: { label: string; value: string; placeholder?: string; onChange: (v: string) => void; onBrowse: () => void; disabled?: boolean }) {
  return (
    <div className="wb-path">
      <input
        className="wb-input"
        aria-label={label}
        placeholder={placeholder}
        value={value}
        disabled={disabled}
        spellcheck={false}
        onInput={(e) => onChange((e.target as HTMLInputElement).value)}
      />
      <button type="button" className="ui-button ui-button--md wb-button-secondary" disabled={disabled} onClick={onBrowse}>
        {t("Browse …")}
      </button>
    </div>
  );
}
