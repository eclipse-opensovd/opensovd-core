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
use http::header::{self, HeaderMap, HeaderName};
use http::response::Parts;
use http::{HeaderValue, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use opensovd_server::Body;

use crate::ServerUri;

/// The largest JSON body whose references to the upstream are rewritten, as
/// the upstream sends it and decoded.
const JSON_LIMIT: usize = 64 * 1024 * 1024;

/// How long the upstream gets by default to answer a request with the head of
/// its response.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The content codings the proxy decodes: those of RFC 9110 8.4.1 but
/// `compress`, and Brotli (RFC 7932).
const DECODED: [&str; 4] = ["gzip", "x-gzip", "deflate", "br"];

/// Headers that apply to a single connection, which a proxy must not pass on.
const HOP_BY_HOP: [HeaderName; 8] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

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
mod unix_socket;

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
            request_timeout: Some(REQUEST_TIMEOUT),
        }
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
                let server = server.as_ref().map(ServerUri::as_str);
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

        let body = match Limited::new(body, JSON_LIMIT).collect().await {
            Ok(body) => body.to_bytes(),
            Err(error) => {
                tracing::warn!(target: "forwarding", error = %error, "Invalid upstream response");
                return bad_gateway("The upstream sent an invalid response");
            }
        };
        // Decoding and rewriting up to `JSON_LIMIT` takes a while, which the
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
            decode(headers, &body)?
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
/// [`DECODED`], the body does not decode, or it is larger than [`JSON_LIMIT`].
fn decode(headers: &HeaderMap, body: &[u8]) -> Option<bytes::Bytes> {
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
        let limit = u64::try_from(JSON_LIMIT).unwrap_or(u64::MAX);
        let mut next = Vec::new();
        reader
            .take(limit.saturating_add(1))
            .read_to_end(&mut next)
            .ok()?;
        if next.len() > JSON_LIMIT {
            return None;
        }
        decoded = next;
    }
    Some(decoded.into())
}

/// Drops the hop-by-hop headers and those the `Connection` header names.
fn strip_hop_by_hop_headers(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::try_from(name.trim()).ok())
        .collect();
    for name in HOP_BY_HOP.iter().chain(&named) {
        headers.remove(name);
    }
}

/// The answer when the upstream cannot be reached or answers what cannot be
/// read, as a SOVD `GenericError`.
fn bad_gateway(message: &str) -> Response<Body> {
    crate::federation::vendor_error(StatusCode::BAD_GATEWAY, "upstream-unreachable", message)
}

#[cfg(test)]
mod tests;
