// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Entity status trait and types.

use std::collections::BTreeSet;

use serde_json::Value;

/// Status of the given entity
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusEntity {
    Ready,
    NotReady,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum StatusAction {
    Start,
    Restart,
    ForceRestart,
    Shutdown,
    ForceShutdown,
}

/// Errors that can occur when querying or modifying the status of an entity.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StatusError {
    #[error("precondition not fulfilled")]
    PreconditionNotFulfilled,

    #[error("internal error: {0}")]
    Internal(String),

    #[error("not supported")]
    NotSupported,
}

/// A `Result` alias where the `Err` variant is [`StatusError`].
pub type StatusResult<T, E = StatusError> = Result<T, E>;

#[async_trait::async_trait]
pub trait StatusProvider: Send + Sync + 'static {
    async fn status_get(&self) -> StatusResult<StatusEntity>;

    async fn status_supports(&self) -> StatusResult<BTreeSet<StatusAction>> {
        Ok(BTreeSet::new())
    }

    async fn status_start(&self, _parameters: Option<Value>) -> StatusResult<()> {
        Err(StatusError::NotSupported)
    }

    async fn status_shutdown(&self, _parameters: Option<Value>) -> StatusResult<()> {
        Err(StatusError::NotSupported)
    }

    async fn status_force_shutdown(&self, _parameters: Option<Value>) -> StatusResult<()> {
        Err(StatusError::NotSupported)
    }

    async fn status_restart(&self, _parameters: Option<Value>) -> StatusResult<()> {
        Err(StatusError::NotSupported)
    }

    async fn status_force_restart(&self, _parameters: Option<Value>) -> StatusResult<()> {
        Err(StatusError::NotSupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_entity_status_not_supported() {
        struct TestProvider;

        #[async_trait::async_trait]
        impl StatusProvider for TestProvider {
            async fn status_get(&self) -> StatusResult<StatusEntity> {
                Ok(StatusEntity::Ready)
            }
        }

        let provider = TestProvider;
        assert_eq!(
            provider.status_start(Some(Value::Null)).await,
            Err(StatusError::NotSupported)
        );
        assert_eq!(
            provider.status_shutdown(Some(Value::Null)).await,
            Err(StatusError::NotSupported)
        );
        assert_eq!(
            provider.status_force_shutdown(Some(Value::Null)).await,
            Err(StatusError::NotSupported)
        );
        assert_eq!(
            provider.status_restart(Some(Value::Null)).await,
            Err(StatusError::NotSupported)
        );
        assert_eq!(
            provider.status_force_restart(Some(Value::Null)).await,
            Err(StatusError::NotSupported)
        );
    }
}
