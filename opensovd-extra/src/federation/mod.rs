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
//! such as `/components/ecu/faults?status=x`, and with the method, end-to-end
//! headers and body, and with the [`ServerUri`] extension. The response is what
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
//!
//! Upstreams found at runtime, such as SOVD servers announced via mDNS, join
//! with [`Federation::add_discovered`] and leave with
//! [`Federation::remove_discovered`]. They serve their entities only. Requests
//! to them carry the [`DISCOVERED_HOP`] header, and a request with it is not
//! sent on to discovered upstreams, so that servers which discover each other
//! do not forward a request in a loop. They get no `Authorization` header
//! unless [`Federation::forward_authorization_to_discovered`] allows it.

use std::collections::HashMap;
use std::convert::Infallible;
use std::error::Error as StdError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock, RwLockWriteGuard};
use std::time::Duration;

use axum::response::IntoResponse;
use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, TRANSFER_ENCODING};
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

/// The header of a request that a server sends to an upstream it discovered.
/// A server does not send a request with it on to the upstreams it
/// discovered itself, as these may include the sender.
pub(crate) const DISCOVERED_HOP: &str = "x-opensovd-discovered-hop";

/// Headers that apply to a single connection, which must not be forwarded.
const HOP_BY_HOP: [HeaderName; 8] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRAILER,
    TRANSFER_ENCODING,
    header::UPGRADE,
];

/// Drops hop-by-hop headers and those named by the `Connection` header.
pub(crate) fn strip_hop_by_hop_headers(headers: &mut HeaderMap) {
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
    /// The configured upstreams, then those discovered at runtime. A change
    /// replaces the list, so that a request takes it as it is without a copy.
    upstreams: RwLock<Arc<[Upstream]>>,
    /// What the server holds, which stays with the server.
    topology: Topology,
    /// The upstream that answered for an entity, by its path, such as
    /// `components/ecu`. It saves asking again, and is no source of truth: an
    /// entry that turns out wrong is dropped.
    owners: RwLock<HashMap<String, Upstream>>,
    /// Counts the changes of the discovered upstreams, so that a look that
    /// began before a change does not remember its owner after it.
    generation: AtomicU64,
    /// Whether the requests to discovered upstreams carry the client's token.
    forward_authorization: bool,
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
    pub fn new(upstreams: Vec<Upstream>, topology: Topology) -> Result<Self, SharedForwardRoute> {
        let contested = ForwardRoute::ALL.into_iter().find(|route| {
            !matches!(route, ForwardRoute::Entities | ForwardRoute::Locks)
                && upstreams.iter().filter(|u| u.includes(*route)).count() > 1
        });
        match contested {
            Some(route) => Err(SharedForwardRoute(route)),
            None => Ok(Self {
                upstreams: RwLock::new(
                    upstreams
                        .into_iter()
                        .map(|mut upstream| {
                            upstream.identity = Arc::new(());
                            upstream
                        })
                        .collect(),
                ),
                topology,
                owners: RwLock::default(),
                generation: AtomicU64::new(0),
                forward_authorization: false,
            }),
        }
    }

    /// Sends the client's `Authorization` header to the upstreams found at
    /// runtime as well if `forward` is set. By default they do not get it, as
    /// any server on the network can announce itself and would learn the
    /// token. The configured upstreams always get it.
    #[must_use]
    pub fn forward_authorization_to_discovered(mut self, forward: bool) -> Self {
        self.forward_authorization = forward;
        self
    }

    /// The federation as a layer around the routes of the server.
    #[must_use]
    pub fn into_layer(self) -> FederationLayer {
        FederationLayer(Arc::new(self))
    }

    /// Adds `upstream`, found at runtime under `name`, such as the DNS-SD
    /// instance name of a server announced via mDNS, after the upstreams
    /// there are. It serves its entities only, as the other routes have one
    /// upstream, which has to stay the same. An upstream of the same name is
    /// replaced in its place, such as one that moved to another address.
    ///
    /// Its requests carry the `x-opensovd-discovered-hop` header, and the client's
    /// token only as [`Self::forward_authorization_to_discovered`] allows.
    pub fn add_discovered(&self, name: &str, upstream: Upstream) {
        let upstream = Upstream {
            identity: Arc::new(()),
            routes: [ForwardRoute::Entities].into(),
            discovered: Some(name.into()),
            forwards_authorization: self.forward_authorization,
            ..upstream
        };
        let mut upstreams = self.upstreams_mut();
        let mut list = upstreams.to_vec();
        match list
            .iter_mut()
            .find(|known| known.discovered.as_deref() == Some(name))
        {
            Some(known) => *known = upstream,
            None => list.push(upstream),
        }
        *upstreams = list.into();
        self.forget_owners_of(name);
    }

    /// Removes the upstream found at runtime under `name`, such as a server
    /// that withdrew its mDNS announcement.
    ///
    /// Returns whether there was one.
    pub fn remove_discovered(&self, name: &str) -> bool {
        let mut upstreams = self.upstreams_mut();
        let list: Vec<_> = upstreams
            .iter()
            .filter(|known| known.discovered.as_deref() != Some(name))
            .cloned()
            .collect();
        let removed = list.len() != upstreams.len();
        if removed {
            *upstreams = list.into();
        }
        self.forget_owners_of(name);
        removed
    }

    /// Forgets the entities that the discovered upstream `name` answered for.
    /// The caller holds the upstreams write lock through this operation.
    fn forget_owners_of(&self, name: &str) {
        // Before the owners are locked, so that a look that holds the lock
        // either still stores its owner, and loses it here, or sees the change.
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.owners_mut()
            .retain(|_, owner| owner.discovered.as_deref() != Some(name));
    }

    // A panic cannot leave the list in a state worse than a missing upstream,
    // so what it left is used.
    fn upstreams_mut(&self) -> RwLockWriteGuard<'_, Arc<[Upstream]>> {
        self.upstreams
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// All upstreams as they are now, the configured ones first.
    fn all_upstreams(&self) -> Arc<[Upstream]> {
        let upstreams = self
            .upstreams
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&upstreams)
    }

    /// The first upstream of `route`, the only one but for entities.
    fn owner(&self, route: ForwardRoute) -> Option<Upstream> {
        self.all_upstreams()
            .iter()
            .find(|u| u.includes(route))
            .cloned()
    }

    /// The first configured upstream of `route`: discovered ones serve
    /// the components and apps of their entities only, not the areas.
    fn configured_owner(&self, route: ForwardRoute) -> Option<Upstream> {
        self.all_upstreams()
            .iter()
            .find(|upstream| upstream.discovered.is_none() && upstream.includes(route))
            .cloned()
    }

    /// Of `all`, the upstreams for the request of `parts`, in the order that
    /// decides between equal entity ids. A request from a discovered
    /// upstream's server does not go on to discovered upstreams, see
    /// [`DISCOVERED_HOP`].
    fn upstreams<'a>(all: &'a [Upstream], parts: &Parts) -> Vec<&'a Upstream> {
        let hop = parts.headers.contains_key(DISCOVERED_HOP);
        all.iter()
            .filter(|upstream| !hop || upstream.discovered.is_none())
            .collect()
    }

    /// Of `all`, the upstreams of entities for the request of `parts`.
    fn entity_upstreams<'a>(all: &'a [Upstream], parts: &Parts) -> Vec<&'a Upstream> {
        let mut upstreams = Self::upstreams(all, parts);
        upstreams.retain(|upstream| upstream.includes(ForwardRoute::Entities));
        upstreams
    }

    /// The upstreams of vehicle locks, which are all configured ones.
    fn lock_upstreams(&self) -> Vec<Upstream> {
        self.all_upstreams()
            .iter()
            .filter(|upstream| upstream.includes(ForwardRoute::Locks))
            .cloned()
            .collect()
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
        let all = self.all_upstreams();
        let entities = !Self::entity_upstreams(&all, parts).is_empty();
        let to_owner = |route| {
            self.owner(route)
                .map_or(Destination::Routes, Destination::Upstream)
        };
        match rule {
            Rule::Route(ForwardRoute::Locks) => {
                let locks = all.iter().any(|u| u.includes(ForwardRoute::Locks));
                if locks {
                    Destination::Locks
                } else {
                    Destination::Routes
                }
            }
            Rule::Route(route) => to_owner(route),
            Rule::Areas if topology.read().await.areas().len() == 0 => self
                .configured_owner(ForwardRoute::Entities)
                .map_or(Destination::Routes, Destination::Upstream),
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
                        topology.get_component(&id).is_ok()
                    } else {
                        topology.get_app(&id).is_ok()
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
