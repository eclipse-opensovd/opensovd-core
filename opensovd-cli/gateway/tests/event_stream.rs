// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! A `text/event-stream` response of an upstream passes through the gateway
//! as it comes: a client gets each event while the upstream still sends.

#![expect(clippy::unwrap_used)]

use std::ffi::OsStr;
use std::time::Duration;

use opensovd_core::Topology;
use opensovd_gateway::{Gateway, cli};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

/// How long a step of the test may take.
const STEP: Duration = Duration::from_secs(5);

/// Reads from `stream` into `read` until it holds `expected`.
async fn read_until(stream: &mut (impl AsyncRead + Unpin), read: &mut Vec<u8>, expected: &str) {
    let found = |read: &[u8]| String::from_utf8_lossy(read).contains(expected);
    tokio::time::timeout(STEP, async {
        while !found(read) {
            let mut chunk = [0; 1024];
            let length = stream.read(&mut chunk).await.unwrap();
            assert_ne!(length, 0, "closed before {expected:?}");
            read.extend_from_slice(chunk.get(..length).unwrap());
        }
    })
    .await
    .unwrap_or_else(|_| {
        let read = String::from_utf8_lossy(read);
        panic!("no {expected:?} in time, got {read:?}")
    });
}

/// An upstream that answers its one request with an event stream, sends the
/// first event, and the second and the end of the stream only once
/// `release` is sent.
async fn upstream(listener: TcpListener, release: oneshot::Receiver<()>) {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    read_until(&mut stream, &mut request, "\r\n\r\n").await;
    let request = String::from_utf8(request).unwrap();
    assert!(
        request.starts_with("GET /vehicle/v15/components/ecu/x-events HTTP/1.1\r\n"),
        "{request}"
    );
    let head = concat!(
        "HTTP/1.1 200 OK\r\n",
        "content-type: text/event-stream\r\n",
        "transfer-encoding: chunked\r\n",
        "\r\n",
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(b"9\r\ndata: 1\n\n\r\n").await.unwrap();
    stream.flush().await.unwrap();
    release.await.unwrap();
    stream
        .write_all(b"9\r\ndata: 2\n\n\r\n0\r\n\r\n")
        .await
        .unwrap();
    stream.flush().await.unwrap();
}

#[tokio::test]
async fn events_of_an_upstream_reach_the_client_unbuffered() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}/vehicle/v15", listener.local_addr().unwrap());
    let (release, released) = oneshot::channel();
    let upstream = tokio::spawn(upstream(listener, released));

    // The runner binds from its URL; reserve an ephemeral port until just before startup.
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reservation.local_addr().unwrap();
    let url = format!("http://{address}/sovd");
    let file = std::env::temp_dir().join(format!("{}-event-stream.toml", std::process::id()));
    std::fs::write(&file, format!("[[upstream]]\nurl = \"{upstream_url}\"\n")).unwrap();
    let options = cli::try_parse_from([
        OsStr::new("gateway"),
        OsStr::new("--url"),
        OsStr::new(&url),
        OsStr::new("--upstream-config"),
        file.as_os_str(),
    ])
    .unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    drop(reservation);
    let gateway = tokio::spawn(
        Gateway::new(options)
            .topology(Topology::default())
            .shutdown(async {
                let _ = stopped.await;
            })
            .run(),
    );
    let mut client = tokio::time::timeout(STEP, async {
        loop {
            if let Ok(stream) = TcpStream::connect(address).await {
                break stream;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("gateway started");
    std::fs::remove_file(&file).unwrap();

    let request = "GET /sovd/v1/components/ecu/x-events HTTP/1.1\r\nHost: localhost\r\n\r\n";
    client.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    read_until(&mut client, &mut response, "data: 1\n\n").await;
    let head = String::from_utf8_lossy(&response).to_lowercase();
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("content-type: text/event-stream"), "{head}");
    assert!(!head.contains("data: 2"), "{head}");

    release.send(()).unwrap();
    read_until(&mut client, &mut response, "data: 2\n\n").await;
    read_until(&mut client, &mut response, "\r\n0\r\n\r\n").await;

    upstream.await.unwrap();
    stop.send(()).unwrap();
    tokio::time::timeout(STEP, gateway)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
