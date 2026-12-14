// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

#![expect(clippy::indexing_slicing)]

mod common;

use http_body_util::BodyExt;
use hyper::Request;
use opensovd_core::{App, Component, Topology};
use opensovd_server::Server;

// not a #[test] fn, so the test-only unwrap allowance does not apply here
#[expect(clippy::unwrap_used)]
async fn advertised_base_uri(server: &common::TestServer, path: &str) -> String {
    let client = common::client();
    let request = Request::builder()
        .uri(server.url(path))
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .unwrap();

    let response = client.request(request).await.unwrap();
    assert!(response.status().is_success());

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    json["sovd_info"][0]["base_uri"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn test_base_path_slash() {
    let server = common::TestServer::builder().base_uri("/").build().await;

    assert_eq!(
        advertised_base_uri(&server, "/version-info").await,
        format!("http://{}/v1", server.addr)
    );
}

#[tokio::test]
async fn test_base_path_with_trailing_slash() {
    let server = common::TestServer::builder()
        .base_uri("/sovd/")
        .build()
        .await;

    assert_eq!(
        advertised_base_uri(&server, "/sovd/version-info").await,
        format!("http://{}/sovd/v1", server.addr)
    );
}

#[tokio::test]
async fn test_base_path_with_slash() {
    let server = common::TestServer::builder()
        .base_uri("/sovd")
        .build()
        .await;

    assert_eq!(
        advertised_base_uri(&server, "/sovd/version-info").await,
        format!("http://{}/sovd/v1", server.addr)
    );
}

#[tokio::test]
async fn test_non_default_base_path_is_advertised() {
    let server = common::TestServer::builder()
        .base_uri("/api/sovd")
        .topology(opensovd_mocks::create_mock_topology().await)
        .build()
        .await;

    assert_eq!(
        advertised_base_uri(&server, "/api/sovd/version-info").await,
        format!("http://{}/api/sovd/v1", server.addr)
    );

    // hrefs share the advertised prefix, so the links resolve
    let client = common::client();
    let request = Request::builder()
        .uri(server.url("/api/sovd/v1/components"))
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .unwrap();

    let response = client.request(request).await.unwrap();
    assert!(response.status().is_success());

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let href = json["items"][0]["href"].as_str().unwrap();

    assert!(
        href.starts_with(&format!("http://{}/api/sovd/v1/components/", server.addr)),
        "unexpected href {href}"
    );
}

#[tokio::test]
async fn test_topology_component_lookup() {
    let topology = Topology::new();
    topology
        .write()
        .await
        .add_component(common::TestEntity::new("ECU", "Engine Control Unit"));

    let server = common::TestServer::builder()
        .topology(topology)
        .build()
        .await;
    let client = common::client();

    // GET /components/{id} uses topology to look up component details
    let request = Request::builder()
        .uri(server.url("/sovd/v1/components/ECU"))
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .unwrap();

    let response = client.request(request).await.unwrap();
    assert!(response.status().is_success());

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(json["id"], "ECU");
    assert_eq!(json["name"], "Engine Control Unit");
}

#[tokio::test]
async fn test_list_components() {
    let topology = opensovd_mocks::create_mock_topology().await;
    let server = common::TestServer::builder()
        .topology(topology)
        .build()
        .await;
    let client = common::client();

    let request = Request::builder()
        .uri(server.url("/sovd/v1/components"))
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .unwrap();

    let response = client.request(request).await.unwrap();
    assert!(response.status().is_success());

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
}

#[tokio::test]
async fn test_list_apps() {
    let topology = opensovd_mocks::create_mock_topology().await;
    let server = common::TestServer::builder()
        .topology(topology)
        .build()
        .await;
    let client = common::client();

    let request = Request::builder()
        .uri(server.url("/sovd/v1/apps"))
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .unwrap();

    let response = client.request(request).await.unwrap();
    assert!(response.status().is_success());

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
}

#[tokio::test]
async fn test_list_areas() {
    let topology = opensovd_mocks::create_mock_topology().await;
    let server = common::TestServer::builder()
        .topology(topology)
        .build()
        .await;
    let client = common::client();

    let request = Request::builder()
        .uri(server.url("/sovd/v1/areas"))
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .unwrap();

    let response = client.request(request).await.unwrap();
    assert!(response.status().is_success());

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let items = json["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
}

#[tokio::test]
async fn test_unknown_path_returns_generic_error() {
    let topology = opensovd_mocks::create_mock_topology().await;
    let client = common::client();

    for (base, path) in [
        ("/sovd", "/sovd/"),
        ("/sovd", "/sovd/v1/unknown"),
        ("/sovd", "/sovd/v1/components/ecu/unknown"),
        ("/sovd", "/sovd/v1/components/ecu/belongs-to"),
        ("/sovd", "/sovd/v1/apps/engine_control/belongs-to"),
        ("/sovd", "/sovd/v1/apps/engine_control/is-located-on"),
        ("/", "/v1/unknown"),
    ] {
        let server = common::TestServer::builder()
            .base_uri(base)
            .topology(topology.clone())
            .build()
            .await;
        let request = Request::builder()
            .uri(server.url(path))
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .unwrap();

        let response = client.request(request).await.unwrap();
        assert_eq!(response.status(), 404, "{path}");
        assert_eq!(
            response.headers()["content-type"],
            "application/json",
            "{path}"
        );

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error_code"], "vendor-specific", "{path}");
        assert_eq!(json["vendor_code"], "resource-not-found", "{path}");
    }
}

#[tokio::test]
async fn test_missing_data_provider_returns_resource_not_found() {
    let topology = Topology::new();
    {
        let mut topo = topology.write().await;
        topo.add_component(Component::new("Display", "Display"));
        topo.add_app(App::new("Radio", "Radio"));
    }
    let server = common::TestServer::builder()
        .topology(topology)
        .build()
        .await;
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http::<http_body_util::Full<bytes::Bytes>>();

    for entity in ["components/Display", "apps/Radio"] {
        for (method, resource, body) in [
            ("GET", "data-categories", ""),
            ("GET", "data-groups", ""),
            ("GET", "data", ""),
            ("GET", "data/volume", ""),
            ("PUT", "data/volume", r#"{"data": 1}"#),
        ] {
            let path = format!("/sovd/v1/{entity}/{resource}");
            let request = Request::builder()
                .method(method)
                .uri(server.url(&path))
                .header("content-type", "application/json")
                .body(http_body_util::Full::new(bytes::Bytes::from_static(
                    body.as_bytes(),
                )))
                .unwrap();

            let response = client.request(request).await.unwrap();
            assert_eq!(response.status(), 404, "{method} {path}");

            let body = response.into_body().collect().await.unwrap().to_bytes();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["error_code"], "vendor-specific", "{method} {path}");
            assert_eq!(json["vendor_code"], "resource-not-found", "{method} {path}");
            assert_eq!(
                json["message"],
                format!("Resource not found: {entity}/{resource}"),
                "{method} {path}"
            );
        }
    }
}

#[tokio::test]
#[should_panic(expected = "Insertion failed due to conflict")]
async fn test_service_on_an_api_route_panics() {
    let svc = tower::service_fn(|_req: Request<opensovd_server::Body>| async {
        Ok::<_, std::convert::Infallible>(http::Response::new(
            http_body_util::Empty::<bytes::Bytes>::new(),
        ))
    });
    let server = Server::builder()
        .listener(tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap())
        .base_uri("/sovd")
        .unwrap()
        .service("/sovd/v1/components", svc)
        .shutdown(std::future::ready(()))
        .build()
        .unwrap();
    let _ = server.serve().await;
}

#[tokio::test]
async fn test_service_below_the_api() {
    let svc = tower::service_fn(|_req: Request<opensovd_server::Body>| async {
        Ok::<_, std::convert::Infallible>(http::Response::new(http_body_util::Full::new(
            bytes::Bytes::from("from service"),
        )))
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let server = Server::builder()
        .listener(listener)
        .base_uri("/sovd")
        .unwrap()
        .service("/sovd/v1/ui", svc)
        .shutdown(async {
            shutdown_rx.await.ok();
        })
        .build()
        .unwrap();

    tokio::spawn(async move { server.serve().await.unwrap() });

    let client = common::client();
    for (path, from_service) in [
        ("/sovd/v1/ui", true),
        ("/sovd/v1/ui/index.html", true),
        ("/sovd/v1/components", false),
    ] {
        let request = Request::builder()
            .uri(format!("http://{addr}{path}"))
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .unwrap();
        let response = client.request(request).await.unwrap();
        assert!(response.status().is_success(), "{path}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..] == b"from service", from_service, "{path}");
    }

    let _ = shutdown_tx.send(());
}

#[tokio::test]
async fn test_service() {
    let svc = tower::service_fn(|_req: Request<opensovd_server::Body>| async {
        Ok::<_, std::convert::Infallible>(http::Response::new(http_body_util::Full::new(
            bytes::Bytes::from("from service"),
        )))
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let server = Server::builder()
        .listener(listener)
        .base_uri("/sovd")
        .unwrap()
        .service("/custom", svc)
        .shutdown(async {
            shutdown_rx.await.ok();
        })
        .build()
        .unwrap();

    tokio::spawn(async move { server.serve().await.unwrap() });

    let client = common::client();
    let request = Request::builder()
        .uri(format!("http://{addr}/custom"))
        .body(http_body_util::Empty::<bytes::Bytes>::new())
        .unwrap();

    let response = client.request(request).await.unwrap();
    assert!(response.status().is_success());

    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"from service");

    let _ = shutdown_tx.send(());
}

#[expect(clippy::unwrap_used)]
async fn first_href(server: &common::TestServer, headers: &[(&str, &str)]) -> String {
    let mut request = Request::builder().uri(server.url("/sovd/v1/components"));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = common::client()
        .request(
            request
                .body(http_body_util::Empty::<bytes::Bytes>::new())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(response.status().is_success());

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    json["items"][0]["href"].as_str().unwrap().to_string()
}

const FORWARDING: &[(&str, &str)] = &[
    ("forwarded", "host=api.example.com;proto=https"),
    ("x-forwarded-prefix", "/evil"),
];

#[tokio::test]
async fn test_forwarded_headers_of_trusted_peer_set_host_and_scheme() {
    let server = common::TestServer::builder()
        .trusted_proxies(&["127.0.0.0/8"])
        .topology(opensovd_mocks::create_mock_topology().await)
        .build()
        .await;

    let href = first_href(&server, FORWARDING).await;
    assert!(
        href.starts_with("https://api.example.com/sovd/v1/components/"),
        "unexpected href {href}"
    );
}

#[tokio::test]
async fn test_forwarded_headers_of_untrusted_peer_are_ignored() {
    let server = common::TestServer::builder()
        .trusted_proxies(&["10.0.0.0/8"])
        .topology(opensovd_mocks::create_mock_topology().await)
        .build()
        .await;

    let href = first_href(&server, FORWARDING).await;
    assert!(
        href.starts_with(&format!("http://{}/sovd/v1/components/", server.addr)),
        "unexpected href {href}"
    );
}

#[tokio::test]
async fn test_forwarded_headers_are_ignored_by_default() {
    let server = common::TestServer::builder()
        .topology(opensovd_mocks::create_mock_topology().await)
        .build()
        .await;

    let href = first_href(&server, FORWARDING).await;
    assert!(
        href.starts_with(&format!("http://{}/sovd/v1/components/", server.addr)),
        "unexpected href {href}"
    );
}
