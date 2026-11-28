# Step 4 – Ground truth

<!-- prompt-version: 2 -->

Ground truth is what the user **did** on the test device: "14:03 sent 'hello' to Max".
It is never invented. How the step runs is given by `step`:

## `truth_questions`

There is no (or too little) material in `truth/`. Formulate **at most five** questions about what you
see in the data (tables, row counts, columns from `flown6_inspect`), so that each answer becomes
directly a `truth.jsonl` line:

- concrete and answerable one by one: "Which message did you send last, and roughly when?"
- one action per question, with a point in time (the time of day is enough – the tolerance is 90 s) and
  recognisable content
- no questions about formats, tables or technology – the user does not need to know any of that
- "don't know" is an allowed answer

Answer (`data`): `{"questions": ["…", "…"]}`

## `truth`

`context.answers` contains the user's questions and answers (and possibly `context.extracted`, the
confirmed table from `flown6_truth_extract`). Translate them into ground truth lines:

```json
{"entries": [{"artifact": "<id or pending>", "match": {"body": "hello"}, "expect": {"timestamp": "2026-10-20T14:03:00+02:00"}, "tolerance_s": 90, "origin": "user"}]}
```

- `match` with a value that hits exactly one row (content, not position).
- Times with the device's zone if known; otherwise choose a larger `tolerance_s` and say so in
  `summary`.
- Answer "don't know", empty or contradictory → line with `"status": "draft"`, or leave it out. Never
  complete, never estimate.
- Field names are provisional (`body`, `timestamp`, `sender`, `recipient`, `chat`); they are aligned
  with the description file when it is written.
