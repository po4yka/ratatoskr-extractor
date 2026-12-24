# HTML candidate selection

How one parsed page gives several candidates and one repeatable decision.

## Strategies

Three strategies read the same DOM. None of them fetches, parses or renders again.

| Strategy, in tie order | What it takes |
|---|---|
| `semantic` | the first `article` with blocks, otherwise the first such `main` |
| `readability` | the container with the most text after links and boilerplate are subtracted |
| `density` | the container with the most such text per element |

Text inside `aside`, `footer`, `form`, `header` and `nav` counts as boilerplate.

Loose text, which `document-ir.md` defines, is in the document but counts nowhere in this page: not for the choice of a container and not for the score. A challenge page or a script shell is often a wall of text in `div` elements, and it must stay rejected. The text of every other block counts, and only paragraphs count for the paragraph distribution.

## Score

The evaluator version is `quality_v1`. The total is 0 to 1000 and is stored divided by 1000.

| Component | Maximum | Full value |
|---|---|---|
| text volume | 300 | 300 bytes of text |
| paragraph distribution | 200 | 4 paragraphs |
| share of text outside links | 200 | no link text |
| share of text outside boilerplate | 200 | no boilerplate |
| title agreement | 100 | a heading equals the title, letter case ignored |

- A candidate is accepted with at least 120 bytes of text (UTF-8) and a score of at least 350. The recorded reasons are `accepted`, `too_short` and `below_threshold`.
- The accepted candidate with the highest score wins. On equal scores the earlier strategy wins.
- The same evidence and evaluator version always give the same components, score, reasons and winner.
- When no candidate is accepted, the run fails with the class `quality` and no document event is published. `render-pipeline.md` says when a browser render is tried first.

Tests: `crates/document-ir/tests/blocks.rs`, `crates/document-ir/tests/candidates.rs`, `crates/document-ir/tests/quality.rs`.

## Stored decisions

- Every candidate is stored under its run with strategy, evaluator version, metrics, score, reasons and the selected marker. Exactly one is selected in a successful run, none in a rejected one.
- Candidates, the final run state, artifacts and outgoing messages commit in one transaction. A quality rejection commits all candidates, the failed state, the raw artifact and the failed operation report, and no Document IR artifact or document event.

Tests: `crates/eventing/tests/completion.rs`.

## Calibration

A change to a weight or a threshold must pass the committed synthetic corpus: a semantic article, a page heavy with boilerplate, malformed HTML and a login shell. Each case names the expected winner or the rejection, and a score range.

Tests: `crates/document-ir/tests/corpus.rs`.
