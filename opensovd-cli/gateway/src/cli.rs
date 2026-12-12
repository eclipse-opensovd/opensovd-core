// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Command-line interface definitions.

use clap::Parser;
use libcli::ServerArgs;

pub const ABOUT: &str = "OpenSOVD Gateway Server";

const VERSION_STRING: &str = concat!(
    env!("VERSION"),
    " (",
    env!("COMMIT_SHA"),
    " ",
    env!("BUILD_DATE"),
    ")"
);

#[derive(Parser)]
#[command(name = "opensovd-gateway")]
#[command(version = VERSION_STRING)]
#[command(about = ABOUT)]
#[command(after_help = examples())]
pub struct Cli {
    #[command(flatten)]
    pub server: ServerArgs,

    /// Enable mock entities for testing and development.
    #[cfg(feature = "mock")]
    #[arg(long, env = "SOVD_MOCK")]
    pub mock: bool,
}

/// The examples for the options this build has.
fn examples() -> String {
    [
        "\
Examples:
  # Listen on all interfaces on port 8080
  opensovd-gateway --url http://0.0.0.0:8080/sovd

  # Custom base URI path
  opensovd-gateway --url http://localhost:7690/api/sovd

  # Behind a reverse proxy at 10.0.0.1
  opensovd-gateway --url http://0.0.0.0:8080/sovd --trusted-proxy 10.0.0.1
",
        #[cfg(unix)]
        "
  # Listen on a Unix socket (filesystem path)
  opensovd-gateway --unix-socket /tmp/opensovd.sock
",
        #[cfg(target_os = "linux")]
        "
  # Listen on an abstract Unix socket
  opensovd-gateway --unix-socket @opensovd
",
        #[cfg(feature = "mdns")]
        "
  # Announce via mDNS on the diagnostic port
  opensovd-gateway --url http://0.0.0.0:7690/sovd --mdns-id ABC123456789 --mdns-interface eth1
",
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use clap::CommandFactory;

    use super::Cli;

    #[test]
    fn every_option_has_an_env_var_named_after_it() {
        for arg in Cli::command().get_arguments() {
            let long = arg.get_long().unwrap();
            let env = format!("SOVD_{}", long.to_uppercase().replace('-', "_"));
            assert_eq!(arg.get_env(), Some(OsStr::new(&env)), "--{long}");
        }
    }
}
