//! The first bytes of a tunnel tell ordinary HTTPS from a `WebSocket`.
//!
//! A tunnel is opaque after its first message. In that message, the TLS `ClientHello`, Chromium
//! offers HTTP/2 for a page or a resource, but never for a connection that it opens for a
//! `WebSocket`, which needs HTTP/1.1. A `WebSocket` inside an HTTP/2 connection that is already open
//! (RFC 8441) cannot be seen here. It reaches only the server of that connection.

/// The longest first message that is looked at: one TLS record.
const MAX_RECORD: usize = 5 + 16_384;
const ALPN: u16 = 16;

/// What a tunnel starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opening {
    /// A TLS connection that offers HTTP/2.
    Https,
    /// A TLS connection without that offer, or no TLS.
    Other,
    /// More bytes are necessary.
    Incomplete,
}

pub(crate) fn classify(bytes: &[u8]) -> Opening {
    if bytes.first().is_some_and(|first| *first != 0x16) {
        return Opening::Other;
    }
    let mut input = Input(bytes);
    let record = input
        .take(3)
        .and_then(|_| input.number(2))
        .map(|length| (length, input.take(length)));
    match record {
        None | Some((_, None)) if bytes.len() < MAX_RECORD => Opening::Incomplete,
        Some((_, Some(record))) if offers_http2(record) == Some(true) => Opening::Https,
        _ => Opening::Other,
    }
}

/// `None` means that the message is malformed or goes on in a second record.
fn offers_http2(record: &[u8]) -> Option<bool> {
    let mut message = Input(record);
    if message.number(1)? != 1 {
        return None;
    }
    let length = message.number(3)?;
    let mut hello = Input(message.take(length)?);
    // Version and random, then the session, the cipher suites and the compression methods.
    hello.take(34)?;
    hello.block(1)?;
    hello.block(2)?;
    hello.block(1)?;
    let mut extensions = Input(hello.block(2)?);
    while !extensions.0.is_empty() {
        let kind = extensions.number(2)?;
        let content = extensions.block(2)?;
        if kind == usize::from(ALPN) {
            let mut protocols = Input(Input(content).block(2)?);
            while !protocols.0.is_empty() {
                if protocols.block(1)? == b"h2" {
                    return Some(true);
                }
            }
            return Some(false);
        }
    }
    Some(false)
}

/// A reader that never reads past the end.
struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(taken)
    }

    /// A big-endian number of `width` bytes, at most three.
    fn number(&mut self, width: usize) -> Option<usize> {
        let bytes = self.take(width)?;
        Some(
            bytes
                .iter()
                .fold(0, |sum, byte| sum << 8 | usize::from(*byte)),
        )
    }

    /// Bytes after a length of `width` bytes.
    fn block(&mut self, width: usize) -> Option<&'a [u8]> {
        let length = self.number(width)?;
        self.take(length)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn block(width: usize, content: &[u8]) -> Vec<u8> {
        let mut bytes = content.len().to_be_bytes()[8 - width..].to_vec();
        bytes.extend_from_slice(content);
        bytes
    }

    /// A `ClientHello` that offers these protocols.
    pub(crate) fn hello(protocols: &[&[u8]]) -> Vec<u8> {
        let list = protocols
            .iter()
            .flat_map(|name| block(1, name))
            .collect::<Vec<_>>();
        let extensions = [
            vec![0x0a, 0x0a],
            block(2, b""),
            vec![0, 16],
            block(2, &block(2, &list)),
        ]
        .concat();
        let body = [
            vec![3; 34],
            block(1, &[7; 32]),
            block(2, &[0x13, 0x01]),
            block(1, &[0]),
            block(2, &extensions),
        ]
        .concat();
        let message = [vec![1], block(3, &body)].concat();
        [vec![0x16, 3, 1], block(2, &message)].concat()
    }

    #[test]
    fn only_an_offer_of_http2_is_https() {
        assert_eq!(classify(&hello(&[b"h2", b"http/1.1"])), Opening::Https);
        assert_eq!(classify(&hello(&[b"http/1.1"])), Opening::Other);
        assert_eq!(classify(&hello(&[])), Opening::Other);
        assert_eq!(classify(b"GET / HTTP/1.1\r\n"), Opening::Other);
    }

    #[test]
    fn a_part_of_the_message_decides_nothing() {
        let whole = hello(&[b"h2"]);
        for length in 0..whole.len() {
            assert_eq!(classify(&whole[..length]), Opening::Incomplete, "{length}");
        }
    }

    #[test]
    fn a_wrong_length_inside_the_message_is_not_https() {
        let whole = hello(&[b"h2"]);
        for index in 5..whole.len() {
            let mut broken = whole.clone();
            broken[index] = 0xff;
            // It must answer, whatever the answer is.
            classify(&broken);
        }
        let mut broken = whole;
        broken[6] = 0xff;
        assert_eq!(classify(&broken), Opening::Other);
    }
}
