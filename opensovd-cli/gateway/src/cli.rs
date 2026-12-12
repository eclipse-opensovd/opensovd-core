// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Command-line interface definitions.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use clap::{Args, Parser};
use http::Uri;
use libcli::ServerArgs;
use opensovd_server::UpstreamFile;

pub const ABOUT: &str = "OpenSOVD Gateway Server";
const UPSTREAM_HEADING: &str = "Upstream Options";

/// Seconds an upstream gets to connect, unless its entry in the file says
/// otherwise.
const DEFAULT_CONNECT_TIMEOUT: u64 = 5;

/// Seconds an upstream gets to answer a discovery request, unless its entry
/// in the file says otherwise.
const DEFAULT_DISCOVERY_TIMEOUT: u64 = 5;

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

    #[command(flatten)]
    pub upstream: UpstreamArgs,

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
        "
  # Forward what the gateway does not serve to the upstreams listed in a TOML file,
  # such as a classic diagnostic adapter (CDA)
  opensovd-gateway --mock --upstream-config upstreams.toml
",
    ]
    .concat()
}

/// Parses the command line, and exits with the usage text on an error.
#[must_use]
pub fn parse() -> Cli {
    Cli::parse()
}

/// Parses gateway arguments and environment without exiting the process on error.
///
/// # Errors
///
/// Returns a clap error for invalid arguments or configuration.
pub fn try_parse_from<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    Cli::try_parse_from(args)
}

#[derive(Args)]
pub struct UpstreamArgs {
    /// TOML file that lists the upstream SOVD servers, in the order of its
    /// [[upstream]] tables. Each table has a `url` and optionally
    /// `connect_timeout` and `discovery_timeout` in seconds. The `url` is the
    /// base URL of the upstream's API, such as the classic diagnostic adapter
    /// at http://localhost:20002/vehicle/v15, or unix:<socket>[:<base path>],
    /// such as unix:///run/cda.sock:/vehicle/v15, to connect over a Unix
    /// domain socket. The connect timeout, 5 seconds by default, limits
    /// connecting. The discovery timeout, 5 seconds by default, limits what
    /// the gateway asks an upstream to find out what it has: `/`,
    /// `/components`, `/apps` and `/areas`, whose entities it lists as its
    /// own, and `/`, which it combines with its own. Without an answer in
    /// time, `/` goes on with the others and the upstream's entities stay as
    /// they were.
    ///
    /// Requests the gateway does not serve itself go to the upstreams, and
    /// their responses are returned with their references to them pointing at
    /// the gateway: entities the gateway does not hold, functions, custom
    /// collections, and locks. The path below the gateway's API version is
    /// appended to the upstream's URL. Without this option, the gateway
    /// answers everything itself.
    ///
    /// All upstreams serve their entities, whose ids have to be unique across
    /// them; if several have an id, the first of them in the file answers for
    /// it. A vehicle lock is acquired on all upstreams. Everything else goes
    /// to the first upstream.
    #[arg(
        help_heading = UPSTREAM_HEADING,
        long = "upstream-config",
        value_name = "FILE",
        env = "SOVD_UPSTREAM_CONFIG"
    )]
    pub upstream_config: Option<PathBuf>,

    /// Seconds between two refreshes of the entities of all upstreams, which
    /// the gateway lists as its own. The gateway asks the upstreams for them
    /// at start, and again for a request that names an unknown entity, at
    /// most once every few seconds. With 0, the default, there is no periodic
    /// refresh: an entity that an upstream removes stays listed until one of
    /// those refreshes.
    #[arg(
        help_heading = UPSTREAM_HEADING,
        long = "upstream-refresh-interval",
        value_name = "SECONDS",
        env = "SOVD_UPSTREAM_REFRESH_INTERVAL",
        default_value_t = 0
    )]
    pub upstream_refresh_interval: u64,
}

/// The upstreams of validated [`UpstreamArgs`].
pub struct UpstreamConfig {
    /// The upstreams, in the order of the file, which decides between equal
    /// entity ids and makes the first take what has a single answer.
    pub upstreams: Vec<UpstreamSpec>,
    /// The time between two refreshes of the upstreams' entities, if they are
    /// refreshed periodically.
    pub refresh_interval: Option<Duration>,
}

/// An upstream with its timeouts.
pub struct UpstreamSpec {
    pub endpoint: Endpoint,
    /// How long to wait for a connection to the upstream.
    pub connect_timeout: Duration,
    /// How long the upstream gets to answer what the gateway asks to find out
    /// what it has.
    pub discovery_timeout: Duration,
}

/// Where an upstream's API is, by how the gateway connects to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// Base URL of the upstream's API, `http://` with a host and no query.
    Tcp(Uri),
    /// An upstream at a Unix domain socket.
    #[cfg(unix)]
    UnixSocket {
        /// Path of the socket, or `@name` for an abstract socket on Linux.
        socket: String,
        /// Path of the upstream's API, such as `/vehicle/v15`, or empty.
        base: String,
    },
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp(url) => url.fmt(f),
            #[cfg(unix)]
            Self::UnixSocket { socket, base } if base.is_empty() => write!(f, "unix:{socket}"),
            #[cfg(unix)]
            Self::UnixSocket { socket, base } => write!(f, "unix:{socket}:{base}"),
        }
    }
}

impl UpstreamArgs {
    /// The validated upstreams, none without `--upstream-config`.
    ///
    /// # Errors
    ///
    /// Returns an error naming the file and the upstream whose entry is
    /// invalid.
    pub fn config(&self) -> anyhow::Result<UpstreamConfig> {
        let Some(path) = &self.upstream_config else {
            return Ok(UpstreamConfig {
                upstreams: Vec::new(),
                refresh_interval: None,
            });
        };
        let file = path.display();
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read --upstream-config {file}"))?;
        let parsed = UpstreamFile::parse(&text)
            .with_context(|| format!("invalid --upstream-config {file}"))?;
        let mut upstreams: Vec<UpstreamSpec> = Vec::new();
        for (at, entry) in parsed.upstream.iter().enumerate() {
            let number = at.saturating_add(1);
            let endpoint = upstream_url(&entry.url)
                .with_context(|| format!("invalid upstream {number} in {file}"))?;
            // The same upstream twice would take a vehicle lock twice.
            anyhow::ensure!(
                !upstreams
                    .iter()
                    .any(|before| same_url(&before.endpoint, &endpoint)),
                "upstream {number} in {file}: url {endpoint} is given more than once"
            );
            upstreams.push(UpstreamSpec {
                endpoint,
                connect_timeout: Duration::from_secs(
                    entry.connect_timeout.unwrap_or(DEFAULT_CONNECT_TIMEOUT),
                ),
                discovery_timeout: Duration::from_secs(
                    entry.discovery_timeout.unwrap_or(DEFAULT_DISCOVERY_TIMEOUT),
                ),
            });
        }
        let refresh_interval = (self.upstream_refresh_interval > 0)
            .then(|| Duration::from_secs(self.upstream_refresh_interval));
        Ok(UpstreamConfig {
            upstreams,
            refresh_interval,
        })
    }
}

fn upstream_url(url: &str) -> anyhow::Result<Endpoint> {
    #[cfg(unix)]
    if let Some(rest) = url.strip_prefix("unix:") {
        return unix_socket_upstream_url(url, rest);
    }
    #[cfg(not(unix))]
    anyhow::ensure!(
        !url.starts_with("unix:"),
        "url {url}: Unix domain sockets are not supported on this platform"
    );
    let uri: Uri = url.parse().with_context(|| format!("invalid url {url}"))?;
    anyhow::ensure!(
        uri.scheme_str() == Some("http"),
        "url must be an http:// URL, got {url}"
    );
    anyhow::ensure!(uri.query().is_none(), "url must not have a query");
    anyhow::ensure!(
        uri.authority().is_some(),
        "url must include host:port, got {url}"
    );
    Ok(Endpoint::Tcp(uri))
}

/// An upstream at a Unix domain socket, `unix:<socket>[:<base path>]`, such as
/// `unix:///run/cda.sock:/vehicle/v15`. The socket is an absolute path, or
/// `@name` for an abstract socket on Linux. The base path starts at the first
/// `:/`, so the socket may contain `:` but not `:/`.
#[cfg(unix)]
fn unix_socket_upstream_url(url: &str, rest: &str) -> anyhow::Result<Endpoint> {
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let (socket, base) = rest
        .split_once(":/")
        .map_or((rest, String::new()), |(socket, base)| {
            (socket, format!("/{base}"))
        });
    let abstract_name = cfg!(target_os = "linux") && socket.starts_with('@');
    anyhow::ensure!(
        socket.starts_with('/') || abstract_name,
        "url must name the socket as an absolute path, got {url}"
    );
    let socket = normal_socket(socket, abstract_name);
    anyhow::ensure!(socket.len() > 1, "url must name the socket, got {url}");
    // Built now so that a socket the platform cannot address, such as one too
    // long for it, fails at startup rather than on every request.
    socket_address(&socket).with_context(|| format!("invalid socket in url {url}"))?;
    anyhow::ensure!(!base.contains(['?', '#']), "url must not have a query");
    if !base.is_empty() {
        base.parse::<http::uri::PathAndQuery>()
            .with_context(|| format!("invalid base path in url {url}"))?;
    }
    Ok(Endpoint::UnixSocket { socket, base })
}

/// `socket` spelled one way only, so that spellings of one socket are the same
/// upstream: a path without `.` segments, repeated `/` or a trailing `/`. A
/// `..` stays, as it may cross a symlink. An abstract name is a name, and
/// stays as it is.
#[cfg(unix)]
fn normal_socket(socket: &str, abstract_name: bool) -> String {
    if abstract_name {
        return socket.to_owned();
    }
    std::path::Path::new(socket)
        .components()
        .collect::<PathBuf>()
        .to_str()
        .map_or_else(|| socket.to_owned(), str::to_owned)
}

/// The address of `socket`, a path or, on Linux, `@name` for an abstract
/// socket.
#[cfg(unix)]
fn socket_address(socket: &str) -> std::io::Result<std::os::unix::net::SocketAddr> {
    #[cfg(target_os = "linux")]
    if let Some(name) = socket.strip_prefix('@') {
        use std::os::linux::net::SocketAddrExt;
        return std::os::unix::net::SocketAddr::from_abstract_name(name);
    }
    std::os::unix::net::SocketAddr::from_pathname(socket)
}

/// Whether `a` and `b` are the same upstream: the scheme and the host ignore
/// case (RFC 3986 6.2.2.1), the default port of `http` is the same as none, and
/// a `/` at the end of the path does not count. Sockets are the same by their
/// path.
fn same_url(a: &Endpoint, b: &Endpoint) -> bool {
    let normal = |uri: &Uri| {
        let scheme = uri.scheme_str().unwrap_or_default().to_ascii_lowercase();
        let host = uri.host().unwrap_or_default().to_ascii_lowercase();
        let port = uri
            .port_u16()
            .filter(|port| !(scheme == "http" && *port == 80));
        let path = uri.path().trim_end_matches('/').to_owned();
        (scheme, host, port, path)
    };
    match (a, b) {
        (Endpoint::Tcp(a), Endpoint::Tcp(b)) => normal(a) == normal(b),
        #[cfg(unix)]
        (
            Endpoint::UnixSocket { socket, base },
            Endpoint::UnixSocket {
                socket: other_socket,
                base: other_base,
            },
        ) => {
            socket == other_socket && base.trim_end_matches('/') == other_base.trim_end_matches('/')
        }
        #[cfg(unix)]
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use clap::CommandFactory;

    use super::*;

    #[test]
    fn default_url_uses_ipv4_loopback() {
        use clap::CommandFactory;

        let command = Cli::command();
        let url = command
            .get_arguments()
            .find(|arg| arg.get_id() == "url")
            .unwrap();
        assert_eq!(
            url.get_default_values().first().and_then(|v| v.to_str()),
            Some("http://127.0.0.1:7690/sovd")
        );
    }

    #[test]
    fn every_option_has_an_env_var_named_after_it() {
        for arg in Cli::command().get_arguments() {
            let long = arg.get_long().unwrap();
            let env = format!("SOVD_{}", long.to_uppercase().replace('-', "_"));
            assert_eq!(arg.get_env(), Some(OsStr::new(&env)), "--{long}");
        }
    }

    #[test]
    fn only_http_urls_with_a_host_are_accepted() {
        for url in [
            "https://cda:20002/vehicle/v15",
            "/vehicle/v15",
            "http://cda/v?x=1",
        ] {
            assert!(upstream_url(url).is_err(), "{url}");
        }
    }

    #[test]
    fn urls_are_the_same_by_their_meaning() {
        let same =
            |a: &str, b: &str| same_url(&upstream_url(a).unwrap(), &upstream_url(b).unwrap());

        assert!(same(
            "http://cda:1/vehicle/v15",
            "HTTP://CDA:1/vehicle/v15/"
        ));
        assert!(same("http://cda/x", "http://cda:80/x"));
        assert!(!same("http://cda:1/x", "http://cda:2/x"));
        assert!(!same("http://cda/x", "http://cda/X"));
        assert!(!same("http://cda/x", "http://other/x"));
        #[cfg(unix)]
        {
            assert!(same("unix:/run/a.sock:/x", "unix:///run/a.sock:/x/"));
            assert!(same("unix:/run/a.sock:/x", "unix:/run/./a.sock:/x"));
            assert!(!same("unix:/run/a.sock:/x", "unix:/run/b.sock:/x"));
            assert!(!same("unix:/run/a.sock:/x", "http://localhost/x"));
        }
    }

    #[test]
    #[cfg(not(unix))]
    fn unix_socket_upstreams_are_refused_without_unix_sockets() {
        assert!(upstream_url("unix:/run/cda.sock:/vehicle/v15").is_err());
    }

    #[test]
    #[cfg(unix)]
    fn unix_socket_upstreams_name_a_socket_and_a_base_path() {
        let unix_socket = |socket: &str, base: &str| Endpoint::UnixSocket {
            socket: socket.to_owned(),
            base: base.to_owned(),
        };

        let endpoint = upstream_url("unix:///run/cda.sock:/vehicle/v15").unwrap();
        assert_eq!(endpoint, unix_socket("/run/cda.sock", "/vehicle/v15"));
        assert_eq!(endpoint.to_string(), "unix:/run/cda.sock:/vehicle/v15");

        let endpoint = upstream_url("unix:/run/cda.sock").unwrap();
        assert_eq!(endpoint, unix_socket("/run/cda.sock", ""));
        assert_eq!(endpoint.to_string(), "unix:/run/cda.sock");

        // A `:` without a `/` after it is part of the socket.
        let endpoint = upstream_url("unix:/run/user:1000/cda.sock:/vehicle/v15").unwrap();
        assert_eq!(
            endpoint,
            unix_socket("/run/user:1000/cda.sock", "/vehicle/v15")
        );
        assert_eq!(
            upstream_url(&endpoint.to_string()).unwrap(),
            endpoint,
            "{endpoint}"
        );

        // A path is spelled one way only, but `..` stays.
        for spelling in [
            "unix:/run/./cda.sock",
            "unix:/run//cda.sock",
            "unix:/run/cda.sock/",
        ] {
            assert_eq!(
                upstream_url(spelling).unwrap(),
                unix_socket("/run/cda.sock", ""),
                "{spelling}"
            );
        }
        assert_eq!(
            upstream_url("unix:/run/x/../cda.sock").unwrap(),
            unix_socket("/run/x/../cda.sock", "")
        );

        // Longer than any platform's `sun_path`.
        let too_long = format!("unix:/{}", "s".repeat(200));

        for url in [
            "unix:",
            "unix:/",
            "unix:/.",
            "unix:run/cda.sock",
            "unix:/run/cda.sock:/v?x=1",
            "unix:/run/cda\0.sock",
            &too_long,
        ] {
            assert!(upstream_url(url).is_err(), "{url}");
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn abstract_unix_socket_upstreams_may_contain_a_colon() {
        assert_eq!(
            upstream_url("unix:@svc:a").unwrap(),
            Endpoint::UnixSocket {
                socket: "@svc:a".to_owned(),
                base: String::new(),
            }
        );

        assert!(upstream_url(&format!("unix:@{}", "s".repeat(200))).is_err());
    }

    fn file_config(name: &str, text: &str) -> anyhow::Result<UpstreamConfig> {
        let path = std::env::temp_dir().join(format!("{}-{name}.toml", std::process::id()));
        std::fs::write(&path, text)?;
        let cli = try_parse_from([
            OsStr::new("gateway"),
            OsStr::new("--upstream-config"),
            path.as_os_str(),
        ]);
        let config = cli?.upstream.config();
        std::fs::remove_file(&path)?;
        config
    }

    #[test]
    fn without_a_config_file_there_are_no_upstreams() {
        let cli = try_parse_from(["gateway"]).unwrap();
        assert!(cli.upstream.config().unwrap().upstreams.is_empty());
    }

    #[test]
    fn the_config_file_is_the_only_upstream_option() {
        for option in [
            "--upstream-url",
            "--upstream-connect-timeout",
            "--upstream-discovery-timeout",
            "--upstream-request-timeout",
        ] {
            let error = try_parse_from(["gateway", option, "5"]).err().unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        }
    }

    #[test]
    fn the_config_file_sets_timeouts_per_upstream_in_file_order() {
        let config = file_config(
            "order",
            "[[upstream]]\nurl = \"http://b:2/x\"\nconnect_timeout = 1\n\n\
             [[upstream]]\nurl = \"http://a:1/x\"\ndiscovery_timeout = 7\n",
        )
        .unwrap();

        let [b, a] = &config.upstreams[..] else {
            panic!("two upstreams")
        };
        assert_eq!(b.endpoint.to_string(), "http://b:2/x");
        assert_eq!(b.connect_timeout, Duration::from_secs(1));
        assert_eq!(b.discovery_timeout, Duration::from_secs(5));
        assert_eq!(a.endpoint.to_string(), "http://a:1/x");
        assert_eq!(a.connect_timeout, Duration::from_secs(5));
        assert_eq!(a.discovery_timeout, Duration::from_secs(7));
    }

    #[test]
    #[cfg(unix)]
    fn the_config_file_takes_unix_socket_urls() {
        let config = file_config(
            "unix",
            "[[upstream]]\nurl = \"unix:///run/cda.sock:/vehicle/v15\"\n",
        )
        .unwrap();

        let [upstream] = &config.upstreams[..] else {
            panic!("one upstream")
        };
        assert_eq!(
            upstream.endpoint,
            Endpoint::UnixSocket {
                socket: "/run/cda.sock".to_owned(),
                base: "/vehicle/v15".to_owned(),
            }
        );
    }

    #[test]
    fn a_bad_config_file_is_refused() {
        let error =
            |name: &str, text: &str| format!("{:#}", file_config(name, text).err().unwrap());

        assert!(error("unknown", "[[upstream]]\nurl = \"http://a:1\"\nx = 1\n").contains('x'));
        assert!(error("nourl", "[[upstream]]\n").contains("url"));
        let scheme = error(
            "scheme",
            "[[upstream]]\nurl = \"http://a:1\"\n[[upstream]]\nurl = \"https://a:1\"\n",
        );
        assert!(scheme.contains("invalid upstream 2 in "), "{scheme}");
        assert!(scheme.contains("url must be an http:// URL"), "{scheme}");
        let twice = error(
            "twice",
            "[[upstream]]\nurl = \"http://a:1/x\"\n[[upstream]]\nurl = \"http://A:1/x/\"\n",
        );
        assert!(twice.contains("upstream 2 in "), "{twice}");
        assert!(
            twice.ends_with("url http://A:1/x/ is given more than once"),
            "{twice}"
        );
        let missing = try_parse_from(["gateway", "--upstream-config", "/nonexistent/u.toml"])
            .unwrap()
            .upstream
            .config();
        assert!(missing.is_err());
    }
}
