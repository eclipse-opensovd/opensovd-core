// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! The API root of the routes with what the upstreams add to it.

use std::convert::Infallible;

use bytes::Bytes;
use futures::future::join_all;
use http::header::CONTENT_LENGTH;
use http::request::Parts;
use http::{Extensions, Method, StatusCode};
use http_body_util::Full;
use opensovd_server::{Body, encode_path_segment};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tower::Service as TowerService;

use super::{
    ApiRequest, AxumRequest, AxumResponse, Federation, ForwardRoute, RESOURCES, Request, Response,
    Routes, Rule, classify, read_body, vendor_error,
};

impl Federation {
    /// The answer of the routes to `request`, with what the upstreams add to
    /// the API root. The lists of entities are the routes' alone: the topology
    /// holds the entities of the upstreams.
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
            _ => answer,
        }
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

    /// The names of what the upstreams advertise to the request of `parts` for
    /// the capabilities of the server, and a client reaches through the server.
    /// The entity collections are not among them, as the topology decides
    /// whether the server advertises them, and `/locks` is the federation's own.
    pub(super) async fn upstream_capabilities(&self, parts: &Parts) -> Vec<String> {
        let capabilities = self
            .upstreams()
            .map(|upstream| upstream.capabilities(parts));
        let mut names: Vec<_> = join_all(capabilities).await.into_iter().flatten().collect();
        for (name, rule) in RESOURCES {
            let own = matches!(rule, Rule::Route(ForwardRoute::Locks));
            if own && rule.route().is_some_and(|route| self.includes(route)) {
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
