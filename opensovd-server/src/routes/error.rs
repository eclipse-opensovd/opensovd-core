// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Error response handling.
//!
//! Defines error types that convert to SOVD-compliant HTTP error responses.

use std::collections::HashMap;

use axum::{
    extract::path::ErrorKind,
    extract::rejection::{JsonRejection, PathRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use axum_extra::{extract::QueryRejection, typed_header::TypedHeaderRejection};
use opensovd_core::{BulkDataError, DataError, FaultError, LogError, UpdateError};
use opensovd_models::{ErrorCode, ErrorDetails, GenericError, JsonPointer};
use serde_json::json;

use super::extract::Json;

/// A `Result` alias where the `Err` variant is [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Handler error that converts to HTTP responses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The path of the entity, such as `components/ecu`.
    #[error("entity not found: {0}")]
    EntityNotFound(String),
    /// The request path below the API version, such as
    /// `components/ecu/unknown`.
    #[error("resource not found: {0}")]
    ResourceNotFound(String),
    /// The request path below the API version of a route that does not serve
    /// the method.
    #[error("method not allowed: {0}")]
    MethodNotAllowed(String),
    #[error(transparent)]
    Data(#[from] DataError),
    #[error(transparent)]
    Fault(#[from] FaultError),
    #[error(transparent)]
    BulkData(#[from] BulkDataError),
    #[error(transparent)]
    Log(#[from] LogError),
    #[error(transparent)]
    Update(#[from] UpdateError),
    #[error("{0}")]
    BadPath(#[from] PathRejection),
    #[error("{0}")]
    BadQuery(#[from] QueryRejection),
    #[error("{0}")]
    InvalidHeader(#[from] TypedHeaderRejection),
    #[error("{0}")]
    BadBody(#[from] JsonRejection),
}

/// A `DataError` naming the erroneous element of the request body.
fn data_error(path: impl Into<String>, message: impl Into<String>) -> ErrorDetails {
    opensovd_models::DataError {
        path: path.into().into(),
        error: Some(GenericError::new(ErrorCode::IncompleteRequest, message)),
    }
    .into()
}

/// The JSON pointer to the element of the request body that failed to
/// deserialize, or the whole body if it is unknown.
fn rejection_path(rejection: &JsonRejection) -> String {
    let mut source = std::error::Error::source(rejection);
    while let Some(error) = source {
        if let Some(error) = error.downcast_ref::<serde_path_to_error::Error<serde_json::Error>>() {
            return JsonPointer::from(error).0;
        }
        source = error.source();
    }
    String::new()
}

/// A malformed body names the erroneous element; other rejections keep
/// their status.
fn body_rejection(rejection: &JsonRejection) -> (StatusCode, ErrorDetails) {
    let message = rejection.body_text();
    match rejection {
        JsonRejection::JsonDataError(_) => (
            StatusCode::BAD_REQUEST,
            data_error(rejection_path(rejection), message),
        ),
        JsonRejection::JsonSyntaxError(_) => (StatusCode::BAD_REQUEST, data_error("", message)),
        _ => (
            rejection.status(),
            GenericError::new(ErrorCode::IncompleteRequest, message).into(),
        ),
    }
}

/// A `vendor-specific` error with `vendor_code`.
fn vendor(status: StatusCode, vendor_code: &str, message: String) -> (StatusCode, ErrorDetails) {
    (
        status,
        GenericError::with_vendor_code(vendor_code, message).into(),
    )
}

/// The message for a path that does not parse, naming a param that is not
/// UTF-8.
fn bad_path(rejection: &PathRejection) -> String {
    if let PathRejection::FailedToDeserializePathParams(e) = rejection
        && let ErrorKind::InvalidUtf8InPathParam { key } = e.kind()
    {
        return format!("Invalid UTF-8 in `{key}`");
    }
    "Bad request path".to_owned()
}

/// An internal error is logged and answered without its details.
fn internal(message: &str) -> GenericError {
    tracing::error!(target: "srv", error = %message, "Internal error");
    GenericError::new(ErrorCode::SovdServerFailure, "An internal error occurred")
}

/// The status and body answering a bulk-data error.
pub(super) fn bulk_data_error(e: &BulkDataError) -> (StatusCode, GenericError) {
    match e {
        BulkDataError::InvalidRequest(_) => (
            StatusCode::BAD_REQUEST,
            GenericError::new(ErrorCode::IncompleteRequest, e.to_string()),
        ),
        BulkDataError::NotFound(_) => (
            StatusCode::NOT_FOUND,
            GenericError::with_vendor_code("resource-not-found", e.to_string()),
        ),
        BulkDataError::DeletionFailed(_) => (
            StatusCode::CONFLICT,
            GenericError::with_vendor_code("unable-to-delete", e.to_string()),
        ),
        BulkDataError::Internal(message) => (StatusCode::INTERNAL_SERVER_ERROR, internal(message)),
    }
}

/// Provides a suitable HTTP response with a status code and error details for
/// an `UpdateError`.
fn update_error(e: &UpdateError) -> (StatusCode, ErrorDetails) {
    match e {
        UpdateError::ResponseFailed(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            GenericError::new(ErrorCode::ErrorResponse, e).into(),
        ),
        UpdateError::AutomatedUpdateNotSupported => (
            StatusCode::CONFLICT,
            GenericError::new(ErrorCode::UpdateAutomatedNotSupported, e.to_string()).into(),
        ),
        UpdateError::UpdateExecutionInProgress(id) => (
            StatusCode::CONFLICT,
            GenericError {
                error_code: ErrorCode::UpdateExecutionInProgress,
                message: e.to_string(),
                parameters: Some(HashMap::from([("id".to_string(), json!(id))])),
                vendor_code: None,
                translation_id: None,
            }
            .into(),
        ),
        UpdateError::UpdateProcessInProgress(id) => (
            StatusCode::CONFLICT,
            GenericError {
                error_code: ErrorCode::UpdateProcessInProgress,
                message: e.to_string(),
                parameters: Some(HashMap::from([("id".to_string(), json!(id))])),
                vendor_code: None,
                translation_id: None,
            }
            .into(),
        ),
        UpdateError::UpdatePreparationInProgress(id) => (
            StatusCode::CONFLICT,
            GenericError {
                error_code: ErrorCode::UpdatePreparationInProgress,
                message: e.to_string(),
                parameters: Some(HashMap::from([("id".to_string(), json!(id))])),
                vendor_code: None,
                translation_id: None,
            }
            .into(),
        ),
        UpdateError::UpdateProviderNotConfigured | UpdateError::IncompatibleModel => (
            StatusCode::INTERNAL_SERVER_ERROR,
            GenericError::new(ErrorCode::SovdServerMisconfigured, e.to_string()).into(),
        ),
        UpdateError::ProviderError(msg) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            GenericError::new(ErrorCode::ErrorResponse, msg).into(),
        ),
        UpdateError::UpdateIdConflict(_id) => {
            vendor(StatusCode::CONFLICT, "update-id-exists", e.to_string())
        }
        UpdateError::UpdateNotFound(id) => vendor(
            StatusCode::NOT_FOUND,
            "entity-not-found",
            format!("Entity not found: {id}"),
        ),
        UpdateError::MalformedUpdate => vendor(
            StatusCode::BAD_REQUEST,
            "invalid-update",
            "Invalid body format".into(),
        ),
        UpdateError::UnsupportedMediaType => vendor(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid-update",
            "Unsupported media type".into(),
        ),
        UpdateError::BodyOverflow => vendor(
            StatusCode::BAD_REQUEST,
            "body-size-overflow",
            "More data than expected has been received".into(),
        ),
        UpdateError::BodyTooLarge => vendor(
            StatusCode::BAD_REQUEST,
            "body-too-large",
            "The body is too large to be handled by the server".into(),
        ),
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, details): (_, ErrorDetails) = match &self {
            Self::EntityNotFound(id) => vendor(
                StatusCode::NOT_FOUND,
                "entity-not-found",
                format!("Entity not found: {id}"),
            ),
            Self::ResourceNotFound(resource) => vendor(
                StatusCode::NOT_FOUND,
                "resource-not-found",
                format!("Resource not found: {resource}"),
            ),
            Self::MethodNotAllowed(resource) => vendor(
                StatusCode::METHOD_NOT_ALLOWED,
                "method-not-allowed",
                format!("Method not allowed: {resource}"),
            ),
            Self::Data(e) => match e {
                DataError::NotFound(_) => provider_error(
                    StatusCode::NOT_FOUND,
                    e,
                    GenericError::with_vendor_code("resource-not-found", e.to_string()).into(),
                ),
                DataError::ReadOnly => {
                    return (
                        StatusCode::METHOD_NOT_ALLOWED,
                        [(header::ALLOW, "GET")],
                        Json(GenericError::with_vendor_code("read-only", e.to_string())),
                    )
                        .into_response();
                }
                DataError::WriteOnly => {
                    return (
                        StatusCode::METHOD_NOT_ALLOWED,
                        [(header::ALLOW, "PUT")],
                        Json(GenericError::with_vendor_code("write-only", e.to_string())),
                    )
                        .into_response();
                }
                DataError::InvalidValue { path, message } => provider_error(
                    StatusCode::BAD_REQUEST,
                    e,
                    data_error(format!("/data{path}"), message),
                ),
                DataError::Internal(message) => provider_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    e,
                    internal(message).into(),
                ),
            },
            Self::Fault(e) => match e {
                FaultError::NotFound(_) => provider_error(
                    StatusCode::NOT_FOUND,
                    e,
                    GenericError::with_vendor_code("resource-not-found", e.to_string()).into(),
                ),
                FaultError::NotSupported(_) => provider_error(
                    StatusCode::NOT_IMPLEMENTED,
                    e,
                    GenericError::with_vendor_code("not-implemented", e.to_string()).into(),
                ),
                FaultError::Internal(message) => provider_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    e,
                    internal(message).into(),
                ),
            },
            Self::BulkData(e) => {
                let (status, error) = bulk_data_error(e);
                provider_error(status, e, error.into())
            }
            Self::BadPath(rejection) => (
                StatusCode::BAD_REQUEST,
                GenericError::new(ErrorCode::IncompleteRequest, bad_path(rejection)).into(),
            ),
            Self::Log(e) => {
                let (status, error) = log_error(e);
                provider_error(status, e, error.into())
            }
            Self::BadQuery(_) => (
                StatusCode::BAD_REQUEST,
                GenericError::new(ErrorCode::IncompleteRequest, "Bad request").into(),
            ),
            Self::InvalidHeader(_) => (
                StatusCode::BAD_REQUEST,
                GenericError::new(ErrorCode::IncompleteRequest, "Bad request headers").into(),
            ),
            Self::BadBody(rejection) => body_rejection(rejection),
            Self::Update(e) => update_error(e),
        };
        (status, Json(details)).into_response()
    }
}

/// The status and body answering a log-provider error before common handling.
fn log_error(e: &LogError) -> (StatusCode, GenericError) {
    match e {
        LogError::InvalidRequest(_) => (
            StatusCode::BAD_REQUEST,
            GenericError::new(ErrorCode::IncompleteRequest, e.to_string()),
        ),
        LogError::NotFound(_) => (
            StatusCode::NOT_FOUND,
            GenericError::with_vendor_code("resource-not-found", e.to_string()),
        ),
        LogError::NotSupported(_) => (
            StatusCode::NOT_IMPLEMENTED,
            GenericError::new(ErrorCode::ErrorResponse, e.to_string()),
        ),
        LogError::Internal(message) => (StatusCode::INTERNAL_SERVER_ERROR, internal(message)),
    }
}

/// A provider error as an `error-response`; a 500 logs the details and hides them.
fn provider_error(
    status: StatusCode,
    error: &impl std::fmt::Display,
    details: ErrorDetails,
) -> (StatusCode, ErrorDetails) {
    if status == StatusCode::INTERNAL_SERVER_ERROR {
        tracing::error!(target: "srv", error = %error, "Internal error");
        (
            status,
            GenericError::new(ErrorCode::SovdServerFailure, "An internal error occurred").into(),
        )
    } else {
        (status, details)
    }
}

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt;

    use super::*;

    async fn json_body(response: Response) -> serde_json::Value {
        let body = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn test_error_entity_not_found() {
        let error = Error::EntityNotFound("components/test-component".into());
        let response = error.into_response();

        assert_eq!(response.status(), 404);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["vendor_code"], "entity-not-found");
        assert_eq!(
            json["message"],
            "Entity not found: components/test-component"
        );
    }

    #[tokio::test]
    async fn test_error_resource_not_found() {
        let error = Error::ResourceNotFound("components/ecu/unknown".into());
        let response = error.into_response();

        assert_eq!(response.status(), 404);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["vendor_code"], "resource-not-found");
        assert_eq!(
            json["message"],
            "Resource not found: components/ecu/unknown"
        );
    }

    #[tokio::test]
    async fn test_error_data_not_found() {
        let error = Error::Data(DataError::NotFound("voltage".into()));
        let response = error.into_response();

        assert_eq!(response.status(), 404);

        let json = json_body(response).await;
        assert_eq!(json["error_code"], "vendor-specific");
        assert_eq!(json["vendor_code"], "resource-not-found");
        assert!(json["message"].as_str().unwrap().contains("voltage"));
    }

    #[tokio::test]
    async fn test_error_fault_not_found() {
        let error = Error::Fault(FaultError::NotFound("P0001".into()));
        let response = error.into_response();

        assert_eq!(response.status(), 404);
        let json = json_body(response).await;
        assert_eq!(json["vendor_code"], "resource-not-found");
        assert_eq!(json["message"], "fault not found: P0001");
    }

    #[tokio::test]
    async fn test_error_fault_not_supported() {
        let error = Error::Fault(FaultError::NotSupported("deletion".into()));
        let response = error.into_response();

        assert_eq!(response.status(), 501);
        let json = json_body(response).await;
        assert_eq!(json["vendor_code"], "not-implemented");
        assert_eq!(
            json["message"],
            "fault provider does not support this operation: deletion"
        );
    }

    #[tokio::test]
    async fn test_error_data_read_only() {
        let error = Error::Data(DataError::ReadOnly);
        let response = error.into_response();

        assert_eq!(response.status(), 405);
        assert_eq!(response.headers()[header::ALLOW], "GET");

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error_code"], "vendor-specific");
        assert_eq!(json["vendor_code"], "read-only");
    }

    #[tokio::test]
    async fn test_error_data_write_only() {
        let error = Error::Data(DataError::WriteOnly);
        let response = error.into_response();

        assert_eq!(response.status(), 405);
        assert_eq!(response.headers()[header::ALLOW], "PUT");

        let json = json_body(response).await;
        assert_eq!(json["error_code"], "vendor-specific");
        assert_eq!(json["vendor_code"], "write-only");
    }

    #[tokio::test]
    async fn test_error_data_invalid_value() {
        let error = Error::Data(DataError::InvalidValue {
            path: "/level".into(),
            message: "expected u8".into(),
        });
        let response = error.into_response();

        assert_eq!(response.status(), 400);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["path"], "/data/level");
        assert_eq!(json["error"]["error_code"], "incomplete-request");
        assert_eq!(json["error"]["message"], "expected u8");
    }

    #[tokio::test]
    async fn test_error_data_internal() {
        let error = Error::Data(DataError::Internal("lock poisoned".into()));
        let response = error.into_response();

        assert_eq!(response.status(), 500);

        // Verify internal details are sanitized - client receives generic message
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error_code"], "sovd-server-failure");
        assert_eq!(json["message"], "An internal error occurred");
        // Ensure the actual error details are NOT leaked
        assert!(!json["message"].as_str().unwrap().contains("lock poisoned"));
    }

    #[tokio::test]
    async fn test_error_fault_internal() {
        let error = Error::Fault(FaultError::Internal("secret provider detail".into()));
        let response = error.into_response();

        assert_eq!(response.status(), 500);
        let json = json_body(response).await;
        assert_eq!(json["error_code"], "sovd-server-failure");
        assert_eq!(json["message"], "An internal error occurred");
        assert!(
            !json["message"]
                .as_str()
                .unwrap()
                .contains("secret provider detail")
        );
    }

    #[tokio::test]
    async fn test_error_bulk_data_invalid_request() {
        let error = Error::BulkData(BulkDataError::InvalidRequest("no file content".into()));
        let response = error.into_response();

        assert_eq!(response.status(), 400);

        let json = json_body(response).await;
        assert_eq!(json["error_code"], "incomplete-request");
        assert!(
            json["message"]
                .as_str()
                .unwrap()
                .contains("no file content")
        );
    }

    #[tokio::test]
    async fn test_error_bulk_data_not_found() {
        let error = Error::BulkData(BulkDataError::NotFound("log.txt".into()));
        let response = error.into_response();

        assert_eq!(response.status(), 404);

        let json = json_body(response).await;
        assert_eq!(json["error_code"], "vendor-specific");
        assert_eq!(json["vendor_code"], "resource-not-found");
    }

    #[tokio::test]
    async fn test_error_bulk_data_deletion_failed() {
        let error = Error::BulkData(BulkDataError::DeletionFailed("in use".into()));
        let response = error.into_response();

        assert_eq!(response.status(), 409);

        let json = json_body(response).await;
        assert_eq!(json["error_code"], "vendor-specific");
        assert_eq!(json["vendor_code"], "unable-to-delete");
    }

    #[tokio::test]
    async fn test_error_bulk_data_internal() {
        let error = Error::BulkData(BulkDataError::Internal("disk full".into()));
        let response = error.into_response();

        assert_eq!(response.status(), 500);

        let json = json_body(response).await;
        assert_eq!(json["error_code"], "sovd-server-failure");
        assert_eq!(json["message"], "An internal error occurred");
    }

    #[tokio::test]
    async fn test_error_from_data_error() {
        let data_error = DataError::NotFound("voltage".into());
        let error: Error = data_error.into();
        let response = error.into_response();

        assert_eq!(response.status(), 404);
    }

    #[tokio::test]
    async fn test_error_bad_query() {
        use axum::{Router, body::Body, http::Request, routing::get};
        use serde::Deserialize;
        use tower::ServiceExt;

        use crate::routes::extract::Query;

        #[derive(Deserialize)]
        struct TestQuery {
            #[expect(dead_code)]
            flag: bool,
        }

        async fn handler(Query(_q): Query<TestQuery>) -> &'static str {
            "ok"
        }

        let app = Router::new().route("/test", get(handler));

        let request = Request::builder()
            .uri("/test?flag=not_a_bool")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), 400);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error_code"], "incomplete-request");
        assert_eq!(json["message"], "Bad request");
    }

    async fn put_body(
        content_type: Option<&'static str>,
        body: &'static str,
    ) -> (StatusCode, serde_json::Value) {
        use axum::{Router, body::Body, http::Request, routing::put};
        use opensovd_models::data::WriteRequest;
        use tower::ServiceExt;

        async fn handler(Json(_body): Json<WriteRequest>) -> StatusCode {
            StatusCode::NO_CONTENT
        }

        let app = Router::new().route("/test", put(handler));
        let mut request = Request::builder().method("PUT").uri("/test");
        if let Some(content_type) = content_type {
            request = request.header("content-type", content_type);
        }
        let request = request.body(Body::from(body)).unwrap();
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn test_error_body_missing_data() {
        let (status, json) = put_body(Some("application/json"), r#"{"value": 42}"#).await;
        assert_eq!(status, 400);
        assert_eq!(json["path"], "/data");
        assert_eq!(json["error"]["error_code"], "incomplete-request");
    }

    #[tokio::test]
    async fn test_error_body_wrong_signature_type() {
        let (status, json) =
            put_body(Some("application/json"), r#"{"data": 1, "signature": 5}"#).await;
        assert_eq!(status, 400);
        assert_eq!(json["path"], "/signature");
    }

    #[tokio::test]
    async fn test_error_body_not_object() {
        let (status, json) = put_body(Some("application/json"), "[]").await;
        assert_eq!(status, 400);
        assert_eq!(json["path"], "");
    }

    #[tokio::test]
    async fn test_error_body_not_json() {
        let (status, json) = put_body(Some("application/json"), "{").await;
        assert_eq!(status, 400);
        assert_eq!(json["path"], "");
        assert_eq!(json["error"]["error_code"], "incomplete-request");
    }

    #[tokio::test]
    async fn test_error_body_missing_content_type() {
        let (status, json) = put_body(None, r#"{"data": 42}"#).await;
        assert_eq!(status, 415);
        assert_eq!(json["error_code"], "incomplete-request");
    }
}
