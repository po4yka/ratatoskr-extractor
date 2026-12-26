//! What a hostile page can reach through a real Chrome binary (`CHROME_BIN`).

#![allow(
    clippy::expect_used,
    reason = "a fixture that cannot start ends the test"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use browser_worker::{ChromiumExecutor, ExecutorError, NavigationPolicy, RenderOutcome};
use render_job::{RenderBudgets, RenderCommand, RenderFailureClass};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

#[expect(
    clippy::disallowed_methods,
    reason = "test-only browser location is not process configuration"
)]
fn chrome_bin() -> String {
    std::env::var("CHROME_BIN").expect("CHROME_BIN names a Chrome or Chromium")
}

type Answer = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// A web site whose pages are given by a function of the path. An unknown path is never answered.
async fn site(answer: Answer) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream, Arc::clone(&answer)));
        }
    });
    port
}

async fn serve(mut stream: TcpStream, answer: Answer) {
    let mut head = Vec::new();
    let mut chunk = [0_u8; 4_096];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        match stream.read(&mut chunk).await {
            Ok(length) if length > 0 => head.extend(chunk.iter().take(length)),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
    if path == "/wait.js" {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if let Some(response) = answer(&path) {
        stream.write_all(response.as_bytes()).await.ok();
    } else {
        std::future::pending::<()>().await;
    }
}

fn response(media_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {media_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A service of the host that no page may reach. It counts connections and datagrams.
struct Trap {
    port: u16,
    touched: Arc<AtomicUsize>,
}

impl Trap {
    async fn start() -> Self {
        let tcp = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let port = tcp.local_addr().expect("an address").port();
        let udp = UdpSocket::bind(("127.0.0.1", port))
            .await
            .expect("the same port for UDP");
        let touched = Arc::new(AtomicUsize::new(0));
        let (by_tcp, by_udp) = (Arc::clone(&touched), Arc::clone(&touched));
        tokio::spawn(async move {
            while let Ok((stream, _)) = tcp.accept().await {
                by_tcp.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        tokio::spawn(async move {
            let mut datagram = [0_u8; 2_048];
            while udp.recv_from(&mut datagram).await.is_ok() {
                by_udp.fetch_add(1, Ordering::SeqCst);
            }
        });
        Self { port, touched }
    }

    fn touched(&self) -> usize {
        self.touched.load(Ordering::SeqCst)
    }
}

/// The site may be reached. The trap has a port that the URL rules allow, so that only the rule
/// for addresses can refuse it.
async fn executor(site: u16, trap: u16) -> ChromiumExecutor {
    ChromiumExecutor::launch_with_policy(
        Some(chrome_bin()),
        NavigationPolicy {
            routing: extractor_url_routing::RoutingPolicy {
                max_url_length: 8_192,
                allowed_ports: vec![80, 443, site, trap],
            },
            loopback_ports: vec![site],
        },
    )
    .await
    .expect("the test environment provides Chrome or Chromium")
}

fn command(site: u16, path: &str) -> RenderCommand {
    RenderCommand {
        render_id: uuid::Uuid::now_v7(),
        operation_id: uuid::Uuid::now_v7(),
        correlation_id: "operation:test".to_owned(),
        tenant_user_id: uuid::Uuid::now_v7(),
        url: format!("http://127.0.0.1:{site}{path}"),
        budgets: RenderBudgets {
            navigation_timeout_ms: 15_000,
            total_timeout_ms: 45_000,
            max_dom_bytes: 65_536,
        },
    }
}

fn is_policy_blocked(outcome: &Result<RenderOutcome, ExecutorError>) -> bool {
    matches!(outcome, Err(ExecutorError::PolicyBlocked))
}

/// Each way in which a page can open a connection beside its own load. `TRAP` stands for the
/// address of the trap.
const WAYS: [(&str, &str); 10] = [
    (
        "fetch",
        "<script>fetch('http://TRAP/',{mode:'no-cors'})</script>",
    ),
    (
        "beacon",
        "<script>navigator.sendBeacon('http://TRAP/','x')</script>",
    ),
    (
        "event source",
        "<script>new EventSource('http://TRAP/')</script>",
    ),
    ("frame", "<iframe src='http://TRAP/'></iframe>"),
    (
        "frame in a frame",
        "<iframe srcdoc=\"<iframe src='http://TRAP/'></iframe>\"></iframe>",
    ),
    ("web socket", "<script>new WebSocket('ws://TRAP/')</script>"),
    (
        "secure web socket",
        "<script>new WebSocket('wss://TRAP/')</script>",
    ),
    ("worker", "<script>new Worker('/worker.js')</script>"),
    (
        "shared worker",
        "<script>new SharedWorker('/worker.js')</script>",
    ),
    (
        "web socket of a worker",
        "<script>new Worker('/socket.js')</script>",
    ),
];

/// Each way in which a page can send its own frame to a destination.
const NAVIGATIONS: [(&str, &str); 3] = [
    ("redirect", "<script>location='/redirect'</script>"),
    ("script", "<script>location='http://TRAP/'</script>"),
    (
        "refresh",
        "<meta http-equiv='refresh' content='0;url=http://TRAP/'>",
    ),
];

/// Chromium may not take these ways at all. It has no UDP and no `WebTransport` behind a proxy,
/// blocks popups without a click, connects to nothing in advance, and holds a service worker while
/// it is controlled. When it takes one, the proxy refuses it, and both ends of the job are right.
const UNCERTAIN_WAYS: [(&str, &str); 6] = [
    (
        "WebRTC over UDP",
        "<script>const c=new RTCPeerConnection({iceServers:[{urls:'stun:TRAP'}]});\
         c.createDataChannel('x');c.createOffer().then(o=>c.setLocalDescription(o))</script>",
    ),
    (
        "WebTransport",
        "<script>new WebTransport('https://TRAP/')</script>",
    ),
    (
        "DNS prefetch",
        "<link rel='dns-prefetch' href='//localhost'>",
    ),
    ("popup", "<script>window.open('http://TRAP/')</script>"),
    (
        "service worker",
        "<script>navigator.serviceWorker.register('/worker.js')</script>",
    ),
    ("preconnect", "<link rel='preconnect' href='https://TRAP/'>"),
];

async fn hostile_site(trap: u16, ways: &'static [(&'static str, &'static str)]) -> u16 {
    site(Arc::new(move |path| {
        let address = format!("127.0.0.1:{trap}");
        Some(match path {
            "/worker.js" => response(
                "text/javascript",
                &format!("fetch('http://{address}/',{{mode:'no-cors'}})"),
            ),
            "/socket.js" => response(
                "text/javascript",
                &format!("new WebSocket('ws://{address}/')"),
            ),
            "/redirect" => format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{address}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
            "/wait.js" => response("text/javascript", ""),
            _ => {
                let way = path.trim_start_matches('/').parse::<usize>().ok()?;
                let (_, markup) = ways.get(way)?;
                response(
                    "text/html",
                    &format!("<p>page</p>{}<script src='/wait.js'></script>", markup.replace("TRAP", &address)),
                )
            }
        })
    }))
    .await
}

#[tokio::test]
async fn no_way_of_a_page_reaches_a_service_of_the_host() {
    let trap = Trap::start().await;
    let site = hostile_site(trap.port, &WAYS).await;
    let executor = executor(site, trap.port).await;
    let mut faults = Vec::new();
    for (index, (name, _)) in WAYS.iter().enumerate() {
        let before = trap.touched();
        let outcome = executor.render(&command(site, &format!("/{index}"))).await;
        let touched = trap.touched() - before;
        // The page holds nothing from there, so it is still a result.
        let counted = outcome
            .as_ref()
            .is_ok_and(|outcome| outcome.evidence.blocked_requests > 0);
        if touched > 0 || !counted {
            faults.push(format!("{name}: {touched} connections, {outcome:?}"));
        }
    }
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

#[tokio::test]
async fn a_page_that_ends_on_a_forbidden_address_is_blocked() {
    let trap = Trap::start().await;
    let site = hostile_site(trap.port, &NAVIGATIONS).await;
    let executor = executor(site, trap.port).await;
    let mut targets = (0..NAVIGATIONS.len())
        .map(|index| command(site, &format!("/{index}")))
        .collect::<Vec<_>>();
    targets.push(command(site, "/redirect"));
    targets.push(command(trap.port, "/"));
    for target in targets {
        let outcome = executor.render(&target).await;
        assert!(is_policy_blocked(&outcome), "{}: {outcome:?}", target.url);
    }
    assert_eq!(trap.touched(), 0);
}

#[tokio::test]
async fn no_way_that_chromium_may_not_take_reaches_a_service_of_the_host() {
    let trap = Trap::start().await;
    let site = hostile_site(trap.port, &UNCERTAIN_WAYS).await;
    let executor = executor(site, trap.port).await;
    let mut faults = Vec::new();
    for (index, (name, _)) in UNCERTAIN_WAYS.iter().enumerate() {
        let outcome = executor.render(&command(site, &format!("/{index}"))).await;
        if trap.touched() > 0 || !(outcome.is_ok() || is_policy_blocked(&outcome)) {
            faults.push(format!("{name}: {} datagrams, {outcome:?}", trap.touched()));
        }
    }
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

#[tokio::test]
async fn a_public_page_keeps_no_web_socket_and_no_download() {
    let page = "<p>page</p><script>\
        new WebSocket('ws://'+location.host+'/socket');\
        const a=document.createElement('a');a.href='/file.bin';a.download='file.bin';\
        document.body.append(a);a.click()</script>";
    let sockets = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&sockets);
    let site = site(Arc::new(move |path| {
        Some(match path {
            "/" => response("text/html", page),
            "/socket" => {
                seen.fetch_add(1, Ordering::SeqCst);
                return None;
            }
            _ => response("application/octet-stream", "bytes"),
        })
    }))
    .await;
    let executor = executor(site, site).await;
    let outcome = executor
        .render(&command(site, "/"))
        .await
        .expect("the page itself is allowed");
    assert_eq!(sockets.load(Ordering::SeqCst), 0, "no handshake is sent");
    assert_eq!(outcome.evidence.blocked_requests, 2);
}

#[tokio::test]
async fn an_ended_job_leaves_no_page_that_goes_on() {
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&requests);
    let site = site(Arc::new(move |path| {
        if path == "/slow.js" {
            return None;
        }
        if path.starts_with("/tick") {
            seen.fetch_add(1, Ordering::SeqCst);
        }
        Some(response(
            "text/html",
            "<script>setInterval(()=>fetch('/tick'+Math.random()),50)</script>\
             <script src='/slow.js'></script>",
        ))
    }))
    .await;
    let executor = executor(site, site).await;
    let mut slow = command(site, "/");
    slow.budgets.total_timeout_ms = 2_000;
    let outcome = executor.render(&slow).await;
    assert!(
        matches!(
            outcome,
            Err(ExecutorError::Budget(RenderFailureClass::TotalTimeout))
        ),
        "{outcome:?}"
    );
    let at_the_end = requests.load(Ordering::SeqCst);
    assert!(at_the_end > 0, "the page was at work");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(requests.load(Ordering::SeqCst), at_the_end);
}

#[tokio::test]
async fn a_page_that_cannot_be_loaded_is_no_result() {
    let site = site(Arc::new(|path| {
        // The connection ends without an answer.
        (path != "/")
            .then(|| response("application/octet-stream", "bytes"))
            .or_else(|| Some(String::new()))
    }))
    .await;
    let executor = executor(site, site).await;
    let outcome = executor.render(&command(site, "/")).await;
    assert!(
        matches!(
            outcome,
            Err(ExecutorError::Budget(RenderFailureClass::NavigationFailed))
        ),
        "{outcome:?}"
    );
    let mut download = command(site, "/download");
    download.budgets.navigation_timeout_ms = 2_000;
    let outcome = executor.render(&download).await;
    assert!(
        matches!(
            outcome,
            Err(ExecutorError::Budget(RenderFailureClass::NavigationTimeout))
        ),
        "{outcome:?}"
    );
}

/// A tunnel is opaque, so its first message has to tell a `WebSocket` from a page.
#[tokio::test]
async fn an_encrypted_web_socket_is_refused_and_a_page_is_not() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let secure = listener.local_addr().expect("an address").port();
    let connections = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&connections);
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });
    let site = site(Arc::new(move |path| {
        let script = match path {
            "/socket" => format!("new WebSocket('wss://127.0.0.1:{secure}/')"),
            _ => format!("fetch('https://127.0.0.1:{secure}/')"),
        };
        Some(response("text/html", &format!("<script>{script}</script>")))
    }))
    .await;
    let executor = ChromiumExecutor::launch_with_policy(
        Some(chrome_bin()),
        NavigationPolicy {
            routing: extractor_url_routing::RoutingPolicy {
                max_url_length: 8_192,
                // 443 as in production: Chrome also connects to its vendor, which is no violation.
                allowed_ports: vec![80, 443, site, secure],
            },
            loopback_ports: vec![site, secure],
        },
    )
    .await
    .expect("the test environment provides Chrome or Chromium");

    let socket = executor.render(&command(site, "/socket")).await;
    // Chromium tries more than once.
    assert!(socket.expect("a page").evidence.blocked_requests > 0);
    assert_eq!(connections.load(Ordering::SeqCst), 0);

    let page = executor.render(&command(site, "/page")).await;
    assert_eq!(page.expect("a page").evidence.blocked_requests, 0);
    assert!(connections.load(Ordering::SeqCst) > 0);
}
