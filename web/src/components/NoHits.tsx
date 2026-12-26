import { t } from "../i18n";
import { useActiveFilters } from "./FilterPanel";

/**
 * A list without a hit, in place of its rows: says so, names what narrows it (search, filters of
 * the panel and `own`: column filters and period of the view) and offers to remove all of that. A blank
 * table would leave open whether nothing was found, is still loading or failed.
 */
export function NoHits({ title, own = [], onClearOwn }: { title?: string; own?: string[]; onClearOwn?: () => void }) {
  const { active, removeAll } = useActiveFilters();
  const parts = [...active.map((f) => `${f.label}: ${f.value}`), ...own];
  return (
    <div className="no-hits" role="status">
      <div className="no-hits__box">
        <strong>{title ?? t("No records match.")}</strong>
        {parts.length ? (
          <>
            <span className="no-hits__filters">{t("Filtered by: {filters}", { filters: parts.join(" · ") })}</span>
            <button
              type="button"
              className="ui-button ui-button--tonal"
              onClick={() => {
                if (active.length) removeAll();
                if (own.length) onClearOwn?.();
              }}
            >
              {t("Remove search and filters")}
            </button>
          </>
        ) : null}
      </div>
    </div>
  );
}
