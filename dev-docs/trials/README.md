# Synthetic comparison, December 20, 2026

One AI reviewer preferred the Glimmer profile's answer in 13 pairs and rated 17 pairs tied. Both systems abstained on all five questions without evidence. The reviewer found two extracts supported by their citations but unhelpful. Task 10 asked for a wheel's speed and task 24 asked for the number of lanterns. In both cases the first passage omitted the answer and the second supplied it.

The [baseline](../../skullfeed/examples/extract_baseline.rs) ran at `5aefbfa29` on Apple Silicon. The `glimmer-mi300x` agent received one batch of questions and numbered passages. The first attempt timed out without a usable response. The [recorded answers](glimmer-answers.json) transcribe the second attempt. A separate `gpt-astra-high` reviewer received only the randomized pairs. The [decisions](trial-decisions.json) record that run's assignments and preferences. Style can reveal which answer is an extract.

The reviewer reported no unsupported claims or arithmetic errors. Independent calculation from the five fixture expressions gave 10, 40, 20, 63 and 80, matching the candidate's equations. The passages already include the totals. This pilot did not measure performance, record a weight digest, test an in-app runtime or qualify a phone model.

## Replay

From the repository root, use new output paths:

```sh
cargo run --offline --locked -q -p skullfeed --example extract_baseline > baseline.json
python3 tools/compare_trials.py baseline.json questions.json
python3 tools/compare_trials.py baseline.json review-run --responses dev-docs/trials/glimmer-answers.json
```

For another candidate, give it only `questions.json` and substitute its answer array for the recorded file. Give the reviewer only `review-run/review.json`. Ask for factual support, clarity, usefulness, language, arithmetic and a preference per pair. Count an abstention as appropriate when no passage is available. Compare decisions with `review-run/private-key.json` after review. Each run randomizes the assignments anew.

The tool checks the exact baseline bytes, output shape, citation indices, length and known spoiler strings. A citation index alone cannot establish factual support.
