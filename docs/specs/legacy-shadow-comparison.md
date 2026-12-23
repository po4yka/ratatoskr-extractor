# Legacy shadow comparison

Offline evidence for switching one source class from the old monolith to the extractor. The owner reads the report in `tools/corpus/shadow/report.md`.

## Samples

- `tools/corpus/shadow/cases.json` pins the revision of the read-only legacy archive. Each sample has one source class, the original address, the recorded legacy result, and the corpus case that supplies the current input.
- A sample without a current extraction path is recorded as unsupported. It is never turned into an empty success, and it keeps its class from being approved.
- The comparison gives one result for every sample. It uses no network and changes no source, observation or expectation.

## Verdicts

Each class is judged alone. The report gives the legacy and current success rates, the content overlap of samples that succeed on both sides, and the number of blocks by kind.

Overlap is the share of distinct legacy words that the current text also has, letter case ignored.

| Class | Minimum overlap |
|---|---|
| `web_article` | 0.90 |
| `youtube_transcript` | 0.95 |
| `x_post` | 1.00 |

- `approve`: the current success rate is not below the legacy rate, every shared success reaches the minimum, and no sample succeeds only on the legacy side.
- `hold`: one of these fails. The report names the criterion or the sample with its value.
- `insufficient-evidence`: the class has no legacy success to compare with.

## Not a switch

- Running the comparison changes no routing, enables no class, does not call the legacy system, and writes to no database, bus or external service. Its only output is the report, to a file or to standard output.
- The report itself says that the owner's approval and a separate cutover change are necessary before any traffic moves.

Tests: `tools/corpus/tests/shadow.rs`.
