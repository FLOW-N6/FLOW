// List hits (list matching, ADR 0019) as small badges: list name, effect in the tooltip.

import { useMemo } from "react";
import type { ArtifactRow, ListHit } from "../adapter";
import type { TableColumn } from "./DataTable";
import { useApp } from "../state";
import { KIND_LABEL, POLICY_LABEL } from "../model";
import { t } from "../i18n";

export function ListHitChips({ ids }: { ids: number[] | undefined }) {
  const { lists } = useApp();
  if (!ids?.length) return null;
  return (
    <span className="wb-list-hits">
      {ids.map((id) => {
        const l = lists.find((x) => x.id === id);
        if (!l) return null;
        return (
          <span key={id} className={`wb-list-hit wb-list-hit--${l.policy}`} title={`${t("List matching")}: ${l.name} · ${KIND_LABEL(l.kind)} · ${POLICY_LABEL(l.policy)}`}>
            {l.name}
          </span>
        );
      })}
    </span>
  );
}

/** Column "Lists" while the case has lists. */
export function useListColumn(): TableColumn<ArtifactRow> | null {
  const { lists } = useApp();
  const any = lists.some((l) => l.hits > 0);
  // The same object between renders (per list state): tables measure their rows again when the columns change.
  return useMemo(
    () =>
      any
        ? {
            key: "lists",
            label: t("Lists"),
            width: 140,
            kind: "compact",
            display: true,
            value: (r) => (r.lists ?? []).map((id) => lists.find((l) => l.id === id)?.name ?? "").join(", "),
            render: (r) => <ListHitChips ids={r.lists} />
          }
        : null,
    [any, lists]
  );
}

/** Hits of a record in the detail view. */
export function ListHitDetails({ hits }: { hits: ListHit[] | undefined }) {
  if (!hits?.length) return null;
  return (
    <section className="viewer-card wb-list-hit-details" aria-label={t("List hits")}>
      <h4>{t("List hits")}</h4>
      <ul>
        {hits.map((h, i) => (
          <li key={`${h.listId}-${h.value}-${i}`}>
            <span className={`wb-list-hit wb-list-hit--${h.policy}`}>{h.name}</span>{" "}
            <span className="list-match__muted">
              {KIND_LABEL(h.kind)} · {POLICY_LABEL(h.policy)}
            </span>
            <div>
              <code title={h.value}>{h.value}</code>
              {h.label ? ` · ${h.label}` : ""}
              {h.category ? ` · ${t("Category {c}", { c: h.category })}` : ""}
              {h.distance !== null ? ` · ${t("PDQ distance {d}", { d: h.distance })}` : ""}
            </div>
          </li>
        ))}
      </ul>
    </section>
  );
}
