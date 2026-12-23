# PDF extraction

Direct text extraction from PDF bytes, for a fetched URL and for a Telegram blob.

## Path

- A response whose effective media type is `application/pdf` takes this path. The URL is not fetched again.
- The verified bytes stay as the `raw_source` artifact with the media type `application/pdf`. A success has one selected candidate, `direct_pdf`, a `document_ir` artifact, the document fact and a succeeded report.
- Each page with text becomes one paragraph, in page order. The title comes from the PDF metadata, and no language is set. Candidate quality uses the same evaluator as HTML.
- The same bytes always give the same blocks, provenance and digest.
- Parsing runs outside the async runtime. Embedded active content is never executed.

Tests: `crates/pdf/tests/extract.rs`, `crates/pdf/tests/determinism.rs`, `services/extractor/tests/pdf_pipeline.rs`.

## Limits and failures

Defaults: `pdf.max_input_bytes` 50 MiB, `pdf.max_pages` 1000, `pdf.max_text_bytes` 8 MiB.

| Case | Failure class |
|---|---|
| a limit is exceeded, the structure is broken, or the parser panics | `parse` |
| a password is required | `pdf_encrypted` |
| no usable text on any page, as in a scan | `pdf_no_text_layer` |

- A limit is enforced before any document or completion event exists.
- A parser panic is contained at the extraction boundary and never stops the worker.
- The only password tried is the empty one. The extractor never guesses a password and never strips encryption in another way.
- A PDF without a text layer stores its rejected candidate and the raw artifact, with no selected candidate and no document event. OCR is out of scope, and this outcome never starts a browser render.

Tests: `crates/pdf/tests/failures.rs`, `services/extractor/tests/pdf_pipeline.rs`.
