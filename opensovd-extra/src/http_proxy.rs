// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Proxy to an upstream SOVD server, such as a classic diagnostic adapter (CDA).
//!
//! The server hands the proxy what it does not serve, with the URI relative
//! to its API version. The proxy sends the request to the upstream below the
//! configured base URL and returns the upstream's response: status, headers and
//! body, streamed. Hop-by-hop headers are dropped, as for any proxy.
//!
//! The upstream refers to its own API with absolute URLs, which a client may not
//! reach and which would bypass the gateway's auth, and with absolute paths,
//! which mean nothing to a client of the gateway. These links are the one
//! thing the proxy changes: `Location`, and in JSON bodies the members that
//! ISO 17978-3 types as `uri-reference`, such as `href`, refer to the gateway
//! if they start with a URL or the path of the upstream's API. Of a JSON body
//! only these strings change; the rest, data values, error messages, numbers,
//! whitespace and keys, stays as the upstream wrote it.
//!
//! A JSON body has to be read for that, so the upstream may only compress it
//! with a content coding the proxy decodes (RFC 9110 8.4): the client's
//! `Accept-Encoding` reaches the upstream without the others, and a JSON body
//! reaches the client decoded. Other bodies stay as the upstream encoded them.
//!
//! Enable `opensovd-extra`'s `http-proxy` feature to use this module. It also
//! enables `federation`; the proxy's client features and compression dependencies
//! are not enabled by `federation` alone.
//!
//! ```
//! use std::time::Duration;
//! use opensovd_extra::{Federation, Upstream, UpstreamProxy};
//!
//! # fn main() -> anyhow::Result<()> {
//! let base = "http://cda:20002/vehicle/v15".parse()?;
//! let proxy = UpstreamProxy::new(&base, Duration::from_secs(5))?;
//! let upstream = Upstream::new(proxy.into_service());
//! let layer = Federation::new(vec![upstream], Default::default())?.into_layer();
//! // Install `layer` around the server's routes, inside any authorization layer.
//! # let _ = layer;
//! # Ok(())
//! # }
//! ```
//!
//! Federation supplies [`ServerUri`] for response rewriting. When calling the
//! proxy service directly, insert that extension with the public API's absolute
//! base URI (including its API version) to rewrite links. Without it, `Location`
//! and body links are left unchanged, but compressed JSON is still decoded.
//!
//! The transport is plain HTTP over TCP or a Unix domain socket. The TCP constructor keeps the existing
//! gateway behavior: it requires an authority, uses HTTP regardless of the
//! supplied scheme, ignores the base URI's query, and trims trailing path
//! slashes. Callers should pass an `http://` base URI without a query.
//! The connect timeout covers connection establishment only. The request
//! timeout, by default 60 seconds, covers a request until the head of the
//! response arrives, including sending the request body; a streamed response
//! body, such as server-sent events, is not cut by it. Discovery timeouts and
//! forwarding routes are configured on [`crate::Upstream`].
//! Run the service on a Tokio runtime.

use std::convert::Infallible;
use std::io::Read;
use std::ops::Range;
use std::time::Duration;

use anyhow::Context;
use http::header::{self, HeaderMap};
use http::response::Parts;
use http::{HeaderValue, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use opensovd_server::Body;

use crate::ServerUri;
use crate::federation::strip_hop_by_hop_headers;

/// The largest JSON body whose references to the upstream are rewritten, as
/// the upstream sends it and decoded.
const JSON_LIMIT: usize = 64 * 1024 * 1024;

/// How long the upstream gets by default to answer a request with the head of
/// its response.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The content codings the proxy decodes: those of RFC 9110 8.4.1 but
/// `compress`, and Brotli (RFC 7932).
const DECODED: [&str; 4] = ["gzip", "x-gzip", "deflate", "br"];

/// An HTTP proxy to an upstream API, for use with [`crate::Upstream`] and
/// [`crate::Federation`]. Available with the `http-proxy` feature, which also
/// enables `federation`.
#[derive(Clone)]
pub struct UpstreamProxy {
    /// Scheme and authority of the upstream.
    origin: Uri,
    /// Path of the upstream's API, without a trailing `/`, such as `/vehicle/v15`.
    base: String,
    /// The upstream as configured, for forwarding logs.
    endpoint: String,
    /// Pooled HTTP client used to forward requests to the upstream.
    client: Transport,
    /// The largest JSON body read, as sent and decoded.
    json_limit: usize,
    /// How long the upstream gets to answer with the head of its response.
    request_timeout: Option<Duration>,
}

#[derive(Clone)]
enum Transport {
    Tcp(Client<HttpConnector, Body>),
    #[cfg(unix)]
    UnixSocket(Client<unix_socket::Connector, Body>),
}

impl Transport {
    async fn request(
        &self,
        request: Request<Body>,
    ) -> Result<Response<hyper::body::Incoming>, hyper_util::client::legacy::Error> {
        match self {
            Self::Tcp(client) => client.request(request).await,
            #[cfg(unix)]
            Self::UnixSocket(client) => client.request(request).await,
        }
    }
}

#[cfg(unix)]
mod unix_socket {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::Duration;

    use http::Uri;
    use hyper_util::rt::TokioIo;
    use tokio::net::UnixStream;

    /// Connects every request to one socket, whatever its authority.
    #[derive(Clone)]
    pub struct Connector {
        socket: String,
        connect_timeout: Duration,
    }

    impl Connector {
        pub const fn new(socket: String, connect_timeout: Duration) -> Self {
            Self {
                socket,
                connect_timeout,
            }
        }

        async fn connect(&self) -> io::Result<UnixStream> {
            let path = match self.socket.strip_prefix('@') {
                Some(name) => format!("\0{name}"),
                None => self.socket.clone(),
            };
            tokio::time::timeout(self.connect_timeout, UnixStream::connect(path))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connect timed out"))?
        }
    }

    impl tower::Service<Uri> for Connector {
        type Response = TokioIo<UnixStream>;
        type Error = io::Error;
        type Future = Pin<Box<dyn Future<Output = io::Result<Self::Response>> + Send>>;

        fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, _: Uri) -> Self::Future {
            let connector = self.clone();
            Box::pin(async move { connector.connect().await.map(TokioIo::new) })
        }
    }
}

impl UpstreamProxy {
    /// A proxy to the upstream API at `url`, such as `http://cda:20002/vehicle/v15`.
    /// Use an `http://` URI without a query. Only its authority and path are used.
    /// `connect_timeout` limits establishing a connection, not response time.
    ///
    /// # Errors
    ///
    /// Returns an error if `url` has no host.
    pub fn new(url: &Uri, connect_timeout: Duration) -> anyhow::Result<Self> {
        let authority = url
            .authority()
            .with_context(|| format!("no host in {url}"))?;
        let origin = Uri::builder()
            .scheme("http")
            .authority(authority.clone())
            .path_and_query("/")
            .build()?;

        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(connect_timeout));
        connector.set_nodelay(true);
        let client = Transport::Tcp(Client::builder(TokioExecutor::new()).build(connector));

        Ok(Self {
            origin,
            base: url.path().trim_end_matches('/').to_owned(),
            endpoint: url.to_string(),
            client,
            json_limit: JSON_LIMIT,
            request_timeout: Some(REQUEST_TIMEOUT),
        })
    }

    /// A proxy over a Unix domain socket. `socket` is a filesystem path or,
    /// on Linux, `@name` for an abstract socket. `base` is the API path.
    /// `connect_timeout` limits establishing a connection, not response time.
    #[cfg(unix)]
    #[must_use]
    pub fn unix_socket(socket: &str, base: &str, connect_timeout: Duration) -> Self {
        let connector = unix_socket::Connector::new(socket.to_owned(), connect_timeout);
        let client = Client::builder(TokioExecutor::new()).build(connector);
        let base = base.trim_end_matches('/').to_owned();
        let endpoint = if base.is_empty() {
            format!("unix:{socket}")
        } else {
            format!("unix:{socket}:{base}")
        };
        Self {
            origin: Uri::from_static("http://localhost/"),
            base,
            endpoint,
            client: Transport::UnixSocket(client),
            json_limit: JSON_LIMIT,
            request_timeout: Some(REQUEST_TIMEOUT),
        }
    }

    /// Reads JSON bodies up to `limit` bytes, as sent and decoded, instead of
    /// 64 MiB. A larger one that has to be read answers 502. Other bodies are
    /// streamed whatever their size.
    #[must_use]
    pub fn json_limit(mut self, limit: usize) -> Self {
        self.json_limit = limit;
        self
    }

    /// Gives the upstream `timeout` to answer a request with the head of its
    /// response, instead of 60 seconds, or no limit for `None`. The time
    /// includes sending the request body. Without the head in time, the proxy
    /// answers 504 with the vendor code `upstream-timeout`; a response body
    /// that follows the head in time is streamed however long it takes.
    #[must_use]
    pub fn request_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// The proxy as a cloneable Tower service accepted by [`crate::Upstream::new`].
    /// Requests use paths relative to the API version; [`ServerUri`] controls
    /// rewriting of links in responses.
    pub fn into_service(
        self,
    ) -> impl tower::Service<
        Request<Body>,
        Response = Response<Body>,
        Error = Infallible,
        Future = impl Future<Output = Result<Response<Body>, Infallible>> + Send,
    > + Clone
    + Send
    + Sync
    + 'static {
        tower::service_fn(move |request: Request<Body>| {
            let proxy = self.clone();
            async move { Ok(proxy.call(request).await) }
        })
    }

    /// The upstream URI of a request whose URI is relative to the API version. A
    /// trailing slash makes no difference, as the upstream's routes have none.
    fn target(&self, uri: &Uri) -> anyhow::Result<Uri> {
        let path = format!("{}{}", self.base, uri.path().trim_end_matches('/'));
        let path = if path.is_empty() { "/" } else { &path };
        let query = uri.query().map_or_else(String::new, |q| format!("?{q}"));
        let mut parts = self.origin.clone().into_parts();
        parts.path_and_query = Some(
            format!("{path}{query}")
                .parse()
                .context("invalid upstream path")?,
        );
        Uri::from_parts(parts).context("invalid upstream URI")
    }

    async fn call(&self, request: Request<Body>) -> Response<Body> {
        let (mut parts, body) = request.into_parts();
        let target = match self.target(&parts.uri) {
            Ok(target) => target,
            Err(error) => return bad_gateway(&format!("{error:#}")),
        };
        let server = parts.extensions.get::<ServerUri>().cloned();
        let values = holds_values(parts.uri.path());
        tracing::debug!(target: "forwarding", upstream = %self.endpoint, "{} {target}", parts.method);
        parts.uri = target;
        strip_hop_by_hop_headers(&mut parts.headers);
        // the client sets the upstream's authority
        parts.headers.remove(header::HOST);
        let accepted = decodable(&parts.headers);
        parts.headers.insert(header::ACCEPT_ENCODING, accepted);

        let request = self.client.request(Request::from_parts(parts, body));
        let answer = match self.request_timeout {
            Some(timeout) => tokio::time::timeout(timeout, request).await,
            None => Ok(request.await),
        };
        let Ok(answer) = answer else {
            tracing::warn!(target: "forwarding", upstream = %self.endpoint, "Upstream did not answer in time");
            return crate::federation::vendor_error(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream-timeout",
                "The upstream did not answer in time",
            );
        };
        match answer {
            Ok(response) => {
                let (mut parts, body) = response.into_parts();
                strip_hop_by_hop_headers(&mut parts.headers);
                let body = Body::new(body);
                let server = server.as_ref().map(|ServerUri(server)| server.as_str());
                self.point_at(server, values, parts, body).await
            }
            Err(error) => {
                tracing::warn!(target: "forwarding", upstream = %self.endpoint, error = %error, "Upstream unreachable");
                bad_gateway("The upstream is unreachable")
            }
        }
    }

    /// The response with a JSON body decoded and, for a client of `server`,
    /// with its links to the upstream referring to `server`, for a body of
    /// `values` if it answers a request for data values. Other bodies stay
    /// streamed.
    async fn point_at(
        &self,
        server: Option<&str>,
        values: bool,
        mut parts: Parts,
        body: Body,
    ) -> Response<Body> {
        let location = parts
            .headers
            .get(header::LOCATION)
            .and_then(|location| location.to_str().ok())
            .zip(server)
            .and_then(|(location, server)| self.at_server(location, server))
            .and_then(|location| HeaderValue::try_from(location).ok());
        if let Some(location) = location {
            parts.headers.insert(header::LOCATION, location);
        }
        let encoded = parts.headers.contains_key(header::CONTENT_ENCODING);
        let rewritten = server.is_some() && self.reference().is_some();
        if !is_json(&parts.headers) || (!rewritten && !encoded) {
            return Response::from_parts(parts, body);
        }

        let body = match Limited::new(body, self.json_limit).collect().await {
            Ok(body) => body.to_bytes(),
            Err(error) => {
                tracing::warn!(target: "forwarding", error = %error, "Invalid upstream response");
                return bad_gateway("The upstream sent an invalid response");
            }
        };
        // Decoding and rewriting a large body takes a while, which the
        // gateway's single thread must not wait for.
        let proxy = self.clone();
        let headers = parts.headers.clone();
        let server = server.map(str::to_owned);
        let length = body.len();
        let readable = tokio::task::spawn_blocking(move || {
            proxy.for_client(&headers, encoded, body, server.as_deref(), values)
        })
        .await;
        let body = match readable {
            Ok(Some(body)) => body,
            Ok(None) => {
                tracing::warn!(target: "forwarding", "Upstream response does not decode");
                return bad_gateway("The upstream sent a response it did not encode as declared");
            }
            Err(error) => {
                tracing::warn!(target: "forwarding", error = %error, "Reading the upstream response failed");
                return bad_gateway("The upstream response could not be read");
            }
        };
        // A body of HEAD or 304 is empty and keeps the headers of the one it
        // stands for.
        if length != 0 {
            parts.headers.remove(header::CONTENT_ENCODING);
            if body.len() != length {
                parts.headers.remove(header::CONTENT_LENGTH);
            }
        }
        Response::from_parts(parts, Body::new(Full::new(body)))
    }

    /// The JSON `body` of a response with `headers`, decoded if it is
    /// `encoded`, and for a client of `server` with its links to the
    /// upstream referring to `server`, for a body of `values` if it answers
    /// a request for data values; nothing if it does not decode.
    fn for_client(
        &self,
        headers: &HeaderMap,
        encoded: bool,
        body: bytes::Bytes,
        server: Option<&str>,
        values: bool,
    ) -> Option<bytes::Bytes> {
        // A body of HEAD or 304 is empty whatever its coding says.
        let body = if encoded && !body.is_empty() {
            decode(headers, &body, self.json_limit)?
        } else {
            body
        };
        let rewritten = server.and_then(|server| self.json_at_server(&body, server, values));
        Some(rewritten.unwrap_or(body))
    }

    /// The JSON `body` with its links to the upstream's API referring to
    /// `server`, or nothing if there is no such link. The links are the
    /// strings [`link_strings`] finds, for a body of `values` if it answers
    /// a request for data values. They are matched decoded, so that escapes
    /// such as `\/` do not hide a reference, and written anew. Everything else
    /// stays as the upstream wrote it, also a body that is no JSON, as without
    /// its members nothing tells a link from data.
    fn json_at_server(&self, body: &[u8], server: &str, values: bool) -> Option<bytes::Bytes> {
        // Checked without building it, so that the strings found below are
        // those of JSON.
        serde_json::from_slice::<serde::de::IgnoredAny>(body).ok()?;
        let reference = self.reference()?.as_bytes();
        let mut rewritten = Vec::new();
        let mut copied = 0;
        for string in link_strings(body, values) {
            let raw = body.get(string.clone())?;
            // A reference shows as it is, or it is escaped.
            let shows = raw
                .windows(reference.len().max(1))
                .any(|window| window == reference);
            if !shows && !raw.contains(&b'\\') {
                continue;
            }
            let Some(link) = serde_json::from_slice::<String>(raw)
                .ok()
                .and_then(|link| self.at_server(&link, server))
            else {
                continue;
            };
            rewritten.extend_from_slice(body.get(copied..string.start)?);
            rewritten.extend(serde_json::to_vec(&link).ok()?);
            copied = string.end;
        }
        if copied == 0 {
            return None;
        }
        rewritten.extend_from_slice(body.get(copied..)?);
        Some(rewritten.into())
    }

    /// What identifies a reference to the upstream's API: its path, or its
    /// host without a path to go by. A socket without a path has no reference.
    fn reference(&self) -> Option<&str> {
        if !self.base.is_empty() {
            return Some(&self.base);
        }
        match &self.client {
            Transport::Tcp(_) => self.origin.authority().map(http::uri::Authority::as_str),
            #[cfg(unix)]
            Transport::UnixSocket(_) => None,
        }
    }

    /// `link`, a URI reference of the upstream, referring to `server`, or
    /// nothing if it does not refer to the upstream's API: a URL of the API
    /// becomes a URL of `server`, and an absolute path of the API the path
    /// of `server`. Only the start of `link` counts, as elsewhere, such as
    /// in its query, the API's path is data.
    ///
    /// The API path identifies the URLs, not the host: an upstream need not build
    /// them from the URL it is reached by. Without a path to go by, only URLs
    /// of the configured host match.
    fn at_server(&self, link: &str, server: &str) -> Option<String> {
        let reference = self.reference()?;
        // A path may hold `://` in its query.
        let url = link.split_once("://").filter(|_| !link.starts_with('/'));
        let (target, rest) = match url {
            Some((scheme, _)) if scheme != "http" && scheme != "https" => return None,
            Some((_, rest)) if self.base.is_empty() => (server, rest.strip_prefix(reference)?),
            Some((_, rest)) => {
                let (host, path) = rest.split_at_checked(rest.find(['/', '?', '#'])?)?;
                if host.is_empty() || !host.chars().all(is_host_char) {
                    return None;
                }
                (server, path.strip_prefix(reference)?)
            }
            None if self.base.is_empty() => return None,
            None => (server_path(server), link.strip_prefix(reference)?),
        };
        (rest.is_empty() || rest.starts_with(['/', '?', '#'])).then(|| format!("{target}{rest}"))
    }
}

/// The members whose value ISO 17978-3 types as `string:uri-reference` or
/// `string[]:uri-reference`: the links of a JSON body, and all the proxy
/// rewrites in it.
const LINKS: [&str; 52] = [
    "added_components",
    "affected_components",
    "apps",
    "areas",
    "base_uri",
    "belongs-to",
    "bulk-data",
    "cached-data",
    "client-defined-resources",
    "communication-logs",
    "component",
    "components",
    "config",
    "configurations",
    "contains",
    "cyclic-subscriptions",
    "data",
    "data-lists",
    "depends-on",
    "entity",
    "entries",
    "event_source",
    "faults",
    "force-restart",
    "force-shutdown",
    "functions",
    "hosts",
    "href",
    "is-located-on",
    "learned-data",
    "locks",
    "log",
    "logs",
    "modes",
    "observed_resource",
    "operations",
    "related-apps",
    "related-components",
    "removed_components",
    "resource",
    "restart",
    "scripts",
    "shutdown",
    "source",
    "start",
    "status",
    "subareas",
    "subcomponents",
    "subscription",
    "triggers",
    "updated_components",
    "updates",
];

/// The member of a `ReadValue` (ISO 17978-3 Table 85) that holds the value,
/// and of the capabilities of an entity (Table 53) the link to its data.
const DATA: &str = "data";

/// The resource collections whose resources answer with a `ReadValue`.
const VALUE_COLLECTIONS: [&str; 3] = ["data", "data-lists", "configurations"];

/// Whether the response to a request for `path`, relative to the API
/// version, holds data values: whether a collection of
/// [`VALUE_COLLECTIONS`] is on the path, where collections and ids take
/// turns, such as `/components/ecu/data/vin`.
fn holds_values(path: &str) -> bool {
    path.trim_start_matches('/')
        .split('/')
        .step_by(2)
        .any(|collection| VALUE_COLLECTIONS.contains(&collection))
}

/// The path of `server`, such as `/sovd/v1` of `http://gw/sovd/v1`.
fn server_path(server: &str) -> &str {
    server
        .split_once("://")
        .and_then(|(_, rest)| rest.find('/').and_then(|path| rest.get(path..)))
        .unwrap_or_default()
}

/// A JSON object or array the scan of [`link_strings`] is in.
enum Container {
    /// An object, with the key of the member it is at, if decoded.
    Object { key: Option<String>, data: bool },
    /// An array, which holds links if it is the value of a link member.
    Array { links: bool, data: bool },
}

/// The links of the JSON `body`, each as the range of the string from its
/// opening to its closing quote: the string values of the [`LINKS`]
/// members, and the strings of an array that is the value of one. What an
/// object or array of [`DATA`] holds is a data value, and so is the string
/// of [`DATA`] in a body of `values`, a `ReadValue`: no links.
fn link_strings(body: &[u8], values: bool) -> Vec<Range<usize>> {
    let mut links = Vec::new();
    let mut containers: Vec<Container> = Vec::new();
    let mut at_key = false;
    let mut bytes = body.iter().enumerate();
    while let Some((start, byte)) = bytes.next() {
        match byte {
            b'"' => {
                let mut escaped = false;
                let closing = bytes.find(|(_, byte)| {
                    let closes = !escaped && **byte == b'"';
                    escaped = !escaped && **byte == b'\\';
                    closes
                });
                let Some((last, _)) = closing else {
                    break;
                };
                let string = start..last.saturating_add(1);
                match containers.last_mut() {
                    Some(Container::Object { key, .. }) if at_key => {
                        *key = body
                            .get(string)
                            .and_then(|raw| serde_json::from_slice(raw).ok());
                    }
                    Some(Container::Object {
                        key: Some(key),
                        data: false,
                    }) if LINKS.contains(&key.as_str()) && !(values && key == DATA) => {
                        links.push(string);
                    }
                    Some(Container::Array {
                        links: true,
                        data: false,
                    }) => links.push(string),
                    _ => {}
                }
            }
            b'{' | b'[' => {
                let (key, data) = match containers.last() {
                    Some(Container::Object { key, data }) => (key.as_deref(), *data),
                    Some(Container::Array { data, .. }) => (None, *data),
                    None => (None, false),
                };
                let data = data || key == Some(DATA);
                let container = if *byte == b'{' {
                    at_key = true;
                    Container::Object { key: None, data }
                } else {
                    let links = key.is_some_and(|key| LINKS.contains(&key));
                    Container::Array { links, data }
                };
                containers.push(container);
            }
            b'}' | b']' => {
                containers.pop();
            }
            b',' => at_key = matches!(containers.last(), Some(Container::Object { .. })),
            b':' => at_key = false,
            _ => {}
        }
    }
    links
}

/// Whether `c` may be part of the host and port of a URL.
fn is_host_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '[' | ']')
}

/// Whether `headers` announce a JSON body.
fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|content_type| content_type.to_str().ok())
        .and_then(|content_type| content_type.split(';').next())
        .is_some_and(|mime| mime.trim() == "application/json" || mime.trim().ends_with("+json"))
}

/// The client's `Accept-Encoding` without the codings the proxy does not
/// decode, and without `*`, which would allow them; `identity` if nothing
/// is left, as no `Accept-Encoding` would allow any coding (RFC 9110 12.5.3).
fn decodable(headers: &HeaderMap) -> HeaderValue {
    let accepted: Vec<_> = headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|coding| {
            let name = coding.split(';').next().unwrap_or_default().trim();
            name.eq_ignore_ascii_case("identity")
                || DECODED.iter().any(|known| name.eq_ignore_ascii_case(known))
        })
        .collect();
    HeaderValue::try_from(accepted.join(", "))
        .ok()
        .filter(|accepted| !accepted.is_empty())
        .unwrap_or_else(|| HeaderValue::from_static("identity"))
}

/// `body` without the content codings that `headers` say were applied, in
/// the order they were (RFC 9110 8.4), or nothing if one is not
/// [`DECODED`], the body does not decode, or it is larger than `limit`.
fn decode(headers: &HeaderMap, body: &[u8], limit: usize) -> Option<bytes::Bytes> {
    let codings: Vec<_> = headers
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .map(|value| value.to_str().ok())
        .collect::<Option<_>>()?;
    let codings: Vec<_> = codings
        .iter()
        .flat_map(|value| value.split(','))
        .map(|coding| coding.trim().to_ascii_lowercase())
        .filter(|coding| !coding.is_empty())
        .collect();
    let mut decoded = body.to_vec();
    for coding in codings.iter().rev() {
        let encoded = decoded.as_slice();
        let reader: Box<dyn Read + '_> = match coding.as_str() {
            "identity" => continue,
            "gzip" | "x-gzip" => Box::new(flate2::read::MultiGzDecoder::new(encoded)),
            // HTTP's deflate is the zlib format (RFC 9110 8.4.1.2).
            "deflate" => Box::new(flate2::read::ZlibDecoder::new(encoded)),
            "br" => Box::new(brotli_decompressor::Decompressor::new(encoded, 4096)),
            _ => return None,
        };
        let wire_limit = u64::try_from(limit).unwrap_or(u64::MAX);
        let mut next = Vec::new();
        reader
            .take(wire_limit.saturating_add(1))
            .read_to_end(&mut next)
            .ok()?;
        if next.len() > limit {
            return None;
        }
        decoded = next;
    }
    Some(decoded.into())
}

/// The answer when the upstream cannot be reached or answers what cannot be
/// read, as a SOVD `GenericError`.
fn bad_gateway(message: &str) -> Response<Body> {
    crate::federation::vendor_error(StatusCode::BAD_GATEWAY, "upstream-unreachable", message)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use bytes::Bytes;
    use http::header::HeaderName;
    use serde_json::Value;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    use super::*;

    fn proxy(url: &str) -> UpstreamProxy {
        UpstreamProxy::new(&url.parse().unwrap(), Duration::from_secs(1)).unwrap()
    }

    #[test]
    fn links_to_the_cda_refer_to_the_gateway() {
        let proxy = proxy("http://cda:20002/vehicle/v15");
        let at_server = |link| proxy.at_server(link, "http://gw:7690/sovd/v1");

        for (link, expected) in [
            (
                "http://localhost:20002/vehicle/v15/components/flxc1000",
                "http://gw:7690/sovd/v1/components/flxc1000",
            ),
            ("https://cda/vehicle/v15", "http://gw:7690/sovd/v1"),
            (
                "http://[::1]:20002/vehicle/v15/x?a=1",
                "http://gw:7690/sovd/v1/x?a=1",
            ),
            ("/vehicle/v15/x-vendor", "/sovd/v1/x-vendor"),
            ("/vehicle/v15?x=1", "/sovd/v1?x=1"),
            ("/vehicle/v15#x", "/sovd/v1#x"),
            (
                "/vehicle/v15/x?next=http://cda/vehicle/v15/y",
                "/sovd/v1/x?next=http://cda/vehicle/v15/y",
            ),
            ("/vehicle/v15", "/sovd/v1"),
        ] {
            assert_eq!(at_server(link).as_deref(), Some(expected), "{link}");
        }
    }

    #[test]
    fn other_text_stays_as_it_is() {
        let proxy = proxy("http://cda:20002/vehicle/v15");

        for text in [
            "",
            "http://example.org/other",
            "http://cda/vehicle/v150/x",
            "/vehicle/v15-old",
            "/vehicle/v15_old",
            "/vehicle/v15.",
            "http://cda/prefix/vehicle/v15/x",
            "/prefix/vehicle/v15",
            "http://cda/Vehicle/v15/x",
            "/VEHICLE/V15/x",
            "ftp://cda/vehicle/v15/x",
            "http:///vehicle/v15/x",
            "vehicle/v15/x",
            "Resource not found: /vehicle/v15/x",
            "/x?next=/vehicle/v15/y",
            "not a link",
        ] {
            assert_eq!(proxy.at_server(text, "http://gw/sovd/v1"), None, "{text}");
        }
    }

    #[test]
    fn without_a_path_only_urls_of_the_host_are_links() {
        let proxy = proxy("http://cda:20002");
        let server = "http://gw/sovd/v1";

        assert_eq!(
            proxy.at_server("http://cda:20002/x", server).as_deref(),
            Some("http://gw/sovd/v1/x")
        );
        assert_eq!(
            proxy.at_server("http://cda:20002", server).as_deref(),
            Some("http://gw/sovd/v1")
        );
        assert_eq!(proxy.at_server("http://cda:200021/x", server), None);
        assert_eq!(proxy.at_server("http://example.org/x", server), None);
        assert_eq!(proxy.at_server("/x", server), None);
        assert_eq!(proxy.at_server("cda:20002 is down", server), None);
    }

    #[derive(Debug, Clone)]
    struct Seen {
        method: http::Method,
        uri: String,
        host: Option<String>,
        connection: bool,
        authorization: Option<String>,
        accept_encoding: Option<String>,
        body: Bytes,
    }

    /// A CDA that records requests and answers 202 with a `Location`, a
    /// hop-by-hop header and a binary body.
    async fn mock_cda() -> (Uri, Arc<Mutex<Vec<Seen>>>) {
        mock_upstream(|| {
            Response::builder()
                .status(202)
                .header("location", "http://localhost:20002/vehicle/v15/x/1")
                .header("content-type", "application/octet-stream")
                .header("keep-alive", "timeout=5")
                .header("x-upstream", "cda")
                .body(Full::new(Bytes::from_static(b"\x00\xffraw")))
                .unwrap()
        })
        .await
    }

    /// An upstream below `/vehicle/v15` that records requests and gives each
    /// the `answer`.
    async fn mock_upstream(
        answer: impl Fn() -> Response<Full<Bytes>> + Clone + Send + Sync + 'static,
    ) -> (Uri, Arc<Mutex<Vec<Seen>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        let service = hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
            let recorded = Arc::clone(&recorded);
            let answer = answer.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = body.collect().await.unwrap().to_bytes();
                let header = |name: &str| {
                    parts
                        .headers
                        .get(name)
                        .map(|v| v.to_str().unwrap().to_owned())
                };
                recorded.lock().unwrap().push(Seen {
                    method: parts.method.clone(),
                    uri: parts.uri.to_string(),
                    host: header("host"),
                    connection: parts.headers.contains_key("x-conn-only"),
                    authorization: header("authorization"),
                    accept_encoding: header("accept-encoding"),
                    body,
                });
                Ok::<_, Infallible>(answer())
            }
        });
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let service = service.clone();
                tokio::spawn(async move {
                    hyper::server::conn::http1::Builder::new()
                        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                        .await
                        .ok();
                });
            }
        });
        (format!("http://{addr}/vehicle/v15/").parse().unwrap(), seen)
    }

    fn request(method: &str, uri: &str, body: &'static [u8]) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "gateway:7690")
            .header("authorization", "Bearer cda-token")
            .header("connection", "x-conn-only")
            .header("x-conn-only", "1")
            .header("accept-encoding", "gzip, br")
            .body(Body::new(Full::new(Bytes::from_static(body))))
            .unwrap()
    }

    #[cfg(unix)]
    fn mock_unix_socket_upstream(listener: tokio::net::UnixListener) -> Arc<Mutex<Vec<String>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        let service = hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
            recorded.lock().unwrap().push(request.uri().to_string());
            async { Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(b"unix")))) }
        });
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let service = service.clone();
                tokio::spawn(async move {
                    hyper::server::conn::http1::Builder::new()
                        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                        .await
                        .ok();
                });
            }
        });
        seen
    }

    #[cfg(unix)]
    async fn assert_forwards_to_the_mock(proxy: UpstreamProxy, seen: &Mutex<Vec<String>>) {
        let response = proxy
            .into_service()
            .oneshot(request("GET", "/components/flxc1000/faults?x=1", b""))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            &response.into_body().collect().await.unwrap().to_bytes()[..],
            b"unix"
        );
        assert_eq!(
            *seen.lock().unwrap(),
            ["/vehicle/v15/components/flxc1000/faults?x=1"]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn forwards_over_a_unix_socket() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("cda.sock");
        let seen = mock_unix_socket_upstream(tokio::net::UnixListener::bind(&socket).unwrap());
        let proxy = UpstreamProxy::unix_socket(
            socket.to_str().unwrap(),
            "/vehicle/v15",
            Duration::from_secs(1),
        );
        assert_forwards_to_the_mock(proxy, &seen).await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn forwards_over_an_abstract_unix_socket() {
        use std::os::linux::net::SocketAddrExt;
        let name = format!("opensovd-gateway-test:{}", std::process::id());
        let address = std::os::unix::net::SocketAddr::from_abstract_name(&name).unwrap();
        let listener = std::os::unix::net::UnixListener::bind_addr(&address).unwrap();
        listener.set_nonblocking(true).unwrap();
        let seen = mock_unix_socket_upstream(tokio::net::UnixListener::from_std(listener).unwrap());
        let proxy =
            UpstreamProxy::unix_socket(&format!("@{name}"), "/vehicle/v15", Duration::from_secs(1));
        assert_forwards_to_the_mock(proxy, &seen).await;
    }

    #[cfg(unix)]
    #[test]
    fn a_unix_socket_upstream_without_a_path_rewrites_no_localhost_urls() {
        let proxy = UpstreamProxy::unix_socket("/run/cda.sock", "", Duration::from_secs(1));
        assert_eq!(
            proxy.at_server(
                "see http://localhost/other-service/x",
                "http://gateway/sovd/v1"
            ),
            None
        );
        assert_eq!(
            proxy.json_at_server(
                br#"{"href":"http://localhost/x"}"#,
                "http://gateway/sovd/v1",
                false
            ),
            None
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn json_without_a_reference_to_rewrite_stays_streamed() {
        fn unreadable_json() -> (Parts, Body) {
            let (parts, ()) = Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(())
                .unwrap()
                .into_parts();
            let failing = futures::stream::iter([Err::<hyper::body::Frame<Bytes>, _>(
                std::io::Error::other("unread"),
            )]);
            (parts, Body::new(http_body_util::StreamBody::new(failing)))
        }
        let socket = UpstreamProxy::unix_socket("/run/cda.sock", "", Duration::from_secs(1));
        let (parts, body) = unreadable_json();
        assert_eq!(
            socket
                .point_at(Some("http://gateway/sovd/v1"), false, parts, body)
                .await
                .status(),
            200
        );
        let (parts, body) = unreadable_json();
        assert_eq!(
            proxy("http://cda:20002/vehicle/v15")
                .point_at(Some("http://gateway/sovd/v1"), false, parts, body)
                .await
                .status(),
            502
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_missing_unix_socket_answers_bad_gateway() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("missing.sock");
        let proxy = UpstreamProxy::unix_socket(
            socket.to_str().unwrap(),
            "/vehicle/v15",
            Duration::from_secs(1),
        );
        let response = proxy
            .into_service()
            .oneshot(request("GET", "/locks", b""))
            .await
            .unwrap();
        assert_eq!(response.status(), 502);
    }

    #[tokio::test]
    async fn forwards_below_the_base_and_returns_the_response() {
        let (url, seen) = mock_cda().await;
        let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();

        let response = proxy
            .into_service()
            .oneshot(request(
                "PUT",
                "/components/flxc1000/genericservice?x=1",
                b"\x22\x10",
            ))
            .await
            .unwrap();

        assert_eq!(response.status(), 202);
        assert_eq!(
            response.headers()["location"],
            "http://localhost:20002/vehicle/v15/x/1"
        );
        assert_eq!(
            response.headers()["content-type"],
            "application/octet-stream"
        );
        assert!(!response.headers().contains_key("keep-alive"));
        assert_eq!(response.headers()["x-upstream"], "cda");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"\x00\xffraw");

        let seen = seen.lock().unwrap().clone();
        let seen = seen.first().unwrap();
        assert_eq!(seen.method, http::Method::PUT);
        assert_eq!(
            seen.uri,
            "/vehicle/v15/components/flxc1000/genericservice?x=1"
        );
        assert_eq!(
            seen.host.as_deref(),
            url.authority().map(http::uri::Authority::as_str)
        );
        assert!(!seen.connection);
        assert_eq!(seen.authorization.as_deref(), Some("Bearer cda-token"));
        assert_eq!(seen.accept_encoding.as_deref(), Some("gzip, br"));
        assert_eq!(&seen.body[..], b"\x22\x10");
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    /// `{"a":1}` as Brotli, by `brotli -c`.
    const BROTLI: &[u8] = &[
        0x0f, 0x03, 0x80, 0x7b, 0x22, 0x61, 0x22, 0x3a, 0x31, 0x7d, 0x03,
    ];

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect()
    }

    #[test]
    fn upstreams_may_only_use_codings_the_proxy_decodes() {
        for (client, upstream) in [
            (None, "identity"),
            (Some("zstd"), "identity"),
            (Some("*"), "identity"),
            (Some("gzip, br;q=0.5, zstd, *;q=0.1"), "gzip, br;q=0.5"),
            (Some("identity;q=0, GZIP"), "identity;q=0, GZIP"),
            (Some("deflate , x-gzip"), "deflate, x-gzip"),
        ] {
            let headers = client.map_or_else(HeaderMap::new, |client| {
                headers(&[("accept-encoding", client)])
            });
            assert_eq!(decodable(&headers), upstream, "{client:?}");
        }
    }

    #[test]
    fn decodes_the_codings_in_the_order_they_were_applied() {
        let json = br#"{"a":1}"#;
        let deflate_then_gzip = gzip(&zlib(json));
        for (coding, body) in [
            ("gzip", gzip(json)),
            ("x-gzip", gzip(json)),
            ("deflate", zlib(json)),
            ("br", BROTLI.to_vec()),
            ("deflate, gzip", deflate_then_gzip),
            ("identity", json.to_vec()),
        ] {
            let headers = HeaderMap::from_iter([(
                header::CONTENT_ENCODING,
                HeaderValue::from_static(coding),
            )]);
            let decoded = decode(&headers, &body, JSON_LIMIT);
            assert_eq!(decoded.as_deref(), Some(&json[..]), "{coding}");
        }
    }

    #[test]
    fn an_unknown_coding_or_a_broken_body_does_not_decode() {
        let unknown = headers(&[("content-encoding", "zstd")]);
        assert_eq!(decode(&unknown, b"x", JSON_LIMIT), None);
        let gzip = headers(&[("content-encoding", "gzip")]);
        assert_eq!(decode(&gzip, b"not gzip", JSON_LIMIT), None);
    }

    /// The response of the proxy to a GET of a client of the gateway, whose
    /// upstream answers with `answer`, and what the upstream saw.
    async fn through_the_gateway(
        answer: impl Fn() -> Response<Full<Bytes>> + Clone + Send + Sync + 'static,
    ) -> (Response<Body>, Seen) {
        let (url, seen) = mock_upstream(answer).await;
        let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();
        let mut request = request("GET", "/components", b"");
        request
            .extensions_mut()
            .insert(ServerUri("http://gw/sovd/v1".to_owned()));
        let response = proxy.into_service().oneshot(request).await.unwrap();
        let seen = seen.lock().unwrap().first().cloned().unwrap();
        (response, seen)
    }

    #[tokio::test]
    async fn a_compressed_json_body_reaches_the_client_decoded_and_rewritten() {
        let (response, seen) = through_the_gateway(|| {
            let json = br#"{"href":"http://cda/vehicle/v15/components/ecu"}"#;
            Response::builder()
                .header("content-type", "application/json")
                .header("content-encoding", "gzip")
                .header("content-length", gzip(json).len())
                .body(Full::new(Bytes::from(gzip(json))))
                .unwrap()
        })
        .await;

        assert_eq!(seen.accept_encoding.as_deref(), Some("gzip, br"));
        assert_eq!(response.status(), 200);
        assert!(!response.headers().contains_key("content-encoding"));
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], br#"{"href":"http://gw/sovd/v1/components/ecu"}"#);
    }

    #[test]
    fn links_in_json_are_matched_decoded() {
        let proxy = proxy("http://cda:20002/vehicle/v15");
        let at_server = |json: &str| {
            proxy
                .json_at_server(json.as_bytes(), "http://gw/sovd/v1", false)
                .map(|body| String::from_utf8(body.to_vec()).unwrap())
        };

        for (json, expected) in [
            (
                r#"{"href":"http:\/\/cda\/vehicle\/v15\/components\/ecu\/faults"}"#,
                r#"{"href":"http://gw/sovd/v1/components/ecu/faults"}"#,
            ),
            (
                r#"{"href":"\u0068ttp:\u002f\u002fcda\u002fvehicle\u002fv15\u002fx"}"#,
                r#"{"href":"http://gw/sovd/v1/x"}"#,
            ),
            (
                r#"{"\u0068ref":"\/vehicle\/v15\/x"}"#,
                r#"{"\u0068ref":"/sovd/v1/x"}"#,
            ),
            (
                r#"{"z":1, "/vehicle/v15/x":"/vehicle/v15/x", "data" : "/vehicle/v15/data"}"#,
                r#"{"z":1, "/vehicle/v15/x":"/vehicle/v15/x", "data" : "/sovd/v1/data"}"#,
            ),
            (
                r#"{"message":"say \"http://cda/vehicle/v15/x\"", "href":"/vehicle/v15/y"}"#,
                r#"{"message":"say \"http://cda/vehicle/v15/x\"", "href":"/sovd/v1/y"}"#,
            ),
            (
                r#"{"items":[{"id":"x","href":"/vehicle/v15/x"}],"faults":"/vehicle/v15/f"}"#,
                r#"{"items":[{"id":"x","href":"/sovd/v1/x"}],"faults":"/sovd/v1/f"}"#,
            ),
            (
                r#"{"status":"ready","start":["/vehicle/v15/s", 1, "/other"]}"#,
                r#"{"status":"ready","start":["/sovd/v1/s", 1, "/other"]}"#,
            ),
        ] {
            assert_eq!(at_server(json).as_deref(), Some(expected), "{json}");
        }
        for json in [
            r#"{ "a" : 1.10, "/vehicle/v15" : 1 }"#,
            // no JSON, as an upstream may answer anyway, has no members
            r#"{"href":"http://cda/vehicle/v15/x""#,
            "\"/vehicle/v15/x\"",
            r#"["/vehicle/v15/x"]"#,
        ] {
            assert_eq!(at_server(json), None, "{json}");
        }
    }

    #[test]
    fn data_values_stay_as_the_upstream_wrote_them() {
        let proxy = proxy("http://cda:20002/vehicle/v15");
        let server = "http://gw/sovd/v1";

        for json in [
            r#"{"id":"path","data":{"href":"/vehicle/v15/x","v":["/vehicle/v15/y"]}}"#,
            r#"{"id":"paths","data":["/vehicle/v15/x"]}"#,
            r#"{"id":"text","data":"see /vehicle/v15/x"}"#,
            r#"{"id":"vin","value":"http://cda/vehicle/v15/x","name":"/vehicle/v15"}"#,
            r#"{"parameters":{"href":"x","target":"/vehicle/v15/x"}}"#,
            r#"{"error_code":"vendor-specific","message":"Not found: /vehicle/v15/x"}"#,
        ] {
            assert_eq!(
                proxy.json_at_server(json.as_bytes(), server, false),
                None,
                "{json}"
            );
            assert_eq!(
                proxy.json_at_server(json.as_bytes(), server, true),
                None,
                "{json}"
            );
        }

        // A data value is a string of `data` too, but only where it is one.
        let read_value = r#"{"id":"link","data":"/vehicle/v15/x"}"#;
        assert_eq!(
            proxy.json_at_server(read_value.as_bytes(), server, true),
            None
        );
        assert_eq!(
            proxy
                .json_at_server(read_value.as_bytes(), server, false)
                .as_deref(),
            Some(&br#"{"id":"link","data":"/sovd/v1/x"}"#[..])
        );
    }

    #[test]
    fn data_values_answer_requests_below_their_collections() {
        for path in [
            "/data/vin",
            "/components/ecu/data/vin",
            "/components/ecu/data-lists/l",
            "/apps/a/configurations/c",
            "/areas/a/subareas/b/data/x",
        ] {
            assert!(holds_values(path), "{path}");
        }
        for path in [
            "/",
            "/components/ecu",
            "/components/data",
            "/components/data/faults",
            "/apps/a/operations/data",
        ] {
            assert!(!holds_values(path), "{path}");
        }
    }

    #[test]
    fn framing_and_connection_headers_stay_with_their_hop() {
        let mut headers = headers(&[
            ("transfer-encoding", "chunked"),
            ("connection", "x-hop"),
            ("x-hop", "1"),
            ("content-type", "application/json"),
        ]);

        strip_hop_by_hop_headers(&mut headers);

        let left: Vec<_> = headers.keys().map(HeaderName::as_str).collect();
        assert_eq!(left, ["content-type"]);
    }

    #[test]
    fn only_the_strings_with_a_reference_change() {
        let proxy = proxy("http://cda:20002/vehicle/v15");
        let json = concat!(
            r#"{ "n" : 1.10, "big":123456789012345678901234567890, "e":1e2,"#,
            r#" "href":"/vehicle/v15/x", "href":"/vehicle/v15/y", "s":"\u00e9" }"#,
        );
        let expected = concat!(
            r#"{ "n" : 1.10, "big":123456789012345678901234567890, "e":1e2,"#,
            r#" "href":"/sovd/v1/x", "href":"/sovd/v1/y", "s":"\u00e9" }"#,
        );

        let rewritten = proxy.json_at_server(json.as_bytes(), "http://gw/sovd/v1", false);

        assert_eq!(rewritten.as_deref(), Some(expected.as_bytes()));
    }

    #[test]
    fn finds_the_links_of_json() {
        let json = concat!(
            r#"{"a" : "x\"y", "href":"h\\", "start":["s", {"href":"t"}, ["u"]],"#,
            r#" "d":{"entity":"e", "x":"f"}, "data":{"href":"g"}, "items":[{"data":"i"}]}"#,
        );

        let links: Vec<_> = link_strings(json.as_bytes(), false)
            .into_iter()
            .map(|range| json.get(range).unwrap())
            .collect();

        assert_eq!(links, [r#""h\\""#, r#""s""#, r#""t""#, r#""e""#, r#""i""#]);
        let values = link_strings(json.as_bytes(), true).len();
        assert_eq!(values, 4);
    }

    #[tokio::test]
    async fn other_bodies_stay_compressed() {
        let (response, _) = through_the_gateway(|| {
            Response::builder()
                .header("content-type", "application/octet-stream")
                .header("content-encoding", "gzip")
                .body(Full::new(Bytes::from(gzip(b"\x00\xff"))))
                .unwrap()
        })
        .await;

        assert_eq!(response.headers()["content-encoding"], "gzip");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], &gzip(b"\x00\xff")[..]);
    }

    #[tokio::test]
    async fn non_json_bodies_are_not_buffered() {
        let proxy = proxy("http://cda:20002/vehicle/v15");
        let (send, receive) = tokio::sync::oneshot::channel();
        let stream = futures::stream::once(async move {
            let data = receive.await.unwrap();
            Ok::<_, Infallible>(http_body::Frame::data(data))
        });
        let response = Response::builder()
            .header("content-type", "application/octet-stream")
            .header("content-encoding", "gzip")
            .header("location", "http://cda/vehicle/v15/x")
            .body(Body::new(http_body_util::StreamBody::new(stream)))
            .unwrap();
        let (parts, body) = response.into_parts();

        // The body has not produced a frame yet, but the headers must be ready.
        let response = tokio::time::timeout(
            Duration::from_secs(1),
            proxy.point_at(Some("http://gw/sovd/v1"), false, parts, body),
        )
        .await
        .unwrap();
        assert_eq!(response.headers()["content-encoding"], "gzip");
        assert_eq!(response.headers()["location"], "http://gw/sovd/v1/x");
        send.send(Bytes::from_static(b"\x00\xffraw")).unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, Bytes::from_static(b"\x00\xffraw"));
    }

    #[tokio::test]
    async fn head_and_not_modified_keep_the_representation_headers() {
        let proxy = proxy("http://cda:20002/vehicle/v15");
        for status in [StatusCode::OK, StatusCode::NOT_MODIFIED] {
            // Hyper delivers an empty body for both HEAD and 304. Test the
            // headers here: the mock's Hyper server strips Content-Length on 304.
            let response = Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .header("content-encoding", "gzip")
                .header("content-length", 123)
                .body(Body::new(Full::new(Bytes::new())))
                .unwrap();
            let (parts, body) = response.into_parts();
            let response = proxy
                .point_at(Some("http://gw/sovd/v1"), false, parts, body)
                .await;

            assert_eq!(response.status(), status);
            assert_eq!(response.headers()["content-encoding"], "gzip");
            assert_eq!(response.headers()["content-length"], "123");
            assert!(
                response
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes()
                    .is_empty()
            );
        }
    }

    #[tokio::test]
    async fn compressed_json_is_decoded_without_a_server_uri() {
        let json = br#"{"href":"http://cda/vehicle/v15/x"}"#;
        let (url, _) = mock_upstream(move || {
            Response::builder()
                .header("content-type", "application/problem+json")
                .header("content-encoding", "gzip")
                .header("content-length", gzip(json).len())
                .body(Full::new(Bytes::from(gzip(json))))
                .unwrap()
        })
        .await;
        let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();

        let response = proxy
            .into_service()
            .oneshot(request("GET", "/components", b""))
            .await
            .unwrap();

        assert!(!response.headers().contains_key("content-encoding"));
        assert!(!response.headers().contains_key("content-length"));
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, Bytes::from_static(json));
    }

    #[test]
    fn a_decoded_body_larger_than_the_json_limit_is_rejected() {
        let body = vec![b' '; JSON_LIMIT.saturating_add(1)];
        let encoded = gzip(&body);
        let headers = headers(&[("content-encoding", "gzip")]);

        assert_eq!(decode(&headers, &encoded, JSON_LIMIT), None);
    }

    #[tokio::test]
    async fn a_json_body_larger_than_the_wire_limit_answers_bad_gateway() {
        let proxy = proxy("http://cda:20002/vehicle/v15");
        let response = Response::builder()
            .header("content-type", "application/json")
            .body(Body::new(Full::new(Bytes::from(vec![
                b' ';
                JSON_LIMIT
                    .saturating_add(
                        1
                    )
            ]))))
            .unwrap();
        let (parts, body) = response.into_parts();

        let response = proxy
            .point_at(Some("http://gw/sovd/v1"), false, parts, body)
            .await;

        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn a_lowered_json_limit_applies_as_sent_and_decoded() {
        let json = [b' '; 1000];
        let compressed = gzip(&json);
        assert!(compressed.len() < 100);
        for limit in [compressed.len().saturating_sub(1), 100] {
            let proxy = proxy("http://cda:20002/vehicle/v15").json_limit(limit);
            let response = Response::builder()
                .header("content-type", "application/json")
                .header("content-encoding", "gzip")
                .body(Body::new(Full::new(Bytes::from(compressed.clone()))))
                .unwrap();
            let (parts, body) = response.into_parts();

            let response = proxy.point_at(None, false, parts, body).await;

            assert_eq!(response.status(), StatusCode::BAD_GATEWAY, "{limit}");
        }
    }

    #[tokio::test]
    async fn a_json_body_that_does_not_decode_answers_bad_gateway() {
        let (response, _) = through_the_gateway(|| {
            Response::builder()
                .header("content-type", "application/json")
                .header("content-encoding", "gzip")
                .body(Full::new(Bytes::from_static(b"{}")))
                .unwrap()
        })
        .await;

        assert_eq!(response.status(), 502);
    }

    #[tokio::test]
    async fn an_unreachable_cda_answers_bad_gateway() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let url: Uri = format!("http://{addr}/vehicle/v15").parse().unwrap();
        let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();

        let response = proxy
            .into_service()
            .oneshot(request("GET", "/locks", b""))
            .await
            .unwrap();

        assert_eq!(response.status(), 502);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error_code"], "vendor-specific");
        assert_eq!(json["vendor_code"], "upstream-unreachable");
    }

    #[tokio::test]
    async fn an_upstream_without_a_response_head_in_time_answers_gateway_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accepts and reads, but never answers.
        let hanging = tokio::spawn(async move {
            let mut connections = Vec::new();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                connections.push(stream);
            }
        });
        let url: Uri = format!("http://{addr}/vehicle/v15").parse().unwrap();
        let proxy = UpstreamProxy::new(&url, Duration::from_secs(1))
            .unwrap()
            .request_timeout(Some(Duration::from_millis(100)));

        let response = tokio::time::timeout(
            Duration::from_secs(5),
            proxy.into_service().oneshot(request("GET", "/locks", b"")),
        )
        .await
        .unwrap()
        .unwrap();

        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error_code"], "vendor-specific");
        assert_eq!(json["vendor_code"], "upstream-timeout");
        hanging.abort();
    }

    #[tokio::test]
    async fn the_request_timeout_ends_with_the_response_head() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let service = hyper::service::service_fn(|_: Request<hyper::body::Incoming>| async {
            let events = futures::stream::unfold(0, |sent| async move {
                if sent == 3 {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                let event = Bytes::from(format!("data: {sent}\n\n"));
                Some((Ok::<_, Infallible>(http_body::Frame::data(event)), sent + 1))
            });
            Ok::<_, Infallible>(
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(http_body_util::StreamBody::new(events))
                    .unwrap(),
            )
        });
        let upstream = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .await
                .ok();
        });
        let url: Uri = format!("http://{addr}/vehicle/v15").parse().unwrap();
        let proxy = UpstreamProxy::new(&url, Duration::from_secs(1))
            .unwrap()
            .request_timeout(Some(Duration::from_millis(150)));

        let response = proxy
            .into_service()
            .oneshot(request("GET", "/components/ecu/x-events", b""))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            body,
            Bytes::from_static(b"data: 0\n\ndata: 1\n\ndata: 2\n\n")
        );
        upstream.abort();
    }

    #[test]
    fn the_target_joins_the_base_and_the_relative_uri() {
        let url: Uri = "http://cda:20002/vehicle/v15/".parse().unwrap();
        let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();
        for (relative, target) in [
            (
                "/components/flxc1000/faults",
                "http://cda:20002/vehicle/v15/components/flxc1000/faults",
            ),
            ("/locks?x=1", "http://cda:20002/vehicle/v15/locks?x=1"),
            ("/", "http://cda:20002/vehicle/v15"),
            ("/?x=1", "http://cda:20002/vehicle/v15?x=1"),
            ("/components/", "http://cda:20002/vehicle/v15/components"),
        ] {
            let relative: Uri = relative.parse().unwrap();
            assert_eq!(
                proxy.target(&relative).unwrap(),
                target.parse::<Uri>().unwrap()
            );
        }

        let url: Uri = "http://cda:20002".parse().unwrap();
        let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();
        let root = proxy.target(&"/".parse().unwrap()).unwrap();
        assert_eq!(root, "http://cda:20002/".parse::<Uri>().unwrap());
    }
}
