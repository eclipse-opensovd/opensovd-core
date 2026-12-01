// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Status resource endpoints.
//!
//! Provides routes below the path of an entity, `{entity_path}`:
//! - GET /{entity_path}/status - Read the status of the entity
//! - PUT /{entity_path}/status/{start,restart,force-restart,shutdown,force-shutdown}
//!   - Ask the entity to change its status
//!
//! A change answers 202 with an empty body, and a `Location` header naming
//! `/{entity_path}/status`.

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header::LOCATION, request::Parts};
use axum::routing::{get, put};
use opensovd_core::{StatusAction, StatusEntity, StatusError, StatusProvider, Topology};
use opensovd_models::status::EntityStatusResponse;
use serde_json::Value;

use super::discovery::encode_path;
use super::error::{Error, Result};
use crate::routes::entity::Entity;
use crate::routes::extract::Json;

async fn perform(
    action: StatusAction,
    provider: &dyn StatusProvider,
    parameters: Option<Value>,
) -> Result<()> {
    match action {
        StatusAction::Start => provider.status_start(parameters).await,
        StatusAction::Restart => provider.status_restart(parameters).await,
        StatusAction::ForceRestart => provider.status_force_restart(parameters).await,
        StatusAction::Shutdown => provider.status_shutdown(parameters).await,
        StatusAction::ForceShutdown => provider.status_force_shutdown(parameters).await,
    }
    .map_err(Error::from)
}

/// The URL of the entity's status, which the change routes are nested below.
fn status_uri(parts: &Parts, entity: &Entity) -> String {
    format!(
        "{}/{}/status",
        super::versioned_uri(parts),
        encode_path(entity.path())
    )
}

async fn get_status(
    State(topology): State<Topology>,
    entity: Entity,
    parts: Parts,
) -> Result<Json<EntityStatusResponse>> {
    let provider = entity.status_provider(&topology.read().await)?;

    let status = match provider.status_get().await? {
        StatusEntity::Ready => opensovd_models::status::StatusEntity::Ready,
        StatusEntity::NotReady => opensovd_models::status::StatusEntity::NotReady,
    };

    let supported = provider.status_supports().await?;

    let status_uri = status_uri(&parts, &entity);
    let link = |action: &str, supported: bool| {
        if supported {
            Some(format!("{status_uri}/{action}").into())
        } else {
            None
        }
    };
    Ok(Json(EntityStatusResponse {
        status,
        start: link("start", supported.contains(&StatusAction::Start)),
        restart: link("restart", supported.contains(&StatusAction::Restart)),
        shutdown: link("shutdown", supported.contains(&StatusAction::Shutdown)),
        force_shutdown: link(
            "force-shutdown",
            supported.contains(&StatusAction::ForceShutdown),
        ),
        force_restart: link(
            "force-restart",
            supported.contains(&StatusAction::ForceRestart),
        ),
    }))
}

/// Asks the entity's provider to `action`, with the JSON body if there is
/// one as its parameters. Answers 202 pointing at the entity's status.
async fn change_status(
    action: StatusAction,
    topology: Topology,
    entity: Entity,
    parts: Parts,
    parameters: Option<Json<Value>>,
) -> Result<(StatusCode, HeaderMap)> {
    let provider = entity.status_provider(&topology.read().await)?;
    perform(
        action,
        provider.as_ref(),
        parameters.map(|Json(value)| value),
    )
    .await?;

    let location = HeaderValue::from_str(&status_uri(&parts, &entity))
        .map_err(|e| StatusError::Internal(e.to_string()))?;
    let mut headers = HeaderMap::new();
    headers.insert(LOCATION, location);
    Ok((StatusCode::ACCEPTED, headers))
}

async fn start(
    State(topology): State<Topology>,
    entity: Entity,
    parts: Parts,
    parameters: Option<Json<Value>>,
) -> Result<(StatusCode, HeaderMap)> {
    change_status(StatusAction::Start, topology, entity, parts, parameters).await
}

async fn restart(
    State(topology): State<Topology>,
    entity: Entity,
    parts: Parts,
    parameters: Option<Json<Value>>,
) -> Result<(StatusCode, HeaderMap)> {
    change_status(StatusAction::Restart, topology, entity, parts, parameters).await
}

async fn force_restart(
    State(topology): State<Topology>,
    entity: Entity,
    parts: Parts,
    parameters: Option<Json<Value>>,
) -> Result<(StatusCode, HeaderMap)> {
    change_status(
        StatusAction::ForceRestart,
        topology,
        entity,
        parts,
        parameters,
    )
    .await
}

async fn shutdown(
    State(topology): State<Topology>,
    entity: Entity,
    parts: Parts,
    parameters: Option<Json<Value>>,
) -> Result<(StatusCode, HeaderMap)> {
    change_status(StatusAction::Shutdown, topology, entity, parts, parameters).await
}

async fn force_shutdown(
    State(topology): State<Topology>,
    entity: Entity,
    parts: Parts,
    parameters: Option<Json<Value>>,
) -> Result<(StatusCode, HeaderMap)> {
    change_status(
        StatusAction::ForceShutdown,
        topology,
        entity,
        parts,
        parameters,
    )
    .await
}

/// Starting, restarting and shutting down an entity.
pub(super) fn routes() -> Router<Topology> {
    Router::new()
        .route("/status", get(get_status))
        .route("/status/start", put(start))
        .route("/status/restart", put(restart))
        .route("/status/force-restart", put(force_restart))
        .route("/status/shutdown", put(shutdown))
        .route("/status/force-shutdown", put(force_shutdown))
}
