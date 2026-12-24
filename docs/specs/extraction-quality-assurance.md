# Extraction quality assurance

The offline evidence that protects extraction output and resource use. None of it needs a live network.

## Golden corpus

- `tools/corpus` holds licensed or synthetic inputs and their expected Document IR as canonical JSON. The cases are `html-semantic`, `html-windows-1251`, `pdf-direct`, `hacker-news`, `reddit` and `youtube-transcript`; together they cover every block kind.
- Verification only reads. When an output differs it fails with the case name, the expected and the actual document, and rewrites nothing. The same inputs always give the same bytes.
- `corpus-bless <case>` is the only way to regenerate an expectation. It rewrites that one case and leaves an ordinary diff for review.

Tests: `tools/corpus/tests/golden.rs`, `tools/corpus/tests/bless.rs`.

## Fuzzing

- Three targets start from committed seeds: `html_parser`, `pdf_extraction` and `url_classification`.
- CI runs each for 15 seconds with `tools/run-fuzz-smoke.sh` and fails on a sanitizer finding, a crash, a timeout or a saved crash artifact.

## Performance

- `tools/run-corpus-performance.sh --check` measures 100 passes over the corpus and compares them with `tools/corpus/performance/baseline.json`.
- Thresholds: at least 100 documents per second, a 95th percentile of at most 20000 microseconds, and at most 786432 KiB of resident memory, which is the 768 MiB `MemoryHigh` of the unit.
- A failure names the metric, the observed value and the allowed value.

Tests: `tools/corpus/tests/performance.rs`.

## Legacy shadow evidence

- The samples, the recorded legacy observations, the criteria and the report of `legacy-shadow-comparison.md` are committed beside the corpus.
- CI regenerates the report and fails when it differs from the committed one. The check does not overwrite the report; `shadow-report --output <path>` writes one for review.

Tests: `tools/corpus/tests/shadow.rs`.
