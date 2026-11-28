import { useRef, useState, type ReactNode } from "react";
import { Icon, More } from "../icons";
import { Popover, useDismiss } from "./Annotations";
import { t, tn } from "../i18n";
import { zoneName } from "../format";

export function WorkspaceToolbar({ where, what, children, className }: { where: ReactNode; what: ReactNode; children?: ReactNode; className?: string }) {
  return (
    <div className={["workspace-toolbar toolbar", className].filter(Boolean).join(" ")} role="group" aria-label={t("Toolbar")}>
      <div className="workspace-toolbar__cluster toolbar__where">{where}</div>
      <div className="toolbar__what">
        {typeof what === "string" ? (
          <div className="workspace-toolbar__summary" title={what}>
            <span className="workspace-toolbar__summary-text">{what}</span>
          </div>
        ) : (
          what
        )}
      </div>
      <div className="workspace-toolbar__actions toolbar__do">{children}</div>
    </div>
  );
}

/** Status line at the foot of a table: what is loaded, what is selected, where it comes from and
 *  how it is sorted. Keeps the toolbar free for path and tools. */
export function TableStatus({ shown, total, text, title, selected, source, sort, filtered, onClearFiltered }: { shown: number; total: number; text: string; title?: string; selected?: string; source?: string; sort?: string; filtered?: string; onClearFiltered?: () => void }) {
  const share = total > 0 ? Math.min(100, Math.max(2, (shown / total) * 100)) : 0;
  return (
    <div className="table-status" role="status">
      <span className="table-status__count" title={title}>{text}</span>
      {filtered ? (
        // Column filters and the period act also while the filter row is hidden: always named here.
        <span className="table-status__filtered" title={filtered}>
          <span className="table-status__filtered-text">{filtered}</span>
          {onClearFiltered ? (
            <button type="button" className="table-status__clear" aria-label={t("Clear column filters and period")} title={t("Clear column filters and period")} onClick={onClearFiltered}>
              ×
            </button>
          ) : null}
        </span>
      ) : null}
      {total > shown ? (
        <span className="table-status__load" aria-hidden="true">
          <span style={{ width: `${share}%` }} />
        </span>
      ) : null}
      {selected ? <span className="table-status__selected">{selected}</span> : null}
      <span className="table-status__space" />
      {source ? <span title={source}>{source}</span> : null}
      {sort ? <span>{sort}</span> : null}
      <span className="table-status__zone">{t("All times in {zone}", { zone: zoneName() })}</span>
    </div>
  );
}

export function Breadcrumb({ trail, current }: { trail: Array<{ label: string; onClick?: () => void }>; current: string }) {
  return (
    <nav className="workspace-breadcrumb" aria-label={t("Path")}>
      <span className="workspace-breadcrumb__trail">
        {trail.map((item, i) => (
          <span key={i} style={{ display: "contents" }}>
            {i > 0 ? <span className="workspace-breadcrumb__sep">›</span> : null}
            {item.onClick ? (
              <button type="button" className="workspace-breadcrumb__item" title={item.label} onClick={item.onClick}>
                {item.label}
              </button>
            ) : (
              <span className="workspace-breadcrumb__item" title={item.label}>
                {item.label}
              </span>
            )}
          </span>
        ))}
      </span>
      <span className="workspace-breadcrumb__sep">›</span>
      <span className="workspace-breadcrumb__item workspace-breadcrumb__item--current" aria-current="page" title={current}>
        {current}
      </span>
    </nav>
  );
}

/** Shows or hides the filter row. `active`: column filters and period in effect; they keep
 *  filtering while the row is hidden, so the button carries their number. */
export function FilterToggle({ on, onToggle, active = 0 }: { on: boolean; onToggle: () => void; active?: number }) {
  const note = active > 0 ? ` · ${tn(active, "{n} filter active", "{n} filters active", { n: active })}` : "";
  return (
    <div className="toolbar__action" data-slot="filter">
      <button
        type="button"
        className={on || active > 0 ? "workspace-toolbar__icon workspace-toolbar__icon--active workspace-toolbar__icon--counted" : "workspace-toolbar__icon"}
        aria-label={t("Show or hide table filters (column filters and timeline)") + note}
        aria-pressed={on}
        title={t("Table filters: column filters and timeline") + note}
        onClick={onToggle}
      >
        <Icon name="filter" />
        {active > 0 ? (
          <span className="workspace-toolbar__count" aria-hidden="true">
            {active}
          </span>
        ) : null}
      </button>
    </div>
  );
}

export type ColumnChoice = { key: string; label: string; visible: boolean };

export function ColumnMenu({ columns, onToggle, onReset, changed }: { columns: ColumnChoice[]; onToggle: (key: string) => void; onReset: () => void; changed: boolean }) {
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const visibleCount = columns.filter((c) => c.visible).length;
  return (
    <div className="toolbar__action" data-slot="view">
      <div className="workspace-toolbar__control">
        <button
          ref={trigger}
          type="button"
          className="workspace-toolbar__icon"
          aria-label={t("Choose columns")}
          aria-haspopup="dialog"
          aria-expanded={anchor !== null}
          title={t("Show and hide columns")}
          onClick={(e) => setAnchor(anchor ? null : e.currentTarget.getBoundingClientRect())}
        >
          <Icon name="columns" />
        </button>
        {anchor ? (
          <Popover anchor={anchor} className="workspace-toolbar__popover column-menu" width={300} label={t("Columns")} role="dialog" trigger={trigger} onClose={() => setAnchor(null)}>
            <div className="column-menu__head">
              <strong>{t("Columns")}</strong>
              <button type="button" className="column-menu__reset" onClick={onReset} disabled={!changed}>
                {t("Reset")}
              </button>
            </div>
            <div className="column-menu__list">
              {columns.map((c) => (
                <div key={c.key} className="column-menu__item">
                  <label className="column-menu__row" title={c.label}>
                    <input type="checkbox" checked={c.visible} disabled={c.visible && visibleCount <= 1} onChange={() => onToggle(c.key)} />
                    <span className="column-menu__label">{c.label}</span>
                    <span className="column-menu__raw">{c.key}</span>
                  </label>
                </div>
              ))}
            </div>
          </Popover>
        ) : null}
      </div>
    </div>
  );
}

/** `extra`: further export variants below "As CSV" (e.g. with all duplicates, ADR 0072). */
export function ExportMenu({ onExport, label, extra }: { onExport: () => void; label?: string; extra?: Array<{ label: string; title?: string; onSelect: () => void }> }) {
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  return (
    <div className="toolbar__action" data-slot="export">
      <button
        ref={trigger}
        type="button"
        className="workspace-toolbar__icon"
        aria-label={t("Export table")}
        aria-haspopup="menu"
        aria-expanded={anchor !== null}
        title={t("Export table as CSV")}
        onClick={(e) => setAnchor(anchor ? null : e.currentTarget.getBoundingClientRect())}
      >
        <Icon name="download" />
      </button>
      {anchor ? (
        <Popover anchor={anchor} className="export-menu" width={260} label={t("Choose export format")} trigger={trigger} onClose={() => setAnchor(null)}>
          <div className="export-menu__title">{label ?? t("Export all filtered rows")}</div>
          <button
            type="button"
            className="export-menu__item"
            role="menuitem"
            onClick={() => {
              onExport();
              setAnchor(null);
            }}
          >
            <Icon name="download" />
            <span>{t("As CSV")}</span>
          </button>
          {(extra ?? []).map((x) => (
            <button
              key={x.label}
              type="button"
              className="export-menu__item"
              role="menuitem"
              title={x.title}
              onClick={() => {
                x.onSelect();
                setAnchor(null);
              }}
            >
              <Icon name="download" />
              <span>{x.label}</span>
            </button>
          ))}
          <div className="export-menu__note">{t("Semicolon-separated, UTF-8 — opens directly in Excel.")}</div>
        </Popover>
      ) : null}
    </div>
  );
}

export type MenuEntry = { kind: "heading"; label: string } | { kind: "item"; label: string; checked?: boolean; title?: string; disabled?: boolean; onSelect: () => void };

export function MoreMenu({ entries, label: labelProp, icon, slot = "more", onOpen }: { entries: MenuEntry[]; label?: string; icon?: ReactNode; slot?: string; onOpen?: () => void }) {
  const label = labelProp ?? t("More");
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useDismiss(ref, () => setOpen(false), open);
  return (
    <div className="toolbar__action" data-slot={slot}>
      <div className="workspace-toolbar__control" ref={ref}>
        <button type="button" className="workspace-toolbar__icon" aria-label={label} title={labelProp ?? t("More functions")} aria-haspopup="menu" aria-expanded={open} onClick={() => {
            if (!open) onOpen?.();
            setOpen(!open);
          }}>
          {icon ?? <More />}
        </button>
        {open ? (
          <div className="workspace-toolbar__popover toolbar-menu" role="menu" aria-label={label}>
            {entries.map((e, i) =>
              e.kind === "heading" ? (
                <div key={i} className="toolbar-menu__heading" role="presentation">
                  {e.label}
                </div>
              ) : (
                <button
                  key={i}
                  type="button"
                  className={e.checked ? "toolbar-menu__item toolbar-menu__item--on" : "toolbar-menu__item"}
                  role={e.checked === undefined ? "menuitem" : "menuitemcheckbox"}
                  aria-checked={e.checked}
                  aria-disabled={e.disabled || undefined}
                  title={e.title}
                  onClick={() => {
                    if (e.disabled) return;
                    e.onSelect();
                    setOpen(false);
                  }}
                >
                  <span className="toolbar-menu__mark">{e.checked ? "✓" : ""}</span>
                  <span className="toolbar-menu__label">{e.label}</span>
                </button>
              )
            )}
          </div>
        ) : null}
      </div>
    </div>
  );
}
