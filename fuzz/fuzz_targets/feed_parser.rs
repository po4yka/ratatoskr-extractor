#![no_main]

use extractor_feeds::{FeedDocument, MAX_ENTRIES, MAX_LINKS, parse};
use libfuzzer_sys::fuzz_target;
use url::Url;

fuzz_target!(|data: &[u8]| {
    let Ok(address) = Url::parse("https://corpus.example/feed.xml") else {
        return;
    };
    match parse(data, None, &address) {
        Ok(FeedDocument::Feed(feed)) => {
            assert!(feed.entries.len() <= MAX_ENTRIES);
            for entry in feed.entries {
                assert!(entry.url.starts_with("http://") || entry.url.starts_with("https://"));
            }
        }
        Ok(FeedDocument::Links(links)) => assert!(!links.is_empty() && links.len() <= MAX_LINKS),
        Err(_) => {}
    }
});
