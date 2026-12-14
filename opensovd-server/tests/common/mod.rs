// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;

use http_body::Body;
use http_body_util::BodyExt;
use hyper::{Method, Request};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use opensovd_core::{Component, Topology};
use opensovd_server::Server;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

pub struct TestEntity;

impl TestEntity {
    #[expect(clippy::new_ret_no_self)]
    pub fn new(id: &str, name: &str) -> Component {
        Component::new(id, name)
    }

    pub fn with_metadata(component: Component, metadata: HashMap<String, String>) -> Component {
        component.with_metadata(metadata)
    }
}

pub type HttpClient<B> = Client<hyper_util::client::legacy::connect::HttpConnector, B>;

pub struct TestServer {
    pub addr: std::net::SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
}

impl TestServer {
    pub async fn start() -> Self {
        TestServerBuilder::default().build().await
    }

    pub fn builder() -> TestServerBuilder {
        TestServerBuilder::default()
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

#[derive(Default)]
pub struct TestServerBuilder {
    base: Option<String>,
    topology: Option<Topology>,
    trusted_proxies: Vec<String>,
}

impl TestServerBuilder {
    pub fn base_uri(mut self, base: &str) -> Self {
        self.base = Some(base.to_string());
        self
    }

    pub fn topology(mut self, topology: Topology) -> Self {
        self.topology = Some(topology);
        self
    }

    pub fn trusted_proxies(mut self, proxies: &[&str]) -> Self {
        self.trusted_proxies = proxies.iter().map(ToString::to_string).collect();
        self
    }

    pub async fn build(self) -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let base = self.base.unwrap_or_else(|| "/sovd".to_string());

        let mut builder = Server::builder()
            .listener(listener)
            .base_uri(&base)
            .unwrap()
            .shutdown(async {
                shutdown_rx.await.ok();
            });

        builder = builder.trusted_proxies(self.trusted_proxies.iter().map(|p| p.parse().unwrap()));

        if let Some(topology) = self.topology {
            builder = builder.topology(topology);
        }

        let server = builder.build().unwrap();
        tokio::spawn(async move {
            server.serve().await.unwrap();
        });

        TestServer {
            addr,
            shutdown: Some(shutdown_tx),
        }
    }
}

pub fn client<B>() -> HttpClient<B>
where
    B: Body + Send,
    B::Data: Send,
{
    Client::builder(TokioExecutor::new()).build_http::<B>()
}

/// A test server over the mock topology.
pub async fn mock_server() -> TestServer {
    TestServer::builder()
        .topology(opensovd_mocks::create_mock_topology().await)
        .build()
        .await
}

/// Sends a request without a body, and returns the status and the JSON body.
pub async fn send(server: &TestServer, method: Method, path: &str) -> (u16, serde_json::Value) {
    let request = Request::builder()
        .method(method)
        .uri(server.url(path))
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .unwrap();
    let response = client().request(request).await.unwrap();
    let status = response.status().as_u16();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}
