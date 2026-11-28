# Step 5b – Write the description file

<!-- prompt-version: 4 -->

Write **one** description file for the selected artifact and check it.

1. First read the package's findings (`flown6_findings`), if not done yet.
2. Write the YAML (schema quick reference in the system prompt). **Comment every field with its
   origin**: table.column and why the type/format was chosen, e.g.
   `timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc }   # messages.ts, range 1.76e12–1.77e12 → ms`.
   Required: `fixtures` and `ground_truth` point to `fixtures/<package>/<app-version>/<device-path>` and
   `truth/<package>/<app-version>/truth.jsonl`; `generated_by` names agent and model.
   **Older/newer app versions:** if only columns are missing, use `source.optional_columns: { table: [column, …] }`
   instead of a variant – missing columns read as NULL, a completely missing table as an empty table
   with these columns (good for `LEFT JOIN`s on newer tables). `variants` only if tables or
   logic differ (table renamed, data in another table). Each variant needs its own
   fixture (`fixtures/<package>/<app-version>/…`).
   **Keep `path_glob` narrow:** a glob like `databases/*.db` often hits neighbouring databases with other
   content (e.g. `crypto_db_<id>.db` next to `<id>.db`); choose a pattern that hits only the intended file.
   **Key (`key`) unique across all fixtures** of a description, otherwise the ground truth is ambiguous.
3. `flown6_write_description` with the YAML. The path follows from the `id`; it goes only to
   `staging/descriptions/`.
4. `flown6_synthesize_fixture` with source file, package and app version: builds the synthetic fixture
   and rewrites the ground truth to the generated values. The field names in the ground truth must fit
   `fields`; if something does not fit, correct the **description file**, not the ground truth.
5. `flown6_validate`. Read every message (schema, fixture run, ground truth match, determinism, PII).

Answer (`data`), even if the check fails:

```json
{"passed": true, "truth_matched": 5, "truth_total": 5}
```

`summary` is **one** line for the user, e.g. "Attempt 1: timestamp as unix_ms, ground truth 5/5".

## Analysis in a case (`context.ground_truth == "device_verification"`)

Here the ground truth only comes later, during verification on the device (ADR 0060). There is no
`private/truth.jsonl`; `flown6_synthesize_fixture` only builds the fixture. The `ground_truth` check
therefore fails and **does not count in this mode** – all other checks must pass.
Do not invent ground truth. `ground_truth:` still points to `truth/<package>/<app-version>/truth.jsonl`.

`context.feedback` (if present) lists deviations from the verification of an earlier round:
kind (`time`, `sender`, `direction`, `content`, `attachment`, `missing`, `count`, `other`), description
and field, never values. Fix the cause specifically, as described in step 5c (e.g. `time` → epoch,
factor 1000, time zone; `direction`/`sender` → which column carries the direction; `missing` → query,
`path_glob`, filter).
