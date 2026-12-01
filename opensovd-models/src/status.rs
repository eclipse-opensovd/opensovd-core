// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

use serde::{Deserialize, Serialize};

use crate::UriReference;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "jsonschema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum StatusEntity {
    Ready,
    NotReady,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "jsonschema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub struct EntityStatusResponse {
    pub status: StatusEntity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<UriReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart: Option<UriReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shutdown: Option<UriReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force_shutdown: Option<UriReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force_restart: Option<UriReference>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "jsonschema", derive(schemars::JsonSchema))]
pub struct EntityStatusResponseBody {
    #[serde(flatten)]
    pub data: StatusEntity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<serde_json::Value>,
}
