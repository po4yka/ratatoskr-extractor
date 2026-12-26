//! What a reader of feeds gets from good, broken and hostile documents.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "a test stops at the first document that is not read as it should be"
)]

use extractor_feeds::{
    Feed, FeedDocument, FeedError, FeedFormat, MAX_ENTRIES, MAX_LINKS, MAX_TITLE_CHARS, parse,
};
use url::Url;

fn repeated(count: usize, part: impl Fn(usize) -> String) -> String {
    (0..count).map(part).collect::<Vec<_>>().concat()
}

fn read(source: &str) -> Result<FeedDocument, FeedError> {
    read_bytes(source.as_bytes(), None)
}

fn read_bytes(source: &[u8], content_type: Option<&str>) -> Result<FeedDocument, FeedError> {
    let address = Url::parse("https://example.org/news/feed.xml").expect("a valid address");
    parse(source, content_type, &address)
}

fn feed(source: &str) -> Feed {
    match read(source) {
        Ok(FeedDocument::Feed(feed)) => feed,
        other => panic!("expected a feed, got {other:?}"),
    }
}

fn rss(items: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>News</title>\
         <link>https://example.org/</link>{items}</channel></rss>"
    )
}

fn urls(feed: &Feed) -> Vec<&str> {
    feed.entries
        .iter()
        .map(|entry| entry.url.as_str())
        .collect()
}

fn titles(feed: &Feed) -> Vec<Option<&str>> {
    feed.entries
        .iter()
        .map(|entry| entry.title.as_deref())
        .collect()
}

#[test]
fn rss_2_gives_the_feed_and_its_entries() {
    let feed = feed(
        r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom" xmlns:dc="http://purl.org/dc/elements/1.1/">
        <channel>
          <atom:link href="https://example.org/news/feed.xml" rel="self" type="application/rss+xml"/>
          <title> Example
             News </title>
          <image><title>Logo</title><link>https://example.org/logo</link></image>
          <link>https://example.org/news/</link>
          <item>
            <title>First &amp; best</title>
            <link>https://example.org/news/1</link>
            <guid isPermaLink="false">tag:1</guid>
            <pubDate>Tue, 10 Dec 2024 10:00:00 +0300</pubDate>
          </item>
          <item>
            <title><![CDATA[Second]]></title>
            <link>https://example.org/news/2</link>
            <dc:date>2024-12-09T08:30:00Z</dc:date>
          </item>
        </channel></rss>"#,
    );

    assert_eq!(feed.format, FeedFormat::Rss);
    assert_eq!(feed.title.as_deref(), Some("Example News"));
    assert_eq!(feed.site_url.as_deref(), Some("https://example.org/news/"));
    assert_eq!(
        urls(&feed),
        ["https://example.org/news/1", "https://example.org/news/2"]
    );
    assert_eq!(titles(&feed), [Some("First & best"), Some("Second")]);
    assert_eq!(
        feed.entries[0].published_at.as_deref(),
        Some("2024-12-10T07:00:00Z")
    );
    assert_eq!(
        feed.entries[1].published_at.as_deref(),
        Some("2024-12-09T08:30:00Z")
    );
    assert!(!feed.truncated);
    assert_eq!(feed.skipped, 0);
}

#[test]
fn atom_prefers_the_alternate_link_and_obeys_xml_base() {
    let feed = feed(
        r#"<feed xmlns="http://www.w3.org/2005/Atom" xml:base="https://blog.example.org/a/">
          <title type="html">My &lt;b&gt;blog&lt;/b&gt;</title>
          <link rel="self" href="feed.atom"/>
          <link href="/"/>
          <entry xml:base="posts/">
            <id>urn:uuid:1</id>
            <title>Use of &lt;b&gt; in HTML</title>
            <link rel="enclosure" href="https://cdn.example.org/1.mp3"/>
            <link rel="alternate" type="application/json" href="one.json"/>
            <link rel="alternate" type="text/html" href="one"/>
            <source><title>Another</title><id>urn:other</id></source>
            <published>2024-12-10T10:00:00.123+03:00</published>
            <updated>2024-12-11T00:00:00Z</updated>
          </entry>
          <entry>
            <id>https://blog.example.org/a/two</id>
            <title type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml">Two <em>words</em></div></title>
          </entry>
        </feed>"#,
    );

    assert_eq!(feed.format, FeedFormat::Atom);
    assert_eq!(feed.title.as_deref(), Some("My blog"));
    assert_eq!(feed.site_url.as_deref(), Some("https://blog.example.org/"));
    assert_eq!(
        urls(&feed),
        [
            "https://blog.example.org/a/posts/one",
            "https://blog.example.org/a/two"
        ]
    );
    assert_eq!(
        titles(&feed),
        [Some("Use of <b> in HTML"), Some("Two words")]
    );
    assert_eq!(
        feed.entries[0].published_at.as_deref(),
        Some("2024-12-10T07:00:00Z")
    );
    assert_eq!(
        feed.entries[0].updated_at.as_deref(),
        Some("2024-12-11T00:00:00Z")
    );
}

#[test]
fn a_prefixed_atom_feed_is_read() {
    let feed = feed(
        r#"<a:feed xmlns:a="http://www.w3.org/2005/Atom"><a:title>T</a:title>
        <a:entry><a:id>1</a:id><a:title>One</a:title><a:link href="https://example.org/1"/></a:entry></a:feed>"#,
    );
    assert_eq!(feed.title.as_deref(), Some("T"));
    assert_eq!(titles(&feed), [Some("One")]);
}

#[test]
fn rss_1_keeps_the_items_outside_the_channel() {
    let feed = feed(
        r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns="http://purl.org/rss/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/">
          <channel rdf:about="https://example.org/"><title>Old</title><link>https://example.org/</link>
            <items><rdf:Seq><rdf:li resource="https://example.org/1"/></rdf:Seq></items></channel>
          <item rdf:about="https://example.org/1"><title>One</title><link>https://example.org/1</link><dc:date>2024-12-09</dc:date></item>
        </rdf:RDF>"#,
    );
    assert_eq!(feed.format, FeedFormat::Rdf);
    assert_eq!(feed.title.as_deref(), Some("Old"));
    assert_eq!(urls(&feed), ["https://example.org/1"]);
    assert_eq!(
        feed.entries[0].published_at.as_deref(),
        Some("2024-12-09T00:00:00Z")
    );
}

#[test]
fn json_feed_is_read() {
    let feed = feed(
        r#"{"version":"https://jsonfeed.org/version/1.1","title":"J &amp; K","home_page_url":"https://example.org/",
        "items":[{"id":7,"url":"/seven","title":"Seven","date_published":"2024-12-10T10:00:00Z"},
                 {"id":"b","external_url":"https://other.example/b","content_text":"no title"}]}"#,
    );
    assert_eq!(feed.format, FeedFormat::Json);
    assert_eq!(feed.title.as_deref(), Some("J &amp; K"));
    assert_eq!(
        urls(&feed),
        ["https://example.org/seven", "https://other.example/b"]
    );
    assert_eq!(titles(&feed), [Some("Seven"), None]);
    assert_eq!(read(r#"{"hello":1}"#), Err(FeedError::NotAFeed));
    assert_eq!(
        read(r#"{"version":"https://jsonfeed.org/version/1","items":["#),
        Err(FeedError::Malformed)
    );
}

#[test]
fn the_encoding_is_found_in_every_place_that_names_it() {
    let source = "<rss><channel><title>Новости</title><item><title>Привет, мир</title>\
                  <link>https://example.org/1</link></item></channel></rss>";
    let (cyrillic, _, _) = encoding_rs::WINDOWS_1251.encode(source);
    let declared = [
        b"<?xml version=\"1.0\" encoding=\"windows-1251\"?>".as_slice(),
        &cyrillic,
    ]
    .concat();
    let wrong = [
        b"<?xml version=\"1.0\" encoding=\"utf-8\"?>".as_slice(),
        &cyrillic,
    ]
    .concat();
    let utf_8_called_1251 =
        format!("<?xml version=\"1.0\" encoding=\"windows-1251\"?>{source}").into_bytes();
    let utf_16 = [0xFF, 0xFE]
        .into_iter()
        .chain(source.encode_utf16().flat_map(u16::to_le_bytes))
        .collect::<Vec<_>>();

    for (name, bytes, content_type) in [
        ("declaration", &declared[..], Some("text/xml")),
        ("header", &cyrillic, Some("text/xml; charset=windows-1251")),
        ("wrong declaration", &wrong, None),
        ("wrong header", &declared, Some("text/xml; charset=utf-8")),
        ("no name", &cyrillic, None),
        ("UTF-8 with a wrong name", &utf_8_called_1251, None),
        ("byte order mark", &utf_16, None),
    ] {
        let Ok(FeedDocument::Feed(feed)) = read_bytes(bytes, content_type) else {
            panic!("{name}: not read");
        };
        assert_eq!(feed.title.as_deref(), Some("Новости"), "{name}");
        assert_eq!(titles(&feed), [Some("Привет, мир")], "{name}");
    }
}

#[test]
fn an_id_does_not_change_with_the_rest_of_the_entry() {
    let before = feed(&rss(
        "<item><guid>a</guid><title>Old</title><link>https://example.org/1</link></item>\
         <item><link>https://example.org/2?utm_source=rss</link></item>",
    ));
    let after = feed(&rss(
        "<item><guid>c</guid><link>https://example.org/3</link></item>\
         <item><guid> a </guid><title>New</title><link>https://example.org/1-moved</link></item>\
         <item><title>Now titled</title><link>https://example.org/2</link></item>",
    ));
    assert_eq!(before.entries[0].id, after.entries[1].id);
    assert_eq!(before.entries[1].id, after.entries[2].id);
    assert_ne!(after.entries[0].id, after.entries[1].id);
    assert_eq!(before.entries[0].id.len(), 64);
    assert!(
        before.entries[0]
            .id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    );
}

#[test]
fn one_id_for_different_links_does_not_hide_entries() {
    let feed = feed(&rss(
        "<item><guid>same</guid><link>https://example.org/1</link></item>\
         <item><guid>same</guid><link>https://example.org/2</link></item>\
         <item><guid>same</guid><link>https://example.org/2</link></item>",
    ));
    assert_eq!(
        urls(&feed),
        ["https://example.org/1", "https://example.org/2"]
    );
    assert_ne!(feed.entries[0].id, feed.entries[1].id);
    assert!(!feed.truncated);
}

#[test]
fn links_become_absolute_and_useless_ones_are_skipped() {
    let feed = feed(&rss("<item><link>/a?x=1&y=2</link></item>\
         <item><link>\n  https://example.org/b  \n</link></item>\
         <item><guid isPermaLink=\"true\">https://example.org/c</guid></item>\
         <item><guid isPermaLink=\"false\">https://example.org/not-a-link</guid></item>\
         <item><link>javascript:alert(1)</link></item>\
         <item><link>https://user:secret@example.org/d</link></item>\
         <item><title>No link</title></item>"));
    assert_eq!(
        urls(&feed),
        [
            "https://example.org/a?x=1&y=2",
            "https://example.org/b",
            "https://example.org/c"
        ]
    );
    assert_eq!(feed.skipped, 4);
}

#[test]
fn titles_are_plain_text() {
    let feed = feed(&rss(
        "<item><link>/1</link><title>A &lt;b&gt;bold&lt;/b&gt; &amp;amp; &amp;laquo;quoted&amp;raquo;</title></item>\
         <item><link>/2</link><title><![CDATA[Line<br/>break &#8212; <a href=\"x\">link</a>]]></title></item>\
         <item><link>/3</link><title>Vec&lt;T&gt; and 1 &lt; 2 &nbsp;AT&T</title></item>\
         <item><link>/4</link><title>Raw <i>tag</i></title></item>\
         <item><link>/5</link><title> \n </title></item>",
    ));
    assert_eq!(
        titles(&feed),
        [
            Some("A bold & «quoted»"),
            Some("Line break — link"),
            Some("Vec<T> and 1 < 2 AT&T"),
            Some("Raw tag"),
            None
        ]
    );
    let long = feed_with_title(&"я".repeat(MAX_TITLE_CHARS + 50));
    assert_eq!(
        long.entries[0]
            .title
            .as_deref()
            .map(|text| text.chars().count()),
        Some(MAX_TITLE_CHARS)
    );
}

fn feed_with_title(title: &str) -> Feed {
    feed(&rss(&format!(
        "<item><link>/1</link><title>{title}</title></item>"
    )))
}

#[test]
fn dates_of_the_wild_are_read_or_left_out() {
    for (raw, expected) in [
        (
            "Tue, 10 Dec 2024 10:00:00 GMT",
            Some("2024-12-10T10:00:00Z"),
        ),
        ("10 Dec 2024 10:00 EST", Some("2024-12-10T15:00:00Z")),
        (
            "Tue, 10 December 24 10:00:00 MSK",
            Some("2024-12-10T07:00:00Z"),
        ),
        ("Dec 10, 2024 10:00:00 PM", Some("2024-12-10T22:00:00Z")),
        (
            "Tue,10 Dec 2024 10:00:00 +03:00",
            Some("2024-12-10T07:00:00Z"),
        ),
        ("Tue Dec 10 10:00:00 2024", Some("2024-12-10T10:00:00Z")),
        ("2024-12-10 10:00:00", Some("2024-12-10T10:00:00Z")),
        ("2024-12-10T10:00+0300", Some("2024-12-10T07:00:00Z")),
        ("2024-02-29", Some("2024-02-29T00:00:00Z")),
        ("2023-02-29", None),
        ("Thu, 01 Jan 0001 00:00:00 +0000", None),
        ("yesterday", None),
        ("", None),
        ("99999999999999999999 Dec 2024", None),
    ] {
        let feed = feed(&rss(&format!(
            "<item><link>/1</link><pubDate>{raw}</pubDate></item>"
        )));
        assert_eq!(feed.entries[0].published_at.as_deref(), expected, "{raw}");
    }
}

#[test]
fn broken_markup_gives_the_entries_that_are_complete() {
    let mismatched = feed(
        "\n\n<rss><channel><title>T</titel></title><item><link>https://example.org/1</link>\
         <description>a <b>b</description></item></channel>",
    );
    assert_eq!(urls(&mismatched), ["https://example.org/1"]);

    let cut = feed(
        "<rss><channel><item><link>https://example.org/1</link></item>\
         <item><link>https://example.org/2</link><description><![CDATA[never clo",
    );
    assert_eq!(urls(&cut), ["https://example.org/1"]);
    assert!(cut.truncated);

    assert_eq!(
        read("<rss><channel><title>T</title><![CDATA[never clo"),
        Err(FeedError::Malformed)
    );
    let empty = feed("<rss><channel><title>T</title></channel></rss>");
    assert_eq!(empty.entries, []);
}

#[test]
fn entity_declarations_and_deep_nesting_are_refused() {
    let bomb = r#"<?xml version="1.0"?><!DOCTYPE rss [<!ENTITY a "aaaa"><!ENTITY b "&a;&a;">]>
        <rss><channel><title>&b;</title></channel></rss>"#;
    let external = r#"<!DOCTYPE rss [<!entity x SYSTEM "file:///etc/passwd">]>
        <rss><channel><title>&x;</title></channel></rss>"#;
    let parameter = r#"<!DOCTYPE rss [<!ENTITY % p SYSTEM "http://127.0.0.1/x">%p;]><rss/>"#;
    let deep = format!("<rss><channel>{}", "<a>".repeat(100_000));
    for source in [bomb, external, parameter, &deep] {
        assert_eq!(read(source), Err(FeedError::Unsafe));
    }

    let harmless = feed(
        "<!DOCTYPE rss PUBLIC \"-//Netscape Communications//DTD RSS 0.91//EN\" \
         \"http://my.netscape.com/publish/formats/rss-0.91.dtd\"><rss version=\"0.91\"><channel>\
         <title>&unknown; T</title></channel></rss>",
    );
    assert_eq!(harmless.title.as_deref(), Some("&unknown; T"));
}

#[test]
fn a_long_feed_is_cut_to_the_newest_entries() {
    let dated = repeated(MAX_ENTRIES + 20, |index| {
        format!(
            "<item><link>/{index}</link><pubDate>2024-01-01T00:{:02}:{:02}Z</pubDate></item>",
            index / 60,
            index % 60
        )
    });
    let newest = feed(&rss(&dated));
    assert_eq!(newest.entries.len(), MAX_ENTRIES);
    assert!(newest.truncated);
    assert_eq!(newest.entries[0].url, "https://example.org/20");

    let undated = repeated(MAX_ENTRIES + 20, |index| {
        format!("<item><link>/{index}</link></item>")
    });
    let first = feed(&rss(&undated));
    assert_eq!(first.entries.len(), MAX_ENTRIES);
    assert!(first.truncated);
    assert_eq!(first.entries[0].url, "https://example.org/0");
}

#[test]
fn a_web_page_names_its_feeds() {
    let page = read(
        r#"<!DOCTYPE html><html><head><base href="https://example.org/blog/"><title>A site</title>
        <link rel="stylesheet" href="x.css">
        <link rel="alternate" hreflang="ru" href="https://example.org/ru/">
        <link rel="alternate" type="application/rss+xml" title="All &amp; more" href="rss.xml">
        <link rel="ALTERNATE nofollow" type="application/atom+xml; charset=utf-8" href="/atom.xml">
        <link rel="alternate" type="application/rss+xml" href="rss.xml">
        <link rel="alternate" type="application/feed+json" href="ftp://example.org/feed.json">
        </head><body><p>Text<br></body></html>"#,
    );
    let Ok(FeedDocument::Links(links)) = page else {
        panic!("got {page:?}");
    };
    assert_eq!(
        links
            .iter()
            .map(|link| (link.url.as_str(), link.title.as_deref(), link.format))
            .collect::<Vec<_>>(),
        [
            (
                "https://example.org/blog/rss.xml",
                Some("All & more"),
                Some(FeedFormat::Rss)
            ),
            ("https://example.org/atom.xml", None, Some(FeedFormat::Atom)),
        ]
    );

    let many = repeated(50, |index| {
        format!("<link rel=alternate type=application/rss+xml href=/{index}>")
    });
    assert!(matches!(read(&many), Ok(FeedDocument::Links(links)) if links.len() == MAX_LINKS));
}

#[test]
fn anything_else_is_not_a_feed() {
    for source in [
        "",
        "plain text",
        "<html><head><title>No feeds</title></head></html>",
        "<?xml version=\"1.0\"?><urlset><url><loc>https://example.org/</loc></url></urlset>",
        "[1,2]",
    ] {
        assert_eq!(read(source), Err(FeedError::NotAFeed), "{source}");
    }
    assert_eq!(
        read_bytes(&[0x89, b'P', b'N', b'G', 0, 1, 2, 0xFF], None),
        Err(FeedError::NotAFeed)
    );
}

/// Runs `work` and fails when it takes far longer than any document of this size may.
fn quickly<T>(name: &str, work: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let result = work();
    let elapsed = started.elapsed();
    assert!(elapsed.as_secs() < 10, "{name} took {elapsed:?}");
    result
}

#[test]
fn a_long_base_costs_nothing_and_is_dropped() {
    let long = format!("https://base.example/{}/", "a".repeat(1_024 * 1_024));
    let items = repeated(2_000, |index| format!("<item><link>{index}</link></item>"));
    let source = format!("<rss xml:base=\"{long}\"><channel>{items}</channel></rss>");
    let parsed = quickly("a long base", || feed(&source));
    assert_eq!(parsed.entries.len(), MAX_ENTRIES);
    assert_eq!(parsed.entries[0].url, "https://example.org/news/0");

    let empty = "<a/>".repeat(500_000);
    let source = format!("<rss xml:base=\"{long}\"><channel>{empty}</channel></rss>");
    quickly("elements below a long base", || feed(&source));

    // Each base is short, and together they are not.
    let step = "b".repeat(1_500);
    let nested = feed(&format!(
        "<rss xml:base=\"https://base.example/{step}/\"><channel xml:base=\"{step}/\">\
         <item><link>1</link></item></channel></rss>"
    ));
    assert_eq!(
        urls(&nested),
        [format!("https://base.example/{step}/1").as_str()]
    );
}

#[test]
fn many_bases_cost_little() {
    let outer = format!("https://base.example/{}/", "a".repeat(2_000));
    let bases = "<a xml:base=\"b\"></a>".repeat(400_000);
    let source = format!("<rss xml:base=\"{outer}\"><channel>{bases}</channel></rss>");
    quickly("bases that no link needs", || feed(&source));
}

#[test]
fn a_page_with_a_long_base_or_many_links_costs_little() {
    let link = |index| format!("<link rel=alternate type=text/rss+xml href=/{index}>");
    let long = "a".repeat(1_024 * 1_024);
    let page = format!(
        "<!doctype html><base href=https://base.example/{long}/>{}",
        repeated(5_000, link)
    );
    let found = quickly("a page with a long base", || read(&page));
    let Ok(FeedDocument::Links(links)) = found else {
        panic!("expected links, got {found:?}");
    };
    assert_eq!(links[0].url, "https://example.org/0");

    let same = "<link rel=alternate type=text/rss+xml href=/a>".repeat(20_000);
    let found = quickly("a page that repeats one feed", || read(&same));
    assert!(matches!(found, Ok(FeedDocument::Links(links)) if links.len() == 1));
}

#[test]
fn a_feed_without_its_end_is_truncated() {
    let item = "<item><link>https://example.org/1</link></item>";
    for cut in [
        format!("<rss><channel>{item}"),
        format!("<rss><channel>{item}</channel>"),
        format!("<rss><channel>{item}<item>"),
    ] {
        let feed = feed(&cut);
        assert_eq!(urls(&feed), ["https://example.org/1"], "{cut}");
        assert!(feed.truncated, "{cut}");
    }
    let whole = feed(&format!("<rss><channel>{item}</channel></rss>\n<junk <"));
    assert_eq!(whole.entries.len(), 1);
    assert!(!whole.truncated, "nothing follows the end of the feed");
}

#[test]
fn one_wrong_json_entry_does_not_cost_the_others() {
    let feed = feed(
        r#"{"version":"https://jsonfeed.org/version/1.1","title":5,"items":[
            {"id":"a","url":"/a"}, {"url":5}, 7, null, [1], {"id":{"x":[1]},"url":"/b","title":[]},
            {"id":"https://example.org/c","url":null}]}"#,
    );
    assert_eq!(
        urls(&feed),
        [
            "https://example.org/a",
            "https://example.org/b",
            "https://example.org/c"
        ]
    );
    assert_eq!(feed.skipped, 4);
    assert!(!feed.truncated);
}

#[test]
fn a_feed_says_how_often_it_may_be_read() {
    let hint = |fields: &str| feed(&rss(fields)).refresh_hint_seconds;
    let daily = "<sy:updatePeriod> daily </sy:updatePeriod>";
    assert_eq!(hint("<ttl>60</ttl>"), Some(3_600));
    assert_eq!(hint(daily), Some(86_400));
    assert_eq!(
        hint(&format!(
            "{daily}<sy:updateFrequency>4</sy:updateFrequency>"
        )),
        Some(21_600)
    );
    assert_eq!(hint(&format!("<ttl>60</ttl>{daily}")), Some(86_400));
    for nonsense in [
        "",
        "<ttl>0</ttl>",
        "<ttl>-5</ttl>",
        "<ttl>soon</ttl>",
        "<sy:updatePeriod>often</sy:updatePeriod>",
        "<sy:updateFrequency>4</sy:updateFrequency>",
        "<item><link>/1</link><ttl>60</ttl></item>",
    ] {
        assert_eq!(hint(nonsense), None, "{nonsense}");
    }
    // A wrong frequency leaves the period.
    assert_eq!(
        hint(&format!(
            "{daily}<sy:updateFrequency>0</sy:updateFrequency>"
        )),
        Some(86_400)
    );
    // The caller bounds nothing, so the parser does.
    assert_eq!(hint("<ttl>18446744073709551615</ttl>"), Some(604_800));
}
