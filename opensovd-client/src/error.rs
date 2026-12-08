// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

use opensovd_models::ErrorDetails;

/// Client error type.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// No advertised SOVD instance matched the selection.
    #[error("no matching SOVD version")]
    NoMatchingVersion,

    /// Server returned a non-success status code.
    #[error("server error {status}: {details:?}")]
    ApiError {
        /// HTTP status code.
        status: http::StatusCode,
        /// Parsed SOVD error details, if available.
        details: Option<ErrorDetails>,
    },

    /// HTTP request construction error.
    #[error("http error: {0}")]
    Http(#[from] http::Error),

    /// Hyper protocol error.
    #[error("hyper error: {0}")]
    Hyper(#[from] hyper::Error),

    /// Service error (transport, timeout, middleware).
    #[error("service error: {source}")]
    Service {
        /// The underlying error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// Request timed out before receiving a full response.
    #[error("request timed out after {0:?}")]
    Timeout(std::time::Duration),

    /// JSON serialization/deserialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// Invalid URI.
    #[error("invalid uri: {0}")]
    InvalidUri(#[from] http::uri::InvalidUri),

    /// A link from the server is not a valid URI reference, or the client base URI it
    /// resolves against is not an absolute URI.
    ///
    /// Separate from [`Error::InvalidUri`] because `http::uri::InvalidUri` cannot be built
    /// from another parser's error.
    #[error("invalid link {href}: {source}")]
    InvalidLink {
        /// The link as the server sent it, without its fragment.
        href: String,
        /// Why the link is invalid.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// A link from the server is a relative-path reference such as `areas/body`.
    ///
    /// Only absolute URIs and references starting with `/` are followed.
    #[error("unsupported relative-path link: {0}")]
    RelativePathLink(String),
}

/// A `Result` alias where the `Err` variant is [`Error`].
pub type Result<T> = std::result::Result<T, Error>;
