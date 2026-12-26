//! Chromium-backed render execution with isolation, interception, and budgets.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chromiumoxide::Page;
use chromiumoxide::browser::Browser;
use chromiumoxide::cdp::browser_protocol::browser::{
    BrowserContextId, EventDownloadWillBegin, SetDownloadBehaviorBehavior,
    SetDownloadBehaviorParams,
};
use chromiumoxide::cdp::browser_protocol::fetch::{
    EnableParams, EventRequestPaused, FailRequestParams, RequestPattern, RequestStage,
};
use chromiumoxide::cdp::browser_protocol::network::{
    ErrorReason, EventResponseReceived, ResourceType,
};
use chromiumoxide::cdp::browser_protocol::page::GetFrameTreeParams;
use chromiumoxide::cdp::browser_protocol::target::{
    CreateBrowserContextParams, CreateTargetParams, DisposeBrowserContextParams,
};
use extractor_url_routing::{RoutingPolicy, SystemDnsLookup, normalize};
use futures_util::StreamExt as _;
use render_job::{NetworkEvidence, RedirectHop, RenderCommand, RenderFailureClass};
use tokio_util::sync::CancellationToken;

use crate::chromium::Chromium;
use crate::egress::{EgressProxy, Job};
use crate::{RenderOutcome, WorkerError};

/// Time for Chromium to open or to close the context of a job. A healthy one needs milliseconds.
const CONTEXT_TIMEOUT: Duration = Duration::from_secs(5);

/// Navigation policy for the worker: shared SSRF rules plus a test-only loopback escape.
#[derive(Debug, Clone)]
pub struct NavigationPolicy {
    /// URL and port rules applied to every navigation hop.
    pub routing: RoutingPolicy,
    /// Ports of `127.0.0.1` and `localhost` that may be reached; integration tests only.
    pub loopback_ports: Vec<u16>,
}

impl Default for NavigationPolicy {
    fn default() -> Self {
        Self {
            routing: RoutingPolicy {
                max_url_length: 8_192,
                allowed_ports: vec![80, 443],
            },
            loopback_ports: Vec::new(),
        }
    }
}

/// Renders pages through a shared Chromium process, one isolated context per job.
#[derive(Debug)]
pub struct ChromiumExecutor {
    browser: tokio::sync::Mutex<(Browser, Chromium)>,
    proxy: EgressProxy,
    routing: RoutingPolicy,
    lost: CancellationToken,
}

/// Why the executor could not start or complete a rendering.
#[derive(Debug, thiserror::Error)]
pub enum ExecutorError {
    /// Chromium failed to launch or answer.
    #[error("chromium is unavailable")]
    BrowserUnavailable(#[from] chromiumoxide::error::CdpError),
    /// A budget was exceeded; the class names which one.
    #[error("render exceeded its budget")]
    Budget(RenderFailureClass),
    /// A navigation destination violated the SSRF policy.
    #[error("navigation target violates the SSRF policy")]
    PolicyBlocked,
    /// Launch configuration was rejected.
    #[error("chromium launch configuration is invalid: {0}")]
    InvalidLaunchConfig(String),
}

impl From<ExecutorError> for WorkerError {
    fn from(error: ExecutorError) -> Self {
        match error {
            ExecutorError::BrowserUnavailable(source) => {
                tracing::warn!(error = %source, "chromium failed");
                WorkerError::Failed(RenderFailureClass::BrowserUnavailable)
            }
            ExecutorError::Budget(class) => WorkerError::Failed(class),
            ExecutorError::PolicyBlocked => WorkerError::Failed(RenderFailureClass::PolicyBlocked),
            ExecutorError::InvalidLaunchConfig(message) => {
                tracing::warn!(message = %message, "chromium launch configuration rejected");
                WorkerError::Failed(RenderFailureClass::BrowserUnavailable)
            }
        }
    }
}

impl ChromiumExecutor {
    /// Launches one shared headless Chromium process under the production navigation policy.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutorError`] when launch fails.
    pub fn launch(
        chrome_bin: Option<String>,
    ) -> impl std::future::Future<Output = Result<Self, ExecutorError>> + Send {
        Self::launch_with_policy(chrome_bin, NavigationPolicy::default())
    }

    /// Launches with an explicit navigation policy; integration tests allow loopback ports.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutorError`] when launch fails.
    pub async fn launch_with_policy(
        chrome_bin: Option<String>,
        policy: NavigationPolicy,
    ) -> Result<Self, ExecutorError> {
        let routing = policy.routing.clone();
        let proxy = EgressProxy::start(policy, Arc::new(SystemDnsLookup))
            .await
            .map_err(|error| ExecutorError::InvalidLaunchConfig(error.to_string()))?;
        let (process, address) = Chromium::start(chrome_bin.as_deref(), &proxy.dead_end()).await?;
        let (browser, mut handler) = Browser::connect(address).await?;
        let lost = CancellationToken::new();
        let ended = lost.clone();
        tokio::spawn(async move {
            // Drives the CDP connection; dropping it would stall every command.
            while handler.next().await.is_some() {}
            ended.cancel();
        });
        Ok(Self {
            browser: tokio::sync::Mutex::new((browser, process)),
            proxy,
            routing,
            lost,
        })
    }

    /// Renders one command target inside a fresh isolated browser context.
    ///
    /// However the job ends, nothing of it goes on: its connections are closed, and its context is
    /// disposed. When Chromium does not confirm that, the process is ended.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutorError`] when the browser fails or a budget is exceeded.
    pub async fn render(&self, command: &RenderCommand) -> Result<RenderOutcome, ExecutorError> {
        if normalize(&command.url, &self.routing).is_err() {
            return Err(ExecutorError::PolicyBlocked);
        }
        let mut guard = self.browser.lock().await;
        let (browser, process) = &mut *guard;
        let unavailable = ExecutorError::Budget(RenderFailureClass::BrowserUnavailable);
        let created = tokio::time::timeout(
            CONTEXT_TIMEOUT,
            browser.execute(
                CreateBrowserContextParams::builder()
                    .proxy_server(self.proxy.address())
                    // Addresses of loopback go to the proxy too.
                    .proxy_bypass_list("<-loopback>")
                    .build(),
            ),
        )
        .await;
        let Ok(Ok(created)) = created else {
            self.lost.cancel();
            process.kill();
            return Err(unavailable);
        };
        let context = created.result.browser_context_id;

        let job = self.proxy.begin_job();
        let total = Duration::from_millis(command.budgets.total_timeout_ms);
        let outcome =
            tokio::time::timeout(total, render_in_context(browser, command, &context, &job))
                .await
                .unwrap_or(Err(ExecutorError::Budget(RenderFailureClass::TotalTimeout)));
        let (violated, overspent) = (job.violated(), job.overspent());
        drop(job);
        let disposed = tokio::time::timeout(
            CONTEXT_TIMEOUT,
            browser.execute(DisposeBrowserContextParams::new(context)),
        )
        .await;
        if !matches!(disposed, Ok(Ok(_))) {
            tracing::warn!("Chromium did not close the context of a job; ending the process");
            self.lost.cancel();
            process.kill();
        }
        match outcome {
            _ if overspent => Err(ExecutorError::Budget(RenderFailureClass::SizeLimit)),
            // The refused destination was that of the page itself. A page that loaded holds nothing
            // from a refused destination, so it stays a result.
            Err(ExecutorError::Budget(RenderFailureClass::NavigationFailed)) if violated => {
                Err(ExecutorError::PolicyBlocked)
            }
            outcome => outcome,
        }
    }
}

async fn render_in_context(
    browser: &Browser,
    command: &RenderCommand,
    context: &BrowserContextId,
    job: &Job,
) -> Result<RenderOutcome, ExecutorError> {
    let blocked = Arc::new(AtomicU64::new(0));
    deny_downloads(browser, context, &blocked).await?;
    // The page is created blank: the single navigation below is the only load of the job.
    let target = CreateTargetParams::builder()
        .url("about:blank")
        .browser_context_id(context.clone())
        .build()
        .map_err(ExecutorError::InvalidLaunchConfig)?;
    let page = browser.new_page(target).await?;
    deny_heavy_resources(&page, &blocked).await?;
    let hops_log: Arc<std::sync::Mutex<Vec<RedirectHop>>> = Arc::default();
    if let Ok(mut responses) = page.event_listener::<EventResponseReceived>().await {
        let hops_task = Arc::clone(&hops_log);
        tokio::spawn(async move {
            while let Some(event) = responses.next().await {
                if let Ok(mut hops) = hops_task.lock() {
                    hops.push(RedirectHop {
                        url: event.response.url.clone(),
                        status: u16::try_from(event.response.status).unwrap_or(0),
                        media_type: Some(event.response.mime_type.clone()),
                    });
                }
            }
        });
    }

    let navigation = Duration::from_millis(command.budgets.navigation_timeout_ms);
    tokio::time::timeout(navigation, async {
        page.goto(command.url.as_str()).await.ok();
        // Give hydration a short settle window instead of waiting forever on network idle.
        tokio::time::sleep(Duration::from_millis(750)).await;
    })
    .await
    .map_err(|_| ExecutorError::Budget(RenderFailureClass::NavigationTimeout))?;

    if !shows_a_loaded_page(&page).await? {
        return Err(ExecutorError::Budget(RenderFailureClass::NavigationFailed));
    }
    let dom = page
        .content()
        .await
        .map_err(ExecutorError::BrowserUnavailable)?;
    if dom.len() > command.budgets.max_dom_bytes {
        return Err(ExecutorError::Budget(RenderFailureClass::SizeLimit));
    }

    Ok(RenderOutcome {
        final_url: page
            .url()
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| command.url.clone()),
        dom: dom.into_bytes(),
        evidence: NetworkEvidence {
            hops: hops_log.lock().map_or_default(|hops| hops.clone()),
            blocked_requests: blocked.load(Ordering::Relaxed) + job.refused(),
        },
    })
}

/// Chromium shows a page of its own when a load fails, and stays blank for a download.
async fn shows_a_loaded_page(page: &Page) -> Result<bool, ExecutorError> {
    let tree = page.execute(GetFrameTreeParams::default()).await?;
    let frame = &tree.result.frame_tree.frame;
    Ok(frame.unreachable_url.is_none() && frame.url != "about:blank")
}

async fn deny_downloads(
    browser: &Browser,
    context: &BrowserContextId,
    blocked: &Arc<AtomicU64>,
) -> Result<(), ExecutorError> {
    let mut downloads = browser.event_listener::<EventDownloadWillBegin>().await?;
    let behavior = SetDownloadBehaviorParams::builder()
        .behavior(SetDownloadBehaviorBehavior::Deny)
        .browser_context_id(context.clone())
        .events_enabled(true)
        .build()
        .map_err(ExecutorError::InvalidLaunchConfig)?;
    browser.execute(behavior).await?;
    let blocked = Arc::downgrade(blocked);
    tokio::spawn(async move {
        // The listener belongs to the browser, so it has to end with the job.
        while let Some(blocked) = downloads.next().await.and(blocked.upgrade()) {
            blocked.fetch_add(1, Ordering::Relaxed);
        }
    });
    Ok(())
}

/// Images, fonts and media have no text. This saves traffic; the proxy keeps the address policy.
async fn deny_heavy_resources(page: &Page, blocked: &Arc<AtomicU64>) -> Result<(), ExecutorError> {
    // The listener is registered before the domain is enabled so the first paused request is
    // never lost.
    let mut paused = page.event_listener::<EventRequestPaused>().await?;
    let patterns = [ResourceType::Image, ResourceType::Font, ResourceType::Media].map(|heavy| {
        RequestPattern::builder()
            .url_pattern("*")
            .resource_type(heavy)
            .request_stage(RequestStage::Request)
            .build()
    });
    page.execute(EnableParams::builder().patterns(patterns).build())
        .await?;
    let page = page.clone();
    let blocked = Arc::clone(blocked);
    tokio::spawn(async move {
        while let Some(event) = paused.next().await {
            let denial =
                FailRequestParams::new(event.request_id.clone(), ErrorReason::BlockedByClient);
            if page.execute(denial).await.is_ok() {
                blocked.fetch_add(1, Ordering::Relaxed);
            }
        }
    });
    Ok(())
}

impl crate::RenderExecutor for ChromiumExecutor {
    async fn render(&self, command: &RenderCommand) -> Result<RenderOutcome, WorkerError> {
        Ok(ChromiumExecutor::render(self, command).await?)
    }

    fn usable(&self) -> bool {
        !self.lost.is_cancelled()
    }
}
