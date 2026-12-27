# YouTube transcripts

How a YouTube URL becomes a document made from its captions, and how the video can be archived.

## Video identity

- These forms give the same eleven-character id (letters, digits, `-`, `_`) and the canonical address `https://www.youtube.com/watch?v=<id>`: `watch?v=`, `/shorts/`, `/live/`, `/embed/`, `/v/`, and a `youtu.be` link. The hosts are `youtube.com` with its subdomains (`music.youtube.com`, `m.youtube.com`), `youtu.be` and `youtube-nocookie.com`.
- Sharing parameters are left out of the canonical address. The captured URL is kept on the run.
- A URL without a valid id, such as a playlist, makes no transcript request. It takes one HTML attempt, and the class `youtube_no_video_id` is recorded.

Tests: `crates/youtube/tests/mapping.rs`.

## Requests

- The canonical watch page is fetched once. When a caption track is selected, its timed-text document is fetched once. Both go through `safe-fetch.md`, and both payloads stay as raw artifacts. The second request is necessary because the track address exists only inside the page.
- The tracks are read from `captions.playerCaptionsTracklistRenderer.captionTracks` of the `ytInitialPlayerResponse` object in the page. A track of the kind `asr` is a generated one. A page without that list has no track.
- A track address is used only when it is HTTPS on one of the hosts above. Any other track is treated as absent and is never requested.

Tests: `services/extractor/tests/youtube_transcripts.rs`, `crates/youtube/tests/player.rs`.

## Track selection

- `youtube.transcript.languages` is an ordered list with at least one entry; the default is `["en"]`. The first language with a track wins, even when a later language has a manual track and this one does not.
- Within a language a manual track is preferred to a generated one.

## Conversion

- The strategy is `youtube_transcript`. Each caption segment is one paragraph, in order. Above 2000 blocks, consecutive segments are merged in a fixed way.
- Other limits: 8000 segments, 2000 characters in a segment, and `parser.max_input_bytes` for the page and for the track. Nothing is cut silently.
- XML and JSON3 timed text are both read.
- The document language is the language of the track. A transcript is always selected; its quality score is only recorded.
- The same input always gives the same document and digest.

Tests: `crates/youtube/tests/convert.rs`, `crates/youtube/tests/timedtext.rs`.

## Timing

- The published document has plain paragraphs and no timing fields.
- A `diagnostics` artifact holds the start and end in milliseconds of each block, the strategy, language, title, channel, duration and segment count, and the archival outcome. With the raw timed text it allows reprocessing without the network.

## Failures

| Case | Outcome |
|---|---|
| the page has no usable player response, or is not HTML | `youtube_player_schema` is recorded, then one HTML attempt |
| no usable caption track | quality rejection `youtube_no_transcript` |
| tracks exist, none in a configured language | quality rejection `youtube_no_language_match` |
| a size limit is crossed, or the timed text cannot be parsed | `parse` |
| the page or the track cannot be retrieved | `fetch` |

The transcript flow is never repeated by itself after one of these.

## Media archive

- Archiving is off by default, and while it is off no download process ever starts. When it is on, it runs only after the document is committed, and no archive failure changes the successful run.
- A process archives one item at a time. A video that already has an unexpired archive is skipped, also when two runs of it are in progress.
- `yt-dlp` runs with an empty environment, fixed arguments, only IPv4 and no playlist. It resolves names and follows redirects itself, so the address policy of [URL routing](safe-url-routing.md) does not cover it. It is killed at the timeout (900 s) and limited to a height of 1080.
- One item may have 2 GiB. The size is checked after the download and again while the file is copied into the store; an oversized item leaves no artifact and no row.
- All unexpired archives together may have 8 GiB, a limit not below the item limit. An exhausted total skips the download. The total is checked again under a database lock when the item is recorded. An item that this check refuses gets no row, and its bytes are erased by the next sweep. The same happens when the user [removes the document](library-removal.md) during the download.
- The recorded outcome is `disabled`, `skipped_duplicate`, `skipped_budget`, `stored`, `failed` or `error`. An oversized item is recorded as `skipped_budget`.
- The stored record has only `BlobRef` fields and an expiry, never a path. The media type is `video/mp4`.
- Retention is 24 hours. An expired archive stops counting against the total at once.
- A sweep at the start of the process and every 10 minutes deletes the rows of the expired archives, and then their files. A file that another row names stays. Files are erased only while no run works, so a sweep that meets a run leaves them to the next one.

Tests: `services/extractor/tests/youtube_media.rs`.
