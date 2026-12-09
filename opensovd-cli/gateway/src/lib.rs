// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Reusable OpenSOVD gateway runner.
//!
//! An embedding application constructs a [`Topology`] with its own providers,
//! parses the ordinary gateway options, and runs the same gateway as the binary:
//!
//! ```no_run
//! # async fn example() -> anyhow::Result<()> {
//! let topology = opensovd_core::Topology::default();
//! // Register components, apps and providers in the topology here.
//! let options = opensovd_gateway::cli::try_parse_from(std::env::args_os())?;
//! opensovd_gateway::run(options, topology).await
//! # }
//! ```
//!
//! The gateway's `SOVD_*` environment variables and command-line options apply
//! equally to an embedded gateway. The caller owns tracing initialization.
//! [`run_with_shutdown`] permits the host to control graceful shutdown.
//!
//! The gateway builds its authentication from `--auth-*`. An application with
//! its own [`Auth`] passes it to [`run_with_auth`] or
//! [`run_with_auth_and_shutdown`] instead, and may not combine it with `--auth-jwks`.

pub mod cli;
#[cfg(feature = "mdns")]
mod discovery;
mod upstream;

use std::time::Duration;

use opensovd_core::Topology;
use opensovd_extra::{Federation, FederationLayer};
#[cfg(feature = "mock")]
use opensovd_mocks::create_mock_topology;
use opensovd_server::{Auth, Server};
use serde::Serialize;
use tokio::sync::oneshot;

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "jsonschema", derive(schemars::JsonSchema))]
struct OpenSovdInfo {
    version: &'static str,
    sha1: &'static str,
    build_date: &'static str,
    name: &'static str,
}

const TARGET: &str = "gw";

const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

const VENDOR_INFO: OpenSovdInfo = OpenSovdInfo {
    version: env!("VERSION"),
    sha1: env!("COMMIT_SHA"),
    build_date: env!("BUILD_DATE"),
    name: "OpenSOVD",
};

/// Runs the gateway with its usual empty or mock topology and signal handling.
///
/// # Errors
///
/// Returns an error if configuration, startup or serving fails.
pub async fn run_default(cli: cli::Cli) -> anyhow::Result<()> {
    let topology = configure_topology(&cli).await;
    serve(
        cli,
        None,
        topology,
        libcli::shutdown_signal(),
        libcli::shutdown_signal(),
    )
    .await
}

/// Runs the gateway with a caller-provided topology and signal handling.
///
/// The caller initializes tracing if required. `--mock` cannot be combined
/// with a supplied topology; use [`run_default`] for the mock topology.
///
/// # Errors
///
/// Returns an error if configuration, startup or serving fails.
pub async fn run(cli: cli::Cli, topology: Topology) -> anyhow::Result<()> {
    ensure_no_mock(&cli)?;
    serve(
        cli,
        None,
        topology,
        libcli::shutdown_signal(),
        libcli::shutdown_signal(),
    )
    .await
}

/// Runs the gateway until `shutdown` resolves, using a caller-provided topology.
///
/// On shutdown the server stops gracefully and any mDNS announcement is withdrawn.
/// Connections still open after a grace period of 5 seconds are dropped.
/// The caller initializes tracing if required.
///
/// # Errors
///
/// Returns an error if `--mock` is selected, or configuration, startup or serving fails.
pub async fn run_with_shutdown(
    cli: cli::Cli,
    topology: Topology,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    ensure_no_mock(&cli)?;
    serve(cli, None, topology, shutdown, std::future::pending()).await
}

#[cfg_attr(not(feature = "mock"), expect(clippy::unnecessary_wraps))]
fn ensure_no_mock(cli: &cli::Cli) -> anyhow::Result<()> {
    #[cfg(feature = "mock")]
    anyhow::ensure!(!cli.mock, "--mock cannot be used with a supplied topology");
    #[cfg(not(feature = "mock"))]
    let _ = cli;
    Ok(())
}

/// Runs the gateway with a caller-provided topology and [`Auth`], and signal handling.
///
/// The `--auth-*` options do not build the authentication here; see
/// [`run_with_auth_and_shutdown`].
///
/// # Errors
///
/// Returns an error if configuration, startup or serving fails.
pub async fn run_with_auth(cli: cli::Cli, topology: Topology, auth: Auth) -> anyhow::Result<()> {
    ensure_no_mock(&cli)?;
    ensure_no_auth_options(&cli)?;
    serve(
        cli,
        Some(auth),
        topology,
        libcli::shutdown_signal(),
        libcli::shutdown_signal(),
    )
    .await
}

/// Runs the gateway with a caller-provided topology and [`Auth`] until `shutdown` resolves.
///
/// For an application that authenticates and authorizes requests itself. The
/// caller initializes tracing if required.
///
/// # Errors
///
/// Returns an error if `--mock` or `--auth-jwks` is selected, as the supplied
/// topology and `auth` replace them, or if configuration, startup or serving
/// fails.
pub async fn run_with_auth_and_shutdown(
    cli: cli::Cli,
    topology: Topology,
    auth: Auth,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    ensure_no_mock(&cli)?;
    ensure_no_auth_options(&cli)?;
    serve(cli, Some(auth), topology, shutdown, std::future::pending()).await
}

fn ensure_no_auth_options(cli: &cli::Cli) -> anyhow::Result<()> {
    anyhow::ensure!(
        !cli.server.auth_enabled(),
        "--auth-jwks cannot be used with supplied auth"
    );
    Ok(())
}

/// Serves the gateway, with `auth` if supplied, or else the auth of `--auth-*`.
async fn serve(
    cli: cli::Cli,
    auth: Option<Auth>,
    topology: Topology,
    shutdown: impl Future<Output = ()>,
    force: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    tracing::info!(
        target: TARGET,
        version = %VENDOR_INFO.version,
        sha1 = %VENDOR_INFO.sha1,
        build_date = %VENDOR_INFO.build_date,
        "{}", cli::ABOUT);
    let args = &cli.server;

    let mut builder = Server::builder();
    let auth = match auth {
        Some(auth) => Some(auth),
        None => args.auth()?,
    };
    if let Some(auth) = auth {
        builder = builder.auth(auth);
    }
    #[cfg(feature = "tls")]
    if let Some(tls) = args.tls()? {
        builder = builder.tls(tls);
    }

    let listener = args.listen().await?;
    #[cfg(feature = "mdns")]
    let announcement = args.mdns(&listener)?;
    builder = builder.listener(listener);
    builder = builder.topology(topology.clone());
    // after auth, so that forwarded requests are authorized like any other
    let federation = create_federation(&cli.upstream, topology)?;
    if let Some(federation) = &federation {
        builder = builder.inner_layer(federation.clone());
    }
    #[cfg(feature = "mdns")]
    let mdns = Mdns {
        announcement,
        discovery: configure_discovery(&cli, federation.as_ref())?,
    };
    #[cfg(not(feature = "mdns"))]
    let _ = federation;

    let cors = args.cors();
    if cors.is_some() {
        tracing::info!(target: TARGET, "CORS enabled");
    }

    if let Some((path, dir)) = args.serve_dir()? {
        builder = builder.service(path, dir);
    }

    #[cfg(feature = "mdns")]
    let (mdns_tx, mdns_rx) = oneshot::channel::<MdnsRunning>();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    builder = builder.shutdown(async move {
        let _ = shutdown_rx.await;
        #[cfg(feature = "mdns")]
        if let Ok(running) = mdns_rx.await {
            running.shutdown().await;
        }
    });

    let server = builder
        .layer(opensovd_extra::trace::server_layer())
        .layer(tower::util::option_layer(cors))
        .base_uri(args.url().clone())?
        .vendor_info(VENDOR_INFO)
        .build()?;

    #[cfg(feature = "mdns")]
    let _ = mdns_tx.send(mdns.start().await?);

    libcli::notify_ready();
    shutdown_gracefully(server.serve(), shutdown, shutdown_tx, force).await?;
    tracing::info!(target: TARGET, "Shutdown complete");

    Ok(())
}

/// Runs `serving` until `shutdown` resolves. Open connections then have
/// `SHUTDOWN_GRACE`, or until `force` resolves, to finish.
async fn shutdown_gracefully(
    serving: impl Future<Output = std::io::Result<()>>,
    shutdown: impl Future<Output = ()>,
    trigger: oneshot::Sender<()>,
    force: impl Future<Output = ()>,
) -> std::io::Result<()> {
    tokio::pin!(serving);
    tokio::select! {
        result = &mut serving => return result,
        () = shutdown => {}
    }
    let _ = trigger.send(());
    let reason = tokio::select! {
        result = &mut serving => return result,
        () = force => "second signal",
        () = tokio::time::sleep(SHUTDOWN_GRACE) => "grace period ended",
    };
    tracing::warn!(target: TARGET, reason, "Shutdown forced");
    Ok(())
}

#[cfg_attr(not(feature = "mock"), expect(clippy::unused_async))]
async fn configure_topology(cli: &cli::Cli) -> Topology {
    #[cfg(feature = "mock")]
    let topology = if cli.mock {
        tracing::info!(target: TARGET, "Mock topology enabled");
        create_mock_topology().await
    } else {
        Topology::default()
    };

    #[cfg(not(feature = "mock"))]
    let topology = {
        let _ = cli;
        Topology::default()
    };

    topology
}

/// The layer that forwards to the upstreams, if there are any.
/// What the gateway does via mDNS once it serves.
#[cfg(feature = "mdns")]
struct Mdns {
    /// Its own announcement, with `--mdns-id`.
    announcement: Option<opensovd_extra::Announcement>,
    /// The search for upstreams, with `--enable-mdns-upstream-discovery`.
    discovery: Option<DiscoveryConfig>,
}

/// The search for upstreams via mDNS, ready to start.
#[cfg(feature = "mdns")]
struct DiscoveryConfig {
    browser: opensovd_extra::Browser,
    federation: std::sync::Arc<Federation>,
    timeouts: discovery::Timeouts,
}

/// What runs via mDNS until the gateway shuts down.
#[cfg(feature = "mdns")]
struct MdnsRunning {
    announcer: Option<opensovd_extra::MdnsAnnouncer>,
    discovery: Option<discovery::Discovery>,
}

#[cfg(feature = "mdns")]
impl Mdns {
    /// Announces the gateway, then looks for upstreams but itself.
    async fn start(self) -> anyhow::Result<MdnsRunning> {
        use anyhow::Context;

        let announcer = match self.announcement {
            Some(announcement) => Some(
                announcement
                    .announce()
                    .await
                    .context("failed to announce via mDNS")?,
            ),
            None => None,
        };
        let discovery = self.discovery.map(|config| {
            let own = announcer
                .as_ref()
                .map(|announcer| -> discovery::OwnEndpoint {
                    std::sync::Arc::new(announcer.endpoint_source())
                });
            discovery::Discovery::start(config.browser, config.federation, own, config.timeouts)
        });
        Ok(MdnsRunning {
            announcer,
            discovery,
        })
    }
}

#[cfg(feature = "mdns")]
impl MdnsRunning {
    /// Stops looking for upstreams and withdraws the announcement.
    async fn shutdown(self) {
        drop(self.discovery);
        if let Some(announcer) = self.announcer {
            announcer.shutdown().await;
        }
    }
}

/// The search for upstreams via mDNS, if `--enable-mdns-upstream-discovery`
/// asks for it, which adds them to `federation`.
#[cfg(feature = "mdns")]
fn configure_discovery(
    cli: &cli::Cli,
    federation: Option<&FederationLayer>,
) -> anyhow::Result<Option<DiscoveryConfig>> {
    use anyhow::Context;

    let Some(federation) = federation.filter(|_| cli.upstream.mdns_discovery) else {
        return Ok(None);
    };
    let browser = opensovd_extra::Browser::new(cli.server.mdns_interfaces())
        .context("failed to look for upstreams via mDNS")?;
    Ok(Some(DiscoveryConfig {
        browser,
        federation: std::sync::Arc::clone(federation.federation()),
        timeouts: discovery::Timeouts {
            connect: Duration::from_secs(cli.upstream.upstream_connect_timeout),
            discovery: Duration::from_secs(cli.upstream.upstream_discovery_timeout),
            request: cli.upstream.request_timeout(),
        },
    }))
}

fn create_federation(
    upstream: &cli::UpstreamArgs,
    topology: Topology,
) -> anyhow::Result<Option<FederationLayer>> {
    let upstreams = upstream::configured(&upstream.config()?)?;
    #[cfg(feature = "mdns")]
    let (discovers, forward_authorization) = (
        upstream.mdns_discovery,
        upstream.mdns_discovery_forward_authorization,
    );
    #[cfg(not(feature = "mdns"))]
    let (discovers, forward_authorization) = (false, false);
    if upstreams.is_empty() && !discovers {
        return Ok(None);
    }
    let federation = Federation::new(upstreams, topology)?
        .forward_authorization_to_discovered(forward_authorization)
        .into_layer();
    Ok(Some(federation))
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use opensovd_core::Component;
    use opensovd_models::data::DataCategory;
    use opensovd_providers::data::{Constant, DataProviderBuilder};
    use opensovd_server::Authenticated;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// Authenticates the token `ok` only.
    struct OkToken;

    impl opensovd_server::Authenticator for OkToken {
        fn authenticate(
            &self,
            parts: &http::request::Parts,
        ) -> Result<Option<opensovd_server::Principal>, opensovd_server::AuthError> {
            Ok(parts
                .headers
                .get(http::header::AUTHORIZATION)
                .filter(|value| *value == "Bearer ok")
                .map(|_| principal()))
        }
    }

    fn principal() -> opensovd_server::Principal {
        opensovd_server::Principal {
            subject: "user".to_owned(),
            roles: Vec::new(),
            scopes: Vec::new(),
            claims: serde_json::Map::new(),
        }
    }

    async fn get(address: SocketAddr, authorization: Option<&str>) -> String {
        let authorization =
            authorization.map_or(String::new(), |value| format!("Authorization: {value}\r\n"));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(mut stream) = tokio::net::TcpStream::connect(address).await {
                    let request = format!(
                        "GET /sovd/version-info HTTP/1.1\r\nHost: localhost\r\n{authorization}Connection: close\r\n\r\n"
                    );
                    stream.write_all(request.as_bytes()).await.unwrap();
                    let mut response = Vec::new();
                    stream.read_to_end(&mut response).await.unwrap();
                    break String::from_utf8(response).unwrap();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("gateway started")
    }

    #[tokio::test]
    async fn supplied_auth_is_enforced_and_shuts_down() {
        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        let url = format!("http://{address}/sovd");
        let cli = cli::try_parse_from(["gateway", "--url", &url]).unwrap();
        let (stop, stopped) = oneshot::channel();
        drop(reservation);
        let task = tokio::spawn(run_with_auth_and_shutdown(
            cli,
            Topology::default(),
            Auth::new(OkToken, Authenticated),
            async {
                let _ = stopped.await;
            },
        ));
        let anonymous = get(address, None).await;
        assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");
        let wrong = get(address, Some("Bearer no")).await;
        assert!(wrong.starts_with("HTTP/1.1 401"), "{wrong}");
        let valid = get(address, Some("Bearer ok")).await;
        assert!(valid.starts_with("HTTP/1.1 200"), "{valid}");
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn supplied_auth_cannot_be_combined_with_jwks() {
        let cli = cli::try_parse_from([
            "gateway",
            "--auth-jwks",
            "jwks.json",
            "--auth-issuer",
            "issuer",
        ])
        .unwrap();
        let error = run_with_auth_and_shutdown(
            cli,
            Topology::default(),
            Auth::new(OkToken, Authenticated),
            std::future::pending(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("--auth-jwks"));
    }

    /// Allows a call of `/v1/authorize` without a token, and the rest with one.
    struct OpenAuthorize;

    impl opensovd_server::Authorizer for OpenAuthorize {
        fn authorize(&self, access: &opensovd_server::Access<'_>) -> bool {
            access.principal.is_some() || access.route == Some("/v1/authorize")
        }
    }

    fn issuing_auth() -> Auth {
        Auth::new(OkToken, OpenAuthorize)
            .with_authorize(opensovd_server::MethodRouter::new().post(|| async { "issued" }))
    }

    async fn post(address: SocketAddr, path: &str) -> String {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(mut stream) = tokio::net::TcpStream::connect(address).await {
                    let request = format!(
                        "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    stream.write_all(request.as_bytes()).await.unwrap();
                    let mut response = Vec::new();
                    stream.read_to_end(&mut response).await.unwrap();
                    break String::from_utf8(response).unwrap();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("gateway started")
    }

    #[tokio::test]
    async fn supplied_authorize_is_served_before_the_upstreams_and_the_stub() {
        // An upstream that does not answer: a forwarded request would be a 502.
        let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream = format!("http://{}/vehicle/v15", unused.local_addr().unwrap());
        drop(unused);
        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        let url = format!("http://{address}/sovd");
        let cli =
            cli::try_parse_from(["gateway", "--url", &url, "--upstream-url", &upstream]).unwrap();
        let (stop, stopped) = oneshot::channel();
        drop(reservation);
        let task = tokio::spawn(run_with_auth_and_shutdown(
            cli,
            Topology::default(),
            issuing_auth(),
            async {
                let _ = stopped.await;
            },
        ));
        let issued = post(address, "/sovd/v1/authorize").await;
        assert!(issued.starts_with("HTTP/1.1 200"), "{issued}");
        assert!(issued.ends_with("issued"), "{issued}");
        // Only the route the authorizer names is open.
        let token = post(address, "/sovd/v1/token").await;
        assert!(token.starts_with("HTTP/1.1 401"), "{token}");
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[cfg(feature = "mock")]
    #[tokio::test]
    async fn supplied_auth_cannot_be_combined_with_mock() {
        let cli = cli::try_parse_from(["gateway", "--mock"]).unwrap();
        let error = run_with_auth_and_shutdown(
            cli,
            Topology::default(),
            Auth::new(OkToken, Authenticated),
            std::future::pending(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("--mock"));
    }

    #[test]
    fn invalid_arguments_are_returned_to_the_caller() {
        assert!(cli::try_parse_from(["gateway", "--not-an-option"]).is_err());
        #[cfg(feature = "mdns")]
        assert!(cli::try_parse_from(["gateway", "--mdns-id", ""]).is_err());
    }

    #[cfg(feature = "mock")]
    #[tokio::test]
    async fn supplied_topology_cannot_be_combined_with_mock() {
        let cli = cli::try_parse_from(["gateway", "--mock"]).unwrap();
        let error = run_with_shutdown(cli, Topology::default(), std::future::pending())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("--mock"));
    }

    #[test]
    fn invalid_cors_is_returned_not_exited() {
        let error = cli::try_parse_from(["gateway", "--cors-origin", "*", "--cors-credentials"])
            .err()
            .unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
    }

    #[cfg(feature = "mdns")]
    #[tokio::test]
    async fn mdns_on_loopback_is_rejected() {
        let cli = cli::try_parse_from([
            "gateway",
            "--url",
            "http://127.0.0.1:0/sovd",
            "--mdns-id",
            "test-id",
        ])
        .unwrap();
        let error = run_with_shutdown(cli, Topology::default(), std::future::pending())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("loopback"));
    }

    #[tokio::test]
    async fn supplied_topology_is_served_alongside_upstream_and_shuts_down() {
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let upstream_topology = Topology::default();
        upstream_topology
            .write()
            .await
            .add_component(Component::new("remote", "Remote"));
        let (upstream_stop, upstream_stopped) = oneshot::channel();
        let upstream = Server::builder()
            .listener(upstream_listener)
            .base_uri(format!("http://{upstream_addr}/remote"))
            .unwrap()
            .topology(upstream_topology)
            .shutdown(async {
                let _ = upstream_stopped.await;
            })
            .build()
            .unwrap();
        let upstream_task = tokio::spawn(async move { upstream.serve().await });

        // The runner binds from its URL; reserve an ephemeral port until just before startup.
        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        let url = format!("http://{address}/sovd");
        let remote = format!("http://{upstream_addr}/remote/v1");
        let cli =
            cli::try_parse_from(["gateway", "--url", &url, "--upstream-url", &remote]).unwrap();
        let provider = DataProviderBuilder::new()
            .read_data(
                "example.version",
                "Version",
                &DataCategory::IdentData,
                Constant::new("1.0.0").unwrap(),
            )
            .build()
            .unwrap();
        let topology = Topology::default();
        topology
            .write()
            .await
            .add_component(Component::new("local", "Local").with_data_provider(provider));
        let (stop, stopped) = oneshot::channel();
        drop(reservation);
        let task = tokio::spawn(run_with_shutdown(cli, topology, async {
            let _ = stopped.await;
        }));
        let response = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(mut stream) = tokio::net::TcpStream::connect(address).await {
                    stream.write_all(b"GET /sovd/v1/components HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await.unwrap();
                    let mut response = Vec::new();
                    stream.read_to_end(&mut response).await.unwrap();
                    break String::from_utf8(response).unwrap();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("gateway started");
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("\"id\":\"local\""), "{response}");
        assert!(response.contains("\"id\":\"remote\""), "{response}");
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        stream.write_all(b"GET /sovd/v1/components/local/data/example.version HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("1.0.0"), "{response}");
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        upstream_stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), upstream_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
