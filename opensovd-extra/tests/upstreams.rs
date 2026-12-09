// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Forwarding to several upstreams: who answers for what.

#![expect(clippy::unwrap_used)]

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::pending;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, Response};
use opensovd_extra::{Federation, ForwardRoute, Upstream};
use opensovd_models::discovery::{Entities, EntityCapabilities, EntityReference};
use opensovd_models::{ErrorCode, GenericError};
use opensovd_server::{Server, Topology};
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};

/// The header of a request from a server to an upstream it discovered.
const DISCOVERED_HOP: &str = "x-opensovd-discovered-hop";

mod common;

/// A SOVD server with the entities `ids`, which change at runtime, and that
/// answers every request with `status` if set. It names itself in its answers
/// and filters its list by the `tags` of the query, as a SOVD server does.
#[derive(Clone, Default)]
struct Backend {
    name: &'static str,
    ids: Arc<Mutex<Vec<String>>>,
    tags: Arc<Mutex<HashMap<String, String>>>,
    status: Arc<Mutex<Option<u16>>>,
    entity_status: Arc<Mutex<Option<u16>>>,
    seen: Arc<Mutex<Vec<String>>>,
    /// The paths of the requests with the [`DISCOVERED_HOP`] header.
    hops: Arc<Mutex<Vec<String>>>,
    /// Requests carrying a test connection-scoped header.
    private: Arc<Mutex<Vec<String>>>,
    /// The requests with an `Authorization` header, such as `GET /components`.
    authorized: Arc<Mutex<Vec<String>>>,
}

impl Backend {
    fn new(name: &'static str, ids: &[&str]) -> Self {
        let backend = Self {
            name,
            ..Self::default()
        };
        for id in ids {
            backend.add(id);
        }
        backend
    }

    fn add(&self, id: &str) {
        self.ids.lock().unwrap().push(id.to_owned());
    }

    /// Gives the entity `id` the one tag `tag`.
    fn tag(&self, id: &str, tag: &str) {
        self.tags
            .lock()
            .unwrap()
            .insert(id.to_owned(), tag.to_owned());
    }

    fn remove(&self, id: &str) {
        self.ids.lock().unwrap().retain(|held| held != id);
    }

    fn set_status(&self, status: u16) {
        *self.status.lock().unwrap() = Some(status);
    }

    fn clear_status(&self) {
        *self.status.lock().unwrap() = None;
    }

    /// The requests so far, such as `PUT /components/ecu`.
    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    /// The paths of the requests so far with the [`DISCOVERED_HOP`] header.
    fn hops(&self) -> Vec<String> {
        self.hops.lock().unwrap().clone()
    }

    /// The requests so far with an `Authorization` header.
    fn authorized(&self) -> Vec<String> {
        self.authorized.lock().unwrap().clone()
    }

    fn answer(&self, path: &str, query: &str) -> (u16, String) {
        if let Some(status) = *self.status.lock().unwrap() {
            return (status, "{}".to_owned());
        }
        if path.starts_with("/components/")
            && let Some(status) = *self.entity_status.lock().unwrap()
        {
            return (status, "{}".to_owned());
        }
        let ids = self.ids.lock().unwrap();
        let tags = self.tags.lock().unwrap();
        let wanted: Vec<_> = query
            .split('&')
            .filter_map(|pair| pair.strip_prefix("tags="))
            .collect();
        let name = self.name;
        if path.ends_with("/missing") {
            return (404, "{}".to_owned());
        }
        let mut segments = path.trim_start_matches('/').split('/');
        match (segments.next(), segments.next()) {
            (Some("components"), None) => {
                let items: Vec<_> = ids
                    .iter()
                    .filter(|id| {
                        wanted.is_empty()
                            || tags
                                .get(*id)
                                .is_some_and(|tag| wanted.contains(&tag.as_str()))
                    })
                    .map(|id| {
                        let tags = tags
                            .get(id)
                            .map_or_else(String::new, |tag| format!(r#","tags":["{tag}"]"#));
                        format!(r#"{{"id":"{id}","name":"{name}","href":"http://x/{id}"{tags}}}"#)
                    })
                    .collect();
                (200, format!(r#"{{"items":[{}]}}"#, items.join(",")))
            }
            (Some("components"), Some(id)) if !ids.iter().any(|held| held == id) => {
                (404, "{}".to_owned())
            }
            (Some(""), None) => (
                200,
                format!(
                    r#"{{"areas":"http://x/a","functions":"http://x/f","locks":"http://x/l","x-{name}":"http://x"}}"#
                ),
            ),
            _ => (200, format!(r#"{{"backend":"{name}"}}"#)),
        }
    }

    fn upstream(&self) -> Upstream {
        let backend = self.clone();
        Upstream::new(tower::service_fn(
            move |request: Request<opensovd_server::Body>| {
                let backend = backend.clone();
                async move {
                    let method = request.method().clone();
                    let path = request.uri().path().to_owned();
                    let query = request.uri().query().unwrap_or_default().to_owned();
                    backend
                        .seen
                        .lock()
                        .unwrap()
                        .push(format!("{method} {path}"));
                    if request.headers().contains_key(DISCOVERED_HOP) {
                        backend.hops.lock().unwrap().push(path.clone());
                    }
                    if request.headers().contains_key("x-private") {
                        backend.private.lock().unwrap().push(path.clone());
                    }
                    if request.headers().contains_key("authorization") {
                        backend
                            .authorized
                            .lock()
                            .unwrap()
                            .push(format!("{method} {path}"));
                    }
                    // as a server that answers a matching condition does
                    if request.headers().contains_key("if-none-match") {
                        return Ok::<_, Infallible>(
                            Response::builder()
                                .status(304)
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        );
                    }
                    let length = request.headers().get("content-length").cloned();
                    let body = request.into_body().collect().await.unwrap().to_bytes();
                    let declared = length.map(|l| l.to_str().unwrap().parse::<usize>().unwrap());
                    assert_eq!(
                        declared.unwrap_or(body.len()),
                        body.len(),
                        "{method} {path}"
                    );
                    let (status, answer) = backend.answer(&path, &query);
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(status)
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from(answer)))
                            .unwrap(),
                    )
                }
            },
        ))
    }
}

struct TestServer {
    addr: std::net::SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

async fn start(upstreams: Vec<Upstream>) -> TestServer {
    start_federation(upstreams).await.0
}

/// A server of `upstreams`, and its federation, to add upstreams found at
/// runtime to.
async fn start_federation(upstreams: Vec<Upstream>) -> (TestServer, Arc<Federation>) {
    let topology = opensovd_mocks::create_mock_topology().await;
    start_federation_of(upstreams, topology).await
}

/// As [`start_federation`], for a server that holds `topology`.
async fn start_federation_of(
    upstreams: Vec<Upstream>,
    topology: Topology,
) -> (TestServer, Arc<Federation>) {
    let federation = Federation::new(upstreams, topology.clone()).unwrap();
    serve(federation, topology).await
}

/// A server of `federation` that holds `topology`.
async fn serve(federation: Federation, topology: Topology) -> (TestServer, Arc<Federation>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let layer = federation.into_layer();
    let federation = Arc::clone(layer.federation());
    let server = Server::builder()
        .listener(listener)
        .base_uri("/sovd")
        .unwrap()
        .topology(topology.clone())
        .inner_layer(layer)
        .shutdown(async {
            shutdown_rx.await.ok();
        })
        .build()
        .unwrap();
    tokio::spawn(async move { server.serve().await.unwrap() });
    let server = TestServer {
        addr,
        shutdown: Some(shutdown_tx),
    };
    (server, federation)
}

/// Two upstreams the way the gateway sets them up: the first takes everything.
async fn start_two(first: &Backend, second: &Backend) -> TestServer {
    start(vec![
        first.upstream(),
        second.upstream().routes([ForwardRoute::Entities]),
    ])
    .await
}

async fn send(
    server: &TestServer,
    method: Method,
    path: &str,
    body: &'static [u8],
) -> (u16, Value) {
    send_with(server, method, path, body, &[]).await
}

async fn send_with(
    server: &TestServer,
    method: Method,
    path: &str,
    body: &'static [u8],
    headers: &[(&str, &str)],
) -> (u16, Value) {
    let mut request = Request::builder()
        .method(method)
        .header("authorization", "Bearer t");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request
        .uri(format!("http://{}/sovd/v1{path}", server.addr))
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();
    let response = common::client().request(request).await.unwrap();
    let status = response.status().as_u16();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

/// The name a [`Backend`] gives in its answers, empty if another answered.
fn backend(json: Value) -> String {
    #[derive(Deserialize)]
    struct Answer {
        backend: String,
    }
    serde_json::from_value::<Answer>(json).map_or(String::new(), |answer| answer.backend)
}

fn entities(json: Value) -> Vec<EntityReference> {
    let list: Entities = serde_json::from_value(json).unwrap();
    list.items
}

/// The `vendor_code` of an error of the gateway's own, which is
/// `vendor-specific` (ISO 17978-3 Table 18).
fn vendor_code(json: Value) -> Option<String> {
    let error: GenericError = serde_json::from_value(json).unwrap();
    assert_eq!(error.error_code, ErrorCode::VendorSpecific);
    error.vendor_code
}

async fn get(server: &TestServer, path: &str) -> (u16, String) {
    let (status, json) = send(server, Method::GET, path, b"").await;
    (status, backend(json))
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_tag_filter_lists_no_upstream_entity_that_the_server_holds() {
    // The server's `ecu` has the tags `powertrain` and `critical` only.
    let a = Backend::new("a", &["ecu", "tagged"]);
    a.tag("ecu", "network");
    a.tag("tagged", "network");
    let server = start_two(&a, &Backend::new("b", &[])).await;

    let (status, json) = send(&server, Method::GET, "/components?tags=network", b"").await;

    assert_eq!(status, 200);
    let mut ids: Vec<_> = entities(json).into_iter().map(|e| e.id).collect();
    ids.sort();
    assert_eq!(ids, ["gateway", "tagged"]);
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_tag_filter_lists_an_entity_of_the_upstream_that_has_its_id() {
    let a = Backend::new("a", &["both", "first"]);
    let b = Backend::new("b", &["both", "second"]);
    a.tag("first", "x");
    b.tag("both", "x");
    b.tag("second", "x");
    let server = start_two(&a, &b).await;

    let (_, json) = send(&server, Method::GET, "/components?tags=x", b"").await;

    // `both` is a's, which does not have the tag, and requests for it reach a.
    let found: Vec<_> = entities(json).into_iter().map(|e| (e.id, e.name)).collect();
    assert_eq!(
        found,
        [
            ("first".to_owned(), "a".to_owned()),
            ("second".to_owned(), "b".to_owned())
        ]
    );
    assert_eq!(
        get(&server, "/components/both").await,
        (200, "a".to_owned())
    );
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn lists_hold_the_entities_of_all_upstreams_once() {
    let a = Backend::new("a", &["flxc1000", "both"]);
    let b = Backend::new("b", &["both", "hovr4000"]);
    let server = start_two(&a, &b).await;

    let (status, json) = send(&server, Method::GET, "/components", b"").await;

    assert_eq!(status, 200);
    let items = entities(json);
    let ids: Vec<_> = items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, ["ecu", "gateway", "flxc1000", "both", "hovr4000"]);
    assert_eq!(items.get(3).unwrap().name, "a");
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_list_holds_what_the_other_upstreams_answer() {
    let a = Backend::new("a", &["flxc1000"]);
    let b = Backend::new("b", &["hovr4000"]);
    a.set_status(503);
    let server = start_two(&a, &b).await;

    let (status, json) = send(&server, Method::GET, "/components", b"").await;

    assert_eq!(status, 200);
    assert_eq!(entities(json).len(), 3);
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn the_root_holds_the_links_each_upstream_serves() {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &[]);
    let server = start(vec![
        a.upstream()
            .routes([ForwardRoute::Entities, ForwardRoute::Functions]),
        b.upstream()
            .routes([ForwardRoute::Entities, ForwardRoute::CustomCollections]),
    ])
    .await;

    let (status, json) = send(&server, Method::GET, "", b"").await;

    assert_eq!(status, 200);
    let links: Map<String, Value> = serde_json::from_value(json.clone()).unwrap();
    let root: EntityCapabilities = serde_json::from_value(json).unwrap();
    assert!(root.components.is_some());
    assert!(root.functions.is_some());
    // custom collections have no field
    assert!(links.contains_key("x-b"));
    // both offer these, but a client would not reach them
    assert!(root.locks.is_none());
    assert!(!links.contains_key("x-a"));
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_request_goes_to_the_owner_of_its_entity_only() {
    let a = Backend::new("a", &["flxc1000"]);
    let b = Backend::new("b", &["hovr4000"]);
    let server = start_two(&a, &b).await;

    let path = "/components/hovr4000/modes/session";
    let (status, json) = send(&server, Method::PUT, path, b"{}").await;

    assert_eq!(status, 200);
    assert_eq!(backend(json), "b");
    assert_eq!(a.seen(), ["GET /components/hovr4000"]);
    assert_eq!(
        b.seen(),
        [
            "GET /components/hovr4000",
            "PUT /components/hovr4000/modes/session"
        ]
    );
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_known_owner_is_not_looked_for_again() {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &["hovr4000"]);
    let server = start_two(&a, &b).await;

    assert_eq!(get(&server, "/components/hovr4000/faults").await.0, 200);
    assert_eq!(get(&server, "/components/hovr4000/faults").await.0, 200);

    assert_eq!(a.seen().len(), 1);
}

/// An upstream that refuses the client may have the entity, so an upstream
/// after it does not get it: an id names the same entity for every client.
#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn an_upstream_that_refuses_keeps_the_entity_from_later_ones() {
    let a = Backend::new("a", &["both"]);
    let b = Backend::new("b", &["both"]);
    let server = start_two(&a, &b).await;

    a.set_status(403);
    assert_eq!(get(&server, "/components/both/faults").await.0, 403);
    // The look at `b` is cancelled once `a` answers, so it may not arrive.
    assert!(b.seen().iter().all(|seen| seen == "GET /components/both"));
    a.clear_status();
    assert_eq!(
        get(&server, "/components/both/faults").await,
        (200, "a".to_owned())
    );
}

/// A 404 below an entity, such as for an unknown data identifier, keeps the
/// owner, so that the upstreams are not asked again.
#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_404_below_the_entity_keeps_its_owner() {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &["hovr4000"]);
    let server = start_two(&a, &b).await;
    assert_eq!(get(&server, "/components/hovr4000/x").await.0, 200);

    assert_eq!(get(&server, "/components/hovr4000/missing").await.0, 404);
    assert_eq!(get(&server, "/components/hovr4000/missing").await.0, 404);

    assert_eq!(a.seen(), ["GET /components/hovr4000"]);
}

/// The upstreams answer a list for the server, so the client's conditions,
/// which apply to the server's answer, do not reach them.
#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_conditional_list_request_lists_the_upstreams_entities() {
    let a = Backend::new("a", &["flxc1000"]);
    let server = start_two(&a, &Backend::new("b", &[])).await;

    let request = Request::builder()
        .header("authorization", "Bearer t")
        .header("if-none-match", "\"x\"")
        .uri(format!("http://{}/sovd/v1/components", server.addr))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let response = common::client().request(request).await.unwrap();

    assert_eq!(response.status(), 200);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let ids: Vec<_> = entities(serde_json::from_slice(&body).unwrap())
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert!(ids.contains(&"flxc1000".to_owned()), "{ids:?}");
}

/// The list request of a client may have a body, which the upstreams'
/// discovery requests do not, so they get none of its framing either.
#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_list_request_with_a_body_lists_the_upstreams_entities() {
    let a = Backend::new("a", &["flxc1000"]);
    let server = start_two(&a, &Backend::new("b", &["hovr4000"])).await;

    let (status, json) = send(&server, Method::GET, "/components", b"{}").await;

    assert_eq!(status, 200);
    let ids: Vec<_> = entities(json).into_iter().map(|e| e.id).collect();
    assert!(ids.contains(&"flxc1000".to_owned()), "{ids:?}");
    assert!(ids.contains(&"hovr4000".to_owned()), "{ids:?}");
}

/// A dot segment could reach another resource of an upstream that removes
/// it, so such a path stays with the server, also with a single upstream.
#[rstest]
#[case("/components/../locks")]
#[case("/components/%2e%2E/locks")]
#[case("/components/ecu2/./data")]
#[case("/data/../locks")]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_path_with_a_dot_segment_goes_to_no_upstream(#[case] path: &str) {
    let a = Backend::new("a", &["ecu2"]);
    let server = start(vec![a.upstream()]).await;

    let (status, _) = send(&server, Method::GET, path, b"").await;

    assert_eq!(status, 404, "{path}");
    assert!(a.seen().is_empty(), "{path}: {:?}", a.seen());
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn equal_ids_go_to_the_first_upstream() {
    let a = Backend::new("a", &["both"]);
    let b = Backend::new("b", &["both"]);
    let server = start_two(&a, &b).await;

    let answer = get(&server, "/components/both/faults").await;

    assert_eq!(answer, (200, "a".to_owned()));
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn the_servers_own_entities_never_go_upstream() {
    let a = Backend::new("a", &["ecu"]);
    let b = Backend::new("b", &["ecu"]);
    let server = start_two(&a, &b).await;

    assert_eq!(get(&server, "/components/ecu").await.0, 200);

    assert_eq!(b.seen(), Vec::<String>::new());
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn an_entity_registered_later_is_found() {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &[]);
    let server = start_two(&a, &b).await;

    let (status, json) = send(&server, Method::GET, "/components/late", b"").await;
    assert_eq!(status, 404);
    assert_eq!(vendor_code(json).as_deref(), Some("entity-not-found"));

    b.add("late");

    assert_eq!(
        get(&server, "/components/late/x").await,
        (200, "b".to_owned())
    );
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn an_entity_that_moved_is_found_by_the_next_request() {
    let a = Backend::new("a", &["moves"]);
    let b = Backend::new("b", &[]);
    let server = start_two(&a, &b).await;
    assert_eq!(
        get(&server, "/components/moves/x").await,
        (200, "a".to_owned())
    );

    a.remove("moves");
    b.add("moves");

    assert_eq!(get(&server, "/components/moves/x").await.0, 404);
    assert_eq!(
        get(&server, "/components/moves/x").await,
        (200, "b".to_owned())
    );
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_failing_upstream_answers_for_the_entities_after_it() {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &["hovr4000"]);
    a.set_status(502);
    let server = start_two(&a, &b).await;

    // `a` may have the entity, so `b` does not get it
    assert_eq!(get(&server, "/components/hovr4000/x").await.0, 502);
    a.clear_status();
    assert_eq!(
        get(&server, "/components/hovr4000/x").await,
        (200, "b".to_owned())
    );
    // a known owner answers whatever the upstreams before it do
    a.set_status(502);
    assert_eq!(
        get(&server, "/components/hovr4000/x").await,
        (200, "b".to_owned())
    );
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn without_an_owner_a_failure_is_the_answer() {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &[]);
    b.set_status(502);
    let server = start_two(&a, &b).await;

    assert_eq!(get(&server, "/components/gone/x").await.0, 502);
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn an_upstream_that_refuses_the_client_answers_for_itself() {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &[]);
    b.set_status(401);
    let server = start_two(&a, &b).await;

    assert_eq!(get(&server, "/components/guarded/x").await.0, 401);
    assert_eq!(b.seen().len(), 2);
}

#[rstest]
#[case(Method::POST, "/authorize")]
#[case(Method::GET, "/functions")]
#[case(Method::GET, "/data")]
#[case(Method::GET, "/x-vendor")]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn what_has_one_answer_goes_to_its_upstream(#[case] method: Method, #[case] path: &str) {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &[]);
    let server = start_two(&a, &b).await;

    let (status, json) = send(&server, method.clone(), path, b"{}").await;

    assert_eq!(status, 200, "{method} {path}");
    assert_eq!(backend(json), "a", "{method} {path}");
    assert_eq!(b.seen(), Vec::<String>::new(), "{method} {path}");
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn the_locks_of_an_entity_go_with_the_entity() {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &["hovr4000"]);
    let server = start_two(&a, &b).await;

    let path = "/components/hovr4000/locks";
    let (status, json) = send(&server, Method::POST, path, b"{}").await;

    assert_eq!(status, 200);
    assert_eq!(backend(json), "b");
}

#[test]
fn a_route_can_only_have_one_upstream() {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &[]);

    let built = Federation::new(
        vec![
            a.upstream().routes([ForwardRoute::Functions]),
            b.upstream().routes([ForwardRoute::Functions]),
        ],
        Topology::default(),
    );

    assert_eq!(
        built.err().map(|error| error.route()),
        Some(ForwardRoute::Functions)
    );
}

#[test]
fn upstreams_share_entities_and_locks() {
    let a = Backend::new("a", &[]);
    let b = Backend::new("b", &[]);
    let shared = [ForwardRoute::Entities, ForwardRoute::Locks];

    let built = Federation::new(
        vec![a.upstream().routes(shared), b.upstream().routes(shared)],
        Topology::default(),
    );

    assert!(built.is_ok());
}

/// An upstream that never answers, with a short time for finding out what it
/// has.
fn hanging() -> Upstream {
    let service = tower::service_fn(|_: Request<opensovd_server::Body>| {
        pending::<Result<Response<Full<Bytes>>, Infallible>>()
    });
    Upstream::new(service)
        .routes([ForwardRoute::Entities])
        .discovery_timeout(std::time::Duration::from_millis(50))
}

/// An upstream that hangs takes itself out of a list, not the list.
#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_list_stands_without_an_upstream_that_hangs() {
    let a = Backend::new("a", &["flxc1000"]);
    let server = start(vec![
        a.upstream().routes([ForwardRoute::Entities]),
        hanging(),
    ])
    .await;

    let (status, json) = send(&server, Method::GET, "/components", b"").await;

    assert_eq!(status, 200);
    assert!(entities(json).iter().any(|item| item.id == "flxc1000"));
}

/// An upstream that hangs keeps no owner from answering, even if it comes first.
#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn an_owner_answers_next_to_an_upstream_that_hangs() {
    let a = Backend::new("a", &["flxc1000"]);
    let server = start(vec![
        a.upstream().routes([ForwardRoute::Entities]),
        hanging(),
    ])
    .await;

    let (status, _) = send(&server, Method::GET, "/components/flxc1000", b"").await;

    assert_eq!(status, 200);
    assert_eq!(
        a.seen()
            .iter()
            .filter(|seen| *seen == "GET /components/flxc1000")
            .count(),
        2,
        "the look and the request"
    );
}

/// Without an owner, the upstream that hangs may have been it.
/// An upstream that hangs may have the entity, so one after it does not get
/// it.
#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn an_upstream_that_hangs_answers_for_the_entities_after_it() {
    let a = Backend::new("a", &["flxc1000"]);
    let server = start(vec![
        hanging(),
        a.upstream().routes([ForwardRoute::Entities]),
    ])
    .await;

    let (status, json) = send(&server, Method::GET, "/components/flxc1000", b"").await;

    assert_eq!(status, 504);
    assert_eq!(vendor_code(json).as_deref(), Some("upstream-timeout"));
    assert_eq!(a.seen(), ["GET /components/flxc1000"]);
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn an_upstream_that_hangs_answers_for_an_unknown_entity() {
    let a = Backend::new("a", &[]);
    let server = start(vec![
        a.upstream().routes([ForwardRoute::Entities]),
        hanging(),
    ])
    .await;

    let (status, json) = send(&server, Method::GET, "/components/unknown", b"").await;

    assert_eq!(status, 504);
    assert_eq!(vendor_code(json).as_deref(), Some("upstream-timeout"));
}

fn ids(json: Value) -> Vec<String> {
    entities(json).into_iter().map(|entity| entity.id).collect()
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn discovered_upstreams_join_and_leave_while_the_server_runs() {
    let configured = Backend::new("configured", &["flxc1000"]);
    let found = Backend::new("found", &["hovr4000"]);
    let (server, federation) = start_federation(vec![configured.upstream()]).await;

    let (_, json) = send(&server, Method::GET, "/components", b"").await;
    assert_eq!(ids(json), ["ecu", "gateway", "flxc1000"]);

    federation.add_discovered("found._sovd._tcp.local.", found.upstream());
    let (_, json) = send(&server, Method::GET, "/components", b"").await;
    assert_eq!(ids(json), ["ecu", "gateway", "flxc1000", "hovr4000"]);
    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "found".to_owned())
    );
    assert!(found.hops().contains(&"/components/hovr4000".to_owned()));
    assert_eq!(configured.hops(), Vec::<String>::new());

    assert!(federation.remove_discovered("found._sovd._tcp.local."));
    assert!(!federation.remove_discovered("found._sovd._tcp.local."));
    let (_, json) = send(&server, Method::GET, "/components", b"").await;
    assert_eq!(ids(json), ["ecu", "gateway", "flxc1000"]);
    let (status, _) = get(&server, "/components/hovr4000").await;
    assert_eq!(status, 404);
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_discovered_upstream_of_the_same_name_is_replaced() {
    let (server, federation) = start_federation(Vec::new()).await;
    let before = Backend::new("before", &["hovr4000"]);
    let after = Backend::new("after", &["hovr4000"]);

    federation.add_discovered("found", before.upstream());
    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "before".to_owned())
    );
    federation.add_discovered("found", after.upstream());

    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "after".to_owned())
    );
    let (_, json) = send(&server, Method::GET, "/components", b"").await;
    assert_eq!(ids(json), ["ecu", "gateway", "hovr4000"]);
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_discovered_upstream_serves_its_entities_only() {
    let (server, federation) = start_federation(Vec::new()).await;
    let found = Backend::new("found", &["hovr4000"]);
    federation.add_discovered("found", found.upstream());

    for path in [
        "/areas",
        "/areas/area",
        "/functions",
        "/data",
        "/x-found",
        "/locks",
    ] {
        let (_, answered_by) = get(&server, path).await;
        assert_eq!(answered_by, "", "{path}");
    }
    assert!(found.seen().iter().all(|seen| !seen.contains("/functions")));
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_request_from_a_discovered_upstream_does_not_go_to_discovered_ones() {
    let configured = Backend::new("configured", &["flxc1000"]);
    let found = Backend::new("found", &["hovr4000"]);
    let (server, federation) = start_federation(vec![configured.upstream()]).await;
    federation.add_discovered("found", found.upstream());
    let hop = [(DISCOVERED_HOP, "1")];

    let (_, json) = send_with(&server, Method::GET, "/components", b"", &hop).await;
    assert_eq!(ids(json), ["ecu", "gateway", "flxc1000"]);
    let (status, _) = send_with(&server, Method::GET, "/components/hovr4000", b"", &hop).await;
    assert_eq!(status, 404);
    assert_eq!(found.seen(), Vec::<String>::new());
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_discovered_upstream_does_not_serve_areas() {
    let found = Backend::new("found", &["hovr4000"]);
    let (server, federation) = start_federation_of(Vec::new(), Topology::default()).await;
    federation.add_discovered("found", found.upstream());

    let (_, answered_by) = get(&server, "/areas").await;
    assert_eq!(answered_by, "");
    let (_, json) = send(&server, Method::GET, "/", b"").await;
    let links: Map<String, Value> = serde_json::from_value(json).unwrap();
    assert!(!links.contains_key("areas"));
    assert!(found.seen().iter().all(|seen| !seen.contains("/areas")));

    let configured = Backend::new("configured", &[]);
    let (server, _) = start_federation_of(vec![configured.upstream()], Topology::default()).await;
    assert_eq!(get(&server, "/areas").await, (200, "configured".to_owned()));
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_look_for_the_owner_keeps_the_discovered_hop_marker() {
    let first = Backend::new("first", &[]);
    let second = Backend::new("second", &["flxc2000"]);
    let (server, _) = start_federation(vec![
        first.upstream(),
        second.upstream().routes([ForwardRoute::Entities]),
    ])
    .await;

    let hop = [(DISCOVERED_HOP, "1")];
    send_with(&server, Method::GET, "/components/flxc2000", b"", &hop).await;

    assert!(first.hops().contains(&"/components/flxc2000".to_owned()));
    assert!(second.hops().contains(&"/components/flxc2000".to_owned()));
}

#[cfg(feature = "http-proxy")]
#[rstest]
#[case(false)]
#[case(true)]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn connection_header_cannot_strip_the_discovery_marker(#[case] discovered: bool) {
    let remote_backend = Backend::new("remote", &["hovr4000"]);
    let (remote, _) = start_federation(vec![remote_backend.upstream()]).await;
    let uri = format!("http://{}/sovd/v1", remote.addr).parse().unwrap();
    let proxy =
        opensovd_extra::UpstreamProxy::new(&uri, std::time::Duration::from_secs(1)).unwrap();
    let upstream = Upstream::new(proxy.into_service());
    let (server, federation) = if discovered {
        let pair = start_federation(Vec::new()).await;
        pair.1.add_discovered("remote", upstream);
        pair
    } else {
        start_federation(vec![upstream]).await
    };
    let mut headers = vec![
        ("connection", "X-OpenSovd-Discovered-Hop, x-private"),
        ("x-private", "secret"),
    ];
    if !discovered {
        headers.push((DISCOVERED_HOP, "1"));
    }

    let (status, json) = send_with(
        &server,
        Method::PUT,
        "/components/hovr4000/data/x",
        b"{}",
        &headers,
    )
    .await;

    assert_eq!((status, backend(json)), (200, "remote".to_owned()));
    assert!(
        remote_backend
            .hops()
            .contains(&"/components/hovr4000/data/x".to_owned())
    );
    assert!(remote_backend.private.lock().unwrap().is_empty());
    drop(federation);
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_previously_found_discovered_owner_is_not_used_for_a_request_with_the_hop_marker() {
    let first = Backend::new("first", &[]);
    let second = Backend::new("second", &[]);
    let found = Backend::new("found", &["hovr4000"]);
    let (server, federation) = start_federation(vec![
        first.upstream(),
        second.upstream().routes([ForwardRoute::Entities]),
    ])
    .await;
    federation.add_discovered("found", found.upstream());
    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "found".to_owned())
    );
    let before = found.seen().len();

    let hop = [(DISCOVERED_HOP, "1")];
    let (status, _) = send_with(&server, Method::GET, "/components/hovr4000", b"", &hop).await;

    assert_eq!(status, 404);
    assert_eq!(found.seen().len(), before);
}

#[rstest]
#[case(false)]
#[case(true)]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn an_in_flight_lookup_does_not_restore_a_removed_or_replaced_owner(#[case] replace: bool) {
    let configured = Backend::new("configured", &[]);
    let after = Backend::new("after", &["hovr4000"]);
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let slow = {
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);
        let first = Arc::new(AtomicBool::new(true));
        Upstream::new(tower::service_fn(
            move |_: Request<opensovd_server::Body>| {
                let started = Arc::clone(&started);
                let release = Arc::clone(&release);
                let first = Arc::clone(&first);
                async move {
                    if first.swap(false, Ordering::SeqCst) {
                        started.notify_one();
                        release.notified().await;
                    }
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(
                        br#"{"backend":"before"}"#,
                    ))))
                }
            },
        ))
    };
    let (server, federation) = start_federation(vec![configured.upstream()]).await;
    federation.add_discovered("found", slow);
    let address = server.addr;
    let pending = tokio::spawn(async move {
        let request = Request::builder()
            .uri(format!("http://{address}/sovd/v1/components/hovr4000"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        common::client().request(request).await.unwrap()
    });
    started.notified().await;
    if replace {
        federation.add_discovered("found", after.upstream());
    } else {
        assert!(federation.remove_discovered("found"));
        federation.add_discovered("other", after.upstream());
    }
    release.notify_one();
    // The old request may still complete against its original snapshot.
    // The following request must not reuse it.
    pending.await.unwrap();
    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "after".to_owned())
    );
}

/// The requests that a discovered upstream and a configured one get for a
/// list, a look for the owner of an entity and a forwarded request, all with
/// a token, when the federation forwards the token to discovered upstreams
/// as `forward` says.
async fn authorized_requests(forward: bool) -> (Vec<String>, Vec<String>) {
    let first = Backend::new("first", &["flxc1000"]);
    let second = Backend::new("second", &[]);
    let found = Backend::new("found", &["hovr4000"]);
    let topology = opensovd_mocks::create_mock_topology().await;
    let federation = Federation::new(
        vec![
            first.upstream(),
            second.upstream().routes([ForwardRoute::Entities]),
        ],
        topology.clone(),
    )
    .unwrap()
    .forward_authorization_to_discovered(forward);
    let (server, federation) = serve(federation, topology).await;
    federation.add_discovered("found", found.upstream());

    let (_, json) = send(&server, Method::GET, "/components", b"").await;
    assert_eq!(ids(json), ["ecu", "gateway", "flxc1000", "hovr4000"]);
    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "found".to_owned())
    );
    let (status, _) = send(&server, Method::PUT, "/components/hovr4000/data/x", b"{}").await;
    assert_eq!(status, 200);
    assert_eq!(
        found.seen(),
        [
            "GET /components",
            "GET /components/hovr4000",
            "GET /components/hovr4000",
            "GET /components/hovr4000",
            "GET /components/hovr4000",
            "PUT /components/hovr4000/data/x",
        ]
    );
    (found.authorized(), first.authorized())
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_discovered_upstream_gets_no_token_by_default() {
    let (found, configured) = authorized_requests(false).await;

    assert_eq!(found, Vec::<String>::new());
    assert!(configured.contains(&"GET /components".to_owned()));
    assert!(configured.contains(&"GET /components/hovr4000".to_owned()));
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_discovered_upstream_gets_the_token_if_the_federation_allows_it() {
    let (found, configured) = authorized_requests(true).await;

    assert_eq!(
        found,
        [
            "GET /components",
            "GET /components/hovr4000",
            "GET /components/hovr4000",
            "GET /components/hovr4000",
            "GET /components/hovr4000",
            "PUT /components/hovr4000/data/x",
        ]
    );
    assert!(configured.contains(&"GET /components".to_owned()));
}

#[rstest]
#[case(401)]
#[case(403)]
#[case(503)]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_discovered_upstream_that_refuses_or_fails_claims_no_entity(#[case] status: u16) {
    let configured = Backend::new("configured", &["flxc1000"]);
    let refusing = Backend::new("refusing", &[]);
    refusing.set_status(status);
    let found = Backend::new("found", &["hovr4000"]);
    let (server, federation) = start_federation(vec![configured.upstream()]).await;
    federation.add_discovered("refusing", refusing.upstream());
    federation.add_discovered("found", found.upstream());

    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "found".to_owned())
    );
    let (status, _) = send(&server, Method::GET, "/components/unknown", b"").await;
    assert_eq!(status, 404);
}

#[rstest]
#[case(403)]
#[case(503)]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn entity_lists_use_the_successful_discovered_owner(#[case] status: u16) {
    let configured = Backend::new("configured", &[]);
    let refusing = Backend::new("refusing", &["shared"]);
    refusing.tag("shared", "private");
    *refusing.entity_status.lock().unwrap() = Some(status);
    let found = Backend::new("found", &["shared"]);
    found.tag("shared", "public");
    let (server, federation) = start_federation(vec![configured.upstream()]).await;
    federation.add_discovered("refusing", refusing.upstream());
    federation.add_discovered("found", found.upstream());

    assert_eq!(
        get(&server, "/components/shared").await,
        (200, "found".to_owned())
    );
    for path in ["/components", "/components?tags=public"] {
        let (_, json) = send(&server, Method::GET, path, b"").await;
        let shared: Vec<_> = entities(json)
            .into_iter()
            .filter(|item| item.id == "shared")
            .collect();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared.first().unwrap().name, "found");
        assert_eq!(
            shared.first().unwrap().tags.as_deref(),
            Some(["public".to_owned()].as_slice())
        );
    }
    let (_, json) = send(&server, Method::GET, "/components?tags=private", b"").await;
    assert!(entities(json).iter().all(|item| item.id != "shared"));
}

#[rstest]
#[case(401)]
#[case(403)]
#[case(503)]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_single_discovered_upstream_must_prove_ownership(#[case] status: u16) {
    let refusing = Backend::new("refusing", &[]);
    refusing.set_status(status);
    let (server, federation) = start_federation(Vec::new()).await;
    let local = send_with(
        &server,
        Method::PUT,
        "/components/unknown/data/x",
        b"{}",
        &[("content-type", "application/json")],
    )
    .await;
    federation.add_discovered("refusing", refusing.upstream());

    let (status, _) = get(&server, "/components/unknown").await;
    assert_eq!(status, 404);
    let answer = send_with(
        &server,
        Method::PUT,
        "/components/unknown/data/x",
        b"{}",
        &[("content-type", "application/json")],
    )
    .await;

    assert_eq!(answer, local);
    assert_eq!(
        refusing.seen(),
        ["GET /components/unknown", "GET /components/unknown"]
    );
}

#[rstest]
#[case(401)]
#[case(403)]
#[case(503)]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_discovered_owner_is_rechecked_when_it_stops_answering(#[case] status: u16) {
    let first = Backend::new("first", &["hovr4000"]);
    let second = Backend::new("second", &["hovr4000"]);
    let (server, federation) = start_federation(Vec::new()).await;
    federation.add_discovered("first", first.upstream());
    federation.add_discovered("second", second.upstream());
    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "first".to_owned())
    );

    first.set_status(status);

    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "second".to_owned())
    );
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn a_replaced_earlier_discovered_upstream_can_take_ownership() {
    let earlier = Backend::new("earlier", &[]);
    let replacement = Backend::new("replacement", &["hovr4000"]);
    let later = Backend::new("later", &["hovr4000"]);
    let (server, federation) = start_federation(Vec::new()).await;
    federation.add_discovered("earlier", earlier.upstream());
    federation.add_discovered("later", later.upstream());
    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "later".to_owned())
    );

    federation.add_discovered("earlier", replacement.upstream());

    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "replacement".to_owned())
    );
}

#[rstest]
#[case(403)]
#[case(503)]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn entity_lists_keep_configured_entries_without_a_known_owner(#[case] status: u16) {
    let configured = Backend::new("configured", &["shared"]);
    *configured.entity_status.lock().unwrap() = Some(status);
    let other = Backend::new("other", &[]);
    let found = Backend::new("found", &["shared"]);
    let upstreams =
        [&configured, &other].map(|backend| backend.upstream().routes([ForwardRoute::Entities]));
    let (server, federation) = start_federation(upstreams.into()).await;
    federation.add_discovered("found", found.upstream());

    let (_, json) = send(&server, Method::GET, "/components", b"").await;

    let names: Vec<_> = entities(json)
        .into_iter()
        .filter(|item| item.id == "shared")
        .map(|item| item.name)
        .collect();
    assert_eq!(names, ["configured"]);
}

/// An upstream that lists `count` components, if any, and answers nothing else.
fn listing_only(count: usize) -> Upstream {
    Upstream::new(tower::service_fn(
        move |request: Request<opensovd_server::Body>| async move {
            if count == 0 || request.uri().path() != "/components" {
                pending::<()>().await;
            }
            let items: Vec<_> = (0..count)
                .map(|n| format!(r#"{{"id":"e{n}","name":"hanging","href":"http://x/e{n}"}}"#))
                .collect();
            let body = format!(r#"{{"items":[{}]}}"#, items.join(","));
            Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(body))))
        },
    ))
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn the_owner_is_not_held_up_by_later_upstreams() {
    let found = Backend::new("found", &["hovr4000"]);
    let (server, federation) = start_federation(Vec::new()).await;
    federation.add_discovered("found", found.upstream());
    federation.add_discovered(
        "hanging",
        listing_only(0).discovery_timeout(std::time::Duration::from_secs(60)),
    );

    assert_eq!(
        get(&server, "/components/hovr4000").await,
        (200, "found".to_owned())
    );
}

#[rstest]
#[timeout(std::time::Duration::from_secs(10))]
#[tokio::test]
async fn checking_the_owners_of_a_list_takes_a_bounded_time() {
    let configured = Backend::new("configured", &["own"]);
    let timeout = std::time::Duration::from_millis(200);
    let upstream = configured.upstream().discovery_timeout(timeout);
    let (server, federation) = start_federation(vec![upstream]).await;
    // One after the other, 16 at a time, these would take 20 s.
    federation.add_discovered("hanging", listing_only(1600).discovery_timeout(timeout));
    let started = std::time::Instant::now();

    let (_, json) = send(&server, Method::GET, "/components", b"").await;

    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let items = entities(json);
    assert!(items.iter().any(|item| item.id == "own"));
    assert!(items.iter().all(|item| item.name != "hanging"));
}
