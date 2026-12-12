// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

use clap::Args;
use opensovd_server::TrustedProxy;

const HEADING: &str = "Reverse Proxy Options";

/// The `--trusted-proxy` option.
#[derive(Args)]
#[group(skip)]
#[command(about = None, long_about = None)]
pub struct ProxyArgs {
    /// Peer IP address or CIDR whose `Forwarded` and `X-Forwarded-*` headers set
    /// the host and scheme of generated links, e.g. 10.0.0.0/8. Repeatable.
    /// Without it, the headers are ignored. Never matches a Unix socket peer.
    #[arg(
        id = "trusted_proxy",
        help_heading = HEADING,
        long = "trusted-proxy",
        value_name = "IP|CIDR",
        env = "SOVD_TRUSTED_PROXY",
        value_delimiter = ','
    )]
    trusted_proxies: Vec<TrustedProxy>,
}

impl ProxyArgs {
    /// The `--trusted-proxy` peers, none by default.
    #[must_use]
    pub fn trusted_proxies(&self) -> &[TrustedProxy] {
        &self.trusted_proxies
    }
}
