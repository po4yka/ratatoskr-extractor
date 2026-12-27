# Feed reader

An internal route that reads one feed for Platform. Platform keeps the subscriptions and has no way to the internet; the extractor has safe retrieval. The route stores nothing and starts no extraction.

## Listener

- `POST /internal/feeds/read` on `api.bind`, by default `127.0.0.1:8102`. Only a loopback address with a non-zero port that is not `admin.bind` is accepted. The listener also has the routes of `library-removal.md`. No operator route is served there, and this route is not on the operator listener.
- The listener exists only when `api.feed_reader_service_secret` is set. The secret has at least 32 visible ASCII characters.
- The caller sends `Authorization: Bearer <secret>`. The credential is checked before the body is read.

## Request

A JSON object of at most 16 KiB with `url` and, from the last answer, `etag` and `last_modified`. Both validators are optional, hold at most 1024 bytes each and must be valid header values. An unknown field is refused.

| Status | `error` | When |
|---|---|---|
| 400 | `invalid_request` | The body is not such an object |
| 401 | `unauthorized` | The credential is missing or wrong |
| 413 | `request_too_large` | The body is above 16 KiB |
| 503 | `busy` | Four reads are in progress, a limit of `safe-fetch.md` is reached, or the process stops |

A request with the right credential and an empty body is a probe: it answers 400 `invalid_request` like any other wrong body, but it is neither logged nor counted.

## Answer

Every read that took place answers 200 with one `result`. A field without a value is absent.

- `feed`: `feed` with `url` (the address after redirects), `format` (`rss`, `atom`, `rdf` or `json`), `title`, `site_url` and `moved_permanently`; `validators` with `etag` and `last_modified`; `entries`; `truncated`; `skipped`; `refresh_hint_seconds`.
- `not_modified`: `validators` and `refresh_hint_seconds`. The server confirmed the validators of the request.
- `feeds_found`: `feeds`, each with `url`, `title` and `format`. The address is an ordinary web page that names at most 10 feeds by `<link rel="alternate">`. Only its first 100 such links are looked at. None of them is fetched.
- `failed`: `class`, and for `http_status` also `status` and `retry_after_seconds`.

The caller plans its next read with these fields:

- `moved_permanently` is true when the address was redirected and each redirect was a 301 or a 308. The caller can then store `feed.url` in place of its address.
- `refresh_hint_seconds` is the longest wait that the server or the feed asks for: `max-age` of `Cache-Control`, `ttl` of RSS, or `sy:updatePeriod` divided by `sy:updateFrequency`. A `not_modified` has only the header. It is from 1 to 604800, and absent without a usable value.
- `retry_after_seconds` is `Retry-After`, given in seconds or as a date, from 0 to 604800. It is absent when the server sends none that can be read.

| `class` | Meaning | The next try can help |
|---|---|---|
| `url_invalid` | The address is not one that may be fetched | no |
| `address_denied` | The address, or that of a redirect, is not public or has only IPv6 | no |
| `not_a_feed` | The document is no feed and names none | no |
| `unsafe_document` | The document declares entities or nests deeper than 256 elements | no |
| `too_large` | The body is above 8 MiB, on the wire or decoded | no |
| `malformed` | The document starts as a feed and no entry can be read, or its content encoding is broken or unknown | yes |
| `dns`, `transport`, `timeout` | The server was not reached or did not answer in time | yes |
| `redirect` | A redirect has no usable target, loops, or is one of too many | yes |
| `http_status` | The final status is not a success | yes |

The route never returns the bytes of the document, so it cannot serve as a proxy.

## Retrieval

`SafeFetcher::read` fetches the address under the rules of `safe-fetch.md`: address policy at each hop, limits, retries, pacing. The pacing and the concurrency limits are the same ones that captures use. A read has the total time limit of a fetch, 30 seconds by default. When `Retry-After` names a later time than that, the read ends at once as `http_status`.

The validators go to every address on the way. A server compares them only with its own document, so they are of use only for the address that gave them. After a redirect to another document than last time, its server can confirm them by chance, mostly a `last_modified`, and answer `not_modified` for entries that the caller never saw. So a caller that changes the address of a feed sends the next read without validators.

## Entries

- `id` is 64 hexadecimal characters: a SHA-256 of the identifier that the feed gives. An entry without one is identified by its normalized link. When entries with different links share one identifier, the link counts too. A changed title or date does not change the `id`.
- `url` is absolute, `http` or `https`, at most 2048 bytes, and passes the syntax rules of `safe-url-routing.md`. No address of an entry is looked up. A relative link is resolved against `xml:base`, then the site address for RSS and the address of the document for the other formats. An RSS `guid` is the link when there is no other and it is not marked `isPermaLink="false"`.
- An entry without a usable link is left out and counted in `skipped`. A repeated `id` is left out and not counted.
- A title is plain text of at most 300 characters. Markup in it is removed.
- `published_at` and `updated_at` are RFC 3339 in UTC. A date that cannot be read is absent. The time of the read is never put in its place.
- An answer holds at most 200 entries in the order of the document. When a longer feed dates every entry, the newest stay; otherwise the first stay. `truncated` is then true.

## Documents

- RSS 0.9x and 2.0, Atom, RSS 1.0 and JSON Feed. The document decides, not its declared media type.
- A byte order mark decides the encoding. Without one, bytes that are valid UTF-8 are UTF-8, whatever name they carry. Then the `charset` of the response decides, then the XML declaration, then the fallback for web pages.
- The parser reads a stream of events and builds no tree. It never loads an external entity or a document type. A declaration of an entity refuses the document.
- A damaged or cut XML feed returns the entries that are complete, with `truncated` true. A feed whose root element is not closed counts as cut, also between two entries. What follows the root element is ignored. A cut JSON Feed is `malformed`.
- In a JSON Feed, a value of a wrong type counts as absent. An item that is no object is counted in `skipped`.
- A declared base (`xml:base`, or `<base>` of a web page) above 2048 bytes, as written or resolved, is ignored. The parser reads at most 10000 entries of one document.

## Privacy

The address of a feed says what a person follows. The log line of a read holds the outcome and the duration, and `ratatoskr_extractor_feed_reads_total` has the one label `outcome`. Neither holds an address, a host, a title or a validator.

Tests: `crates/feeds/tests/parse.rs`, `services/extractor/tests/feed_reader.rs`, `services/extractor/tests/boot.rs`, `crates/safe-fetch/src/read/tests.rs`.
