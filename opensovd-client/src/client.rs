// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use http_body::Body;
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper_util::{
    client::legacy::{self, connect::HttpConnector},
    rt::TokioExecutor,
};
use iri_string::types::{UriAbsoluteStr, UriReferenceStr};
use opensovd_models::UriReference;
use serde::{Serialize, de::DeserializeOwned};
use thiserror::Error;
use tokio::sync::OnceCell;
use tower::{
    Layer, Service, ServiceExt,
    layer::util::{Identity, Stack},
    util::{BoxCloneSyncService, MapErrLayer, MapResponseLayer},
};

use crate::discovery::Discovery;
use crate::entities::{App, Area, Component};
use crate::error::{Error, Result};
use crate::list::ListEntitiesRequest;
#[cfg(unix)]
use crate::unix::UnixConnector;

/// Boxed error type for HTTP service flexibility with layers.
pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Boxed body type for HTTP responses.
pub(crate) type BoxResponseBody = BoxBody<Bytes, BoxError>;

/// Type-erased HTTP service used by the client.
pub(crate) type HttpService =
    BoxCloneSyncService<http::Request<Full<Bytes>>, http::Response<BoxResponseBody>, BoxError>;

/// Error returned when building a client fails.
#[derive(Debug, Error)]
pub enum BuilderError {
    /// Base URI was not provided.
    #[error("base URI is required")]
    NoBaseUri,
    /// Invalid base URI.
    #[error("invalid base URI")]
    InvalidUri,
}

/// Builder for constructing a [`Client`] with custom configuration.
#[must_use]
pub struct ClientBuilder<Conn = HttpConnector, Layers = Identity> {
    base_uri: Option<http::Uri>,
    timeout: Option<Duration>,
    connector: Conn,
    layer: Layers,
}

impl ClientBuilder<HttpConnector, Identity> {
    fn new() -> Self {
        Self {
            base_uri: None,
            timeout: None,
            connector: HttpConnector::new(),
            layer: Identity::new(),
        }
    }
}

impl<Conn, Layers> ClientBuilder<Conn, Layers> {
    /// Set the base URI for the SOVD server.
    ///
    /// The URI should include the SOVD version prefix,
    /// e.g. `http://localhost:7690/sovd/v1`.
    ///
    /// # Errors
    ///
    /// Returns an error if the URI is malformed.
    pub fn base_uri(
        mut self,
        uri: impl TryInto<http::Uri>,
    ) -> std::result::Result<Self, BuilderError> {
        let uri: http::Uri = uri.try_into().map_err(|_| BuilderError::InvalidUri)?;
        self.base_uri = Some(uri);
        Ok(self)
    }

    /// Set a custom connector for the HTTP transport.
    pub fn connector<NewConn>(self, connector: NewConn) -> ClientBuilder<NewConn, Layers> {
        ClientBuilder {
            base_uri: self.base_uri,
            timeout: self.timeout,
            connector,
            layer: self.layer,
        }
    }

    /// Set a total per-request timeout covering send and full response body collection.
    pub fn timeout(mut self, duration: Duration) -> Self {
        self.timeout = Some(duration);
        self
    }

    /// Add a Tower layer to the HTTP client stack.
    ///
    /// Layers are applied in order: the first layer added is the outermost.
    pub fn layer<NewLayer>(self, layer: NewLayer) -> ClientBuilder<Conn, Stack<NewLayer, Layers>> {
        ClientBuilder {
            base_uri: self.base_uri,
            timeout: self.timeout,
            connector: self.connector,
            layer: Stack::new(layer, self.layer),
        }
    }

    /// Build the client.
    ///
    /// # Errors
    ///
    /// Returns [`BuilderError::NoBaseUri`] if the base URI has not been set.
    pub fn build<ResBody>(self) -> std::result::Result<Client, BuilderError>
    where
        Conn: legacy::connect::Connect + Clone + Send + Sync + 'static,
        Layers: Layer<legacy::Client<Conn, Full<Bytes>>> + Clone + Send + Sync + 'static,
        Layers::Service: Service<http::Request<Full<Bytes>>, Response = http::Response<ResBody>>
            + Clone
            + Send
            + Sync
            + 'static,
        <Layers::Service as Service<http::Request<Full<Bytes>>>>::Future: Send,
        <Layers::Service as Service<http::Request<Full<Bytes>>>>::Error: Into<BoxError>,
        ResBody: Body<Data = Bytes> + Send + Sync + 'static,
        ResBody::Error: Into<BoxError>,
    {
        let base_uri = self.base_uri.ok_or(BuilderError::NoBaseUri)?;
        let http = legacy::Client::builder(TokioExecutor::new()).build(self.connector);
        let service = self.layer.layer(http);
        // Map response body to BoxBody and service error to BoxError
        let service = MapErrLayer::new(Into::<BoxError>::into).layer(
            MapResponseLayer::new(|resp: http::Response<ResBody>| {
                resp.map(|body| body.map_err(Into::into).boxed())
            })
            .layer(service),
        );
        Ok(Client {
            base_uri,
            timeout: self.timeout,
            http: BoxCloneSyncService::new(service),
        })
    }

    /// Build a [`Discovery`] client for the unversioned `/version-info` endpoint, reusing this
    /// builder's transport.
    ///
    /// The base URI must be the unversioned SOVD root (no version identifier), e.g.
    /// `http://localhost:7690/sovd`. Select a version on the returned [`Discovery`] to reach a
    /// [`Client`].
    ///
    /// # Errors
    ///
    /// Returns [`BuilderError::NoBaseUri`] if the base URI has not been set.
    pub fn discovery<ResBody>(self) -> std::result::Result<Discovery, BuilderError>
    where
        Conn: legacy::connect::Connect + Clone + Send + Sync + 'static,
        Layers: Layer<legacy::Client<Conn, Full<Bytes>>> + Clone + Send + Sync + 'static,
        Layers::Service: Service<http::Request<Full<Bytes>>, Response = http::Response<ResBody>>
            + Clone
            + Send
            + Sync
            + 'static,
        <Layers::Service as Service<http::Request<Full<Bytes>>>>::Future: Send,
        <Layers::Service as Service<http::Request<Full<Bytes>>>>::Error: Into<BoxError>,
        ResBody: Body<Data = Bytes> + Send + Sync + 'static,
        ResBody::Error: Into<BoxError>,
    {
        Ok(Discovery {
            inner: self.build()?,
            cache: Arc::new(OnceCell::new()),
        })
    }
}

#[cfg(unix)]
impl<Conn, Layers> ClientBuilder<Conn, Layers> {
    /// Route requests over a Unix domain socket (filesystem path).
    ///
    /// The eventual base URI should include the path prefix,
    /// e.g. `http://localhost/sovd/v1`. The host is ignored;
    /// all requests are routed to the socket at `path`.
    pub fn unix_socket(
        self,
        path: impl AsRef<std::path::Path>,
    ) -> ClientBuilder<UnixConnector, Layers> {
        self.connector(UnixConnector::new(path))
    }

    /// Route requests over a Linux abstract Unix socket.
    ///
    /// `name` is the abstract socket name (without a leading null byte).
    /// The eventual base URI should include the path prefix,
    /// e.g. `http://localhost/sovd/v1`.
    #[cfg(target_os = "linux")]
    pub fn unix_socket_abstract(
        self,
        name: impl AsRef<[u8]>,
    ) -> ClientBuilder<UnixConnector, Layers> {
        self.connector(UnixConnector::abstract_name(name))
    }
}

/// SOVD REST client with a type-erased HTTP transport.
#[derive(Clone)]
pub struct Client {
    pub(crate) base_uri: http::Uri,
    pub(crate) timeout: Option<Duration>,
    pub(crate) http: HttpService,
}

impl Client {
    /// Create a new client builder.
    pub fn builder() -> ClientBuilder {
        ClientBuilder::new()
    }

    /// Connect to an SOVD server over TCP.
    ///
    /// The `uri` should include the SOVD version prefix,
    /// e.g. `http://localhost:7690/sovd/v1`.
    ///
    /// # Errors
    ///
    /// Returns [`BuilderError::InvalidUri`] if the URI is invalid.
    pub fn connect(uri: &str) -> std::result::Result<Self, BuilderError> {
        Self::builder().base_uri(uri)?.build()
    }

    /// Returns a request builder for listing components.
    #[must_use]
    pub fn list_components(&self) -> ListEntitiesRequest<'_> {
        ListEntitiesRequest {
            client: self,
            path: "/components".into(),
            schema: false,
        }
    }

    /// Returns a request builder for listing apps.
    #[must_use]
    pub fn list_apps(&self) -> ListEntitiesRequest<'_> {
        ListEntitiesRequest {
            client: self,
            path: "/apps".into(),
            schema: false,
        }
    }

    /// Returns a request builder for listing areas.
    #[must_use]
    pub fn list_areas(&self) -> ListEntitiesRequest<'_> {
        ListEntitiesRequest {
            client: self,
            path: "/areas".into(),
            schema: false,
        }
    }

    /// Returns a reference to a specific component by ID.
    #[must_use]
    pub fn component(&self, id: &str) -> Component<'_> {
        Component {
            client: self,
            id: encode(id),
        }
    }

    /// Returns a reference to a specific app by ID.
    #[must_use]
    pub fn app(&self, id: &str) -> App<'_> {
        App {
            client: self,
            id: encode(id),
        }
    }

    /// Returns a reference to a specific area by ID.
    #[must_use]
    pub fn area(&self, id: &str) -> Area<'_> {
        Area {
            client: self,
            id: encode(id),
        }
    }

    /// GET a JSON resource at `path` (relative to the base URI) with optional query parameters.
    pub async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<T> {
        self.get_uri(build_uri_with_query(&self.base_uri, path, query)?)
            .await
    }

    /// GET the JSON resource at an href the server advertised.
    ///
    /// On the Unix socket transport, a link to another host still goes to the same
    /// socket; only the `Host` header differs.
    pub(crate) async fn follow<T: DeserializeOwned>(&self, href: &UriReference) -> Result<T> {
        self.get_uri(resolve_link(&self.base_uri, &href.0)?).await
    }

    async fn get_uri<T: DeserializeOwned>(&self, uri: http::Uri) -> Result<T> {
        let req = http::Request::builder()
            .method(http::Method::GET)
            .uri(uri)
            .body(Full::new(Bytes::new()))?;
        let bytes = self.request(req).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// PUT a JSON body at `path` (relative to the base URI) with optional query parameters.
    pub async fn put(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: &impl Serialize,
    ) -> Result<()> {
        let uri = build_uri_with_query(&self.base_uri, path, query)?;
        let json = serde_json::to_vec(body)?;
        let req = http::Request::builder()
            .method(http::Method::PUT)
            .uri(&uri)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(json)))?;
        self.request(req).await?;
        Ok(())
    }

    /// Send an HTTP request and return the response body bytes.
    ///
    /// Returns an [`Error::ApiError`] if the server responds with a non-success status.
    pub(crate) async fn request(&self, req: http::Request<Full<Bytes>>) -> Result<Bytes> {
        let request = async {
            let resp = self
                .http
                .clone()
                .oneshot(req)
                .await
                .map_err(|e| Error::Service { source: e })?;
            let status = resp.status();
            let body = resp
                .into_body()
                .collect()
                .await
                .map_err(|e| Error::Service { source: e })?
                .to_bytes();
            if !status.is_success() {
                let details = serde_json::from_slice(&body).ok();
                return Err(Error::ApiError { status, details });
            }
            Ok(body)
        };

        if let Some(timeout) = self.timeout {
            tokio::time::timeout(timeout, request)
                .await
                .map_err(|_| Error::Timeout(timeout))?
        } else {
            request.await
        }
    }
}

#[cfg(unix)]
impl Client {
    /// Connect to an SOVD server over a Unix domain socket (filesystem path).
    ///
    /// `uri` is the full URI including the path prefix,
    /// e.g. `http://localhost/sovd/v1`. The host is ignored;
    /// all requests are routed to the socket at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`BuilderError::InvalidUri`] if the URI is invalid.
    pub fn connect_unix(
        uri: &str,
        path: impl AsRef<std::path::Path>,
    ) -> std::result::Result<Self, BuilderError> {
        Self::builder().base_uri(uri)?.unix_socket(path).build()
    }

    /// Connect to an SOVD server over a Linux abstract Unix socket.
    ///
    /// `name` is the abstract socket name (without a leading null byte).
    /// `uri` is the full URI including the path prefix,
    /// e.g. `http://localhost/sovd/v1`.
    ///
    /// # Errors
    ///
    /// Returns [`BuilderError::InvalidUri`] if the URI is invalid.
    #[cfg(target_os = "linux")]
    pub fn connect_unix_abstract(
        uri: &str,
        name: impl AsRef<[u8]>,
    ) -> std::result::Result<Self, BuilderError> {
        Self::builder()
            .base_uri(uri)?
            .unix_socket_abstract(name)
            .build()
    }
}

/// Return query pairs for the `include-schema` parameter.
pub(crate) fn schema_query(include: bool) -> &'static [(&'static str, &'static str)] {
    if include {
        &[("include-schema", "true")]
    } else {
        &[]
    }
}

/// Percent-encode a path segment.
pub(crate) fn encode(segment: &str) -> String {
    percent_encoding::utf8_percent_encode(segment, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Build a URI by appending a path and optional query parameters to a base URI.
pub(crate) fn build_uri_with_query(
    base_uri: &http::Uri,
    path: &str,
    query: &[(&str, &str)],
) -> Result<http::Uri> {
    // A root base URI such as `http://localhost` renders with a trailing slash;
    // avoid a doubled slash when the path also starts with one.
    let mut base = base_uri.to_string();
    if path.starts_with('/') && base.ends_with('/') {
        base.pop();
    }
    base.push_str(path);
    Ok(build_uri_query_string(&base, query).parse()?)
}

/// Resolve a link from the server against `base_uri` (RFC 3986 section 5.2).
///
/// ISO 17978-3 types links as `uri-reference`, so a server may send an absolute URI or
/// a reference such as `/sovd/v1/components/ecu`. Absolute URIs are used as they are,
/// apart from dot segments; network-path (`//host/path`) and absolute-path (`/path`)
/// references take the missing parts from `base_uri`.
///
/// Relative-path references (`areas/body`, `../x`, `?q`) are rejected: RFC 3986 resolves
/// them against the URI of the response that carried them, not the client base URI, so
/// guessing a base would silently reach the wrong resource.
pub(crate) fn resolve_link(base_uri: &http::Uri, href: &str) -> Result<http::Uri> {
    let reference = parse_reference(href)?;
    let relative_path = reference.scheme_str().is_none()
        && reference.authority_str().is_none()
        && !reference.path_str().starts_with('/');
    if relative_path {
        return Err(Error::RelativePathLink(reference.as_str().to_owned()));
    }
    resolve(base_uri, reference)
}

/// Resolve any URI reference against `base` (RFC 3986 section 5.2), where `base` is
/// the URI of the response that carried the reference.
pub(crate) fn resolve_reference(base: &http::Uri, href: &str) -> Result<http::Uri> {
    resolve(base, parse_reference(href)?)
}

/// Parse `href` as a URI reference without its fragment, which is never sent to the
/// server.
fn parse_reference(href: &str) -> Result<&UriReferenceStr> {
    let href = href.split_once('#').map_or(href, |(before, _)| before);
    UriReferenceStr::new(href).map_err(|e| invalid_link(href, e))
}

fn resolve(base: &http::Uri, reference: &UriReferenceStr) -> Result<http::Uri> {
    let base = base.to_string();
    let base = UriAbsoluteStr::new(&base)
        .map_err(|_| invalid_link(reference.as_str(), BaseNotAbsolute(base.clone())))?;
    let resolved = reference.resolve_against(base);
    resolved
        .ensure_rfc3986_normalizable()
        .map_err(|e| invalid_link(reference.as_str(), e))?;
    Ok(resolved.to_string().parse()?)
}

/// The client base URI, such as `/sovd/v1` from the builder, has no scheme or host,
/// so no link can be resolved against it.
#[derive(Debug, thiserror::Error)]
#[error("client base URI {0} is not an absolute URI")]
struct BaseNotAbsolute(String);

fn invalid_link(href: &str, source: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::InvalidLink {
        href: href.to_owned(),
        source: Box::new(source),
    }
}

/// Append query parameters to an already-formed URI string.
pub(crate) fn build_uri_query_string(base: &str, query: &[(&str, &str)]) -> String {
    if query.is_empty() {
        return base.to_string();
    }
    let qs: Vec<String> = query.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("{base}?{}", qs.join("&"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(base: &str, href: &str) -> String {
        resolve_link(&base.parse().unwrap(), href)
            .unwrap()
            .to_string()
    }

    #[test]
    fn absolute_uri_is_unchanged() {
        assert_eq!(
            resolve(
                "http://localhost/sovd/v1",
                "https://example.com:8443/sovd/v1/areas/body"
            ),
            "https://example.com:8443/sovd/v1/areas/body"
        );
    }

    #[test]
    fn absolute_path_takes_scheme_and_authority_from_base() {
        assert_eq!(
            resolve("http://localhost:7690/sovd/v1", "/sovd/v1/components/ecu"),
            "http://localhost:7690/sovd/v1/components/ecu"
        );
        assert_eq!(
            resolve(
                "https://gw.example/sovd/v1",
                "/sovd/v1/apps/a?include-schema=true#x"
            ),
            "https://gw.example/sovd/v1/apps/a?include-schema=true"
        );
    }

    #[test]
    fn absolute_path_removes_dot_segments() {
        assert_eq!(
            resolve("http://localhost/sovd/v1", "/sovd/v1/apps/../areas/./body"),
            "http://localhost/sovd/v1/areas/body"
        );
        assert_eq!(
            resolve("http://localhost/sovd/v1", "/../sovd/v1/areas/.."),
            "http://localhost/sovd/v1/"
        );
    }

    #[test]
    fn network_path_takes_scheme_from_base() {
        assert_eq!(
            resolve(
                "https://localhost/sovd/v1",
                "//other:7690/sovd/v1/areas/body"
            ),
            "https://other:7690/sovd/v1/areas/body"
        );
    }

    #[test]
    fn absolute_uri_removes_dot_segments() {
        assert_eq!(
            resolve(
                "http://localhost/sovd/v1",
                "http://h/sovd/v1/apps/../areas/body"
            ),
            "http://h/sovd/v1/areas/body"
        );
    }

    #[test]
    fn percent_encoded_dot_segments_are_dot_segments() {
        // RFC 3986 section 6.2.2.2: %2E is an unreserved period, so it forms dot segments.
        assert_eq!(
            resolve("http://localhost/sovd/v1", "http://h/a/%2E%2E/b"),
            "http://h/b"
        );
        assert_eq!(
            resolve(
                "http://localhost/sovd/v1",
                "/sovd/v1/apps/%2e%2e/areas/body"
            ),
            "http://localhost/sovd/v1/areas/body"
        );
    }

    #[test]
    fn percent_encoded_slash_is_kept() {
        assert_eq!(
            resolve("http://localhost/sovd/v1", "/sovd/v1/apps/a%2F..%2Fb"),
            "http://localhost/sovd/v1/apps/a%2F..%2Fb"
        );
    }

    #[test]
    fn base_without_scheme_names_the_base() {
        let base: http::Uri = "/sovd/v1".parse().unwrap();
        let Err(Error::InvalidLink { href, source }) = resolve_link(&base, "/sovd/v1/areas/body")
        else {
            panic!("expected InvalidLink");
        };
        assert_eq!(href, "/sovd/v1/areas/body");
        assert_eq!(
            source.to_string(),
            "client base URI /sovd/v1 is not an absolute URI"
        );
    }

    #[test]
    fn relative_path_is_rejected() {
        let base: http::Uri = "http://localhost/sovd/v1".parse().unwrap();
        for href in ["areas/body", "../areas/body", "?q=1", ""] {
            assert!(
                matches!(
                    resolve_link(&base, href),
                    Err(Error::RelativePathLink(rejected)) if rejected == href
                ),
                "{href:?}"
            );
        }
    }

    #[test]
    fn invalid_absolute_uri_is_rejected() {
        let base: http::Uri = "http://localhost/sovd/v1".parse().unwrap();
        assert!(matches!(
            resolve_link(&base, "a:b/c d"),
            Err(Error::InvalidLink { href, .. }) if href == "a:b/c d"
        ));
    }

    #[test]
    fn reference_resolves_against_the_response_uri() {
        let base = "http://localhost:7690/sovd/version-info?include-schema=true";
        let reference = |href| {
            resolve_reference(&base.parse().unwrap(), href)
                .unwrap()
                .to_string()
        };
        assert_eq!(reference("v1"), "http://localhost:7690/sovd/v1");
        assert_eq!(reference("./v1/"), "http://localhost:7690/sovd/v1/");
        assert_eq!(reference("../v1"), "http://localhost:7690/v1");
        assert_eq!(reference("/v1"), "http://localhost:7690/v1");
        assert_eq!(
            reference(""),
            "http://localhost:7690/sovd/version-info?include-schema=true"
        );
        assert_eq!(
            reference("?x=1"),
            "http://localhost:7690/sovd/version-info?x=1"
        );
    }
}
