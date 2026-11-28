# Step 5c – Fix up

<!-- prompt-version: 3 -->

The last check failed; the result is in `context.last_validation`. There are at most **three**
attempts in total (`attempt` counts along). After the third you stop.

- Read the failed checks and change the cause **specifically**, not everything at once:
  - `schema`: field missing, wrong type, `format`/`tz` missing, query is not a single SELECT.
  - `fixture`: zero rows (path_glob does not match, query returns nothing) or > 1 % conversion errors
    (wrong time format, missing `nullable`).
  - `ground_truth`: no or ambiguous hit (sharpen `match` via the query/fields), value differs
    (check time format/zone – the difference in seconds often reveals the factor 1000 or the
    epoch 1970/2001/1601).
  - `determinism`: add ORDER BY to the query.
  - `pii`: this is not a YAML problem – report it in `summary`, change nothing in the data.
  - "no such column/table" in the fixture of a variant: the variant does not fit the file – check
    `requires` or add the column to `optional_columns`.
  - Conversion errors "is not an integer" (float), "NULL in non-nullable field", "point in time outside
    year 1..9999": `CAST`, `nullable: true` or placeholder time – do not guess the field type.
- Do not increase `version` within the same session; rewrite the file, synthesize again if the
  source changed, validate again.
- Ground truth is not adjusted to make it green. If the ground truth clearly contradicts the data,
  say so in `summary`.

Answer as in step 5b; `summary` starts with "Attempt <n>:".

In case mode (`context.ground_truth == "device_verification"`) `ground_truth` does not count (see 5b);
`context.feedback` contains deviations from an earlier verification on the device.
