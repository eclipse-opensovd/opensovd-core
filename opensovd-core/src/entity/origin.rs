// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Where an entity comes from.

use crate::entity::EntityPath;

/// Who owns an entity: this server, or an upstream server.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Origin {
    /// The entity is served here.
    #[default]
    Local,
    /// The entity is served by an upstream.
    Remote(RemoteOrigin),
}

impl Origin {
    /// The origin of an entity owned by `owner`, found at `path` there.
    #[must_use]
    pub fn remote(owner: impl Into<String>, path: EntityPath) -> Self {
        Self::Remote(RemoteOrigin::new(owner, path))
    }

    /// The owner id, or `None` for a local entity.
    #[must_use]
    pub fn owner(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::Remote(remote) => Some(remote.owner()),
        }
    }

    #[must_use]
    pub const fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }
}

/// An entity owned by an upstream.
///
/// The path is the one at the owner. It is kept apart from the id and path
/// at this server, as the two are not necessarily equal: placing the entity
/// below a prefix changes one and not the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteOrigin {
    owner: String,
    path: EntityPath,
}

impl RemoteOrigin {
    #[must_use]
    pub fn new(owner: impl Into<String>, path: EntityPath) -> Self {
        Self {
            owner: owner.into(),
            path,
        }
    }

    /// The id of the upstream that owns the entity.
    #[must_use]
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// The path of the entity at the owner.
    #[must_use]
    pub const fn path(&self) -> &EntityPath {
        &self.path
    }

    /// The id of the entity at the owner.
    #[must_use]
    pub fn id(&self) -> &str {
        self.path.id()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_local() {
        let origin = Origin::default();
        assert!(origin.is_local());
        assert_eq!(origin.owner(), None);
    }

    #[test]
    fn remote_keeps_owner_and_path() {
        let path = EntityPath::component("ecu").unwrap().into();
        let origin = Origin::remote("up1", path);
        assert!(!origin.is_local());
        assert_eq!(origin.owner(), Some("up1"));
        let Origin::Remote(remote) = &origin else {
            panic!("expected remote");
        };
        assert_eq!(remote.id(), "ecu");
        assert_eq!(remote.path(), &EntityPath::component("ecu").unwrap().into());
    }
}
