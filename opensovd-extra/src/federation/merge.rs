// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! The answers of the routes with what the upstreams add to them.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use futures::future::join_all;
use http::header::CONTENT_LENGTH;
use http::request::Parts;
use http::{Extensions, Method, StatusCode, Uri};
use http_body_util::Full;
use opensovd_models::discovery::{Entities, EntitiesQuery, EntityReference};
use opensovd_server::{Body, encode_path_segment};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tower::Service as TowerService;

use super::{
    ApiRequest, AxumRequest, AxumResponse, COMPONENTS, Federation, ForwardRoute, RESOURCES,
    Request, Response, Routes, Rule, Upstream, api_uri, classify, read_body, vendor_error,
};

impl Federation {
    /// The answer of the routes to `request`, with what the upstreams add to
    /// the lists of entities and to the API root.
    pub(super) async fn combined<S>(
        &self,
        request: Request,
        routes: Routes<S>,
        path: &str,
    ) -> Response
    where
        S: TowerService<AxumRequest, Response = AxumResponse, Error = Infallible>,
    {
        if request.method() != Method::GET {
            return routes.run(request).await;
        }
        let (parts, body) = request.into_parts();
        let answer = routes.run(Request::from_parts(parts.clone(), body)).await;
        if answer.status() != StatusCode::OK {
            return answer;
        }
        match classify(path) {
            Some((Rule::Root, _)) => self.with_capabilities(answer, &parts).await,
            Some((Rule::Entities, _)) => {
                let collection = path.trim_start_matches('/');
                self.with_entities(answer, &parts, collection).await
            }
            _ => answer,
        }
    }

    /// `answer`, a list of `collection`, with the entities the upstreams add to
    /// it. An id is the server's if it holds the entity, and else the first
    /// upstream's that has it, as for requests (see [`Self::destination`]), so
    /// that the list describes the entity its link reaches. Who has an id does
    /// not depend on tags: the upstreams are asked for all their entities, and
    /// the tags filter what is left.
    pub(super) async fn with_entities(
        &self,
        answer: Response,
        parts: &Parts,
        collection: &str,
    ) -> Response {
        let entities = self.upstream_entities(&without_tags(parts)).await;
        if entities.is_empty() {
            return answer;
        }
        let mut held: BTreeSet<String> = {
            let topology = self.topology.read().await;
            if collection == COMPONENTS {
                topology.components().map(|c| c.id().to_owned()).collect()
            } else {
                topology.apps().map(|app| app.id().to_owned()).collect()
            }
        };
        let owners = self.listed_owners(parts, collection, &entities).await;
        let tags = tags(&api_uri(&parts.extensions));
        let base = server_uri(&parts.extensions);
        with_json(answer, |list: &mut Entities| {
            held.extend(list.items.iter().map(|item| item.id.clone()));
            for (upstream, mut entity) in entities {
                // Without a known owner, only a configured upstream is
                // taken at its word.
                let listed = match owners.get(&entity.id) {
                    Some(Some(owner)) => Arc::ptr_eq(&owner.identity, &upstream.identity),
                    Some(None) => upstream.discovered.is_none(),
                    None => true,
                };
                if !listed {
                    continue;
                }
                let first = held.insert(entity.id.clone());
                let matches = tags.is_empty()
                    || entity
                        .tags
                        .as_ref()
                        .is_some_and(|own| tags.iter().any(|tag| own.contains(tag)));
                if !first || !matches {
                    continue;
                }
                let segment = encode_path_segment(&entity.id);
                entity.href = format!("{base}/{collection}/{segment}").into();
                list.items.push(entity);
            }
        })
        .await
    }

    /// `answer`, the API root, with links to what the upstreams offer next to
    /// the server's own capabilities, which win where both have one. They lead
    /// to the server, as forwarded requests go through its auth.
    pub(super) async fn with_capabilities(&self, answer: Response, parts: &Parts) -> Response {
        let names = self.upstream_capabilities(parts).await;
        if names.is_empty() {
            return answer;
        }
        let base = server_uri(&parts.extensions);
        with_json(answer, |root: &mut Map<String, Value>| {
            for name in names {
                let segment = encode_path_segment(&name);
                let link = format!("{base}/{segment}");
                root.entry(name).or_insert(link.into());
            }
        })
        .await
    }

    /// The entities the upstreams add to the list request of `parts`, in their
    /// order, which decides between equal ids.
    pub(super) async fn upstream_entities(
        &self,
        parts: &Parts,
    ) -> Vec<(Upstream, EntityReference)> {
        let all = self.all_upstreams();
        let upstreams = Self::entity_upstreams(&all, parts);
        let lists = upstreams
            .iter()
            .map(|upstream| upstream.discovery::<Entities>(parts));
        let answers = join_all(lists).await;
        upstreams
            .into_iter()
            .zip(answers)
            .flat_map(|(upstream, list)| {
                list.into_iter().flat_map(move |list| {
                    list.items
                        .into_iter()
                        .map(move |entity| (upstream.clone(), entity))
                })
            })
            .collect()
    }

    /// The names of what the upstreams advertise to the request of `parts` for
    /// the capabilities of the server, and a client reaches through the server.
    /// The entities of upstreams are only known by asking, so `/components`
    /// and `/apps` are always among them, and `/locks` is the federation's own.
    pub(super) async fn upstream_capabilities(&self, parts: &Parts) -> Vec<String> {
        let all = self.all_upstreams();
        let upstreams = Self::upstreams(&all, parts);
        let capabilities = upstreams
            .iter()
            .map(|upstream| upstream.capabilities(parts));
        let mut names: Vec<_> = join_all(capabilities).await.into_iter().flatten().collect();
        for (name, rule) in RESOURCES {
            let own = matches!(rule, Rule::Entities | Rule::Route(ForwardRoute::Locks));
            let routed = rule
                .route()
                .is_some_and(|route| upstreams.iter().any(|upstream| upstream.includes(route)));
            if own && routed {
                names.push(name.to_owned());
            }
        }
        names
    }
}

/// The server's API as its client reaches it.
pub(super) fn server_uri(extensions: &Extensions) -> String {
    extensions
        .get::<ApiRequest>()
        .map_or(String::new(), |api| api.server_uri.clone())
}

/// `parts` of a request without the `tags` query parameter, for the
/// upstreams to list all their entities.
pub(super) fn without_tags(parts: &Parts) -> Parts {
    let mut parts = parts.clone();
    if let Some(api) = parts.extensions.get_mut::<ApiRequest>() {
        let query: Vec<_> = api
            .uri
            .query()
            .unwrap_or_default()
            .split('&')
            .filter(|pair| !pair.is_empty() && *pair != "tags" && !pair.starts_with("tags="))
            .collect();
        let uri = match query.as_slice() {
            [] => api.uri.path().to_owned(),
            query => format!("{}?{}", api.uri.path(), query.join("&")),
        };
        if let Ok(uri) = uri.parse() {
            api.uri = uri;
        }
    }
    parts
}

/// The values of the `tags` query parameter of `uri`, read as the server
/// reads them.
#[expect(
    clippy::disallowed_types,
    reason = "the server's query parser, without its rejection, which is the server's to answer"
)]
pub(super) fn tags(uri: &Uri) -> Vec<String> {
    use axum_extra::extract::Query;
    Query::<EntitiesQuery>::try_from_uri(uri).map_or(Vec::new(), |Query(query)| query.tags)
}

/// `answer` with its JSON body, a `T`, changed by `change`, or as it is if its
/// body is no `T`.
pub(super) async fn with_json<T: DeserializeOwned + Serialize>(
    answer: Response,
    change: impl FnOnce(&mut T),
) -> Response {
    let (mut head, body) = answer.into_parts();
    let Ok(body) = read_body(body).await else {
        return vendor_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "response-too-large",
            "The response is too large",
        );
    };
    let Ok(mut json) = serde_json::from_slice::<T>(&body) else {
        return Response::from_parts(head, Body::new(Full::new(body)));
    };
    change(&mut json);
    let Ok(changed) = serde_json::to_vec(&json) else {
        return Response::from_parts(head, Body::new(Full::new(body)));
    };
    head.headers.remove(CONTENT_LENGTH);
    Response::from_parts(head, Body::new(Full::new(Bytes::from(changed))))
}
