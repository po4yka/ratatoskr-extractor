//! The only way from Chromium to a network: a filtering proxy inside the worker.
//!
//! Chromium has many ways to open a connection, and no list of switched-off features is complete.
//! The proxy resolves a name once, checks every address of the answer, and connects to exactly
//! those addresses. So it does not matter which part of a page asks, and an answer of DNS that
//! changes later has no effect.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use extractor_url_routing::{
    DnsLookup, LookupFuture, ResolutionError, ValidatingResolver, normalize, validate_address,
};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt as _, Empty};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::NavigationPolicy;
use crate::client_hello::{self, Opening};

/// Bytes that one job may receive, all connections together.
const MAX_JOB_BYTES: u64 = 64 * 1_024 * 1_024;
/// Time for one connection attempt, and for the first bytes of a tunnel.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The proxy of one Chromium process. It listens until it is dropped.
#[derive(Debug)]
pub(crate) struct EgressProxy {
    port: u16,
    dead_end: u16,
    gate: Arc<Gate>,
    _listeners: tokio::task::JoinSet<()>,
}

struct Gate {
    policy: NavigationPolicy,
    resolver: ValidatingResolver<SharedLookup>,
    job: Mutex<Option<Arc<Traffic>>>,
}

struct SharedLookup(Arc<dyn DnsLookup>);

/// What the connections of one job did. Dropping the [`Job`] closes them.
#[derive(Debug, Default)]
pub(crate) struct Traffic {
    ended: CancellationToken,
    violated: AtomicBool,
    refused: AtomicU64,
    received: AtomicU64,
}

/// The time in which the proxy serves. Without a job it refuses everything.
#[derive(Debug)]
pub(crate) struct Job {
    gate: Arc<Gate>,
    traffic: Arc<Traffic>,
}

/// Why a connection is not made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum Refusal {
    #[error("no job is running")]
    NoJob,
    #[error("the destination violates the policy")]
    Policy,
    #[error("the destination is unreachable")]
    Unreachable,
    #[error("the request is malformed")]
    Malformed,
}

type Body = BoxBody<Bytes, hyper::Error>;

impl DnsLookup for SharedLookup {
    fn lookup(&self, host: String) -> LookupFuture<'_> {
        self.0.lookup(host)
    }
}

impl std::fmt::Debug for Gate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Gate").finish_non_exhaustive()
    }
}

impl EgressProxy {
    pub(crate) async fn start(
        policy: NavigationPolicy,
        lookup: Arc<dyn DnsLookup>,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let dead_end = closed.local_addr()?.port();
        let gate = Arc::new(Gate {
            policy,
            resolver: ValidatingResolver::new(SharedLookup(lookup)),
            job: Mutex::new(None),
        });
        let accepting = Arc::clone(&gate);
        let mut listeners = tokio::task::JoinSet::new();
        listeners.spawn(accept(listener, move |stream| {
            tokio::spawn(serve(stream, Arc::clone(&accepting)));
        }));
        listeners.spawn(accept(closed, drop));
        Ok(Self {
            port,
            dead_end,
            gate,
            _listeners: listeners,
        })
    }

    /// The proxy for the browser context of a job.
    pub(crate) fn address(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// A proxy that serves nothing. Chromium itself gets it: the browser connects to its vendor
    /// without being asked, also while a job runs.
    pub(crate) fn dead_end(&self) -> String {
        format!("http://127.0.0.1:{}", self.dead_end)
    }

    /// Opens the proxy for one job. The jobs of a worker follow each other.
    pub(crate) fn begin_job(&self) -> Job {
        let traffic = Arc::new(Traffic::default());
        self.gate.set_job(Some(Arc::clone(&traffic)));
        Job {
            gate: Arc::clone(&self.gate),
            traffic,
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.gate.set_job(None);
        self.traffic.ended.cancel();
    }
}

impl Job {
    /// Whether something asked for a destination that the policy forbids.
    pub(crate) fn violated(&self) -> bool {
        self.traffic.violated.load(Ordering::Relaxed)
    }

    /// Whether the job received more than it may.
    pub(crate) fn overspent(&self) -> bool {
        self.traffic.received.load(Ordering::Relaxed) > MAX_JOB_BYTES
    }

    /// Destinations that the policy forbids, and tunnels that carry no ordinary HTTPS.
    pub(crate) fn refused(&self) -> u64 {
        self.traffic.refused.load(Ordering::Relaxed)
    }
}

impl Traffic {
    /// Counts received bytes, and ends the job's connections above the limit.
    fn receive(&self, length: usize) {
        let length = u64::try_from(length).unwrap_or(u64::MAX);
        if self.received.fetch_add(length, Ordering::Relaxed) + length > MAX_JOB_BYTES {
            self.ended.cancel();
        }
    }
}

impl Gate {
    fn set_job(&self, job: Option<Arc<Traffic>>) {
        *self.job.lock().unwrap_or_else(PoisonError::into_inner) = job;
    }

    fn job(&self) -> Option<Arc<Traffic>> {
        self.job
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Returns the addresses to connect to. No later step looks at the name again.
    async fn destinations(&self, scheme: &str, target: &Uri) -> Result<Vec<SocketAddr>, Refusal> {
        let authority = target.authority().ok_or(Refusal::Malformed)?;
        let url = normalize(&format!("{scheme}://{authority}/"), &self.policy.routing)
            .map_err(|_| Refusal::Policy)?;
        let url = url.normalized();
        let port = url.port_or_known_default().ok_or(Refusal::Malformed)?;
        let addresses = match url.host().ok_or(Refusal::Malformed)? {
            url::Host::Ipv4(address)
                if address == Ipv4Addr::LOCALHOST && self.policy.loopback_ports.contains(&port) =>
            {
                vec![address.into()]
            }
            url::Host::Domain("localhost") if self.policy.loopback_ports.contains(&port) => {
                vec![Ipv4Addr::LOCALHOST.into()]
            }
            url::Host::Ipv4(address) => vec![address.into()],
            url::Host::Ipv6(address) => vec![address.into()],
            url::Host::Domain(host) => self
                .resolver
                .resolve_host(host)
                .await
                .map_err(|error| match error {
                    ResolutionError::Policy { .. } => Refusal::Policy,
                    _ => Refusal::Unreachable,
                })?
                .into_iter()
                .map(|address| address.ip())
                .collect(),
        };
        for address in &addresses {
            let excepted = address.is_loopback() && self.policy.loopback_ports.contains(&port);
            if !excepted && validate_address(*address).is_err() {
                return Err(Refusal::Policy);
            }
        }
        Ok(addresses
            .into_iter()
            .map(|address| SocketAddr::new(address, port))
            .collect())
    }
}

async fn accept(listener: TcpListener, serve: impl Fn(TcpStream)) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => serve(stream),
            // The process has no free descriptor. A connection that ends frees one.
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

async fn serve(stream: TcpStream, gate: Arc<Gate>) {
    let service = hyper::service::service_fn(move |request| answer(Arc::clone(&gate), request));
    // An error is a closed connection. Chromium sees it, and nobody else has to know.
    hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await
        .ok();
}

/// Serves one request of Chromium. An error closes the connection without an answer, because
/// Chromium would show an answer to a plain request as if it were the page.
async fn answer(gate: Arc<Gate>, request: Request<Incoming>) -> Result<Response<Body>, Refusal> {
    let job = gate.job().ok_or(Refusal::NoJob)?;
    let served = tokio::select! {
        () = job.ended.cancelled() => Err(Refusal::NoJob),
        served = async {
            if request.method() == Method::CONNECT {
                tunnel(&gate, &job, request).await
            } else {
                forward(&gate, &job, request).await
            }
        } => served,
    };
    if served.as_ref().err() == Some(&Refusal::Policy) {
        job.violated.store(true, Ordering::Relaxed);
        job.refused.fetch_add(1, Ordering::Relaxed);
    }
    served
}

async fn connect(addresses: &[SocketAddr]) -> Result<TcpStream, Refusal> {
    for address in addresses {
        if let Ok(Ok(stream)) =
            tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await
        {
            return Ok(stream);
        }
    }
    Err(Refusal::Unreachable)
}

async fn forward(
    gate: &Gate,
    job: &Arc<Traffic>,
    mut request: Request<Incoming>,
) -> Result<Response<Body>, Refusal> {
    if request.uri().scheme_str() != Some("http") {
        return Err(Refusal::Malformed);
    }
    let addresses = gate.destinations("http", request.uri()).await?;
    let host = request
        .uri()
        .authority()
        .and_then(|authority| HeaderValue::from_str(authority.as_str()).ok())
        .ok_or(Refusal::Malformed)?;
    let path = request
        .uri()
        .path_and_query()
        .map_or("/", |path| path.as_str())
        .parse::<Uri>()
        .map_err(|_| Refusal::Malformed)?;
    *request.uri_mut() = path;
    remove_connection_headers(request.headers_mut());
    request.headers_mut().insert(header::HOST, host);

    let stream = connect(&addresses).await?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake::<_, Incoming>(TokioIo::new(stream))
            .await
            .map_err(|_| Refusal::Unreachable)?;
    let ended = job.ended.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = ended.cancelled() => {}
            _ = connection => {}
        }
    });
    let mut response = sender
        .send_request(request)
        .await
        .map_err(|_| Refusal::Unreachable)?;
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        return Err(Refusal::Malformed);
    }
    remove_connection_headers(response.headers_mut());
    let job = Arc::clone(job);
    Ok(response.map(|body| {
        body.map_frame(move |frame| {
            job.receive(frame.data_ref().map_or(0, Bytes::len));
            frame
        })
        .boxed()
    }))
}

fn remove_connection_headers(headers: &mut HeaderMap) {
    let named = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| name.trim().parse::<HeaderName>().ok())
        .collect::<Vec<_>>();
    for name in named {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

async fn tunnel(
    gate: &Gate,
    job: &Arc<Traffic>,
    request: Request<Incoming>,
) -> Result<Response<Body>, Refusal> {
    let addresses = gate.destinations("https", request.uri()).await?;
    let job = Arc::clone(job);
    tokio::spawn(async move {
        let Ok(upgraded) = hyper::upgrade::on(request).await else {
            return;
        };
        tokio::select! {
            () = job.ended.cancelled() => {}
            () = carry(TokioIo::new(upgraded), &addresses, &job) => {}
        }
    });
    Ok(Response::new(
        Empty::new().map_err(|never| match never {}).boxed(),
    ))
}

/// Carries a tunnel whose first bytes are those of an ordinary HTTPS connection.
///
/// The destination is contacted only after that. A connection for a `WebSocket`, with or without TLS,
/// and any other protocol ends here.
async fn carry(
    mut chromium: TokioIo<hyper::upgrade::Upgraded>,
    addresses: &[SocketAddr],
    job: &Traffic,
) {
    let mut first = Vec::new();
    let opening = tokio::time::timeout(CONNECT_TIMEOUT, async {
        loop {
            match client_hello::classify(&first) {
                Opening::Incomplete => {}
                decided => return decided,
            }
            if !matches!(chromium.read_buf(&mut first).await, Ok(length) if length > 0) {
                return Opening::Incomplete;
            }
        }
    })
    .await;
    match opening {
        Ok(Opening::Https) => {}
        Ok(Opening::Other) => {
            job.refused.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // Chromium opened the tunnel for later and sent nothing.
        Ok(Opening::Incomplete) | Err(_) => return,
    }
    let Ok(mut server) = connect(addresses).await else {
        return;
    };
    if server.write_all(&first).await.is_err() {
        return;
    }
    let (mut from_server, mut to_server) = server.split();
    let (mut from_chromium, mut to_chromium) = tokio::io::split(chromium);
    let up = async {
        tokio::io::copy(&mut from_chromium, &mut to_server)
            .await
            .ok();
        to_server.shutdown().await.ok();
    };
    let down = async {
        let mut chunk = vec![0; 16 * 1_024];
        while let Ok(length @ 1..) = from_server.read(&mut chunk).await {
            job.receive(length);
            let Some(received) = chunk.get(..length) else {
                break;
            };
            if to_chromium.write_all(received).await.is_err() {
                break;
            }
        }
        to_chromium.shutdown().await.ok();
    };
    tokio::join!(up, down);
}

#[cfg(test)]
mod tests;
