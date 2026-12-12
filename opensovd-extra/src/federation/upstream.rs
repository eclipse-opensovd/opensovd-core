// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! An upstream of the federation and what the federation asks it.

use std::convert::Infallible;
use std::error::Error as StdError;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::header::{
    ACCEPT, AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, IF_MATCH,
    IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, IF_UNMODIFIED_SINCE, RANGE, TRANSFER_ENCODING,
};
use http::request::Parts;
use http::{Method, StatusCode, Uri};
use opensovd_core::{EntityOwner, OwnedEntity, OwnerError};
use opensovd_models::discovery::{Entities, EntityReference};
use opensovd_server::Body;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tower::util::BoxCloneSyncService;
use tower::{Service as TowerService, ServiceExt};

use super::{
    ApiRequest, COLLECTIONS, CUSTOM_PREFIX, DISCOVERY_TIMEOUT, ForwardRoute, RESOURCES, Request,
    Response, ServerUri, Service, TARGET, api_uri, empty_body, read_body, server_unavailable,
};

/// A server that takes requests the server does not serve itself, by default
/// all [`ForwardRoute`]s. Given to [`Federation::new`](super::Federation::new), which takes several.
#[derive(Clone)]
pub struct Upstream {
    /// The owner id of its entities in the topology, set by the federation.
    pub(super) id: String,
    pub(super) service: Service,
    pub(super) routes: Arc<[ForwardRoute]>,
    /// How long this upstream gets to answer a discovery request.
    pub(super) discovery_timeout: Duration,
}

impl Upstream {
    /// Forwards to `svc`, such as a proxy to a classic diagnostic adapter.
    pub fn new<S, ResBody>(svc: S) -> Self
    where
        S: TowerService<Request, Response = http::Response<ResBody>, Error = Infallible>
            + Clone
            + Send
            + Sync
            + 'static,
        S::Future: Send + 'static,
        ResBody: http_body::Body<Data = Bytes> + Send + 'static,
        ResBody::Error: Into<Box<dyn StdError + Send + Sync>>,
    {
        let svc = svc.map_response(|response: http::Response<ResBody>| response.map(Body::new));
        Self {
            id: String::new(),
            service: BoxCloneSyncService::new(svc),
            routes: ForwardRoute::ALL.into(),
            discovery_timeout: DISCOVERY_TIMEOUT,
        }
    }

    /// Forwards only `routes` to this upstream. The server answers the others
    /// as it does without an upstream, unless another upstream takes them.
    #[must_use]
    pub fn routes(mut self, routes: impl IntoIterator<Item = ForwardRoute>) -> Self {
        self.routes = routes.into_iter().collect();
        self
    }

    /// Gives this upstream `timeout` to answer what the server asks to find
    /// out what it has, by default 5 seconds: a request for a list or the root,
    /// and the look for the owner of an entity. A list or the root without its
    /// answer holds the rest, so an upstream that hangs does not hang the
    /// others. A look without an answer in time is a failure, which answers
    /// for an entity unless an upstream before it owns the entity. Forwarded
    /// requests have no timeout, as flashing and operations may run long.
    #[must_use]
    pub fn discovery_timeout(mut self, timeout: Duration) -> Self {
        self.discovery_timeout = timeout;
        self
    }

    /// The id the topology records as the owner of this upstream's entities:
    /// `upstream-N` for the N-th upstream given to the federation, counting
    /// from 0. Empty before the upstream is given to one.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether the requests of `route` go to this upstream.
    pub(super) fn includes(&self, route: ForwardRoute) -> bool {
        self.routes.contains(&route)
    }

    /// Sends `request` upstream with its URI relative to the API version, and
    /// returns what the upstream service answers.
    pub(super) async fn forward(&self, request: Request) -> Response {
        let uri = api_uri(request.extensions());
        let (parts, body) = request.into_parts();
        self.send_to(parts, body, uri).await
    }

    /// Sends a request of `parts` and `body` to `uri`, relative to the API
    /// version of the upstream, and returns what the upstream service answers.
    pub(super) async fn send_to(&self, mut parts: Parts, body: Body, uri: Uri) -> Response {
        let server = parts.extensions.get::<ApiRequest>().cloned();
        if let Some(api) = server {
            parts.extensions.insert(ServerUri(api.server_uri));
        }
        parts.uri = uri;
        let request = Request::from_parts(parts, body);
        match self.service.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }

    /// Sends the server's own request of `method` to `uri`, for a request of
    /// the client of `parts`. It has no body, and of the client's headers only
    /// the token, so that the upstream decides what the client may do.
    pub(super) async fn request_with_client_token(
        &self,
        parts: &Parts,
        method: Method,
        uri: Uri,
    ) -> Response {
        let mut own = parts.clone();
        own.method = method;
        own.headers = HeaderMap::new();
        if let Some(token) = parts.headers.get(AUTHORIZATION) {
            own.headers.insert(AUTHORIZATION, token.clone());
        }
        self.send_to(own, empty_body(), uri).await
    }

    /// The upstream's answer to a look at the entity `uri` for the client of
    /// `parts`, or a 504 if it does not answer in time.
    pub(super) async fn look_at(&self, parts: &Parts, uri: Uri) -> Response {
        let look = self.request_with_client_token(parts, Method::GET, uri);
        tokio::time::timeout(self.discovery_timeout, look)
            .await
            .unwrap_or_else(|_| {
                tracing::warn!(target: TARGET, "Upstream did not answer a look in time");
                server_unavailable("The upstream did not answer in time")
            })
    }

    /// The upstream's answer to the discovery request of `parts`, or nothing
    /// if the upstream has none to give: the server's own answer stands on its
    /// own, whatever state the upstream is in.
    pub(super) async fn discovery<T: DeserializeOwned>(&self, parts: &Parts) -> Option<T> {
        let answer = tokio::time::timeout(self.discovery_timeout, self.discover(parts)).await;
        answer.unwrap_or_else(|_| {
            tracing::warn!(target: TARGET, "Upstream did not answer a discovery request in time");
            None
        })
    }

    /// The upstream's answer to the discovery request of `parts`, however long
    /// it takes.
    pub(super) async fn discover<T: DeserializeOwned>(&self, parts: &Parts) -> Option<T> {
        // The client's request, without the body and what describes it: the
        // upstream answers it for this client, with its token, its `Accept` and
        // its query. The server needs the whole answer, so the client's
        // conditions and ranges, which apply to the server's answer, stay too.
        let mut parts = parts.clone();
        for name in [
            CONTENT_LENGTH,
            TRANSFER_ENCODING,
            CONTENT_TYPE,
            CONTENT_ENCODING,
            IF_MATCH,
            IF_NONE_MATCH,
            IF_MODIFIED_SINCE,
            IF_UNMODIFIED_SINCE,
            IF_RANGE,
            RANGE,
        ] {
            parts.headers.remove(name);
        }
        let request = Request::from_parts(parts, empty_body());
        let response = self.forward(request).await;
        let status = response.status();
        if !status.is_success() {
            tracing::warn!(target: TARGET, %status, "Upstream did not answer a discovery request");
            return None;
        }
        let answer = read_body(response.into_body())
            .await
            .map_err(|error| error.to_string())
            .and_then(|body| serde_json::from_slice(&body).map_err(|error| error.to_string()));
        match answer {
            Ok(answer) => Some(answer),
            Err(error) => {
                tracing::warn!(target: TARGET, %error, "Upstream sent an invalid discovery answer");
                None
            }
        }
    }

    /// Whether a client that follows the upstream's link to the resource
    /// collection `name` of its `/` reaches the upstream.
    pub(super) fn forwards_capability(&self, name: &str) -> bool {
        let rule = RESOURCES.iter().find(|(resource, _)| *resource == name);
        match rule {
            Some((_, rule)) => rule.route().is_some_and(|route| self.includes(route)),
            None if COLLECTIONS.contains(&name) => self.includes(ForwardRoute::Collections),
            None => {
                name.starts_with(CUSTOM_PREFIX) && self.includes(ForwardRoute::CustomCollections)
            }
        }
    }

    /// The names of what the upstream advertises to the request of `parts`
    /// for the capabilities of the server, and a client reaches through the
    /// server.
    pub(super) async fn capabilities(&self, parts: &Parts) -> Vec<String> {
        // `/authorize` is no capability, so nothing else is worth the request
        if self.routes.iter().all(|r| *r == ForwardRoute::Authorize) {
            return Vec::new();
        }
        self.discovery::<Map<String, Value>>(parts)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|(name, link)| link.is_string() && self.forwards_capability(name))
            .map(|(name, _)| name)
            .collect()
    }
}

impl Upstream {
    /// The items of the list `collection` of the upstream, or none if it has
    /// no such list and `optional`.
    async fn list(
        &self,
        collection: &str,
        optional: bool,
    ) -> Result<Vec<EntityReference>, OwnerError> {
        let (parts, ()) = http::Request::builder()
            .method(Method::GET)
            .header(ACCEPT, "application/json")
            .body(())
            .map_err(|error| OwnerError::new(error.to_string()))?
            .into_parts();
        let uri = Uri::try_from(format!("/{collection}"))
            .map_err(|error| OwnerError::new(error.to_string()))?;
        let request = self.send_to(parts, empty_body(), uri);
        let response = tokio::time::timeout(self.discovery_timeout, request)
            .await
            .map_err(|_| OwnerError::new(format!("no answer for /{collection} in time")))?;
        let status = response.status();
        if optional && status == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            return Err(OwnerError::new(format!("/{collection} answered {status}")));
        }
        let body = read_body(response.into_body())
            .await
            .map_err(|error| OwnerError::new(format!("/{collection}: {error}")))?;
        let list: Entities = serde_json::from_slice(&body)
            .map_err(|error| OwnerError::new(format!("/{collection} is unreadable: {error}")))?;
        Ok(list.items)
    }
}

#[async_trait]
impl EntityOwner for Upstream {
    /// The components, apps and areas the upstream lists. The components are
    /// required, so an upstream that has no `/components` is failing. Its
    /// subcomponents are not asked for, as that takes a request per component.
    async fn entities(&self) -> Result<Vec<OwnedEntity>, OwnerError> {
        let (components, apps, areas) = futures::try_join!(
            self.list("components", false),
            self.list("apps", true),
            self.list("areas", true),
        )?;
        let owned = |item: EntityReference, make: fn(String, String) -> OwnedEntity| {
            make(item.id, item.name).with_tags(item.tags.unwrap_or_default())
        };
        let components = components
            .into_iter()
            .map(|c| owned(c, OwnedEntity::component));
        let apps = apps.into_iter().map(|a| owned(a, OwnedEntity::app));
        let areas = areas.into_iter().map(|a| owned(a, OwnedEntity::area));
        Ok(components.chain(apps).chain(areas).collect())
    }
}
