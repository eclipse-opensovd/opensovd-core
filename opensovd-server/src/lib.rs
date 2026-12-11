// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

#![doc = include_str!("../README.md")]

mod auth;
mod body;
mod connect_info;
mod routes;
mod schema;
mod server;
#[cfg(feature = "tls")]
mod tls;
mod upstream_config;

pub use ::http::request::Parts;
pub use auth::{Access, Auth, AuthError, Authenticated, Authenticator, Authorizer, Principal};
pub use axum::routing::MethodRouter;
pub use body::Body;
#[cfg(unix)]
pub use connect_info::UdsConnectInfo;
pub use connect_info::{ConnectInfo, TcpConnectInfo};
pub use opensovd_core::{DataProvider, Topology, Updates};
pub use opensovd_models::version::VendorInfo;
pub use routes::{api_request_uri, api_uri, encode_path_segment};
pub use schema::JsonSchema;
pub use server::{BuilderError, Listener, Server, ServerBuilder};
pub use upstream_config::{UpstreamEntry, UpstreamFile, UpstreamFileError};
