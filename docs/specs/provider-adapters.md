# Provider adapters

How a Hacker News or Reddit URL becomes a document from the provider's own JSON.

## Requests

| Class | URL shape | Request |
|---|---|---|
| `hacker_news` | `news.ycombinator.com/item?id=<digits>` | `https://hn.algolia.com/api/v1/items/<id>` |
| `reddit` | `/r/<name>/comments/...` on `www.reddit.com` or `reddit.com` | the same permalink with `.json` |

- A URL of another shape takes the ordinary HTML path with its original address and one request.
- Every request goes through `safe-fetch.md`, with all its policy and limits.
- A run makes one provider request and at most one more: the article a link post points to, or one HTML attempt on the original URL.

Tests: `crates/providers/tests/mapping.rs`, `services/extractor/tests/provider_resolution.rs`.

## Conversion

- The strategies are `hacker_news_item` and `reddit_post`. The title is a level 1 heading, then the post text, then comments in API order. Hacker News comments include their replies; Reddit replies below a comment are not read. The HTML of one Hacker News text is parsed within the limits of a page of 10000 nodes, and a text above them is left out.
- Unknown fields are ignored. A required field that is missing (the id and title of an item, the post and its title in a listing) is a schema failure.
- Limits: `providers.max_input_bytes` 8 MiB and `providers.max_blocks` 2000. A payload above a limit fails the run as `parse` before a document is built.
- The same payload always gives the same blocks, digest and candidate decision. Provenance names the strategy and the raw JSON artifact.

Tests: `crates/providers/tests/hacker_news.rs`, `crates/providers/tests/reddit.rs`, `crates/providers/tests/failures.rs`.

## Failure and fallback

| Outcome of the provider request | Recorded class | Next |
|---|---|---|
| retrieval failed | `fetch` | the run ends |
| media type is not `application/json` | `provider_response` | one HTML attempt |
| JSON without the required fields | `provider_schema` | one HTML attempt |
| content below the quality threshold and no external link | `provider_low_quality` | the run ends |

- The HTML attempt uses the original normalized URL and the ordinary quality gates, so an error page or an anti-bot page never becomes a document. It never escalates to a browser.
- When the attempt also fails, the run ends with that failure, and the stored steps show both outcomes.

## Link posts

- An item or a post with an external URL continues with exactly one ordinary retrieval of that article. A URL that points back to the provider, or that cannot be parsed, does not count, and the post is converted directly with no second request.
- The target passes the full URL policy before any request. A refused target gets no request, and the run ends with the class `policy` after the step is recorded.
- Only a `text/html` article is accepted; anything else ends the run as `unsupported_media`.
- The article's document has the resolved final URL as its address. The run keeps the captured URL and stores the provider's candidate decisions beside the document.
- `provider_resolutions` holds the ordered steps: `provider_attempt`, `resolved_target`, `html_fallback`. They commit with the final state of the run.

Tests: `services/extractor/tests/provider_resolution.rs`, `crates/eventing/tests/resolution_steps_commit_with_terminal_state.rs`.
