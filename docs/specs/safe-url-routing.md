# Safe URL routing

URL identity, source ownership, and the network policy that applies before any connection. Every path that reaches the network uses it, the browser worker included.

## Accepted URLs

- Only an absolute `http` or `https` URL with a host is accepted.
- Refused before DNS: another scheme, a user name or a password, port 0, a port outside `fetch.allowed_ports` (80 and 443), more than `fetch.max_url_length` bytes (8192), and a numeric host that is not in canonical dotted form.

Tests: `crates/url-routing/tests/normalization.rs`.

## Normalization

- The original URL is kept unchanged beside the normalized one.
- Normalization lowercases the scheme and the host, and removes the fragment, the default port and these query parameters: `utm_source`, `utm_medium`, `utm_campaign`, `utm_term`, `utm_content`, `gclid`, `fbclid`. Every other parameter stays, in its order.
- The routing fingerprint is the SHA-256 of the normalized URL. Two URLs that differ only in the parts above have the same normalized form and the same fingerprint.

Tests: `crates/url-routing/tests/normalization.rs`.

## Classification

Classification uses no network. A host matches exactly or as a subdomain; a lookalike such as `github.com.example.test` or `youtube-nocookie.com.example.test` stays generic web.

| Class | Hosts |
|---|---|
| `github` | `github.com` |
| `x` | `x.com`, `twitter.com` |
| `instagram` | `instagram.com` |
| `threads` | `threads.net` |
| `reddit` | `reddit.com`, `redd.it` |
| `hacker_news` | `news.ycombinator.com` |
| `youtube` | `youtube.com`, `youtu.be`, `youtube-nocookie.com` |
| `pdf` | any other host, when the path ends in `.pdf` in any letter case |
| `generic_web` | everything else |

Tests: `crates/url-routing/tests/classification.rs`.

## Prohibited addresses

- Denied classes: unspecified, loopback, private, shared, link-local, documentation, benchmarking, multicast, reserved, and cloud metadata (`169.254.169.254`, `169.254.170.2`, `fd00:ec2::254`).
- An IPv4-mapped IPv6 address is judged as its IPv4 address. IPv6 transition, NAT64 and site-local ranges, and everything outside global unicast, are reserved.
- Only IPv4 addresses are connected to. A computer of the local network can have a global IPv6 address, and nothing tells it from the internet. So a global IPv6 address is denied as class `ipv6`, also as a literal in a URL.
- A name with addresses of both kinds is reached at its IPv4 addresses. A name with only IPv6 addresses is a policy denial: such a site cannot be captured, read as a feed or rendered.
- The policy covers every address of an answer. One prohibited address of another class than `ipv6` denies the whole answer, and no address from it is used.
- The policy runs again at every resolution, after a redirect too. An earlier safe answer never authorizes a later prohibited one.
- A failed or empty DNS answer is a DNS failure. An answer that the policy refuses is a policy denial. The denial names only the class, never the address.

Tests: `crates/url-routing/tests/policy.rs`, `crates/url-routing/tests/resolver.rs`.
