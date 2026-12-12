// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Entity topology management.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::Arc;

use indexmap::IndexMap;
use indexmap::IndexSet;
use indexmap::map::Values;
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard, broadcast};

use crate::ToModel;
use crate::UpdateDescriptor;
use crate::UpdateProvider;
use crate::Updates;
use crate::entity::{App, Area, Component, EntityKind, EntityPath, EntityRef, Origin};
use crate::owner::{Collision, OwnedEntity, OwnerSync};
use crate::updates::FromRequest;

/// Events emitted when the topology changes.
#[derive(Debug, Clone)]
pub enum TopologyEvent {
    /// An entity was added to the topology.
    Added(EntityRef),
    /// An entity was removed from the topology.
    Removed(EntityRef),
}

/// A `Result` alias where the `Err` variant is [`TopologyError`].
pub type Result<T> = std::result::Result<T, TopologyError>;

#[derive(Debug, thiserror::Error)]
pub enum TopologyError {
    #[error("{0} not found")]
    NotFound(EntityRef),
}

/// Removes `id` from the set under `key`, dropping the set once empty.
fn unindex(index: &mut HashMap<String, IndexSet<String>>, key: &str, id: &str) {
    if let Some(set) = index.get_mut(key) {
        set.shift_remove(id);
        if set.is_empty() {
            index.remove(key);
        }
    }
}

/// Removes `entity` from the set of the owner of `origin`, if it is remote.
fn unindex_owner(
    index: &mut HashMap<String, IndexSet<EntityRef>>,
    origin: &Origin,
    entity: &EntityRef,
) {
    if let Some(owner) = origin.owner()
        && let Some(set) = index.get_mut(owner)
    {
        set.shift_remove(entity);
        if set.is_empty() {
            index.remove(owner);
        }
    }
}

/// Adds `entity` to the set of the owner of `origin`, if it is remote.
fn index_owner(
    index: &mut HashMap<String, IndexSet<EntityRef>>,
    origin: &Origin,
    entity: &EntityRef,
) {
    if let Some(owner) = origin.owner() {
        index
            .entry(owner.to_owned())
            .or_default()
            .insert(entity.clone());
    }
}

pub struct TopologyState {
    components: IndexMap<String, Component>,
    apps: IndexMap<String, App>,
    areas: IndexMap<String, Area>,
    /// Component ID -> set of app IDs hosted on it
    apps_by_component: HashMap<String, IndexSet<String>>,
    /// Area ID -> set of component IDs in that area
    components_by_area: HashMap<String, IndexSet<String>>,
    /// Area ID -> set of app IDs in that area
    apps_by_area: HashMap<String, IndexSet<String>>,
    /// Parent component ID -> set of subcomponent IDs
    subcomponents_by_parent: HashMap<String, IndexSet<String>>,
    /// Owner ID -> entities of remote origin owned by it
    entities_by_owner: HashMap<String, IndexSet<EntityRef>>,
    /// UpdateProvider at root level
    update_provider: Option<Updates>,
}

impl TopologyState {
    fn new() -> Self {
        Self {
            components: IndexMap::new(),
            apps: IndexMap::new(),
            areas: IndexMap::new(),
            apps_by_component: HashMap::new(),
            components_by_area: HashMap::new(),
            apps_by_area: HashMap::new(),
            subcomponents_by_parent: HashMap::new(),
            entities_by_owner: HashMap::new(),
            update_provider: None,
        }
    }

    fn insert_component(&mut self, id: String, component: Component) {
        if let Some(old) = self.components.get(&id) {
            if let Some(area) = old.area_id() {
                unindex(&mut self.components_by_area, area, &id);
            }
            if let Some(parent) = old.parent_id() {
                unindex(&mut self.subcomponents_by_parent, parent, &id);
            }
            unindex_owner(&mut self.entities_by_owner, old.origin(), old.entity_ref());
        }
        if let Some(parent) = component.parent_id() {
            self.subcomponents_by_parent
                .entry(parent.to_owned())
                .or_default()
                .insert(id.clone());
        }
        index_owner(
            &mut self.entities_by_owner,
            component.origin(),
            component.entity_ref(),
        );
        if let Some(area) = component.area_id() {
            self.components_by_area
                .entry(area.to_owned())
                .or_default()
                .insert(id.clone());
        }
        self.components.insert(id, component);
    }

    fn remove_component(&mut self, id: &str) -> Option<Component> {
        let removed = self.components.shift_remove(id)?;
        if let Some(area) = removed.area_id() {
            unindex(&mut self.components_by_area, area, id);
        }
        if let Some(parent) = removed.parent_id() {
            unindex(&mut self.subcomponents_by_parent, parent, id);
        }
        unindex_owner(
            &mut self.entities_by_owner,
            removed.origin(),
            removed.entity_ref(),
        );
        Some(removed)
    }

    fn insert_app(&mut self, id: String, app: App) {
        if let Some(old) = self.apps.get(&id) {
            if let Some(comp) = old.component_id() {
                unindex(&mut self.apps_by_component, comp, &id);
            }
            if let Some(area) = old.area_id() {
                unindex(&mut self.apps_by_area, area, &id);
            }
            unindex_owner(&mut self.entities_by_owner, old.origin(), old.entity_ref());
        }
        index_owner(&mut self.entities_by_owner, app.origin(), app.entity_ref());
        if let Some(comp) = app.component_id() {
            self.apps_by_component
                .entry(comp.to_owned())
                .or_default()
                .insert(id.clone());
        }
        if let Some(area) = app.area_id() {
            self.apps_by_area
                .entry(area.to_owned())
                .or_default()
                .insert(id.clone());
        }
        self.apps.insert(id, app);
    }

    fn remove_app(&mut self, id: &str) -> Option<App> {
        let removed = self.apps.shift_remove(id)?;
        if let Some(comp) = removed.component_id() {
            unindex(&mut self.apps_by_component, comp, id);
        }
        if let Some(area) = removed.area_id() {
            unindex(&mut self.apps_by_area, area, id);
        }
        unindex_owner(
            &mut self.entities_by_owner,
            removed.origin(),
            removed.entity_ref(),
        );
        Some(removed)
    }

    fn insert_area(&mut self, id: String, area: Area) {
        if let Some(old) = self.areas.get(&id) {
            unindex_owner(&mut self.entities_by_owner, old.origin(), old.entity_ref());
        }
        index_owner(
            &mut self.entities_by_owner,
            area.origin(),
            area.entity_ref(),
        );
        self.areas.insert(id, area);
    }

    fn remove_area(&mut self, id: &str) -> Option<Area> {
        let removed = self.areas.shift_remove(id)?;
        self.components_by_area.remove(id);
        self.apps_by_area.remove(id);
        unindex_owner(
            &mut self.entities_by_owner,
            removed.origin(),
            removed.entity_ref(),
        );
        Some(removed)
    }

    /// Adds an update provider at the topology root.
    pub fn add_update_provider<
        UpdateImpl: UpdateDescriptor + FromRequest + 'static,
        FeedbackImpl: ToModel<FeedbackModel> + 'static,
        FeedbackModel: 'static,
    >(
        &mut self,
        provider: impl UpdateProvider,
    ) {
        self.update_provider = Some(Updates::new::<UpdateImpl, FeedbackImpl, FeedbackModel>(
            provider,
        ));
    }

    /// Gets the update provider at the topology root, if any.
    #[must_use]
    pub fn get_updates(&self) -> Option<Updates> {
        self.update_provider.clone()
    }

    pub fn remove_update_provider(&mut self) {
        self.update_provider = None;
    }

    /// Gets a component by ID.
    ///
    /// # Errors
    ///
    /// Returns [`TopologyError::NotFound`] if the component does not exist.
    pub fn get_component(&self, id: &str) -> Result<&Component> {
        self.components
            .get(id)
            .ok_or_else(|| TopologyError::NotFound(EntityRef::component(id)))
    }

    /// Lists all components.
    #[must_use]
    pub fn components(&self) -> Values<'_, String, Component> {
        self.components.values()
    }

    /// Gets an app by ID.
    ///
    /// # Errors
    ///
    /// Returns [`TopologyError::NotFound`] if the app does not exist.
    pub fn get_app(&self, id: &str) -> Result<&App> {
        self.apps
            .get(id)
            .ok_or_else(|| TopologyError::NotFound(EntityRef::app(id)))
    }

    /// Lists all apps.
    #[must_use]
    pub fn apps(&self) -> Values<'_, String, App> {
        self.apps.values()
    }

    /// Queries all apps hosted on a specific component.
    pub fn apps_of_component(&self, component_id: &str) -> impl Iterator<Item = &App> {
        self.apps_by_component
            .get(component_id)
            .into_iter()
            .flatten()
            .filter_map(|id| self.apps.get(id))
    }

    /// Gets an area by ID.
    ///
    /// # Errors
    ///
    /// Returns [`TopologyError::NotFound`] if the area does not exist.
    pub fn get_area(&self, id: &str) -> Result<&Area> {
        self.areas
            .get(id)
            .ok_or_else(|| TopologyError::NotFound(EntityRef::area(id)))
    }

    /// Lists all areas.
    #[must_use]
    pub fn areas(&self) -> Values<'_, String, Area> {
        self.areas.values()
    }

    /// Queries all components contained in a specific area.
    pub fn components_of_area(&self, area_id: &str) -> impl Iterator<Item = &Component> {
        self.components_by_area
            .get(area_id)
            .into_iter()
            .flatten()
            .filter_map(|id| self.components.get(id))
    }

    /// Queries all apps contained in a specific area.
    pub fn apps_of_area(&self, area_id: &str) -> impl Iterator<Item = &App> {
        self.apps_by_area
            .get(area_id)
            .into_iter()
            .flatten()
            .filter_map(|id| self.apps.get(id))
    }

    /// Queries the direct subcomponents of a component.
    pub fn subcomponents_of(&self, parent_id: &str) -> impl Iterator<Item = &Component> {
        self.subcomponents_by_parent
            .get(parent_id)
            .into_iter()
            .flatten()
            .filter_map(|id| self.components.get(id))
    }

    /// Gets the parent of a component, or `None` for a top-level component.
    ///
    /// # Errors
    ///
    /// Returns [`TopologyError::NotFound`] if the component does not exist.
    pub fn parent_of_component(&self, component_id: &str) -> Result<Option<&Component>> {
        let component = self.get_component(component_id)?;
        let Some(parent_id) = component.parent_id() else {
            return Ok(None);
        };
        Ok(self.components.get(parent_id))
    }

    /// Gets the origin of an entity.
    ///
    /// # Errors
    ///
    /// Returns [`TopologyError::NotFound`] if the entity does not exist.
    pub fn origin_of(&self, entity: &EntityRef) -> Result<&Origin> {
        let origin = match entity.kind() {
            EntityKind::Component => self.components.get(entity.id()).map(Component::origin),
            EntityKind::App => self.apps.get(entity.id()).map(App::origin),
            EntityKind::Area => self.areas.get(entity.id()).map(Area::origin),
            EntityKind::Function | EntityKind::Server => None,
        };
        origin.ok_or_else(|| TopologyError::NotFound(entity.clone()))
    }

    /// Gets the owner of an entity, or `None` if the entity is local.
    ///
    /// # Errors
    ///
    /// Returns [`TopologyError::NotFound`] if the entity does not exist.
    pub fn owner_of(&self, entity: &EntityRef) -> Result<Option<&str>> {
        self.origin_of(entity).map(Origin::owner)
    }

    /// Queries all entities owned by an upstream.
    pub fn entities_of_owner(&self, owner: &str) -> impl Iterator<Item = &EntityRef> {
        self.entities_by_owner.get(owner).into_iter().flatten()
    }

    /// Gets the component that hosts a given app (the "is-located-on" relationship).
    ///
    /// # Errors
    ///
    /// Returns [`TopologyError::NotFound`] if the app does not exist.
    pub fn component_of_app(&self, app_id: &str) -> Result<Option<&Component>> {
        let app = self
            .apps
            .get(app_id)
            .ok_or_else(|| TopologyError::NotFound(EntityRef::app(app_id)))?;
        let Some(component_id) = app.component_id() else {
            return Ok(None);
        };
        Ok(self.components.get(component_id))
    }

    /// Gets the area that contains a given component (the "belongs-to" relationship).
    ///
    /// # Errors
    ///
    /// Returns [`TopologyError::NotFound`] if the component does not exist.
    pub fn area_of_component(&self, component_id: &str) -> Result<Option<&Area>> {
        let component = self
            .components
            .get(component_id)
            .ok_or_else(|| TopologyError::NotFound(EntityRef::component(component_id)))?;
        let Some(area_id) = component.area_id() else {
            return Ok(None);
        };
        Ok(self.areas.get(area_id))
    }

    /// Gets the area that contains a given app (the "belongs-to" relationship).
    ///
    /// # Errors
    ///
    /// Returns [`TopologyError::NotFound`] if the app does not exist.
    pub fn area_of_app(&self, app_id: &str) -> Result<Option<&Area>> {
        let app = self
            .apps
            .get(app_id)
            .ok_or_else(|| TopologyError::NotFound(EntityRef::app(app_id)))?;
        let Some(area_id) = app.area_id() else {
            return Ok(None);
        };
        Ok(self.areas.get(area_id))
    }
}

struct TopologyInner {
    state: RwLock<TopologyState>,
    events: broadcast::Sender<TopologyEvent>,
}

/// A read guard over the topology state.
///
/// Holds a single read lock for the duration of its lifetime, ensuring
/// consistent reads across multiple queries. All read-only topology
/// methods are available on this guard.
pub struct TopologyReadGuard<'a>(RwLockReadGuard<'a, TopologyState>);

impl Deref for TopologyReadGuard<'_> {
    type Target = TopologyState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// A write guard over the topology state.
///
/// Holds a single write lock for the duration of its lifetime. Mutations
/// are applied immediately while topology events are batched and emitted
/// when the guard is dropped.
pub struct TopologyWriteGuard<'a> {
    state: RwLockWriteGuard<'a, TopologyState>,
    events: &'a broadcast::Sender<TopologyEvent>,
    pending: Vec<TopologyEvent>,
}

impl Deref for TopologyWriteGuard<'_> {
    type Target = TopologyState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl TopologyWriteGuard<'_> {
    /// Adds a component. Overwrites an existing entry with the same ID.
    pub fn add_component(&mut self, component: Component) {
        let entity_ref = EntityRef::component(component.id());
        self.state
            .insert_component(component.id().to_owned(), component);
        self.pending.push(TopologyEvent::Added(entity_ref));
    }

    /// Adds an app. Overwrites an existing entry with the same ID.
    pub fn add_app(&mut self, app: App) {
        let entity_ref = EntityRef::app(app.id());
        self.state.insert_app(app.id().to_owned(), app);
        self.pending.push(TopologyEvent::Added(entity_ref));
    }

    /// Adds an area. Overwrites an existing entry with the same ID.
    pub fn add_area(&mut self, area: Area) {
        let entity_ref = EntityRef::area(area.id());
        self.state.insert_area(area.id().to_owned(), area);
        self.pending.push(TopologyEvent::Added(entity_ref));
    }

    /// Adds an update provider to the topology root.
    pub fn add_update_provider<
        UpdateImpl: UpdateDescriptor + FromRequest + 'static,
        FeedbackImpl: ToModel<FeedbackModel> + 'static,
        FeedbackModel: 'static,
    >(
        &mut self,
        provider: impl UpdateProvider,
    ) {
        self.state
            .add_update_provider::<UpdateImpl, FeedbackImpl, FeedbackModel>(provider);
    }

    /// Removes a component by ID. Missing IDs are silently skipped.
    pub fn remove_component(&mut self, id: &str) {
        if self.state.remove_component(id).is_some() {
            self.pending
                .push(TopologyEvent::Removed(EntityRef::component(id)));
        }
    }

    /// Removes an app by ID. Missing IDs are silently skipped.
    pub fn remove_app(&mut self, id: &str) {
        if self.state.remove_app(id).is_some() {
            self.pending
                .push(TopologyEvent::Removed(EntityRef::app(id)));
        }
    }

    /// Removes an area by ID. Missing IDs are silently skipped.
    pub fn remove_area(&mut self, id: &str) {
        if self.state.remove_area(id).is_some() {
            self.pending
                .push(TopologyEvent::Removed(EntityRef::area(id)));
        }
    }

    /// Removes the update provider from the topology root.
    pub fn remove_update_provider(&mut self) {
        self.state.remove_update_provider();
    }

    /// Removes all entities of `owner`.
    pub fn remove_owner_entities(&mut self, owner: &str) {
        let entities: Vec<_> = self.state.entities_of_owner(owner).cloned().collect();
        for entity in entities {
            match entity.kind() {
                EntityKind::Component => self.remove_component(entity.id()),
                EntityKind::App => self.remove_app(entity.id()),
                EntityKind::Area => self.remove_area(entity.id()),
                EntityKind::Function | EntityKind::Server => {}
            }
        }
    }

    /// Adds `entities` as owned by `owner`, which has none in the topology
    /// when this is called: see [`Self::remove_owner_entities`].
    ///
    /// An entity whose id is taken is skipped, so what is in the topology
    /// first wins. The result tells what was skipped.
    pub fn add_owner_entities(&mut self, owner: &str, entities: Vec<OwnedEntity>) -> OwnerSync {
        let mut sync = OwnerSync::default();
        for entity in entities {
            let entity_ref = entity.entity_ref();
            if let Ok(origin) = self.state.origin_of(&entity_ref) {
                sync.collisions.push(Collision {
                    entity: entity_ref,
                    holder: origin.owner().map(str::to_owned),
                });
                continue;
            }
            let path: std::result::Result<EntityPath, _> = match entity.kind() {
                EntityKind::App => EntityPath::app(entity.id()).map(Into::into),
                EntityKind::Area => EntityPath::area(entity.id()).map(Into::into),
                _ => EntityPath::component(entity.id()).map(Into::into),
            };
            let Ok(path) = path else {
                sync.rejected.push(entity_ref);
                continue;
            };
            let origin = Origin::remote(owner, path);
            let tags = entity.tags().to_vec();
            let (id, name) = (entity.id(), entity.name());
            match entity.kind() {
                EntityKind::App => {
                    let mut app = App::new(id, name).with_origin(origin).with_tags(tags);
                    if let Some(parent) = entity.parent_id() {
                        app = app.with_component_id(parent);
                    }
                    self.add_app(app);
                }
                EntityKind::Area => {
                    self.add_area(Area::new(id, name).with_origin(origin).with_tags(tags));
                }
                _ => {
                    let mut component =
                        Component::new(id, name).with_origin(origin).with_tags(tags);
                    if let Some(parent) = entity.parent_id() {
                        component = component.with_parent_id(parent);
                    }
                    self.add_component(component);
                }
            }
            sync.added = sync.added.saturating_add(1);
        }
        sync
    }

    /// Replaces all entities of `owner` with `entities` in this one write.
    pub fn replace_owner_entities(&mut self, owner: &str, entities: Vec<OwnedEntity>) -> OwnerSync {
        self.remove_owner_entities(owner);
        self.add_owner_entities(owner, entities)
    }
}

impl Drop for TopologyWriteGuard<'_> {
    fn drop(&mut self) {
        for event in self.pending.drain(..) {
            let _ = self.events.send(event);
        }
    }
}

/// Default capacity for the topology event broadcast channel.
const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 64;

/// Thread-safe topology holding a set of components.
#[derive(Clone)]
pub struct Topology(Arc<TopologyInner>);

impl Topology {
    /// Creates an empty topology with the default event channel capacity.
    #[must_use]
    pub fn new() -> Self {
        Self::with_event_capacity(DEFAULT_EVENT_CHANNEL_CAPACITY)
    }

    /// Creates an empty topology with the given event channel capacity.
    ///
    /// The capacity controls how many [`TopologyEvent`] values the broadcast
    /// channel can buffer before slow receivers start lagging.
    #[must_use]
    pub fn with_event_capacity(capacity: usize) -> Self {
        let (events, _) = broadcast::channel(capacity);
        Self(Arc::new(TopologyInner {
            state: RwLock::new(TopologyState::new()),
            events,
        }))
    }

    /// Subscribes to topology change events.
    ///
    /// Returns a receiver that yields [`TopologyEvent`] values whenever
    /// entities are added or removed.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<TopologyEvent> {
        self.0.events.subscribe()
    }

    /// Acquires a read guard over the topology state.
    ///
    /// The returned [`TopologyReadGuard`] holds a single read lock, ensuring
    /// consistent reads across multiple queries for the duration of its
    /// lifetime.
    pub async fn read(&self) -> TopologyReadGuard<'_> {
        TopologyReadGuard(self.0.state.read().await)
    }

    /// Acquires a write guard over the topology state.
    ///
    /// The returned [`TopologyWriteGuard`] holds a single write lock.
    /// Mutations are applied immediately while topology events are batched
    /// and flushed when [`TopologyWriteGuard::flush_events`] is called or
    /// the guard is dropped.
    pub async fn write(&self) -> TopologyWriteGuard<'_> {
        let guard = self.0.state.write().await;
        TopologyWriteGuard {
            state: guard,
            events: &self.0.events,
            pending: Vec::new(),
        }
    }
}

impl Default for Topology {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_topology_empty() {
        let topology = Topology::default();
        assert_eq!(topology.read().await.components().len(), 0);
    }

    #[tokio::test]
    async fn test_topology_get_component() {
        let topology = Topology::new();
        topology
            .write()
            .await
            .add_component(Component::new("ecu", "ECU"));

        let topo = topology.read().await;
        let entity = topo.get_component("ecu");
        assert!(entity.is_ok());
        assert_eq!(entity.unwrap().id(), "ecu");
    }

    #[tokio::test]
    async fn test_topology_get_nonexistent() {
        let topology = Topology::default();
        assert!(topology.read().await.get_component("nonexistent").is_err());
    }

    #[tokio::test]
    async fn test_topology_list() {
        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_component(Component::new("ecu1", "ECU 1"));
            t.add_component(Component::new("ecu2", "ECU 2"));
        }

        assert_eq!(topology.read().await.components().len(), 2);
    }

    #[tokio::test]
    async fn test_topology_clone() {
        let topology = Topology::new();
        topology
            .write()
            .await
            .add_component(Component::new("ecu", "ECU"));

        assert_eq!(
            topology.read().await.get_component("ecu").unwrap().id(),
            "ecu"
        );
    }

    #[tokio::test]
    async fn test_topology_subscribe_add_remove() {
        let topology = Topology::default();
        let mut rx = topology.subscribe();

        topology
            .write()
            .await
            .add_component(Component::new("ecu1", "ECU 1"));

        let event = rx.try_recv().unwrap();
        match &event {
            TopologyEvent::Added(entity_ref) => {
                assert_eq!(entity_ref.kind(), EntityKind::Component);
                assert_eq!(entity_ref.id(), "ecu1");
            }
            TopologyEvent::Removed(_) => panic!("expected Added event"),
        }

        topology.write().await.remove_component("ecu1");

        let event = rx.try_recv().unwrap();
        match &event {
            TopologyEvent::Removed(entity_ref) => {
                assert_eq!(entity_ref.kind(), EntityKind::Component);
                assert_eq!(entity_ref.id(), "ecu1");
            }
            TopologyEvent::Added(_) => panic!("expected Removed event"),
        }
    }

    #[tokio::test]
    async fn test_add_areas() {
        use crate::entity::Area;

        let topology = Topology::default();
        {
            let mut t = topology.write().await;
            t.add_area(Area::new("powertrain", "Powertrain Domain"));
            t.add_area(Area::new("network", "Network Domain"));
        }

        let topo = topology.read().await;
        assert_eq!(topo.areas().len(), 2);
        assert_eq!(topo.get_area("powertrain").unwrap().id(), "powertrain");
        assert_eq!(topo.get_area("network").unwrap().id(), "network");
    }

    #[tokio::test]
    async fn test_remove_areas() {
        use crate::entity::Area;

        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_area(Area::new("powertrain", "Powertrain Domain"));
            t.add_area(Area::new("network", "Network Domain"));
        }

        topology.write().await.remove_area("powertrain");

        let topo = topology.read().await;
        assert_eq!(topo.areas().len(), 1);
        assert!(topo.get_area("powertrain").is_err());
    }

    #[tokio::test]
    async fn test_add_overwrites_existing() {
        use crate::entity::Area;

        let topology = Topology::new();
        topology
            .write()
            .await
            .add_area(Area::new("powertrain", "Powertrain Domain"));

        // Adding again with same ID overwrites
        topology
            .write()
            .await
            .add_area(Area::new("powertrain", "Powertrain v2"));

        let topo = topology.read().await;
        assert_eq!(topo.areas().len(), 1);
        assert_eq!(topo.get_area("powertrain").unwrap().name(), "Powertrain v2");
    }

    #[tokio::test]
    async fn test_remove_skips_missing() {
        use crate::entity::Area;

        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_area(Area::new("powertrain", "Powertrain Domain"));
            t.add_area(Area::new("network", "Network Domain"));
        }

        // Remove one existing and one missing (should skip missing)
        {
            let mut t = topology.write().await;
            t.remove_area("powertrain");
            t.remove_area("nonexistent");
            t.add_area(Area::new("chassis", "Chassis"));
        }

        // powertrain was removed, nonexistent was skipped, chassis was added
        let topo = topology.read().await;
        assert_eq!(topo.areas().len(), 2);
        let ids: Vec<&str> = topo.areas().map(Area::id).collect();
        assert!(ids.contains(&"network"));
        assert!(ids.contains(&"chassis"));
    }

    #[tokio::test]
    async fn test_app_component_existing_app() {
        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_component(Component::new("ecu1", "ECU 1"));
            t.add_app(App::new("app1", "App 1").with_component_id("ecu1"));
        }

        let topo = topology.read().await;
        let result = topo.component_of_app("app1").unwrap();
        assert!(result.is_some());
        assert_eq!(result.unwrap().id(), "ecu1");
    }

    #[tokio::test]
    async fn test_app_component_nonexistent_app() {
        let topology = Topology::default();
        let topo = topology.read().await;
        let result = topo.component_of_app("nonexistent");
        assert!(matches!(result, Err(TopologyError::NotFound(_))));
    }

    #[tokio::test]
    async fn test_component_area() {
        use crate::entity::Area;

        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_area(Area::new("powertrain", "Powertrain"));
            t.add_component(Component::new("ecu1", "ECU 1").with_area_id("powertrain"));
        }

        let topo = topology.read().await;
        let result = topo.area_of_component("ecu1").unwrap();
        assert!(result.is_some());
        assert_eq!(result.unwrap().id(), "powertrain");
    }

    #[tokio::test]
    async fn test_component_area_no_area() {
        let topology = Topology::new();
        topology
            .write()
            .await
            .add_component(Component::new("ecu1", "ECU 1"));

        let topo = topology.read().await;
        let result = topo.area_of_component("ecu1").unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_app_area() {
        use crate::entity::Area;

        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_area(Area::new("powertrain", "Powertrain"));
            t.add_app(App::new("app1", "App 1").with_area_id("powertrain"));
        }

        let topo = topology.read().await;
        let result = topo.area_of_app("app1").unwrap();
        assert!(result.is_some());
        assert_eq!(result.unwrap().id(), "powertrain");
    }

    #[tokio::test]
    async fn test_component_area_nonexistent() {
        let topology = Topology::default();
        let topo = topology.read().await;
        let result = topo.area_of_component("nonexistent");
        assert!(matches!(result, Err(TopologyError::NotFound(_))));
    }

    #[tokio::test]
    async fn test_remove_area_cleans_component_index() {
        use crate::entity::Area;

        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_area(Area::new("powertrain", "Powertrain"));
            t.add_component(Component::new("ecu1", "ECU 1").with_area_id("powertrain"));
        }

        assert_eq!(
            topology
                .read()
                .await
                .components_of_area("powertrain")
                .count(),
            1
        );

        topology.write().await.remove_area("powertrain");

        assert_eq!(
            topology
                .read()
                .await
                .components_of_area("powertrain")
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn test_remove_area_cleans_app_index() {
        use crate::entity::Area;

        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_area(Area::new("network", "Network"));
            t.add_app(App::new("diag", "Diagnostics").with_area_id("network"));
        }

        assert_eq!(topology.read().await.apps_of_area("network").count(), 1);

        topology.write().await.remove_area("network");

        assert_eq!(topology.read().await.apps_of_area("network").count(), 0);
    }

    #[tokio::test]
    async fn test_write_guard_read_through_deref() {
        let topology = Topology::new();
        let mut t = topology.write().await;
        t.add_component(Component::new("ecu1", "ECU 1"));
        assert_eq!(t.get_component("ecu1").unwrap().id(), "ecu1");
        assert_eq!(t.components().len(), 1);
    }

    #[tokio::test]
    async fn test_remove_area_then_reinsert_no_stale_data() {
        use crate::entity::Area;

        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_area(Area::new("powertrain", "Powertrain"));
            t.add_component(Component::new("ecu1", "ECU 1").with_area_id("powertrain"));
        }

        // Remove the area
        topology.write().await.remove_area("powertrain");

        // Re-insert area with same ID but no components assigned to it
        topology
            .write()
            .await
            .add_area(Area::new("powertrain", "Powertrain v2"));

        // Should not inherit stale component index
        assert_eq!(
            topology
                .read()
                .await
                .components_of_area("powertrain")
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn test_readd_component_moves_area_index() {
        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_component(Component::new("ecu1", "ECU 1").with_area_id("powertrain"));
            t.add_component(Component::new("ecu1", "ECU 1").with_area_id("chassis"));
        }

        let topo = topology.read().await;
        assert_eq!(topo.components_of_area("powertrain").count(), 0);
        assert_eq!(topo.components_of_area("chassis").count(), 1);
    }

    #[tokio::test]
    async fn test_readd_app_moves_component_and_area_index() {
        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_app(
                App::new("diag", "Diagnostics")
                    .with_component_id("gw")
                    .with_area_id("network"),
            );
            t.add_app(
                App::new("diag", "Diagnostics")
                    .with_component_id("ecu1")
                    .with_area_id("powertrain"),
            );
        }

        let topo = topology.read().await;
        assert_eq!(topo.apps_of_component("gw").count(), 0);
        assert_eq!(topo.apps_of_component("ecu1").count(), 1);
        assert_eq!(topo.apps_of_area("network").count(), 0);
        assert_eq!(topo.apps_of_area("powertrain").count(), 1);
    }

    fn remote(owner: &str, id: &str) -> Origin {
        Origin::remote(owner, EntityPath::component(id).unwrap().into())
    }

    #[tokio::test]
    async fn test_owner_of() {
        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_component(Component::new("local", "Local"));
            t.add_component(Component::new("ecu", "ECU").with_origin(remote("up1", "ecu")));
            t.add_app(App::new("diag", "Diag").with_origin(Origin::remote(
                "up2",
                EntityPath::app("diag").unwrap().into(),
            )));
            t.add_area(Area::new("zone", "Zone").with_origin(Origin::remote(
                "up1",
                EntityPath::area("zone").unwrap().into(),
            )));
        }

        let topo = topology.read().await;
        assert_eq!(topo.owner_of(&EntityRef::component("local")).unwrap(), None);
        assert_eq!(
            topo.owner_of(&EntityRef::component("ecu")).unwrap(),
            Some("up1")
        );
        assert_eq!(topo.owner_of(&EntityRef::app("diag")).unwrap(), Some("up2"));
        assert_eq!(
            topo.owner_of(&EntityRef::area("zone")).unwrap(),
            Some("up1")
        );
        assert!(matches!(
            topo.owner_of(&EntityRef::component("missing")),
            Err(TopologyError::NotFound(_))
        ));
        assert!(matches!(
            topo.owner_of(&EntityRef::app("ecu")),
            Err(TopologyError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn test_origin_keeps_gateway_and_owner_ids_apart() {
        let topology = Topology::new();
        topology
            .write()
            .await
            .add_component(Component::new("up1-ecu", "ECU").with_origin(remote("up1", "ecu")));

        let topo = topology.read().await;
        let component = topo.get_component("up1-ecu").unwrap();
        let Origin::Remote(origin) = component.origin() else {
            panic!("expected remote");
        };
        assert_eq!(component.id(), "up1-ecu");
        assert_eq!(origin.id(), "ecu");
    }

    #[tokio::test]
    async fn test_entities_of_owner() {
        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_component(Component::new("local", "Local"));
            t.add_component(Component::new("a", "A").with_origin(remote("up1", "a")));
            t.add_component(Component::new("b", "B").with_origin(remote("up1", "b")));
            t.add_component(Component::new("c", "C").with_origin(remote("up2", "c")));
        }

        let topo = topology.read().await;
        let up1: Vec<_> = topo.entities_of_owner("up1").cloned().collect();
        assert_eq!(up1, [EntityRef::component("a"), EntityRef::component("b")]);
        assert_eq!(topo.entities_of_owner("up2").count(), 1);
        assert_eq!(topo.entities_of_owner("unknown").count(), 0);
    }

    #[tokio::test]
    async fn test_owner_index_follows_overwrite_and_remove() {
        let topology = Topology::new();
        topology
            .write()
            .await
            .add_component(Component::new("a", "A").with_origin(remote("up1", "a")));

        topology
            .write()
            .await
            .add_component(Component::new("a", "A").with_origin(remote("up2", "a")));
        {
            let topo = topology.read().await;
            assert_eq!(topo.entities_of_owner("up1").count(), 0);
            assert_eq!(topo.entities_of_owner("up2").count(), 1);
        }

        topology
            .write()
            .await
            .add_component(Component::new("a", "A"));
        assert_eq!(topology.read().await.entities_of_owner("up2").count(), 0);

        {
            let mut t = topology.write().await;
            t.add_app(
                App::new("x", "X")
                    .with_origin(Origin::remote("up1", EntityPath::app("x").unwrap().into())),
            );
        }
        topology.write().await.remove_app("x");
        assert_eq!(topology.read().await.entities_of_owner("up1").count(), 0);
    }

    #[tokio::test]
    async fn test_subcomponents() {
        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_component(Component::new("cabin", "Cabin"));
            t.add_component(Component::new("display", "Display").with_parent_id("cabin"));
            t.add_component(Component::new("seat", "Seat").with_parent_id("cabin"));
        }

        let topo = topology.read().await;
        let ids: Vec<_> = topo.subcomponents_of("cabin").map(Component::id).collect();
        assert_eq!(ids, ["display", "seat"]);
        assert_eq!(topo.subcomponents_of("display").count(), 0);
        assert_eq!(
            topo.parent_of_component("display")
                .unwrap()
                .map(Component::id),
            Some("cabin")
        );
        assert!(topo.parent_of_component("cabin").unwrap().is_none());
        assert!(matches!(
            topo.parent_of_component("missing"),
            Err(TopologyError::NotFound(_))
        ));
        drop(topo);

        topology.write().await.remove_component("seat");
        assert_eq!(topology.read().await.subcomponents_of("cabin").count(), 1);
    }

    fn ids<'a>(topo: &'a TopologyState, owner: &str) -> Vec<&'a str> {
        topo.entities_of_owner(owner).map(EntityRef::id).collect()
    }

    #[tokio::test]
    async fn owner_entities_are_recorded_with_their_owner() {
        let topology = Topology::new();
        let sync = topology.write().await.add_owner_entities(
            "up1",
            vec![
                OwnedEntity::component("ecu", "ECU").with_tags(vec!["t".to_owned()]),
                OwnedEntity::component("sub", "Sub").with_parent_id("ecu"),
                OwnedEntity::app("app", "App").with_parent_id("ecu"),
                OwnedEntity::area("zone", "Zone"),
            ],
        );

        assert_eq!(sync.added, 4);
        assert!(sync.collisions.is_empty() && sync.rejected.is_empty());
        let topo = topology.read().await;
        assert_eq!(
            topo.owner_of(&EntityRef::component("ecu")).unwrap(),
            Some("up1")
        );
        assert_eq!(topo.owner_of(&EntityRef::app("app")).unwrap(), Some("up1"));
        assert_eq!(
            topo.owner_of(&EntityRef::area("zone")).unwrap(),
            Some("up1")
        );
        assert_eq!(topo.get_component("ecu").unwrap().tags(), ["t"]);
        assert_eq!(topo.subcomponents_of("ecu").count(), 1);
        assert_eq!(topo.get_app("app").unwrap().component_id(), Some("ecu"));
        assert_eq!(ids(&topo, "up1").len(), 4);
    }

    #[tokio::test]
    async fn replacing_the_entities_of_an_owner_leaves_the_others() {
        let topology = Topology::new();
        {
            let mut t = topology.write().await;
            t.add_component(Component::new("local", "Local"));
            t.replace_owner_entities(
                "up1",
                vec![
                    OwnedEntity::component("a", "A"),
                    OwnedEntity::component("b", "B"),
                ],
            );
            t.replace_owner_entities("up2", vec![OwnedEntity::component("c", "C")]);
        }

        let sync = topology
            .write()
            .await
            .replace_owner_entities("up1", vec![OwnedEntity::component("b", "B2")]);

        assert_eq!(sync.added, 1);
        let topo = topology.read().await;
        assert!(topo.get_component("a").is_err());
        assert_eq!(topo.get_component("b").unwrap().name(), "B2");
        assert_eq!(ids(&topo, "up1"), ["b"]);
        assert_eq!(ids(&topo, "up2"), ["c"]);
        assert_eq!(topo.owner_of(&EntityRef::component("local")).unwrap(), None);
    }

    #[tokio::test]
    async fn a_replacement_is_one_write() {
        let topology = Topology::new();
        topology
            .write()
            .await
            .replace_owner_entities("up1", vec![OwnedEntity::component("a", "A")]);
        let mut events = topology.subscribe();

        let mut write = topology.write().await;
        write.replace_owner_entities("up1", vec![OwnedEntity::component("b", "B")]);
        assert!(events.try_recv().is_err());
        drop(write);

        assert!(matches!(events.try_recv(), Ok(TopologyEvent::Removed(_))));
        assert!(matches!(events.try_recv(), Ok(TopologyEvent::Added(_))));
    }

    #[tokio::test]
    async fn a_taken_id_is_skipped_and_names_the_holder() {
        let topology = Topology::new();
        let mut t = topology.write().await;
        t.add_component(Component::new("mine", "Mine"));
        t.replace_owner_entities("up1", vec![OwnedEntity::component("shared", "First")]);

        let sync = t.replace_owner_entities(
            "up2",
            vec![
                OwnedEntity::component("mine", "Theirs"),
                OwnedEntity::component("shared", "Second"),
                OwnedEntity::app("shared", "An app"),
                OwnedEntity::component("..", "Bad"),
            ],
        );

        assert_eq!(sync.added, 1);
        assert_eq!(
            sync.collisions,
            [
                Collision {
                    entity: EntityRef::component("mine"),
                    holder: None
                },
                Collision {
                    entity: EntityRef::component("shared"),
                    holder: Some("up1".to_owned())
                },
            ]
        );
        assert_eq!(sync.rejected, [EntityRef::component("..")]);
        assert_eq!(t.get_component("mine").unwrap().name(), "Mine");
        assert_eq!(t.get_component("shared").unwrap().name(), "First");
        assert_eq!(ids(&t, "up2"), ["shared"]);
    }
}
