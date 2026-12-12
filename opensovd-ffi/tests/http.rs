// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Serves the readers of the C and C++ test components and reads them over HTTP.

#![expect(unsafe_code, reason = "calls the C and C++ test components")]
#![expect(clippy::unwrap_used)]

use std::ffi::c_int;
use std::net::SocketAddr;
use std::time::Duration;

use opensovd_core::{Component, DataError, DataProvider};
use opensovd_ffi::{OpensovdRegistry, Registry};
use opensovd_providers::data::DataProviderBuilder;
use opensovd_server::{Server, Topology};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[link(name = "opensovd_ffi_c_consumer", kind = "static")]
unsafe extern "C" {
    fn c_consumer_register(registry: *mut OpensovdRegistry) -> c_int;
    fn c_consumer_released() -> c_int;
}

#[link(name = "opensovd_ffi_cpp_consumer", kind = "static")]
unsafe extern "C" {
    fn cpp_consumer_register(registry: *mut OpensovdRegistry) -> c_int;
    fn cpp_consumer_held_started() -> usize;
    fn cpp_consumer_held_finish();
    fn cpp_consumer_slow_cancelled() -> usize;
}

async fn serve(mut registry: Registry) -> SocketAddr {
    let topology = Topology::new();
    for entity in registry.entities() {
        let provider = registry
            .drain_into(&entity, DataProviderBuilder::new())
            .build()
            .unwrap();
        let component = Component::new(entity.clone(), entity).with_data_provider(provider);
        topology.write().await.add_component(component);
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = Server::builder()
        .base_uri(format!("http://{addr}/sovd"))
        .unwrap()
        .listener(listener)
        .topology(topology)
        .build()
        .unwrap();
    tokio::spawn(server.serve());
    addr
}

/// Minimal HTTP/1.1 GET, so the test needs no client crate.
async fn get(addr: SocketAddr, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "GET /sovd/v1/components/{path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap())
}

async fn wait_until(condition: impl Fn() -> bool) {
    for _ in 0..10_000 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("condition not reached");
}

#[tokio::test(flavor = "multi_thread")]
async fn c_component() {
    // HTTP hides internal error messages, so check them on the provider.
    let mut registry = Registry::new();
    assert_eq!(unsafe { c_consumer_register(registry.as_ffi()) }, 0);
    let provider = registry
        .drain_into("c-app", DataProviderBuilder::new())
        .build()
        .unwrap();
    let error = provider.data_read("out-of-range", false).await.unwrap_err();
    assert_eq!(error.to_string(), "internal error: reader error 0x31");
    assert!(matches!(
        provider.data_read("not-found", false).await,
        Err(DataError::NotFound(_))
    ));
    drop((registry, provider));
    assert_eq!(
        unsafe { c_consumer_released() },
        3,
        "dropping the provider releases each reader"
    );

    let mut registry = Registry::new();
    assert_eq!(unsafe { c_consumer_register(registry.as_ffi()) }, 0);
    assert_eq!(registry.entities(), ["c-app"]);
    let addr = serve(registry).await;

    let (status, body) = get(addr, "c-app/data/version").await;
    assert_eq!((status, &body["data"]), (200, &json!({"value": "1"})));
    let (status, body) = get(addr, "c-app/data/version?include-schema=true").await;
    assert_eq!(
        (status, &body["schema"]["properties"]["data"]),
        (200, &json!({"type": "object"}))
    );
    assert_eq!(get(addr, "c-app/data/out-of-range").await.0, 500);
    assert_eq!(get(addr, "c-app/data/not-found").await.0, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn cpp_component() {
    let mut registry = Registry::new();
    assert_eq!(unsafe { cpp_consumer_register(registry.as_ffi()) }, 0);
    let addr = serve(registry).await;

    let (status, body) = get(addr, "cpp-app/data/version").await;
    assert_eq!((status, &body["data"]), (200, &json!({"value": "2"})));
    assert_eq!(get(addr, "cpp-app/data/throwing").await.0, 500);
    assert_eq!(get(addr, "cpp-app/data/not-found").await.0, 404);

    let first = tokio::spawn(get(addr, "cpp-app/data/held"));
    wait_until(|| unsafe { cpp_consumer_held_started() } == 1).await;
    assert_eq!(get(addr, "cpp-app/data/held").await.0, 500);
    assert_eq!(
        unsafe { cpp_consumer_held_started() },
        1,
        "a busy reader is not started"
    );
    unsafe { cpp_consumer_held_finish() };
    let (status, body) = first.await.unwrap();
    assert_eq!((status, &body["data"]), (200, &json!({"value": "held"})));

    assert_eq!(get(addr, "cpp-app/data/slow").await.0, 500);
    wait_until(|| unsafe { cpp_consumer_slow_cancelled() } == 1).await;
}
