# Thread titles

Generates thread titles for real thread shapes with the server's Codex title generator, then sets each new title against the old one for a blind review.

## Run

```sh
cd evals
pnpm thread-titles --model <codex model> --out runs/titles
pnpm thread-titles --model <codex model> --out runs/titles-new --baseline runs/titles/results.json
```

- The runner uses the Rust server’s title prompt and Codex adapter. It needs Cargo, a Codex executable on PATH, and a signed-in Codex home. The title input contains the conversation and attachment descriptions. It does not fetch linked pages. Record a fresh baseline if an older run used link metadata.
- `--case <id>` limits the run to one case. Repeat the flag for multiple cases.
- `--initial` titles from the first message only, as a new thread does.
- A run writes `results.json` (titles and latency), `review.json` (titles A and B in random order, with a rubric), and `answer-key.json`. Score `review.json` before you open `answer-key.json`.

## Add a case

Add an entry to `cases.ts` with an `id`, a `source`, the thread `messages`, the `previousTitle`, an optional `projectTitle`, optional `instructions` (the Thread title instructions setting), and a `rubric` that says what a good title names.
