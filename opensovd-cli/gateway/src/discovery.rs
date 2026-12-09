// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Upstream SOVD servers found via mDNS, for `--upstream-mdns-discovery`.
//!
//! A server announced as `_sovd._tcp` joins the federation as an upstream of
//! its entities once its `/version-info` names its API, and leaves when it
//! withdraws its announcement.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use http::{Method, Request, Uri};
use http_body_util::{BodyExt, Limited};
use opensovd_extra::{BrowseEvent, Browser, DiscoveredServer};
use opensovd_extra::{Federation, Upstream, UpstreamProxy};
use opensovd_server::Body;
use tokio::sync::Semaphore;
use tokio::task::{AbortHandle, JoinSet};
use tower::ServiceExt;

const TARGET: &str = "mdns";

/// The largest `/version-info` accepted from a discovered server.
const VERSION_INFO_LIMIT: usize = 1024 * 1024;

/// How the upstreams found are reached.
#[derive(Clone, Copy)]
pub struct Timeouts {
    /// For connecting to an upstream.
    pub connect: Duration,
    /// For what is asked to find out what an upstream has, including its
    /// `/version-info`.
    pub discovery: Duration,
    /// For the head of the response to a forwarded request, none for no
    /// limit.
    pub request: Option<Duration>,
}

/// Whether an endpoint reaches the gateway's own listener.
pub type OwnEndpoint = Arc<dyn Fn(SocketAddr) -> bool + Send + Sync>;

/// How many servers are probed at once.
const PROBES: usize = 8;

/// How many addresses of a server a probe tries, so that one announcement
/// cannot hold a probe for long.
const ADDRESSES: usize = 8;

/// When servers are probed.
#[derive(Clone, Copy)]
struct Pace {
    /// The wait before a server whose probe failed is probed again, as a
    /// server may announce itself before it serves. It doubles with each
    /// failure in a row.
    first_retry: Duration,
    /// The longest wait between the probes of a server.
    last_retry: Duration,
}

impl Pace {
    const DEFAULT: Self = Self {
        first_retry: Duration::from_secs(1),
        last_retry: Duration::from_secs(60),
    };

    /// The wait after a failed probe that was made `waited` after the one
    /// before, or at once.
    fn retry(self, waited: Duration) -> Duration {
        if waited.is_zero() {
            self.first_retry
        } else {
            waited.saturating_mul(2).min(self.last_retry)
        }
    }
}

/// What makes an announcement unusable however often it is probed, such as
/// an `https` accessurl, so that it is not probed again until it changes.
#[derive(Debug)]
struct Unusable(String);

impl std::fmt::Display for Unusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unusable {}

/// What a probe finds: the API of a server and the upstream that forwards
/// to it.
type ProbeFuture = Pin<Box<dyn Future<Output = anyhow::Result<(Uri, Upstream)>> + Send>>;

/// How a server is probed, [`upstream`] but in tests.
type Probe = Arc<dyn Fn(DiscoveredServer, Timeouts) -> ProbeFuture + Send + Sync>;

/// Where discovery learns of the servers there are.
trait Events: Send + 'static {
    /// The next server found or removed, or `None` once there are no more.
    fn next(&mut self) -> impl Future<Output = Option<BrowseEvent>> + Send;
}

impl Events for Browser {
    fn next(&mut self) -> impl Future<Output = Option<BrowseEvent>> + Send {
        Browser::next(self)
    }
}

/// The task that adds the servers a [`Browser`] finds to a [`Federation`].
/// Dropping it stops looking.
pub struct Discovery {
    task: tokio::task::JoinHandle<()>,
}

impl Discovery {
    /// Starts adding what `browser` finds to `federation`, but the gateway's
    /// own announcement `own`.
    pub fn start(
        browser: Browser,
        federation: Arc<Federation>,
        own: Option<OwnEndpoint>,
        timeouts: Timeouts,
    ) -> Self {
        let probe: Probe = Arc::new(
            |server: DiscoveredServer, timeouts: Timeouts| -> ProbeFuture {
                Box::pin(async move { upstream(&server, timeouts).await })
            },
        );
        let state = State::new(federation, own, timeouts, probe, Pace::DEFAULT);
        let task = tokio::spawn(run(browser, state));
        Self { task }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The outcome of the probe of a server.
struct Probed {
    name: String,
    /// Which probe of `name` this is, as a newer one replaces it.
    seq: u64,
    server: DiscoveredServer,
    result: anyhow::Result<(Uri, Upstream)>,
}

/// A probe that has not finished, or waits to be made again.
struct Pending {
    seq: u64,
    server: DiscoveredServer,
    /// How long the probe waited before it was made, zero for the first.
    waited: Duration,
    handle: AbortHandle,
}

/// What discovery knows, and does with the events of the browser.
struct State {
    federation: Arc<Federation>,
    own: Option<OwnEndpoint>,
    timeouts: Timeouts,
    probe: Probe,
    pace: Pace,
    /// What is known of each server added, so that an announcement repeated
    /// as it is does not ask for its `/version-info` again.
    known: HashMap<String, DiscoveredServer>,
    /// Permanently unusable snapshots, until they change or are removed.
    rejected: HashMap<String, DiscoveredServer>,
    /// The probes under way or to be made again, by server. A server that is
    /// removed or announced again leaves no stale probe that could add it.
    pending: HashMap<String, Pending>,
    probes: JoinSet<Probed>,
    permits: Arc<Semaphore>,
    seq: u64,
}

async fn run(mut events: impl Events, mut state: State) {
    loop {
        tokio::select! {
            event = events.next() => match event {
                Some(event) => {
                    state.event(event);
                }
                None => break,
            },
            Some(done) = state.probes.join_next(), if !state.probes.is_empty() => {
                // A probe that was aborted has been replaced or removed.
                if let Ok(probed) = done {
                    state.probed(probed);
                }
            }
        }
    }
}

impl State {
    fn new(
        federation: Arc<Federation>,
        own: Option<OwnEndpoint>,
        timeouts: Timeouts,
        probe: Probe,
        pace: Pace,
    ) -> Self {
        Self {
            federation,
            own,
            timeouts,
            probe,
            pace,
            known: HashMap::new(),
            rejected: HashMap::new(),
            pending: HashMap::new(),
            probes: JoinSet::new(),
            permits: Arc::new(Semaphore::new(PROBES)),
            seq: 0,
        }
    }

    fn is_own(&self, server: &DiscoveredServer) -> bool {
        self.own.as_ref().is_some_and(|own| {
            addresses(&server.addresses)
                .first()
                .is_some_and(|ip| own(SocketAddr::new(*ip, server.port)))
        })
    }

    fn event(&mut self, event: BrowseEvent) {
        match event {
            BrowseEvent::Resolved(server) => {
                if self.is_own(&server) {
                    // It may have named another server before.
                    self.forget(&server.fullname);
                    return;
                }
                if let Some(pending) = self.pending.get(&server.fullname) {
                    if pending.server == server {
                        return;
                    }
                    // Even an announcement matching the registered server
                    // supersedes a different probe already in flight.
                    if let Some(pending) = self.pending.remove(&server.fullname) {
                        pending.handle.abort();
                    }
                }
                if self.known.get(&server.fullname) == Some(&server) {
                    return;
                }
                if self.rejected.get(&server.fullname) == Some(&server) {
                    return;
                }
                self.rejected.remove(&server.fullname);
                self.probe(server, Duration::ZERO);
            }
            BrowseEvent::Removed(fullname) => {
                self.forget(&fullname);
            }
            _ => {}
        }
    }

    /// Asks `server` what it has after `wait`, instead of any probe of it
    /// before.
    fn probe(&mut self, server: DiscoveredServer, wait: Duration) {
        if let Some(old) = self.pending.remove(&server.fullname) {
            old.handle.abort();
        }
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let timeouts = self.timeouts;
        let probe = Arc::clone(&self.probe);
        let permits = Arc::clone(&self.permits);
        let name = server.fullname.clone();
        let task_server = server.clone();
        let own = self.own.clone();
        let handle = self.probes.spawn(async move {
            // It waits without a permit, so that a server that keeps failing
            // holds up the probes of no other.
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
            let result = {
                let _permit = permits.acquire_owned().await;
                // An address such as that of a container bridge may be one
                // of this host as well, and is not one to fall back to.
                let mut target = task_server.clone();
                if let Some(own) = own {
                    target
                        .addresses
                        .retain(|ip| !own(SocketAddr::new(*ip, target.port)));
                }
                probe(target, timeouts).await
            };
            Probed {
                name,
                seq,
                server: task_server,
                result,
            }
        });
        self.pending.insert(
            server.fullname.clone(),
            Pending {
                seq,
                server,
                waited: wait,
                handle,
            },
        );
    }

    /// Forgets the server `fullname` and its upstream, and what is on its way.
    fn forget(&mut self, fullname: &str) {
        if let Some(old) = self.pending.remove(fullname) {
            old.handle.abort();
        }
        self.known.remove(fullname);
        self.rejected.remove(fullname);
        if self.federation.remove_discovered(fullname) {
            tracing::info!(target: TARGET, server = %fullname, "Upstream left");
        }
    }

    fn probed(&mut self, probed: Probed) {
        let Probed {
            name,
            seq,
            server,
            result,
        } = probed;
        let waited = match self.pending.get(&name) {
            Some(pending) if pending.seq == seq => pending.waited,
            _ => return,
        };
        self.pending.remove(&name);
        if self.is_own(&server) {
            self.forget(&name);
            return;
        }
        match result {
            Ok((api, upstream)) => {
                tracing::info!(
                    target: TARGET,
                    server = %name,
                    identification = server.identification.as_deref().map(tracing::field::debug),
                    %api,
                    "Upstream found"
                );
                self.federation.add_discovered(&name, upstream);
                self.known.insert(name, server);
            }
            Err(error) if error.downcast_ref::<Unusable>().is_some() => {
                tracing::warn!(
                    target: TARGET,
                    server = %name,
                    error = format!("{error:#}"),
                    "Upstream found but not used"
                );
                self.known.remove(&name);
                self.rejected.insert(name.clone(), server);
                if self.federation.remove_discovered(&name) {
                    tracing::info!(target: TARGET, server = %name, "Upstream left");
                }
            }
            Err(error) => {
                let retry = self.pace.retry(waited);
                if waited.is_zero() {
                    tracing::warn!(
                        target: TARGET,
                        server = %name,
                        error = format!("{error:#}"),
                        ?retry,
                        "Upstream found but not used yet"
                    );
                } else {
                    tracing::debug!(
                        target: TARGET,
                        server = %name,
                        error = format!("{error:#}"),
                        ?retry,
                        "Upstream still not used"
                    );
                }
                // A known server is probed again only when its announcement
                // changed. What it announces now is unusable, so the upstream
                // it had is not what it offers anymore, even if that may be
                // for a moment only: it is added again once a probe succeeds.
                self.known.remove(&name);
                if self.federation.remove_discovered(&name) {
                    tracing::info!(target: TARGET, server = %name, "Upstream left");
                }
                // It is probed again for as long as it is announced so, which
                // a removal or another announcement of it ends.
                self.probe(server, retry);
            }
        }
    }
}

/// The API of `server` and the upstream that forwards to it.
async fn upstream(
    server: &DiscoveredServer,
    timeouts: Timeouts,
) -> anyhow::Result<(Uri, Upstream)> {
    let unusable = |reason: String| anyhow::Error::new(Unusable(reason));
    let (scheme, path) = server
        .access()
        .ok_or_else(|| unusable("the announcement has no valid accessurl".to_owned()))?;
    if !scheme.eq_ignore_ascii_case("http") {
        let reason = format!("only http upstreams are supported, the accessurl is {scheme}");
        return Err(unusable(reason));
    }
    let mut failure = unusable("the announcement has no usable address".to_owned());
    for ip in addresses(&server.addresses).into_iter().take(ADDRESSES) {
        match upstream_at(SocketAddr::new(ip, server.port), path, timeouts).await {
            Ok(found) => return Ok(found),
            Err(error) => failure = error.context(format!("at {ip}")),
        }
    }
    Err(failure)
}

/// The API at `origin`, whose `/version-info` is below `path`, and the
/// upstream that forwards to it.
async fn upstream_at(
    origin: SocketAddr,
    path: &str,
    timeouts: Timeouts,
) -> anyhow::Result<(Uri, Upstream)> {
    let root: Uri = format!("http://{origin}{path}")
        .parse()
        .map_err(|error| anyhow::Error::new(Unusable(format!("invalid accessurl: {error}"))))?;
    let base = api_path(&root, timeouts).await?;
    let api: Uri = format!("http://{origin}{base}")
        .parse()
        .context("invalid base_uri in /version-info")?;
    let proxy = UpstreamProxy::new(&api, timeouts.connect)?.request_timeout(timeouts.request);
    let upstream = Upstream::new(proxy.into_service()).discovery_timeout(timeouts.discovery);
    Ok((api, upstream))
}

/// The addresses to reach a server at: IPv4 first, and no IPv6 link-local one,
/// which needs a scope the announcement does not carry.
fn addresses(announced: &[IpAddr]) -> Vec<IpAddr> {
    let usable = |ip: &&IpAddr| match ip {
        IpAddr::V4(v4) => !v4.is_unspecified(),
        IpAddr::V6(v6) => !v6.is_unspecified() && !v6.is_unicast_link_local(),
    };
    let mut usable: Vec<_> = announced.iter().filter(usable).copied().collect();
    usable.sort_by_key(IpAddr::is_ipv6);
    usable
}

/// The path of the API below `root`, the parent of `/version-info`, as the
/// first entry of its `/version-info` names it, such as `/sovd/v1`.
async fn api_path(root: &Uri, timeouts: Timeouts) -> anyhow::Result<String> {
    // The proxy reads compressed JSON before it returns the response.
    let service = UpstreamProxy::new(root, timeouts.connect)?
        .json_limit(VERSION_INFO_LIMIT)
        .into_service();
    let request = Request::builder()
        .method(Method::GET)
        .uri("/version-info")
        .body(Body::new(String::new()))?;
    let body = tokio::time::timeout(timeouts.discovery, async {
        let Ok(response) = service.oneshot(request).await;
        let status = response.status();
        anyhow::ensure!(status.is_success(), "/version-info answered {status}");
        let body = Limited::new(response.into_body(), VERSION_INFO_LIMIT)
            .collect()
            .await
            .map_err(|error| anyhow::anyhow!("failed to read /version-info: {error}"))?;
        Ok(body.to_bytes())
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("/version-info did not answer in time")))?;
    base_path(&body)
}

/// The path of the `base_uri` of the first entry of a `/version-info` `body`.
/// Only the path is used, as the server is reached at the address it was
/// found at.
fn base_path(body: &[u8]) -> anyhow::Result<String> {
    let info: serde_json::Value = serde_json::from_slice(body).context("invalid /version-info")?;
    let base = info
        .pointer("/sovd_info/0/base_uri")
        .and_then(serde_json::Value::as_str)
        .context("/version-info names no base_uri")?;
    let base: Uri = base
        .parse()
        .with_context(|| format!("invalid base_uri {base:?} in /version-info"))?;
    Ok(base.path().trim_end_matches('/').to_owned())
}

#[cfg(test)]
mod tests;
