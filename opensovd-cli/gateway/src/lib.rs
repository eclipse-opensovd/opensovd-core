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
//! opensovd_gateway::Gateway::new(options)
//!     .topology(topology)
//!     .run()
//!     .await
//! # }
//! ```
//!
//! The gateway's `SOVD_*` environment variables and command-line options apply
//! equally to an embedded gateway. The caller owns tracing initialization.
//! [`Gateway::shutdown`] permits the host to control graceful shutdown.
//!
//! The gateway builds its authentication from `--auth-*`. An application with
//! its own [`Auth`] passes it to [`Gateway::auth`] instead, and may not combine
//! it with `--auth-jwks`.

pub mod cli;
mod upstream;

use std::pin::Pin;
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

/// The gateway of the binary, set up with the parts an embedding application
/// supplies, and run by [`Gateway::run`].
#[must_use]
pub struct Gateway {
    cli: cli::Cli,
    topology: Option<Topology>,
    auth: Option<Auth>,
    shutdown: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl Gateway {
    /// The gateway of `cli`, with its empty or `--mock` topology, the auth of
    /// `--auth-*`, and shutdown on SIGTERM or Ctrl-C, of which a second one
    /// forces it.
    pub fn new(cli: cli::Cli) -> Self {
        Self {
            cli,
            topology: None,
            auth: None,
            shutdown: None,
        }
    }

    /// Serves `topology` instead, which cannot be combined with `--mock`.
    pub fn topology(mut self, topology: Topology) -> Self {
        self.topology = Some(topology);
        self
    }

    /// Authenticates and authorizes with `auth` instead, which cannot be
    /// combined with `--auth-jwks`.
    pub fn auth(mut self, auth: Auth) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Shuts down once `shutdown` resolves instead of on a signal. The server
    /// stops gracefully and any mDNS announcement is withdrawn; connections
    /// still open after a grace period of 5 seconds are dropped.
    pub fn shutdown(mut self, shutdown: impl Future<Output = ()> + Send + 'static) -> Self {
        self.shutdown = Some(Box::pin(shutdown));
        self
    }

    /// Runs the gateway until it shuts down. The caller initializes tracing
    /// if required.
    ///
    /// # Errors
    ///
    /// Returns an error if a supplied topology meets `--mock` or a supplied
    /// auth `--auth-jwks`, or if configuration, startup or serving fails.
    pub async fn run(self) -> anyhow::Result<()> {
        let Self {
            cli,
            topology,
            auth,
            shutdown,
        } = self;
        let topology = match topology {
            Some(topology) => {
                ensure_no_mock(&cli)?;
                topology
            }
            None => configure_topology(&cli).await,
        };
        if auth.is_some() {
            ensure_no_auth_options(&cli)?;
        }
        if let Some(shutdown) = shutdown {
            serve(cli, auth, topology, shutdown, std::future::pending()).await
        } else {
            let signal = libcli::shutdown_signal;
            serve(cli, auth, topology, signal(), signal()).await
        }
    }
}

#[cfg_attr(not(feature = "mock"), expect(clippy::unnecessary_wraps))]
fn ensure_no_mock(cli: &cli::Cli) -> anyhow::Result<()> {
    #[cfg(feature = "mock")]
    anyhow::ensure!(!cli.mock, "--mock cannot be used with a supplied topology");
    #[cfg(not(feature = "mock"))]
    let _ = cli;
    Ok(())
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
    let mdns = args.mdns(&listener)?;
    builder = builder.listener(listener);
    builder = builder.topology(topology.clone());
    // after auth, so that forwarded requests are authorized like any other
    let mut refresh = None;
    if let Some((layer, interval)) = create_federation(&cli.upstream, topology)? {
        let federation = layer.federation();
        federation.sync().await;
        refresh = interval.map(|interval| federation.refresh_every(interval));
        builder = builder.inner_layer(layer);
    }

    let cors = args.cors();
    if cors.is_some() {
        tracing::info!(target: TARGET, "CORS enabled");
    }

    if let Some((path, dir)) = args.serve_dir()? {
        builder = builder.service(path, dir);
    }

    #[cfg(feature = "mdns")]
    let (announcer_tx, announcer_rx) = oneshot::channel::<Option<opensovd_extra::MdnsAnnouncer>>();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    builder = builder.shutdown(async move {
        let _ = shutdown_rx.await;
        #[cfg(feature = "mdns")]
        if let Ok(Some(announcer)) = announcer_rx.await {
            announcer.shutdown().await;
        }
    });

    let server = builder
        .layer(opensovd_extra::trace::server_layer())
        .layer(tower::util::option_layer(cors))
        .base_uri(args.url().clone())?
        .vendor_info(VENDOR_INFO)
        .build()?;

    #[cfg(feature = "mdns")]
    {
        use anyhow::Context;

        let announcer = match mdns {
            Some(mdns) => Some(
                mdns.announce()
                    .await
                    .context("failed to announce via mDNS")?,
            ),
            None => None,
        };
        let _ = announcer_tx.send(announcer);
    }

    libcli::notify_ready();
    let result = shutdown_gracefully(server.serve(), shutdown, shutdown_tx, force).await;
    if let Some(refresh) = refresh {
        refresh.abort();
    }
    result?;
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

/// The layer that forwards to the upstreams, if there are any, and the time
/// between refreshes of their entities, if they are refreshed periodically.
fn create_federation(
    upstream: &cli::UpstreamArgs,
    topology: Topology,
) -> anyhow::Result<Option<(FederationLayer, Option<Duration>)>> {
    let config = upstream.config()?;
    let upstreams = upstream::configured(&config)?;
    if upstreams.is_empty() {
        return Ok(None);
    }
    let federation = Federation::new(upstreams, topology)?.into_layer();
    Ok(Some((federation, config.refresh_interval)))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::net::SocketAddr;

    use opensovd_core::Component;
    use opensovd_models::data::DataCategory;
    use opensovd_providers::data::{Constant, DataProviderBuilder};
    use opensovd_server::Authenticated;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// A file that lists `url` as the only upstream.
    fn upstream_file(name: &str, url: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("{}-{name}.toml", std::process::id()));
        std::fs::write(&path, format!("[[upstream]]\nurl = \"{url}\"\n")).unwrap();
        path
    }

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
        let task = tokio::spawn(
            Gateway::new(cli)
                .topology(Topology::default())
                .auth(Auth::new(OkToken, Authenticated))
                .shutdown(async {
                    let _ = stopped.await;
                })
                .run(),
        );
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
        let error = Gateway::new(cli)
            .topology(Topology::default())
            .auth(Auth::new(OkToken, Authenticated))
            .shutdown(std::future::pending())
            .run()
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
        // An upstream that does not answer: a forwarded request would be a 504.
        let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream = format!("http://{}/vehicle/v15", unused.local_addr().unwrap());
        drop(unused);
        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        let url = format!("http://{address}/sovd");
        let file = upstream_file("authorize", &upstream);
        let cli = cli::try_parse_from([
            OsStr::new("gateway"),
            OsStr::new("--url"),
            OsStr::new(&url),
            OsStr::new("--upstream-config"),
            file.as_os_str(),
        ])
        .unwrap();
        let (stop, stopped) = oneshot::channel();
        drop(reservation);
        let task = tokio::spawn(
            Gateway::new(cli)
                .topology(Topology::default())
                .auth(issuing_auth())
                .shutdown(async {
                    let _ = stopped.await;
                })
                .run(),
        );
        let issued = post(address, "/sovd/v1/authorize").await;
        std::fs::remove_file(&file).unwrap();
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
        let error = Gateway::new(cli)
            .topology(Topology::default())
            .auth(Auth::new(OkToken, Authenticated))
            .shutdown(std::future::pending())
            .run()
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
        let error = Gateway::new(cli)
            .topology(Topology::default())
            .shutdown(std::future::pending())
            .run()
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
        let error = Gateway::new(cli)
            .topology(Topology::default())
            .shutdown(std::future::pending())
            .run()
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
        let file = upstream_file("topology", &remote);
        let cli = cli::try_parse_from([
            OsStr::new("gateway"),
            OsStr::new("--url"),
            OsStr::new(&url),
            OsStr::new("--upstream-config"),
            file.as_os_str(),
        ])
        .unwrap();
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
        let task = tokio::spawn(
            Gateway::new(cli)
                .topology(topology)
                .shutdown(async {
                    let _ = stopped.await;
                })
                .run(),
        );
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
        std::fs::remove_file(&file).unwrap();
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

    async fn start_upstream(
        id: &str,
    ) -> (
        SocketAddr,
        oneshot::Sender<()>,
        tokio::task::JoinHandle<Result<(), std::io::Error>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let topology = Topology::default();
        topology.write().await.add_component(Component::new(id, id));
        let (stop, stopped) = oneshot::channel();
        let server = Server::builder()
            .listener(listener)
            .base_uri(format!("http://{address}/remote"))
            .unwrap()
            .topology(topology)
            .shutdown(async {
                let _ = stopped.await;
            })
            .build()
            .unwrap();
        (
            address,
            stop,
            tokio::spawn(async move { server.serve().await }),
        )
    }

    #[tokio::test]
    async fn upstreams_come_from_the_config_file() {
        let (first, first_stop, first_task) = start_upstream("first").await;
        let (second, second_stop, second_task) = start_upstream("second").await;
        let file =
            std::env::temp_dir().join(format!("gateway-upstreams-{}.toml", std::process::id()));
        std::fs::write(
            &file,
            format!(
                "[[upstream]]\nurl = \"http://{first}/remote/v1\"\n\n\
                 [[upstream]]\nurl = \"http://{second}/remote/v1\"\n"
            ),
        )
        .unwrap();

        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        let url = format!("http://{address}/sovd");
        let cli = cli::try_parse_from([
            OsStr::new("gateway"),
            OsStr::new("--url"),
            OsStr::new(&url),
            OsStr::new("--upstream-config"),
            file.as_os_str(),
        ])
        .unwrap();
        let (stop, stopped) = oneshot::channel();
        drop(reservation);
        let task = tokio::spawn(
            Gateway::new(cli)
                .topology(Topology::default())
                .shutdown(async {
                    let _ = stopped.await;
                })
                .run(),
        );
        let components = tokio::time::timeout(Duration::from_secs(5), async {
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
        std::fs::remove_file(&file).unwrap();
        assert!(components.starts_with("HTTP/1.1 200"), "{components}");
        assert!(components.contains("\"id\":\"first\""), "{components}");
        assert!(components.contains("\"id\":\"second\""), "{components}");

        stop.send(()).unwrap();
        first_stop.send(()).unwrap();
        second_stop.send(()).unwrap();
        for task in [first_task, second_task] {
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    async fn http_get(address: SocketAddr, path: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8(response).unwrap()
    }

    #[tokio::test]
    async fn entities_of_an_upstream_that_went_down_stay_listed_and_answer_504() {
        let (upstream, upstream_stop, upstream_task) = start_upstream("remote").await;
        let file = upstream_file("down", &format!("http://{upstream}/remote/v1"));
        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        let url = format!("http://{address}/sovd");
        let cli = cli::try_parse_from([
            OsStr::new("gateway"),
            OsStr::new("--url"),
            OsStr::new(&url),
            OsStr::new("--upstream-config"),
            file.as_os_str(),
        ])
        .unwrap();
        let (stop, stopped) = oneshot::channel();
        drop(reservation);
        let task = tokio::spawn(
            Gateway::new(cli)
                .topology(Topology::default())
                .shutdown(async {
                    let _ = stopped.await;
                })
                .run(),
        );
        let components = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if tokio::net::TcpStream::connect(address).await.is_ok() {
                    break http_get(address, "/sovd/v1/components").await;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("gateway started");
        std::fs::remove_file(&file).unwrap();
        assert!(components.contains("\"id\":\"remote\""), "{components}");

        upstream_stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), upstream_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();

        let components = http_get(address, "/sovd/v1/components").await;
        assert!(components.contains("\"id\":\"remote\""), "{components}");
        let faults = http_get(address, "/sovd/v1/components/remote/faults").await;
        assert!(faults.starts_with("HTTP/1.1 504"), "{faults}");
        assert!(faults.contains("server-unavailable"), "{faults}");

        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
