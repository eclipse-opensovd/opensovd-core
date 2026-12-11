// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Entity types.

use std::fmt;

pub use app::App;
pub use area::Area;
pub use component::Component;
pub use origin::{Origin, RemoteOrigin};
pub use path::{
    AppPath, AreaPath, ComponentPath, EntityKind, EntityPath, FunctionPath, InvalidPath,
};

mod app;
mod area;
mod component;
mod origin;
mod path;

impl fmt::Display for EntityKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Component => f.write_str("component"),
            Self::App => f.write_str("app"),
            Self::Area => f.write_str("area"),
            Self::Function => f.write_str("function"),
            Self::Server => f.write_str("server"),
        }
    }
}

/// A lightweight reference to an entity by kind and ID.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityRef {
    kind: EntityKind,
    id: String,
}

impl EntityRef {
    /// Creates an `EntityRef` for a top-level component.
    #[must_use]
    pub fn component(id: impl Into<String>) -> Self {
        Self {
            kind: EntityKind::Component,
            id: id.into(),
        }
    }

    /// Creates an `EntityRef` for an app.
    #[must_use]
    pub fn app(id: impl Into<String>) -> Self {
        Self {
            kind: EntityKind::App,
            id: id.into(),
        }
    }

    /// Creates an `EntityRef` for a top-level area.
    #[must_use]
    pub fn area(id: impl Into<String>) -> Self {
        Self {
            kind: EntityKind::Area,
            id: id.into(),
        }
    }

    /// Returns the entity kind.
    #[must_use]
    pub const fn kind(&self) -> EntityKind {
        self.kind
    }

    /// Returns the entity ID string.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl fmt::Display for EntityRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} '{}'", self.kind, self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_component_entity() {
        let component = Component::new("test-id", "Test Component");

        assert_eq!(component.id(), "test-id");
        assert_eq!(component.name(), "Test Component");
        assert_eq!(component.tags(), Vec::<String>::new());
        assert!(component.metadata().is_empty());
    }

    #[test]
    fn entity_ref_constructors() {
        let comp = EntityRef::component("ECU1");
        assert_eq!(comp.kind(), EntityKind::Component);
        assert_eq!(comp.id(), "ECU1");

        let app = EntityRef::app("diag-app");
        assert_eq!(app.kind(), EntityKind::App);
        assert_eq!(app.id(), "diag-app");

        let area = EntityRef::area("zone-front");
        assert_eq!(area.kind(), EntityKind::Area);
        assert_eq!(area.id(), "zone-front");
    }

    #[test]
    fn entity_ref_equality() {
        assert_eq!(EntityRef::component("a"), EntityRef::component("a"));
        assert_ne!(EntityRef::component("a"), EntityRef::component("b"));
        assert_ne!(EntityRef::component("a"), EntityRef::app("a"));
    }

    #[test]
    fn entity_kind_display() {
        assert_eq!(EntityKind::Component.to_string(), "component");
        assert_eq!(EntityKind::App.to_string(), "app");
        assert_eq!(EntityKind::Area.to_string(), "area");
        assert_eq!(EntityKind::Function.to_string(), "function");
        assert_eq!(EntityKind::Server.to_string(), "server");
    }

    #[test]
    fn entity_ref_display() {
        assert_eq!(EntityRef::component("ECU1").to_string(), "component 'ECU1'");
        assert_eq!(EntityRef::app("diag").to_string(), "app 'diag'");
        assert_eq!(EntityRef::area("zone").to_string(), "area 'zone'");
    }

    #[test]
    fn component_entity_ref() {
        let component = Component::new("ecu1", "ECU 1");
        let eid = component.entity_ref();
        assert_eq!(eid.kind(), EntityKind::Component);
        assert_eq!(eid.id(), "ecu1");
    }

    #[test]
    fn app_entity_ref() {
        let app = App::new("diag", "Diagnostics");
        let eid = app.entity_ref();
        assert_eq!(eid.kind(), EntityKind::App);
        assert_eq!(eid.id(), "diag");
    }

    #[test]
    fn area_entity_ref() {
        let area = Area::new("zone-front", "Front Zone");
        let eid = area.entity_ref();
        assert_eq!(eid.kind(), EntityKind::Area);
        assert_eq!(eid.id(), "zone-front");
    }

    #[test]
    fn app_component_id() {
        let hosted = App::new("diag", "Diagnostics").with_component_id("ecu1");
        assert_eq!(hosted.component_id(), Some("ecu1"));

        let standalone = App::new("standalone", "Standalone");
        assert_eq!(standalone.component_id(), None);
    }
}
