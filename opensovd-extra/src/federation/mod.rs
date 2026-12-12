// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Several SOVD servers behind one: a layer that serves what the server does
//! not hold from upstream services, such as classic diagnostic adapters. The
//! server does not know about it. The layer belongs inside auth, so that
//! forwarded requests are authorized like any other: add it with
//! [`ServerBuilder::inner_layer`](opensovd_server::ServerBuilder::inner_layer),
//! where it also learns how clients reach the server.
//!
//! The server still answers what it serves itself: entities in the topology,
//! on every path below them, including the stub routes. The [`ForwardRoute`]s
//! of an upstream are forwarded, by default all of them; what is not forwarded is
//! answered as without an upstream.
//!
//! Upstreams share [`ForwardRoute::Entities`], where the upstream that has the
//! entity answers, and [`ForwardRoute::Locks`], where a lock holds on all of
//! them. Every other route has one upstream, as there is one
//! answer. Functional locks stay with the upstream of the function.
//!
//! The upstream receives the request with its URI relative to the API version,
//! such as `/components/ecu/faults?status=x`, and with the method, headers and
//! body unchanged, and with the [`ServerUri`] extension. The response is what
//! the upstream service answers, which is not verbatim what a remote server
//! sent: a proxy such as the gateway's replaces the server's references to
//! itself with the [`ServerUri`].
//!
//! The entities of the upstream are part of the server's discovery: `/`
//! advertises `/components` and `/apps`, and these lists hold the upstream's
//! entities next to the server's own. Without a working upstream they hold the
//! server's own only.
//!
//! So are the other resources of the upstream that clients reach through the
//! server: `/` adds the links of the upstream's own `/` for the routes that
//! are forwarded, and keeps what the server advertises itself. What is left of
//! that answer describes the upstream. The combining stops at these links: a
//! collection has one answer, not the items of both.

use std::collections::HashMap;
use std::convert::Infallible;
use std::error::Error as StdError;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::response::IntoResponse;
use bytes::Bytes;
use http::request::Parts;
use http::{Extensions, StatusCode, Uri};
use http_body_util::{BodyExt, Empty, Limited};
use opensovd_models::error::GenericError;
use opensovd_server::{Body, Topology, api_request_uri};
use percent_encoding::percent_decode_str;
use serde::Serialize;
use tower::Service as TowerService;
use tower::util::BoxCloneSyncService;

mod layer;
mod locks;
mod merge;
mod owners;
mod sync;
mod upstream;

use layer::Routes;
pub use layer::{FederationLayer, FederationService};
use merge::server_uri;
use owners::lacks_entity;
pub use upstream::Upstream;

/// The log target of forwarding.
const TARGET: &str = "forwarding";

/// A request to an upstream.
type Request = http::Request<Body>;

/// The answer of an upstream.
type Response = http::Response<Body>;

/// A request as the server's router sees it.
type AxumRequest = http::Request<axum::body::Body>;

/// An answer as the server's router sees it.
type AxumResponse = http::Response<axum::body::Body>;

/// A request of the API as the server's client made it.
#[derive(Clone, Debug)]
struct ApiRequest {
    /// The URI relative to the API version, with the query, such as
    /// `/components/ecu/faults?status=x`.
    uri: Uri,
    /// The server's API as its client reaches it, such as
    /// `http://localhost:7690/sovd/v1`.
    server_uri: String,
}

/// What an [`Upstream`] sends its requests to, which hides whether that is a
/// proxy to a remote server or a service in this process.
type Service = BoxCloneSyncService<Request, Response, Infallible>;

/// How long an upstream gets to answer a discovery request by default.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest discovery response accepted from the upstream.
const DISCOVERY_LIMIT: usize = 16 * 1024 * 1024;

/// Prefix of the custom resource collections, ISO 17978-3 5.4.5.
const CUSTOM_PREFIX: &str = "x-";

/// The collection of components.
const COMPONENTS: &str = "components";

/// The collection of apps.
const APPS: &str = "apps";

/// The collection of areas.
const AREAS: &str = "areas";

/// The collection of functions.
const FUNCTIONS: &str = "functions";

/// The collection of vehicle locks.
const LOCKS: &str = "locks";

/// The collection of updates.
const UPDATES: &str = "updates";

/// The resources of the `SOVDServer` that are not plain
/// [`COLLECTIONS`], and how each is handled. This is the one place that names
/// them: [`classify`] and what `/` advertises follow from it.
const RESOURCES: [(&str, Rule); 6] = [
    (COMPONENTS, Rule::Entities),
    (APPS, Rule::Entities),
    (AREAS, Rule::Areas),
    (FUNCTIONS, Rule::Route(ForwardRoute::Functions)),
    (LOCKS, Rule::Route(ForwardRoute::Locks)),
    (UPDATES, Rule::Updates),
];

/// Resource collections of the `SOVDServer` (ISO 17978-3 Table 8 and Table 53)
/// that go upstream as [`ForwardRoute::Collections`]. The resources that are
/// handled differently are in [`RESOURCES`].
///
/// The list tells these names apart from other keys:
/// - In the upstream's `/`, only links with these names are copied into the
///   server's `/`. Keys that describe the upstream itself, such as `id` or
///   `schema`, are dropped.
/// - A request starting with one of these names, such as `GET /faults`, goes
///   upstream.
///
/// A name appears at `/` only if the upstream advertises it.
const COLLECTIONS: [&str; 14] = [
    "belongs-to",
    "bulk-data",
    "communication-logs",
    "configurations",
    "cyclic-subscriptions",
    "data",
    "data-lists",
    "depends-on",
    "faults",
    "logs",
    "modes",
    "operations",
    "scripts",
    "triggers",
];

/// Resources of the `SOVDServer` in ISO 17978-3 Table 10 that Table 53 has no
/// attribute for: [`ForwardRoute::Collections`], but not advertised at `/`.
const DATA_RESOURCES: [&str; 2] = ["data-categories", "data-groups"];

/// The server's API as its client reaches it, such as
/// `http://gateway:7690/sovd/v1`: an extension of forwarded requests, for an
/// upstream proxy to point links in responses at the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerUri(String);

impl ServerUri {
    /// The server's API at `uri`, such as `http://gateway:7690/sovd/v1`.
    pub fn new(uri: impl Into<String>) -> Self {
        Self(uri.into())
    }

    /// The URI of the server's API.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Requests the server can forward instead of answering them itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ForwardRoute {
    // Only `Entities` and `Locks` can have several upstreams; see `Federation::new`.
    /// Requests below `/components/{id}` and `/apps/{id}` with an `id` the
    /// topology does not hold, and below `/areas` if it holds no area. The
    /// upstream's entities are also listed by `/components` and `/apps`.
    Entities,
    /// Requests below `/functions`, as the topology holds no functions.
    /// Without an upstream these requests answer as the stubs do.
    Functions,
    /// Requests below the resource collections of the server, such as
    /// `/data` and `/data-categories`, as the server holds none but
    /// `/updates`, which goes upstream without an update provider in the
    /// topology. Without an upstream the routes answer.
    Collections,
    /// Requests below the custom resource collections of the server, whose
    /// names start with `x-` (ISO 17978-3 5.4.5), such as `/x-acme-reports`.
    /// Those of an entity go with the entity.
    CustomCollections,
    /// The server-level `/locks` and `/locks/{lock_id}`.
    ///
    /// A lock here applies to all entities, so upstreams share this route and
    /// a lock holds on all of them; see [`Upstream::routes`]. Without an upstream
    /// the stubs answer. The locks of entities go with their entity.
    Locks,
    /// The server-level `/authorize`. Without an upstream the stub answers.
    Authorize,
}

impl ForwardRoute {
    /// Every route, what the server forwards by default.
    pub const ALL: [Self; 6] = [
        Self::Entities,
        Self::Functions,
        Self::Collections,
        Self::CustomCollections,
        Self::Locks,
        Self::Authorize,
    ];
}

/// Serves what the server does not hold from upstreams, in the order they are
/// given, which decides between equal entity ids. Entity ids have to be
/// unique across the upstreams: the order keeps an id with one entity while
/// an upstream before its owner refuses the client or fails, see
/// [`Upstream::discovery_timeout`].
pub struct Federation {
    upstreams: Vec<Upstream>,
    /// What the server holds, which stays with the server.
    topology: Topology,
    /// The upstream that answered for an entity, by its path, such as
    /// `components/ecu`. It saves asking again, and is no source of truth: an
    /// entry that turns out wrong is dropped.
    owners: RwLock<HashMap<String, Upstream>>,
    /// When the entities of the upstreams were last asked for, which limits
    /// how often a request for an unknown entity asks again.
    refreshed: tokio::sync::Mutex<Option<tokio::time::Instant>>,
}

/// Where a request goes.
enum Destination {
    /// To the routes of the server.
    Routes,
    /// To an upstream.
    Upstream(Upstream),
    /// To the upstream remembered as the owner of the entity with this key.
    Owner(Upstream, String),
    /// Nowhere, this is the answer.
    Answer(Response),
    /// To the vehicle locks.
    Locks,
}

/// More than one upstream for a route that has one answer.
#[derive(Debug, thiserror::Error)]
#[error("{0:?} can have one upstream only")]
pub struct SharedForwardRoute(ForwardRoute);

impl SharedForwardRoute {
    /// The route that has more than one upstream.
    #[must_use]
    pub fn route(&self) -> ForwardRoute {
        self.0
    }
}

impl Federation {
    /// A federation of `upstreams` next to a server that holds `topology`.
    ///
    /// Every route but [`ForwardRoute::Entities`] and [`ForwardRoute::Locks`],
    /// which upstreams share, has one upstream, as there is one answer.
    ///
    /// # Errors
    ///
    /// Returns the route that has more.
    pub fn new(
        mut upstreams: Vec<Upstream>,
        topology: Topology,
    ) -> Result<Self, SharedForwardRoute> {
        for (index, upstream) in upstreams.iter_mut().enumerate() {
            upstream.id = format!("upstream-{index}");
        }
        let contested = ForwardRoute::ALL.into_iter().find(|route| {
            !matches!(route, ForwardRoute::Entities | ForwardRoute::Locks)
                && upstreams.iter().filter(|u| u.includes(*route)).count() > 1
        });
        match contested {
            Some(route) => Err(SharedForwardRoute(route)),
            None => Ok(Self {
                upstreams,
                topology,
                owners: RwLock::default(),
                refreshed: tokio::sync::Mutex::default(),
            }),
        }
    }

    /// The federation as a layer around the routes of the server.
    #[must_use]
    pub fn into_layer(self) -> FederationLayer {
        FederationLayer(Arc::new(self))
    }

    /// Whether the requests of `route` go upstream.
    fn includes(&self, route: ForwardRoute) -> bool {
        self.owner(route).is_some()
    }

    /// The first upstream of `route`, the only one but for entities.
    fn owner(&self, route: ForwardRoute) -> Option<&Upstream> {
        self.upstreams.iter().find(|u| u.includes(route))
    }

    /// All upstreams, in the order that decides between equal entity ids.
    fn upstreams(&self) -> impl Iterator<Item = &Upstream> {
        self.upstreams.iter()
    }

    fn entity_upstreams(&self) -> impl Iterator<Item = &Upstream> {
        self.upstreams()
            .filter(|upstream| upstream.includes(ForwardRoute::Entities))
    }

    fn lock_upstreams(&self) -> impl Iterator<Item = &Upstream> {
        self.upstreams()
            .filter(|upstream| upstream.includes(ForwardRoute::Locks))
    }

    /// Where the request of `parts` for `path`, a path relative to the API
    /// version, goes. Paths [`classify`] does not know, ids that do not decode,
    /// and paths with dot segments are left to the routes.
    async fn destination(&self, parts: &Parts, path: &str) -> Destination {
        if has_dot_segment(path) {
            return Destination::Routes;
        }
        let Some((rule, raw_id)) = classify(path) else {
            return Destination::Routes;
        };
        let topology = &self.topology;
        let entities = self.entity_upstreams().next().is_some();
        let to_owner = |route| {
            self.owner(route)
                .map_or(Destination::Routes, |u| Destination::Upstream(u.clone()))
        };
        match rule {
            Rule::Route(ForwardRoute::Locks) => {
                if self.lock_upstreams().next().is_some() {
                    Destination::Locks
                } else {
                    Destination::Routes
                }
            }
            Rule::Route(route) => to_owner(route),
            Rule::Areas if entities && topology.read().await.areas().len() == 0 => {
                to_owner(ForwardRoute::Entities)
            }
            Rule::Updates if topology.read().await.get_updates().is_none() => {
                to_owner(ForwardRoute::Collections)
            }
            Rule::Entity(collection) if entities => {
                let raw_id = raw_id.unwrap_or_default();
                let Ok(id) = percent_decode_str(raw_id).decode_utf8() else {
                    return Destination::Routes;
                };
                let held = {
                    let topology = topology.read().await;
                    if collection == COMPONENTS {
                        topology
                            .get_component(&id)
                            .is_ok_and(|c| c.origin().is_local())
                    } else {
                        topology.get_app(&id).is_ok_and(|a| a.origin().is_local())
                    }
                };
                if held {
                    return Destination::Routes;
                }
                self.find_owner(parts, collection, raw_id).await
            }
            Rule::Root | Rule::Areas | Rule::Updates | Rule::Entities | Rule::Entity(_) => {
                Destination::Routes
            }
        }
    }

    /// The answer to `request`, which is outside the API or goes through
    /// [`Self::route`].
    async fn answer<S>(&self, request: Request, routes: Routes<S>) -> Response
    where
        S: TowerService<AxumRequest, Response = AxumResponse, Error = Infallible>,
    {
        let (mut parts, body) = request.into_parts();
        let Some(uri) = api_request_uri(&parts) else {
            return routes.run(Request::from_parts(parts, body)).await;
        };
        let server_uri = opensovd_server::api_uri(&parts);
        parts.extensions.insert(ApiRequest { uri, server_uri });
        self.route(Request::from_parts(parts, body), routes).await
    }

    /// The answer to a request the routes may serve.
    async fn route<S>(&self, request: Request, routes: Routes<S>) -> Response
    where
        S: TowerService<AxumRequest, Response = AxumResponse, Error = Infallible>,
    {
        let uri = api_uri(request.extensions());
        let path = uri.path();
        let (parts, body) = request.into_parts();
        let destination = self.destination(&parts, path).await;
        let request = Request::from_parts(parts, body);
        match destination {
            Destination::Routes => self.combined(request, routes, path).await,
            Destination::Upstream(upstream) => upstream.forward(request).await,
            Destination::Owner(owner, key) => {
                let (parts, body) = request.into_parts();
                let response = owner
                    .forward(Request::from_parts(parts.clone(), body))
                    .await;
                if response.status() == StatusCode::NOT_FOUND
                    && lacks_entity(&owner, &parts, path, &key).await
                {
                    self.owners_mut().remove(&key);
                }
                response
            }
            Destination::Answer(response) => response,
            Destination::Locks => locks::handle(self, request, routes).await,
        }
    }
}

/// What a path relative to the API version is, for [`Federation::destination`].
#[derive(Clone, Copy)]
enum Rule {
    /// The API root, which the routes answer and the upstreams add links to.
    Root,
    /// All of it goes to the upstream of the route.
    Route(ForwardRoute),
    /// [`ForwardRoute::Entities`], unless the server holds areas.
    Areas,
    /// [`ForwardRoute::Collections`], unless the server holds updates.
    Updates,
    /// A list of entities, which the routes answer and the upstreams add to.
    Entities,
    /// [`ForwardRoute::Entities`]: below an entity of a collection, such as
    /// `components`, unless the server holds it.
    Entity(&'static str),
}

impl Rule {
    /// The route a client of this rule reaches an upstream by, none for the
    /// root, which stays with the server.
    fn route(self) -> Option<ForwardRoute> {
        match self {
            Self::Root => None,
            Self::Route(route) => Some(route),
            Self::Areas | Self::Entities | Self::Entity(_) => Some(ForwardRoute::Entities),
            Self::Updates => Some(ForwardRoute::Collections),
        }
    }
}

/// The [`Rule`] that decides where `path` goes, by its first segment. `path` is
/// relative to the API version, such as `/components/ecu/data`.
///
/// Below an entity this is [`Rule::Entity`], with the id still percent-encoded
/// as in the path. `None` for a path no rule covers, such as `/unknown`, which
/// the routes answer.
fn classify(path: &str) -> Option<(Rule, Option<&str>)> {
    let path = path.strip_prefix('/')?;
    if path.is_empty() {
        return Some((Rule::Root, None));
    }
    let (name, below) = match path.split_once('/') {
        Some((name, below)) => (name, Some(below)),
        None => (path, None),
    };
    if let Some(&(name, rule)) = RESOURCES.iter().find(|(known, _)| *known == name) {
        return match (rule, below) {
            (Rule::Entities, Some(below)) => {
                let id = below.split('/').next().filter(|id| !id.is_empty())?;
                Some((Rule::Entity(name), Some(id)))
            }
            (Rule::Route(ForwardRoute::Locks), Some(id)) if id.is_empty() || id.contains('/') => {
                None
            }
            _ => Some((rule, None)),
        };
    }
    if COLLECTIONS.contains(&name) || DATA_RESOURCES.contains(&name) {
        return Some((Rule::Route(ForwardRoute::Collections), None));
    }
    if name.starts_with(CUSTOM_PREFIX) {
        return Some((Rule::Route(ForwardRoute::CustomCollections), None));
    }
    (name == "authorize" && below.is_none()).then_some((Rule::Route(ForwardRoute::Authorize), None))
}

/// Whether `path` has a segment `.` or `..`, also percent-encoded. An
/// upstream may remove dot segments (RFC 3986 5.2.4), so such a path would
/// reach a resource other than the one auth allowed, such as `/locks` for
/// `/components/../locks`.
fn has_dot_segment(path: &str) -> bool {
    path.split('/').any(|segment| {
        matches!(
            percent_decode_str(segment).decode_utf8().as_deref(),
            Ok("." | "..")
        )
    })
}

/// The URI of a request relative to the API version.
fn api_uri(extensions: &Extensions) -> Uri {
    extensions
        .get::<ApiRequest>()
        .map_or_else(|| Uri::from_static("/"), |api| api.uri.clone())
}

fn empty_body() -> Body {
    Body::new(Empty::<Bytes>::new())
}

async fn read_body(body: Body) -> Result<Bytes, Box<dyn StdError + Send + Sync>> {
    Ok(Limited::new(body, DISCOVERY_LIMIT)
        .collect()
        .await?
        .to_bytes())
}

/// A JSON answer of the federation itself.
fn json_response(status: StatusCode, body: &impl Serialize) -> Response {
    (status, axum::Json(body)).into_response().map(Body::new)
}

/// A SOVD `GenericError` with the vendor `code`, as the federation and the
/// proxy answer themselves.
pub(crate) fn vendor_error(status: StatusCode, code: &str, message: &str) -> Response {
    json_response(status, &GenericError::with_vendor_code(code, message))
}

/// The vendor code of the one error for an upstream that is not available,
/// whether it did not answer in time or could not be reached (ISO 17978-3
/// 5.8.3).
pub(crate) const SERVER_UNAVAILABLE: &str = "server-unavailable";

/// The 504 answer for an upstream that is not available.
pub(crate) fn server_unavailable(message: &str) -> Response {
    vendor_error(StatusCode::GATEWAY_TIMEOUT, SERVER_UNAVAILABLE, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_the_paths_it_decides_on() {
        use ForwardRoute::{Authorize, Collections, CustomCollections, Locks};

        let rule = |path| classify(path).and_then(|(rule, id)| Some((rule.route()?, id)));
        let entity = |path| matches!(classify(path), Some((Rule::Entity(COMPONENTS), _)));

        assert_eq!(
            rule("/components/ecu"),
            Some((ForwardRoute::Entities, Some("ecu")))
        );
        assert_eq!(
            rule("/components/ecu/"),
            Some((ForwardRoute::Entities, Some("ecu")))
        );
        assert_eq!(
            rule("/components/ecu/data/x"),
            Some((ForwardRoute::Entities, Some("ecu")))
        );
        assert!(entity("/components/ecu/data/x"));
        assert!(!entity("/components"));
        assert_eq!(rule("/components/"), None);
        assert_eq!(rule("/components//data"), None);

        assert_eq!(rule("/locks"), Some((Locks, None)));
        assert_eq!(rule("/locks/id"), Some((Locks, None)));
        assert_eq!(rule("/locks/"), None);
        assert_eq!(rule("/locks/id/"), None);
        assert_eq!(rule("/locks/id/x"), None);

        assert_eq!(rule("/data"), Some((Collections, None)));
        assert_eq!(rule("/data/"), Some((Collections, None)));
        assert_eq!(rule("/data-groups/x/y"), Some((Collections, None)));
        assert_eq!(rule("/authorize"), Some((Authorize, None)));
        assert_eq!(rule("/authorize/"), None);

        assert!(matches!(classify("/"), Some((Rule::Root, None))));
        assert!(classify("//").is_none());
        assert_eq!(rule("/x-vendor"), Some((CustomCollections, None)));
        assert_eq!(rule("/x-vendor/a/b"), Some((CustomCollections, None)));
        assert_eq!(
            rule("/components/ecu/x-vendor"),
            Some((ForwardRoute::Entities, Some("ecu")))
        );
        assert_eq!(rule("/unknown"), None);
    }

    #[test]
    fn finds_dot_segments_also_encoded() {
        for path in [
            "/components/..",
            "/components/../locks",
            "/components/%2e%2E/locks",
            "/data/./x",
            "/x-vendor/%2E",
        ] {
            assert!(has_dot_segment(path), "{path}");
        }
        for path in [
            "/",
            "/components/ecu",
            "/components/.ecu",
            "/data/...",
            "/x/a..b",
        ] {
            assert!(!has_dot_segment(path), "{path}");
        }
    }
}
