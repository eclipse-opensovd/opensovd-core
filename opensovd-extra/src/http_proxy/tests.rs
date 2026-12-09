// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::HeaderName;
use serde_json::Value;
use tokio::net::TcpListener;
use tower::ServiceExt;

use super::*;

fn proxy(url: &str) -> UpstreamProxy {
    UpstreamProxy::new(&url.parse().unwrap(), Duration::from_secs(1)).unwrap()
}

#[test]
fn links_to_the_cda_refer_to_the_gateway() {
    let proxy = proxy("http://cda:20002/vehicle/v15");
    let at_server = |link| proxy.at_server(link, "http://gw:7690/sovd/v1");

    for (link, expected) in [
        (
            "http://localhost:20002/vehicle/v15/components/flxc1000",
            "http://gw:7690/sovd/v1/components/flxc1000",
        ),
        ("https://cda/vehicle/v15", "http://gw:7690/sovd/v1"),
        (
            "http://[::1]:20002/vehicle/v15/x?a=1",
            "http://gw:7690/sovd/v1/x?a=1",
        ),
        ("/vehicle/v15/x-vendor", "/sovd/v1/x-vendor"),
        ("/vehicle/v15?x=1", "/sovd/v1?x=1"),
        ("/vehicle/v15#x", "/sovd/v1#x"),
        (
            "/vehicle/v15/x?next=http://cda/vehicle/v15/y",
            "/sovd/v1/x?next=http://cda/vehicle/v15/y",
        ),
        ("/vehicle/v15", "/sovd/v1"),
    ] {
        assert_eq!(at_server(link).as_deref(), Some(expected), "{link}");
    }
}

#[test]
fn other_text_stays_as_it_is() {
    let proxy = proxy("http://cda:20002/vehicle/v15");

    for text in [
        "",
        "http://example.org/other",
        "http://cda/vehicle/v150/x",
        "/vehicle/v15-old",
        "/vehicle/v15_old",
        "/vehicle/v15.",
        "http://cda/prefix/vehicle/v15/x",
        "/prefix/vehicle/v15",
        "http://cda/Vehicle/v15/x",
        "/VEHICLE/V15/x",
        "ftp://cda/vehicle/v15/x",
        "http:///vehicle/v15/x",
        "vehicle/v15/x",
        "Resource not found: /vehicle/v15/x",
        "/x?next=/vehicle/v15/y",
        "not a link",
    ] {
        assert_eq!(proxy.at_server(text, "http://gw/sovd/v1"), None, "{text}");
    }
}

#[test]
fn without_a_path_only_urls_of_the_host_are_links() {
    let proxy = proxy("http://cda:20002");
    let server = "http://gw/sovd/v1";

    assert_eq!(
        proxy.at_server("http://cda:20002/x", server).as_deref(),
        Some("http://gw/sovd/v1/x")
    );
    assert_eq!(
        proxy.at_server("http://cda:20002", server).as_deref(),
        Some("http://gw/sovd/v1")
    );
    assert_eq!(proxy.at_server("http://cda:200021/x", server), None);
    assert_eq!(proxy.at_server("http://example.org/x", server), None);
    assert_eq!(proxy.at_server("/x", server), None);
    assert_eq!(proxy.at_server("cda:20002 is down", server), None);
}

#[derive(Debug, Clone)]
struct Seen {
    method: http::Method,
    uri: String,
    host: Option<String>,
    connection: bool,
    authorization: Option<String>,
    accept_encoding: Option<String>,
    body: Bytes,
}

/// A CDA that records requests and answers 202 with a `Location`, a
/// hop-by-hop header and a binary body.
async fn mock_cda() -> (Uri, Arc<Mutex<Vec<Seen>>>) {
    mock_upstream(|| {
        Response::builder()
            .status(202)
            .header("location", "http://localhost:20002/vehicle/v15/x/1")
            .header("content-type", "application/octet-stream")
            .header("keep-alive", "timeout=5")
            .header("x-upstream", "cda")
            .body(Full::new(Bytes::from_static(b"\x00\xffraw")))
            .unwrap()
    })
    .await
}

/// An upstream below `/vehicle/v15` that records requests and gives each
/// the `answer`.
async fn mock_upstream(
    answer: impl Fn() -> Response<Full<Bytes>> + Clone + Send + Sync + 'static,
) -> (Uri, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    let service = hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
        let recorded = Arc::clone(&recorded);
        let answer = answer.clone();
        async move {
            let (parts, body) = request.into_parts();
            let body = body.collect().await.unwrap().to_bytes();
            let header = |name: &str| {
                parts
                    .headers
                    .get(name)
                    .map(|v| v.to_str().unwrap().to_owned())
            };
            recorded.lock().unwrap().push(Seen {
                method: parts.method.clone(),
                uri: parts.uri.to_string(),
                host: header("host"),
                connection: parts.headers.contains_key("x-conn-only"),
                authorization: header("authorization"),
                accept_encoding: header("accept-encoding"),
                body,
            });
            Ok::<_, Infallible>(answer())
        }
    });
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let service = service.clone();
            tokio::spawn(async move {
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                    .await
                    .ok();
            });
        }
    });
    (format!("http://{addr}/vehicle/v15/").parse().unwrap(), seen)
}

fn request(method: &str, uri: &str, body: &'static [u8]) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "gateway:7690")
        .header("authorization", "Bearer cda-token")
        .header("connection", "x-conn-only")
        .header("x-conn-only", "1")
        .header("accept-encoding", "gzip, br")
        .body(Body::new(Full::new(Bytes::from_static(body))))
        .unwrap()
}

#[cfg(unix)]
fn mock_unix_socket_upstream(listener: tokio::net::UnixListener) -> Arc<Mutex<Vec<String>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    let service = hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
        recorded.lock().unwrap().push(request.uri().to_string());
        async { Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(b"unix")))) }
    });
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let service = service.clone();
            tokio::spawn(async move {
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                    .await
                    .ok();
            });
        }
    });
    seen
}

#[cfg(unix)]
async fn assert_forwards_to_the_mock(proxy: UpstreamProxy, seen: &Mutex<Vec<String>>) {
    let response = proxy
        .into_service()
        .oneshot(request("GET", "/components/flxc1000/faults?x=1", b""))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        &response.into_body().collect().await.unwrap().to_bytes()[..],
        b"unix"
    );
    assert_eq!(
        *seen.lock().unwrap(),
        ["/vehicle/v15/components/flxc1000/faults?x=1"]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn forwards_over_a_unix_socket() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("cda.sock");
    let seen = mock_unix_socket_upstream(tokio::net::UnixListener::bind(&socket).unwrap());
    let proxy = UpstreamProxy::unix_socket(
        socket.to_str().unwrap(),
        "/vehicle/v15",
        Duration::from_secs(1),
    );
    assert_forwards_to_the_mock(proxy, &seen).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn forwards_over_an_abstract_unix_socket() {
    use std::os::linux::net::SocketAddrExt;
    let name = format!("opensovd-gateway-test:{}", std::process::id());
    let address = std::os::unix::net::SocketAddr::from_abstract_name(&name).unwrap();
    let listener = std::os::unix::net::UnixListener::bind_addr(&address).unwrap();
    listener.set_nonblocking(true).unwrap();
    let seen = mock_unix_socket_upstream(tokio::net::UnixListener::from_std(listener).unwrap());
    let proxy =
        UpstreamProxy::unix_socket(&format!("@{name}"), "/vehicle/v15", Duration::from_secs(1));
    assert_forwards_to_the_mock(proxy, &seen).await;
}

#[cfg(unix)]
#[test]
fn a_unix_socket_upstream_without_a_path_rewrites_no_localhost_urls() {
    let proxy = UpstreamProxy::unix_socket("/run/cda.sock", "", Duration::from_secs(1));
    assert_eq!(
        proxy.at_server(
            "see http://localhost/other-service/x",
            "http://gateway/sovd/v1"
        ),
        None
    );
    assert_eq!(
        proxy.json_at_server(
            br#"{"href":"http://localhost/x"}"#,
            "http://gateway/sovd/v1",
            false
        ),
        None
    );
}

#[cfg(unix)]
#[tokio::test]
async fn json_without_a_reference_to_rewrite_stays_streamed() {
    fn unreadable_json() -> (Parts, Body) {
        let (parts, ()) = Response::builder()
            .status(200)
            .header("content-type", "application/json")
            .body(())
            .unwrap()
            .into_parts();
        let failing = futures::stream::iter([Err::<hyper::body::Frame<Bytes>, _>(
            std::io::Error::other("unread"),
        )]);
        (parts, Body::new(http_body_util::StreamBody::new(failing)))
    }
    let socket = UpstreamProxy::unix_socket("/run/cda.sock", "", Duration::from_secs(1));
    let (parts, body) = unreadable_json();
    assert_eq!(
        socket
            .point_at(Some("http://gateway/sovd/v1"), false, parts, body)
            .await
            .status(),
        200
    );
    let (parts, body) = unreadable_json();
    assert_eq!(
        proxy("http://cda:20002/vehicle/v15")
            .point_at(Some("http://gateway/sovd/v1"), false, parts, body)
            .await
            .status(),
        502
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_missing_unix_socket_answers_bad_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("missing.sock");
    let proxy = UpstreamProxy::unix_socket(
        socket.to_str().unwrap(),
        "/vehicle/v15",
        Duration::from_secs(1),
    );
    let response = proxy
        .into_service()
        .oneshot(request("GET", "/locks", b""))
        .await
        .unwrap();
    assert_eq!(response.status(), 502);
}

#[tokio::test]
async fn forwards_below_the_base_and_returns_the_response() {
    let (url, seen) = mock_cda().await;
    let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();

    let response = proxy
        .into_service()
        .oneshot(request(
            "PUT",
            "/components/flxc1000/genericservice?x=1",
            b"\x22\x10",
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), 202);
    assert_eq!(
        response.headers()["location"],
        "http://localhost:20002/vehicle/v15/x/1"
    );
    assert_eq!(
        response.headers()["content-type"],
        "application/octet-stream"
    );
    assert!(!response.headers().contains_key("keep-alive"));
    assert_eq!(response.headers()["x-upstream"], "cda");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"\x00\xffraw");

    let seen = seen.lock().unwrap().clone();
    let seen = seen.first().unwrap();
    assert_eq!(seen.method, http::Method::PUT);
    assert_eq!(
        seen.uri,
        "/vehicle/v15/components/flxc1000/genericservice?x=1"
    );
    assert_eq!(
        seen.host.as_deref(),
        url.authority().map(http::uri::Authority::as_str)
    );
    assert!(!seen.connection);
    assert_eq!(seen.authorization.as_deref(), Some("Bearer cda-token"));
    assert_eq!(seen.accept_encoding.as_deref(), Some("gzip, br"));
    assert_eq!(&seen.body[..], b"\x22\x10");
}

fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn zlib(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// `{"a":1}` as Brotli, by `brotli -c`.
const BROTLI: &[u8] = &[
    0x0f, 0x03, 0x80, 0x7b, 0x22, 0x61, 0x22, 0x3a, 0x31, 0x7d, 0x03,
];

fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
    pairs
        .iter()
        .map(|(name, value)| {
            (
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            )
        })
        .collect()
}

#[test]
fn upstreams_may_only_use_codings_the_proxy_decodes() {
    for (client, upstream) in [
        (None, "identity"),
        (Some("zstd"), "identity"),
        (Some("*"), "identity"),
        (Some("gzip, br;q=0.5, zstd, *;q=0.1"), "gzip, br;q=0.5"),
        (Some("identity;q=0, GZIP"), "identity;q=0, GZIP"),
        (Some("deflate , x-gzip"), "deflate, x-gzip"),
    ] {
        let headers = client.map_or_else(HeaderMap::new, |client| {
            headers(&[("accept-encoding", client)])
        });
        assert_eq!(decodable(&headers), upstream, "{client:?}");
    }
}

#[test]
fn decodes_the_codings_in_the_order_they_were_applied() {
    let json = br#"{"a":1}"#;
    let deflate_then_gzip = gzip(&zlib(json));
    for (coding, body) in [
        ("gzip", gzip(json)),
        ("x-gzip", gzip(json)),
        ("deflate", zlib(json)),
        ("br", BROTLI.to_vec()),
        ("deflate, gzip", deflate_then_gzip),
        ("identity", json.to_vec()),
    ] {
        let headers =
            HeaderMap::from_iter([(header::CONTENT_ENCODING, HeaderValue::from_static(coding))]);
        let decoded = decode(&headers, &body, JSON_LIMIT);
        assert_eq!(decoded.as_deref(), Some(&json[..]), "{coding}");
    }
}

#[test]
fn an_unknown_coding_or_a_broken_body_does_not_decode() {
    let unknown = headers(&[("content-encoding", "zstd")]);
    assert_eq!(decode(&unknown, b"x", JSON_LIMIT), None);
    let gzip = headers(&[("content-encoding", "gzip")]);
    assert_eq!(decode(&gzip, b"not gzip", JSON_LIMIT), None);
}

/// The response of the proxy to a GET of a client of the gateway, whose
/// upstream answers with `answer`, and what the upstream saw.
async fn through_the_gateway(
    answer: impl Fn() -> Response<Full<Bytes>> + Clone + Send + Sync + 'static,
) -> (Response<Body>, Seen) {
    let (url, seen) = mock_upstream(answer).await;
    let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();
    let mut request = request("GET", "/components", b"");
    request
        .extensions_mut()
        .insert(ServerUri::new("http://gw/sovd/v1"));
    let response = proxy.into_service().oneshot(request).await.unwrap();
    let seen = seen.lock().unwrap().first().cloned().unwrap();
    (response, seen)
}

#[tokio::test]
async fn a_compressed_json_body_reaches_the_client_decoded_and_rewritten() {
    let (response, seen) = through_the_gateway(|| {
        let json = br#"{"href":"http://cda/vehicle/v15/components/ecu"}"#;
        Response::builder()
            .header("content-type", "application/json")
            .header("content-encoding", "gzip")
            .header("content-length", gzip(json).len())
            .body(Full::new(Bytes::from(gzip(json))))
            .unwrap()
    })
    .await;

    assert_eq!(seen.accept_encoding.as_deref(), Some("gzip, br"));
    assert_eq!(response.status(), 200);
    assert!(!response.headers().contains_key("content-encoding"));
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], br#"{"href":"http://gw/sovd/v1/components/ecu"}"#);
}

#[test]
fn links_in_json_are_matched_decoded() {
    let proxy = proxy("http://cda:20002/vehicle/v15");
    let at_server = |json: &str| {
        proxy
            .json_at_server(json.as_bytes(), "http://gw/sovd/v1", false)
            .map(|body| String::from_utf8(body.to_vec()).unwrap())
    };

    for (json, expected) in [
        (
            r#"{"href":"http:\/\/cda\/vehicle\/v15\/components\/ecu\/faults"}"#,
            r#"{"href":"http://gw/sovd/v1/components/ecu/faults"}"#,
        ),
        (
            r#"{"href":"\u0068ttp:\u002f\u002fcda\u002fvehicle\u002fv15\u002fx"}"#,
            r#"{"href":"http://gw/sovd/v1/x"}"#,
        ),
        (
            r#"{"\u0068ref":"\/vehicle\/v15\/x"}"#,
            r#"{"\u0068ref":"/sovd/v1/x"}"#,
        ),
        (
            r#"{"z":1, "/vehicle/v15/x":"/vehicle/v15/x", "data" : "/vehicle/v15/data"}"#,
            r#"{"z":1, "/vehicle/v15/x":"/vehicle/v15/x", "data" : "/sovd/v1/data"}"#,
        ),
        (
            r#"{"message":"say \"http://cda/vehicle/v15/x\"", "href":"/vehicle/v15/y"}"#,
            r#"{"message":"say \"http://cda/vehicle/v15/x\"", "href":"/sovd/v1/y"}"#,
        ),
        (
            r#"{"items":[{"id":"x","href":"/vehicle/v15/x"}],"faults":"/vehicle/v15/f"}"#,
            r#"{"items":[{"id":"x","href":"/sovd/v1/x"}],"faults":"/sovd/v1/f"}"#,
        ),
        (
            r#"{"status":"ready","start":["/vehicle/v15/s", 1, "/other"]}"#,
            r#"{"status":"ready","start":["/sovd/v1/s", 1, "/other"]}"#,
        ),
    ] {
        assert_eq!(at_server(json).as_deref(), Some(expected), "{json}");
    }
    for json in [
        r#"{ "a" : 1.10, "/vehicle/v15" : 1 }"#,
        // no JSON, as an upstream may answer anyway, has no members
        r#"{"href":"http://cda/vehicle/v15/x""#,
        "\"/vehicle/v15/x\"",
        r#"["/vehicle/v15/x"]"#,
    ] {
        assert_eq!(at_server(json), None, "{json}");
    }
}

#[test]
fn data_values_stay_as_the_upstream_wrote_them() {
    let proxy = proxy("http://cda:20002/vehicle/v15");
    let server = "http://gw/sovd/v1";

    for json in [
        r#"{"id":"path","data":{"href":"/vehicle/v15/x","v":["/vehicle/v15/y"]}}"#,
        r#"{"id":"paths","data":["/vehicle/v15/x"]}"#,
        r#"{"id":"text","data":"see /vehicle/v15/x"}"#,
        r#"{"id":"vin","value":"http://cda/vehicle/v15/x","name":"/vehicle/v15"}"#,
        r#"{"parameters":{"href":"x","target":"/vehicle/v15/x"}}"#,
        r#"{"error_code":"vendor-specific","message":"Not found: /vehicle/v15/x"}"#,
    ] {
        assert_eq!(
            proxy.json_at_server(json.as_bytes(), server, false),
            None,
            "{json}"
        );
        assert_eq!(
            proxy.json_at_server(json.as_bytes(), server, true),
            None,
            "{json}"
        );
    }

    // A data value is a string of `data` too, but only where it is one.
    let read_value = r#"{"id":"link","data":"/vehicle/v15/x"}"#;
    assert_eq!(
        proxy.json_at_server(read_value.as_bytes(), server, true),
        None
    );
    assert_eq!(
        proxy
            .json_at_server(read_value.as_bytes(), server, false)
            .as_deref(),
        Some(&br#"{"id":"link","data":"/sovd/v1/x"}"#[..])
    );
}

#[test]
fn data_values_answer_requests_below_their_collections() {
    for path in [
        "/data/vin",
        "/components/ecu/data/vin",
        "/components/ecu/data-lists/l",
        "/apps/a/configurations/c",
        "/areas/a/subareas/b/data/x",
    ] {
        assert!(holds_values(path), "{path}");
    }
    for path in [
        "/",
        "/components/ecu",
        "/components/data",
        "/components/data/faults",
        "/apps/a/operations/data",
    ] {
        assert!(!holds_values(path), "{path}");
    }
}

#[test]
fn framing_and_connection_headers_stay_with_their_hop() {
    let mut headers = headers(&[
        ("transfer-encoding", "chunked"),
        ("connection", "x-hop"),
        ("x-hop", "1"),
        ("content-type", "application/json"),
    ]);

    strip_hop_by_hop_headers(&mut headers);

    let left: Vec<_> = headers.keys().map(HeaderName::as_str).collect();
    assert_eq!(left, ["content-type"]);
}

#[test]
fn only_the_strings_with_a_reference_change() {
    let proxy = proxy("http://cda:20002/vehicle/v15");
    let json = concat!(
        r#"{ "n" : 1.10, "big":123456789012345678901234567890, "e":1e2,"#,
        r#" "href":"/vehicle/v15/x", "href":"/vehicle/v15/y", "s":"\u00e9" }"#,
    );
    let expected = concat!(
        r#"{ "n" : 1.10, "big":123456789012345678901234567890, "e":1e2,"#,
        r#" "href":"/sovd/v1/x", "href":"/sovd/v1/y", "s":"\u00e9" }"#,
    );

    let rewritten = proxy.json_at_server(json.as_bytes(), "http://gw/sovd/v1", false);

    assert_eq!(rewritten.as_deref(), Some(expected.as_bytes()));
}

#[test]
fn finds_the_links_of_json() {
    let json = concat!(
        r#"{"a" : "x\"y", "href":"h\\", "start":["s", {"href":"t"}, ["u"]],"#,
        r#" "d":{"entity":"e", "x":"f"}, "data":{"href":"g"}, "items":[{"data":"i"}]}"#,
    );

    let links: Vec<_> = link_strings(json.as_bytes(), false)
        .into_iter()
        .map(|range| json.get(range).unwrap())
        .collect();

    assert_eq!(links, [r#""h\\""#, r#""s""#, r#""t""#, r#""e""#, r#""i""#]);
    let values = link_strings(json.as_bytes(), true).len();
    assert_eq!(values, 4);
}

#[tokio::test]
async fn other_bodies_stay_compressed() {
    let (response, _) = through_the_gateway(|| {
        Response::builder()
            .header("content-type", "application/octet-stream")
            .header("content-encoding", "gzip")
            .body(Full::new(Bytes::from(gzip(b"\x00\xff"))))
            .unwrap()
    })
    .await;

    assert_eq!(response.headers()["content-encoding"], "gzip");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], &gzip(b"\x00\xff")[..]);
}

#[tokio::test]
async fn non_json_bodies_are_not_buffered() {
    let proxy = proxy("http://cda:20002/vehicle/v15");
    let (send, receive) = tokio::sync::oneshot::channel();
    let stream = futures::stream::once(async move {
        let data = receive.await.unwrap();
        Ok::<_, Infallible>(http_body::Frame::data(data))
    });
    let response = Response::builder()
        .header("content-type", "application/octet-stream")
        .header("content-encoding", "gzip")
        .header("location", "http://cda/vehicle/v15/x")
        .body(Body::new(http_body_util::StreamBody::new(stream)))
        .unwrap();
    let (parts, body) = response.into_parts();

    // The body has not produced a frame yet, but the headers must be ready.
    let response = tokio::time::timeout(
        Duration::from_secs(1),
        proxy.point_at(Some("http://gw/sovd/v1"), false, parts, body),
    )
    .await
    .unwrap();
    assert_eq!(response.headers()["content-encoding"], "gzip");
    assert_eq!(response.headers()["location"], "http://gw/sovd/v1/x");
    send.send(Bytes::from_static(b"\x00\xffraw")).unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body, Bytes::from_static(b"\x00\xffraw"));
}

#[tokio::test]
async fn head_and_not_modified_keep_the_representation_headers() {
    let proxy = proxy("http://cda:20002/vehicle/v15");
    for status in [StatusCode::OK, StatusCode::NOT_MODIFIED] {
        // Hyper delivers an empty body for both HEAD and 304. Test the
        // headers here: the mock's Hyper server strips Content-Length on 304.
        let response = Response::builder()
            .status(status)
            .header("content-type", "application/json")
            .header("content-encoding", "gzip")
            .header("content-length", 123)
            .body(Body::new(Full::new(Bytes::new())))
            .unwrap();
        let (parts, body) = response.into_parts();
        let response = proxy
            .point_at(Some("http://gw/sovd/v1"), false, parts, body)
            .await;

        assert_eq!(response.status(), status);
        assert_eq!(response.headers()["content-encoding"], "gzip");
        assert_eq!(response.headers()["content-length"], "123");
        assert!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn compressed_json_is_decoded_without_a_server_uri() {
    let json = br#"{"href":"http://cda/vehicle/v15/x"}"#;
    let (url, _) = mock_upstream(move || {
        Response::builder()
            .header("content-type", "application/problem+json")
            .header("content-encoding", "gzip")
            .header("content-length", gzip(json).len())
            .body(Full::new(Bytes::from(gzip(json))))
            .unwrap()
    })
    .await;
    let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();

    let response = proxy
        .into_service()
        .oneshot(request("GET", "/components", b""))
        .await
        .unwrap();

    assert!(!response.headers().contains_key("content-encoding"));
    assert!(!response.headers().contains_key("content-length"));
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body, Bytes::from_static(json));
}

#[test]
fn a_decoded_body_larger_than_the_json_limit_is_rejected() {
    let body = vec![b' '; JSON_LIMIT.saturating_add(1)];
    let encoded = gzip(&body);
    let headers = headers(&[("content-encoding", "gzip")]);

    assert_eq!(decode(&headers, &encoded, JSON_LIMIT), None);
}

#[tokio::test]
async fn a_json_body_larger_than_the_wire_limit_answers_bad_gateway() {
    let proxy = proxy("http://cda:20002/vehicle/v15");
    let response = Response::builder()
        .header("content-type", "application/json")
        .body(Body::new(Full::new(Bytes::from(vec![
            b' ';
            JSON_LIMIT
                .saturating_add(
                    1
                )
        ]))))
        .unwrap();
    let (parts, body) = response.into_parts();

    let response = proxy
        .point_at(Some("http://gw/sovd/v1"), false, parts, body)
        .await;

    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn a_lowered_json_limit_applies_as_sent_and_decoded() {
    let json = [b' '; 1000];
    let compressed = gzip(&json);
    assert!(compressed.len() < 100);
    for limit in [compressed.len().saturating_sub(1), 100] {
        let proxy = proxy("http://cda:20002/vehicle/v15").json_limit(limit);
        let response = Response::builder()
            .header("content-type", "application/json")
            .header("content-encoding", "gzip")
            .body(Body::new(Full::new(Bytes::from(compressed.clone()))))
            .unwrap();
        let (parts, body) = response.into_parts();

        let response = proxy.point_at(None, false, parts, body).await;

        assert_eq!(response.status(), StatusCode::BAD_GATEWAY, "{limit}");
    }
}

#[tokio::test]
async fn a_json_body_that_does_not_decode_answers_bad_gateway() {
    let (response, _) = through_the_gateway(|| {
        Response::builder()
            .header("content-type", "application/json")
            .header("content-encoding", "gzip")
            .body(Full::new(Bytes::from_static(b"{}")))
            .unwrap()
    })
    .await;

    assert_eq!(response.status(), 502);
}

#[tokio::test]
async fn an_unreachable_cda_answers_bad_gateway() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let url: Uri = format!("http://{addr}/vehicle/v15").parse().unwrap();
    let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();

    let response = proxy
        .into_service()
        .oneshot(request("GET", "/locks", b""))
        .await
        .unwrap();

    assert_eq!(response.status(), 502);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error_code"], "vendor-specific");
    assert_eq!(json["vendor_code"], "upstream-unreachable");
}

#[tokio::test]
async fn an_upstream_without_a_response_head_in_time_answers_gateway_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // Accepts and reads, but never answers.
    let hanging = tokio::spawn(async move {
        let mut connections = Vec::new();
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            connections.push(stream);
        }
    });
    let url: Uri = format!("http://{addr}/vehicle/v15").parse().unwrap();
    let proxy = UpstreamProxy::new(&url, Duration::from_secs(1))
        .unwrap()
        .request_timeout(Some(Duration::from_millis(100)));

    let response = tokio::time::timeout(
        Duration::from_secs(5),
        proxy.into_service().oneshot(request("GET", "/locks", b"")),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error_code"], "vendor-specific");
    assert_eq!(json["vendor_code"], "upstream-timeout");
    hanging.abort();
}

#[tokio::test]
async fn the_request_timeout_ends_with_the_response_head() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = hyper::service::service_fn(|_: Request<hyper::body::Incoming>| async {
        let events = futures::stream::unfold(0, |sent| async move {
            if sent == 3 {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            let event = Bytes::from(format!("data: {sent}\n\n"));
            Some((Ok::<_, Infallible>(http_body::Frame::data(event)), sent + 1))
        });
        Ok::<_, Infallible>(
            Response::builder()
                .header("content-type", "text/event-stream")
                .body(http_body_util::StreamBody::new(events))
                .unwrap(),
        )
    });
    let upstream = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        hyper::server::conn::http1::Builder::new()
            .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
            .await
            .ok();
    });
    let url: Uri = format!("http://{addr}/vehicle/v15").parse().unwrap();
    let proxy = UpstreamProxy::new(&url, Duration::from_secs(1))
        .unwrap()
        .request_timeout(Some(Duration::from_millis(150)));

    let response = proxy
        .into_service()
        .oneshot(request("GET", "/components/ecu/x-events", b""))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        body,
        Bytes::from_static(b"data: 0\n\ndata: 1\n\ndata: 2\n\n")
    );
    upstream.abort();
}

#[test]
fn the_target_joins_the_base_and_the_relative_uri() {
    let url: Uri = "http://cda:20002/vehicle/v15/".parse().unwrap();
    let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();
    for (relative, target) in [
        (
            "/components/flxc1000/faults",
            "http://cda:20002/vehicle/v15/components/flxc1000/faults",
        ),
        ("/locks?x=1", "http://cda:20002/vehicle/v15/locks?x=1"),
        ("/", "http://cda:20002/vehicle/v15"),
        ("/?x=1", "http://cda:20002/vehicle/v15?x=1"),
        ("/components/", "http://cda:20002/vehicle/v15/components"),
    ] {
        let relative: Uri = relative.parse().unwrap();
        assert_eq!(
            proxy.target(&relative).unwrap(),
            target.parse::<Uri>().unwrap()
        );
    }

    let url: Uri = "http://cda:20002".parse().unwrap();
    let proxy = UpstreamProxy::new(&url, Duration::from_secs(1)).unwrap();
    let root = proxy.target(&"/".parse().unwrap()).unwrap();
    assert_eq!(root, "http://cda:20002/".parse::<Uri>().unwrap());
}
