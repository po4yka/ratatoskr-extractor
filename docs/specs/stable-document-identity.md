# Stable document identity

Which identifier a document gets. Every consumer of the document fact sees it.

- `document_id` is a pure function of the owner of the capture and the content digest. It is never minted per run.
- It is an RFC 9562 version 8 UUID: the first 16 bytes of a SHA-256 over a fixed domain string, the owner's UUID bytes and the lowercase hexadecimal digest, with the version and variant bits set.
- The same text for the same owner has the same identity by every route: the same blob captured twice, or one PDF sent once as a blob and once as a URL. Another text or another owner gives another identity.
- Two captures of the same text stay two operations. Each succeeds with its own event id and its own report, and both name the same `document:<id>` and the same `content_digest`.
- A claimed run carries the owner of the capture and no document identity. `extraction_runs.document_id` is set when the run succeeds, and only a [removal](library-removal.md) reads it.
- Every extraction path builds its document through one constructor, `assemble_document`, so no path can choose an identity.

`docs/specs/content-document-identity.md` of `ratatoskr-workspace` holds the rule shared by all repositories.

Tests: `crates/document-ir/tests/stable_identity.rs`, `services/extractor/tests/document_identity.rs`.
