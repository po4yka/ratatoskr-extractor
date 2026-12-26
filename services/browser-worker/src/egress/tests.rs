use std::collections::VecDeque;

use extractor_url_routing::RoutingPolicy;

use super::*;
use crate::client_hello::tests::hello;

/// Answers each lookup with the next address, and the last one for ever.
struct ChangingLookup(Mutex<VecDeque<&'static str>>);

impl DnsLookup for ChangingLookup {
    fn lookup(&self, _host: String) -> LookupFuture<'_> {
        let mut answers = self.0.lock().expect("no test panics with the lock");
        let address = if answers.len() > 1 {
            answers.pop_front()
        } else {
            answers.front().copied()
        };
        let address = address.expect("an answer").parse().expect("an address");
        Box::pin(std::future::ready(Ok(vec![SocketAddr::new(address, 0)])))
    }
}

struct Upstream {
    port: u16,
    connections: Arc<AtomicU64>,
}

/// A service on loopback that answers each connection with `answer`.
async fn upstream(answer: Vec<u8>) -> Upstream {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    let connections = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&connections);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let answer = answer.clone();
            tokio::spawn(async move {
                let mut request = [0; 1_024];
                let _ = stream.read(&mut request).await;
                stream.write_all(&answer).await.ok();
            });
        }
    });
    Upstream { port, connections }
}

async fn proxy(ports: Vec<u16>, loopback: Vec<u16>, answers: &[&'static str]) -> EgressProxy {
    EgressProxy::start(
        NavigationPolicy {
            routing: RoutingPolicy {
                max_url_length: 8_192,
                allowed_ports: ports,
            },
            loopback_ports: loopback,
        },
        Arc::new(ChangingLookup(Mutex::new(
            answers.iter().copied().collect(),
        ))),
    )
    .await
    .expect("a port")
}

/// Sends raw bytes to the proxy and returns all that comes back.
async fn ask(proxy: &EgressProxy, request: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port))
        .await
        .expect("the proxy listens");
    stream.write_all(request.as_bytes()).await.expect("a write");
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.ok();
    answer
}

fn get(host: &str, port: u16) -> String {
    format!("GET http://{host}:{port}/a?b HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
}

const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npage";

#[tokio::test]
async fn a_name_that_resolves_to_a_private_address_later_is_refused_then() {
    let service = upstream(OK.to_vec()).await;
    // The first answer is public and has nobody behind it. The second is the attack.
    let proxy = proxy(
        vec![service.port],
        Vec::new(),
        &["198.51.99.1", "127.0.0.1"],
    )
    .await;
    let job = proxy.begin_job();
    let gate = &proxy.gate;
    let target = format!("http://rebind.example:{}/", service.port)
        .parse()
        .expect("a URI");
    assert_eq!(
        gate.destinations("http", &target).await,
        Ok(vec![SocketAddr::from(([198, 51, 99, 1], service.port))]),
        "the address that is checked is the one to connect to"
    );
    assert_eq!(ask(&proxy, &get("rebind.example", service.port)).await, b"");
    assert!(job.violated());
    assert_eq!(service.connections.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn every_spelling_of_a_forbidden_address_is_refused() {
    let service = upstream(OK.to_vec()).await;
    let port = service.port;
    for host in [
        "127.0.0.1",
        "127.1",
        "2130706433",
        "0x7f.1",
        "0.0.0.0",
        "[::1]",
        "[::ffff:127.0.0.1]",
        "10.0.0.1",
        "192.168.1.1",
        "100.64.0.1",
        "169.254.169.254",
        "[fe80::1]",
        "[fd00::1]",
        "[2606:4700:4700::1111]",
        "localhost",
    ] {
        for request in [
            get(host, port),
            format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n"),
        ] {
            let proxy = proxy(vec![port], Vec::new(), &["127.0.0.1"]).await;
            let job = proxy.begin_job();
            assert!(ask(&proxy, &request).await.is_empty(), "{request}");
            assert!(job.violated(), "{request}");
        }
    }
    assert_eq!(service.connections.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_port_outside_the_policy_is_refused() {
    let service = upstream(OK.to_vec()).await;
    let proxy = proxy(vec![80, 443], vec![service.port], &["127.0.0.1"]).await;
    let job = proxy.begin_job();
    assert_eq!(ask(&proxy, &get("127.0.0.1", service.port)).await, b"");
    assert!(job.violated());
}

#[tokio::test]
async fn without_a_job_nothing_passes() {
    let service = upstream(OK.to_vec()).await;
    let proxy = proxy(vec![service.port], vec![service.port], &["127.0.0.1"]).await;
    let request = get("127.0.0.1", service.port);
    assert_eq!(ask(&proxy, &request).await, b"");
    let job = proxy.begin_job();
    assert!(ask(&proxy, &request).await.ends_with(b"page"));
    assert!(!job.violated());
    drop(job);
    assert_eq!(ask(&proxy, &request).await, b"");
    assert_eq!(service.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_job_receives_a_bounded_number_of_bytes() {
    let mut endless = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
    endless.resize(
        usize::try_from(MAX_JOB_BYTES).expect("64 MiB") + 4 * 1_024 * 1_024,
        b'x',
    );
    let service = upstream(endless).await;
    let proxy = proxy(vec![service.port], vec![service.port], &["127.0.0.1"]).await;
    let job = proxy.begin_job();
    let received = ask(&proxy, &get("127.0.0.1", service.port)).await.len();
    assert!(job.overspent());
    assert!(u64::try_from(received).expect("a length") <= MAX_JOB_BYTES + 1_024 * 1_024);
}

#[tokio::test]
async fn a_tunnel_carries_https_both_ways_and_nothing_else() {
    let service = upstream(b"answer of the server".to_vec()).await;
    let proxy = proxy(vec![service.port], vec![service.port], &["127.0.0.1"]).await;
    let job = proxy.begin_job();
    for (first, expected) in [
        (hello(&[b"h2", b"http/1.1"]), "answer of the server"),
        (hello(&[b"http/1.1"]), ""),
        (b"GET / HTTP/1.1\r\n\r\n".to_vec(), ""),
    ] {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port))
            .await
            .expect("the proxy listens");
        let connect = format!("CONNECT 127.0.0.1:{} HTTP/1.1\r\n\r\n", service.port);
        stream.write_all(connect.as_bytes()).await.expect("a write");
        let mut accepted = Vec::new();
        while !accepted.ends_with(b"\r\n\r\n") {
            accepted.push(stream.read_u8().await.expect("the tunnel opens"));
        }
        stream.write_all(&first).await.expect("a write");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.ok();
        assert_eq!(answer, expected);
    }
    assert_eq!(job.refused(), 2);
    assert_eq!(service.connections.load(Ordering::SeqCst), 1);
}
