// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! The boundary to a server that owns entities, such as an upstream.

use async_trait::async_trait;

use crate::entity::{EntityKind, EntityRef};

/// An entity an [`EntityOwner`] reports, as the owner names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedEntity {
    kind: EntityKind,
    id: String,
    name: String,
    parent_id: Option<String>,
    tags: Vec<String>,
}

impl OwnedEntity {
    fn new(kind: EntityKind, id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            kind,
            id: id.into(),
            name: name.into(),
            parent_id: None,
            tags: Vec::new(),
        }
    }

    /// A component.
    #[must_use]
    pub fn component(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::new(EntityKind::Component, id, name)
    }

    /// An app.
    #[must_use]
    pub fn app(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::new(EntityKind::App, id, name)
    }

    /// An area.
    #[must_use]
    pub fn area(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::new(EntityKind::Area, id, name)
    }

    /// Sets the parent: the parent component of a component, or the
    /// component that hosts an app. Areas have no parent.
    #[must_use]
    pub fn with_parent_id(mut self, parent_id: impl Into<String>) -> Self {
        self.parent_id = Some(parent_id.into());
        self
    }

    #[must_use]
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }

    #[must_use]
    pub const fn kind(&self) -> EntityKind {
        self.kind
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn parent_id(&self) -> Option<&str> {
        self.parent_id.as_deref()
    }

    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    pub(crate) fn entity_ref(&self) -> EntityRef {
        match self.kind {
            EntityKind::App => EntityRef::app(&self.id),
            EntityKind::Area => EntityRef::area(&self.id),
            _ => EntityRef::component(&self.id),
        }
    }
}

/// An owner could not report its entities.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct OwnerError(String);

impl OwnerError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// A server that owns entities of the topology, such as an upstream SOVD
/// server. The topology records which entities an owner has; what is sent to
/// the owner for a request into one of them is up to whoever forwards it.
#[async_trait]
pub trait EntityOwner: Send + Sync {
    /// All entities of the owner now.
    ///
    /// # Errors
    ///
    /// Returns an error if the owner cannot be asked or its answer is
    /// unreadable. What the topology holds for the owner stays then.
    async fn entities(&self) -> Result<Vec<OwnedEntity>, OwnerError>;
}

/// An entity that was not taken into the topology because its id is taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collision {
    pub entity: EntityRef,
    /// The owner of the entity that holds the id, `None` if it is local.
    pub holder: Option<String>,
}

/// What came of taking the entities of an owner into the topology.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnerSync {
    /// How many entities are in the topology now.
    pub added: usize,
    /// Entities skipped as their id is taken.
    pub collisions: Vec<Collision>,
    /// Entities skipped as their id cannot be a path segment.
    pub rejected: Vec<EntityRef>,
}
