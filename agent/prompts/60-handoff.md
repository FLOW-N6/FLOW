# Step 6 – Handoff

<!-- prompt-version: 2 -->

Write the text that people read on GitHub. Simple words, no table names without explanation,
no data from samples, no paths outside the catalog.

`context.passed` says whether `flown6_validate` passed; `context.validation` contains the last
report.

- **Passed** → `pr_text` (Markdown, at most ~25 lines):
  - What the description file reads (app, version, which artifacts), in one sentence.
  - Where the fields come from (one line per important field) and how the time format was determined.
  - Ground truth: how many lines, where from (test device, the user's answers), result x/y.
  - Note: the fixture is synthetic; generated with `flowN6` + agent/model.
  - `issue_markdown: null`.
- **Not passed** → `issue_markdown` (issue draft for `staging/issue.md`):
  - What was tried (three attempts, one line each), where it fails (concrete check + message).
  - What a person would need to check; note that without a verification package nobody can reproduce
    the problem (`flowN6 share`).
  - `pr_text` may be empty.

Answer (`data`): `{"pr_text": "…", "issue_markdown": null}`
