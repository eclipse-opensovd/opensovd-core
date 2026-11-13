// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! OpenSOVD Gateway server binary.

mod cli;
mod upstream;

use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use opensovd_core::Topology;
use opensovd_extra::{Federation, FederationLayer};
#[cfg(feature = "mock")]
use opensovd_mocks::create_mock_topology;
use opensovd_server::Server;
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

#[expect(clippy::print_stderr)]
fn main() -> ExitCode {
    let cli = cli::Cli::parse();

    if let Err(e) = libcli::init_tracing("warn,gw=info,srv=info,mdns=info,tower_http=debug", None) {
        eprintln!("Failed to initialize tracing: {e}");
        return ExitCode::FAILURE;
    }

    if let Err(e) = block_on(run(cli)) {
        eprintln!("Error: {e:?}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

fn block_on(future: impl Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(future);
    // Blocking tasks still running, such as a stuck file read, do not delay the exit.
    runtime.shutdown_background();
    result
}

async fn run(cli: cli::Cli) -> anyhow::Result<()> {
    tracing::info!(
        target: TARGET,
        version = %VENDOR_INFO.version,
        sha1 = %VENDOR_INFO.sha1,
        build_date = %VENDOR_INFO.build_date,
        "{}", cli::ABOUT);
    let args = &cli.server;

    let mut builder = Server::builder();
    #[cfg(feature = "tls")]
    if let Some(tls) = args.tls()? {
        builder = builder.tls(tls);
    }

    let listener = args.listen().await?;
    #[cfg(feature = "mdns")]
    let mdns = args.mdns(&listener)?;
    builder = builder.listener(listener);
    let topology = configure_topology(&cli).await;
    builder = builder.topology(topology.clone());

    let cors = args.cors();
    if cors.is_some() {
        tracing::info!(target: TARGET, "CORS enabled");
    }

    if let Some((path, dir)) = args.serve_dir()? {
        builder = builder.service(path, dir);
    }

    // Forwarding has to run inside auth, and layers run outside the auth of the
    // builder, so the gateway adds both.
    let uri = args.url();
    let base = uri.path().trim_end_matches('/');
    let federation = create_federation(&cli.upstream, topology, uri.scheme_str(), base)?;
    let auth = args
        .auth()?
        .map(|auth| auth.into_layer(Some(base).filter(|base| !base.is_empty())));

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
        .layer(tower::util::option_layer(auth))
        .layer(tower::util::option_layer(federation))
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
    shutdown_on_signal(server.serve(), shutdown_tx).await?;
    tracing::info!(target: TARGET, "Shutdown complete");

    Ok(())
}

/// Runs `serving` until a shutdown signal. Open connections then have
/// `SHUTDOWN_GRACE`, or until another signal, to finish.
async fn shutdown_on_signal(
    serving: impl Future<Output = std::io::Result<()>>,
    shutdown: oneshot::Sender<()>,
) -> std::io::Result<()> {
    tokio::pin!(serving);
    tokio::select! {
        result = &mut serving => return result,
        () = libcli::shutdown_signal() => {}
    }
    let _ = shutdown.send(());
    let reason = tokio::select! {
        result = &mut serving => return result,
        () = libcli::shutdown_signal() => "second signal",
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
fn create_federation(
    upstream: &cli::UpstreamArgs,
    topology: Topology,
    scheme: Option<&str>,
    base: &str,
) -> anyhow::Result<Option<FederationLayer>> {
    let upstreams = upstream::configured(&upstream.config()?)?;
    if upstreams.is_empty() {
        return Ok(None);
    }
    let federation = Federation::new(upstreams, topology)?
        .scheme(scheme.unwrap_or("http"))
        .base(base)
        .into_layer();
    Ok(Some(federation))
}
