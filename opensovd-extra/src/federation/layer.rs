// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! The federation as a Tower layer around the routes of the server.

use std::convert::Infallible;
use std::mem;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures::future::BoxFuture;
use opensovd_server::Body;
use tower::{Layer, Service as TowerService};

use super::{AxumRequest, AxumResponse, Federation, Request, Response};

/// [`Federation`] as a layer.
#[derive(Clone)]
pub struct FederationLayer(pub(super) Arc<Federation>);

impl FederationLayer {
    /// The federation of the layer, to sync the entities of its upstreams
    /// into the topology, once started and then while the server runs.
    #[must_use]
    pub fn federation(&self) -> &Arc<Federation> {
        &self.0
    }
}

impl<S> Layer<S> for FederationLayer {
    type Service = FederationService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        FederationService {
            federation: Arc::clone(&self.0),
            inner,
        }
    }
}

/// The service of a [`FederationLayer`].
#[derive(Clone)]
pub struct FederationService<S> {
    federation: Arc<Federation>,
    inner: S,
}

impl<S> TowerService<AxumRequest> for FederationService<S>
where
    S: TowerService<AxumRequest, Response = AxumResponse, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
{
    type Response = AxumResponse;
    type Error = Infallible;
    type Future = BoxFuture<'static, Result<AxumResponse, Infallible>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: AxumRequest) -> Self::Future {
        let federation = Arc::clone(&self.federation);
        // the clone may not be ready, the one that was polled is
        let inner = self.inner.clone();
        let routes = Routes(mem::replace(&mut self.inner, inner));
        Box::pin(async move {
            let request = request.map(Body::new);
            Ok(federation
                .answer(request, routes)
                .await
                .map(axum::body::Body::new))
        })
    }
}

/// The routes of the server, inside the layer.
pub(super) struct Routes<S>(pub(super) S);

impl<S> Routes<S>
where
    S: TowerService<AxumRequest, Response = AxumResponse, Error = Infallible>,
{
    /// The server's answer to `request`.
    pub(super) async fn run(mut self, request: Request) -> Response {
        match self.0.call(request.map(axum::body::Body::new)).await {
            Ok(response) => response.map(Body::new),
            Err(never) => match never {},
        }
    }
}
