// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;

use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use opensovd_core::{Component, StatusEntity, StatusError, StatusProvider, StatusResult, Topology};
use serde_json::{Value, json};

/// Starts and restarts, unless the parameters ask for a failure.
struct Provider;

#[async_trait::async_trait]
impl StatusProvider for Provider {
    async fn status_supports(&self) -> StatusResult<BTreeSet<opensovd_core::StatusAction>> {
        Ok(BTreeSet::from([
            opensovd_core::StatusAction::Start,
            opensovd_core::StatusAction::Restart,
        ]))
    }

    async fn status_get(&self) -> StatusResult<StatusEntity> {
        Ok(StatusEntity::Ready)
    }

    async fn status_start(&self, _parameters: Option<Value>) -> StatusResult<()> {
        Ok(())
    }

    async fn status_restart(&self, parameters: Option<Value>) -> StatusResult<()> {
        match parameters.as_ref().and_then(|p| p["fail"].as_str()) {
            Some("precondition") => Err(StatusError::PreconditionNotFulfilled),
            Some("internal") => Err(StatusError::Internal("secret detail".into())),
            _ => Ok(()),
        }
    }
}

async fn server() -> common::TestServer {
    let topology = Topology::new();
    topology
        .write()
        .await
        .add_component(Component::new("ecu", "ECU").with_status_provider(Provider));
    common::TestServer::builder()
        .topology(topology)
        .build()
        .await
}

async fn put(
    server: &common::TestServer,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Option<String>, Vec<u8>) {
    let builder = Request::builder().method(Method::PUT).uri(server.url(path));
    let response = if let Some(body) = body {
        let request = builder
            .header("Content-Type", "application/json")
            .body(Full::<bytes::Bytes>::from(body.to_string()))
            .unwrap();
        common::client().request(request).await.unwrap()
    } else {
        let request = builder.body(Empty::<bytes::Bytes>::new()).unwrap();
        common::client().request(request).await.unwrap()
    };

    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .map(|l| l.to_str().unwrap().to_owned());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, location, body.to_vec())
}

#[tokio::test]
async fn status_links_to_each_change() {
    let server = server().await;
    let (status, json) = common::send(&server, Method::GET, "/sovd/v1/components/ecu/status").await;
    assert_eq!(status, 200);
    let base = format!("http://{}/sovd/v1/components/ecu/status", server.addr);
    assert_eq!(json["status"], "ready");

    for (field, action) in [
        ("start", Some("start")),
        ("restart", Some("restart")),
        ("shutdown", None),
        ("force-shutdown", None),
        ("force-restart", None),
    ] {
        assert_eq!(
            json.get(field).and_then(|s| s.as_str()),
            action.map(|a| format!("{base}/{a}")).as_deref(),
            "{field}"
        );
    }
}

#[tokio::test]
async fn a_change_is_accepted_and_points_at_the_status() {
    let server = server().await;
    let status = format!("http://{}/sovd/v1/components/ecu/status", server.addr);

    for body in [None, Some(json!({"delay": 1}))] {
        let (code, location, response) =
            put(&server, "/sovd/v1/components/ecu/status/restart", body).await;
        assert_eq!(code, 202);
        assert_eq!(location.as_deref(), Some(status.as_str()));
        assert_eq!(response, [] as [u8; 0]);
    }
}

#[tokio::test]
async fn provider_errors_answer_their_status() {
    let server = server().await;

    let (code, _, body) = put(
        &server,
        "/sovd/v1/components/ecu/status/restart",
        Some(json!({"fail": "precondition"})),
    )
    .await;
    assert_eq!(code, 409);
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error_code"], "precondition-not-fulfilled");

    let (code, _, body) = put(
        &server,
        "/sovd/v1/components/ecu/status/restart",
        Some(json!({"fail": "internal"})),
    )
    .await;
    assert_eq!(code, 500);
    assert!(!String::from_utf8(body).unwrap().contains("secret detail"));

    let (code, _, _) = put(&server, "/sovd/v1/components/ecu/status/shutdown", None).await;
    assert_eq!(code, 501);
}
