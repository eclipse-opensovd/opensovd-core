// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Requests to a server on the loopback interface, one at a time over a
//! kept-alive connection, with and without a token to check.

#![expect(clippy::expect_used, clippy::arithmetic_side_effects)]

mod fixture;

use std::hint::black_box;
use std::time::Instant;

use bytes::Bytes;
use criterion::{Criterion, criterion_group, criterion_main};
use http::HeaderValue;
use http::header::{AUTHORIZATION, HOST};
use http_body_util::{BodyExt, Empty};
use hyper::Request;
use hyper::client::conn::http1::{SendRequest, handshake};
use hyper_util::rt::TokioIo;
use opensovd_core::{Component, Topology};
use opensovd_models::data::DataCategory;
use opensovd_providers::data::{Constant, DataProviderBuilder};
use opensovd_server::{Auth, Server};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;

const COMPONENT_COUNT: usize = 20;
const LIST: &str = "/v1/components";
const DATA: &str = "/v1/components/c-0/data/voltage";

type Sender = SendRequest<Empty<Bytes>>;

async fn topology() -> Topology {
    let topology = Topology::new();
    {
        let mut state = topology.write().await;
        for index in 0..COMPONENT_COUNT {
            let provider = DataProviderBuilder::new()
                .read_data(
                    "voltage",
                    "Battery Voltage",
                    &DataCategory::CurrentData,
                    Constant::new(12.6).expect("constant"),
                )
                .build()
                .expect("build provider");
            state.add_component(
                Component::new(format!("c-{index}"), format!("Component {index}"))
                    .with_data_provider(provider),
            );
        }
    }
    topology
}

/// Starts a server and returns a connection to it.
async fn connect(auth: Option<Auth>) -> Sender {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local address");
    let mut builder = Server::builder()
        .listener(listener)
        .shutdown(std::future::pending())
        .topology(topology().await);
    if let Some(auth) = auth {
        builder = builder.auth(auth);
    }
    tokio::spawn(builder.build().expect("build server").serve());

    let stream = TcpStream::connect(addr).await.expect("connect");
    stream.set_nodelay(true).expect("nodelay");
    let (sender, connection) = handshake(TokioIo::new(stream)).await.expect("handshake");
    tokio::spawn(connection);
    sender
}

async fn get(sender: &mut Sender, path: &str, token: Option<&HeaderValue>) -> Bytes {
    let mut request = Request::get(path).header(HOST, "localhost");
    if let Some(token) = token {
        request = request.header(AUTHORIZATION, token);
    }
    let request = request.body(Empty::new()).expect("request");
    let response = sender.send_request(request).await.expect("send");
    assert!(
        response.status().is_success(),
        "{path}: {}",
        response.status()
    );
    response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
}

fn bench_get(
    c: &mut Criterion,
    rt: &Runtime,
    name: &str,
    sender: &mut Sender,
    path: &str,
    token: Option<&HeaderValue>,
) {
    c.bench_function(name, |b| {
        b.iter_custom(|iters| {
            rt.block_on(async {
                let start = Instant::now();
                for _ in 0..iters {
                    black_box(get(sender, path, token).await);
                }
                start.elapsed()
            })
        });
    });
}

fn bench_requests(c: &mut Criterion) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let token = HeaderValue::try_from(format!("Bearer {}", fixture::make_token())).expect("token");
    let mut open = rt.block_on(connect(None));
    let mut checked = rt.block_on(connect(Some(Auth::new(
        fixture::authenticator(),
        fixture::authorizer(),
    ))));

    for (name, path) in [("list_components", LIST), ("data_read", DATA)] {
        bench_get(c, &rt, &format!("http/{name}"), &mut open, path, None);
        bench_get(
            c,
            &rt,
            &format!("http/{name}_auth"),
            &mut checked,
            path,
            Some(&token),
        );
    }
}

criterion_group!(benches, bench_requests);
criterion_main!(benches);
