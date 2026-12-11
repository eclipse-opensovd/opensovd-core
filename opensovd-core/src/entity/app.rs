// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! App entity implementation.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use crate::bulkdata::BulkDataProvider;
use crate::data::DataProvider;
use crate::entity::{EntityRef, Origin};
use crate::faults::FaultProvider;
use crate::log::LogProvider;
use crate::updates::FromRequest;
use crate::{ToModel, UpdateDescriptor, UpdateProvider, Updates};

pub struct App {
    entity_ref: EntityRef,
    name: String,
    origin: Origin,
    component_id: Option<String>,
    area_id: Option<String>,
    metadata: HashMap<String, String>,
    tags: Vec<String>,
    translation_id: Option<String>,
    data_provider: Option<Box<dyn DataProvider>>,
    fault_provider: Option<Arc<dyn FaultProvider>>,
    bulkdata_provider: Option<Arc<dyn BulkDataProvider>>,
    log_provider: Option<Arc<dyn LogProvider>>,
    update_provider: Option<Updates>,
}

impl fmt::Debug for App {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("App")
            .field("entity_ref", &self.entity_ref)
            .field("name", &self.name)
            .field("origin", &self.origin)
            .field("component_id", &self.component_id)
            .field("area_id", &self.area_id)
            .field("metadata", &self.metadata)
            .field("tags", &self.tags)
            .field("translation_id", &self.translation_id)
            .field("data_provider", &self.data_provider.as_ref().map(|_| "..."))
            .field(
                "fault_provider",
                &self.fault_provider.as_ref().map(|_| "..."),
            )
            .field(
                "bulkdata_provider",
                &self.bulkdata_provider.as_ref().map(|_| "..."),
            )
            .field("log_provider", &self.log_provider.as_ref().map(|_| "..."))
            .field(
                "update_provider",
                &self.update_provider.as_ref().map(|_| "..."),
            )
            .finish()
    }
}

impl App {
    #[must_use]
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            entity_ref: EntityRef::app(id),
            name: name.into(),
            origin: Origin::Local,
            component_id: None,
            area_id: None,
            metadata: HashMap::new(),
            tags: Vec::new(),
            translation_id: None,
            data_provider: None,
            fault_provider: None,
            bulkdata_provider: None,
            log_provider: None,
            update_provider: None,
        }
    }

    /// Sets who owns the entity. Entities are local by default.
    #[must_use]
    pub fn with_origin(mut self, origin: Origin) -> Self {
        self.origin = origin;
        self
    }

    #[must_use]
    pub fn with_metadata(mut self, metadata: HashMap<String, String>) -> Self {
        self.metadata = metadata;
        self
    }

    #[must_use]
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }

    #[must_use]
    pub fn with_translation_id(mut self, translation_id: impl Into<String>) -> Self {
        self.translation_id = Some(translation_id.into());
        self
    }

    #[must_use]
    pub fn with_data_provider(mut self, provider: impl DataProvider) -> Self {
        self.data_provider = Some(Box::new(provider));
        self
    }

    #[must_use]
    pub fn with_fault_provider(mut self, provider: impl FaultProvider) -> Self {
        self.fault_provider = Some(Arc::new(provider));
        self
    }

    #[must_use]
    pub fn with_bulkdata_provider(mut self, provider: impl BulkDataProvider) -> Self {
        self.bulkdata_provider = Some(Arc::new(provider));
        self
    }

    #[must_use]
    pub fn with_log_provider(mut self, provider: impl LogProvider) -> Self {
        self.log_provider = Some(Arc::new(provider));
        self
    }

    #[must_use]
    pub fn with_update_provider<
        UpdateImpl: UpdateDescriptor + FromRequest + 'static,
        FeedbackImpl: ToModel<FeedbackModel> + 'static,
        FeedbackModel: 'static,
    >(
        mut self,
        provider: impl UpdateProvider,
    ) -> Self {
        self.update_provider = Some(Updates::new::<UpdateImpl, FeedbackImpl, FeedbackModel>(
            provider,
        ));
        self
    }

    #[must_use]
    pub fn with_area_id(mut self, area_id: impl Into<String>) -> Self {
        self.area_id = Some(area_id.into());
        self
    }

    /// Records the component this app is located on, the SOVD
    /// "is-located-on" relationship.
    #[must_use]
    pub fn with_component_id(mut self, component_id: impl Into<String>) -> Self {
        self.component_id = Some(component_id.into());
        self
    }
}

impl App {
    #[must_use]
    pub fn id(&self) -> &str {
        self.entity_ref.id()
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the id of the hosting component for the SOVD "is-located-on"
    /// relationship, or `None` if the app is not located on one.
    #[must_use]
    pub fn component_id(&self) -> Option<&str> {
        self.component_id.as_deref()
    }

    #[must_use]
    pub const fn metadata(&self) -> &HashMap<String, String> {
        &self.metadata
    }

    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    #[must_use]
    pub fn translation_id(&self) -> Option<&str> {
        self.translation_id.as_deref()
    }

    #[must_use]
    pub fn data_provider(&self) -> Option<&dyn DataProvider> {
        self.data_provider.as_deref()
    }

    #[must_use]
    pub fn fault_provider(&self) -> Option<Arc<dyn FaultProvider>> {
        self.fault_provider.clone()
    }

    #[must_use]
    pub fn bulkdata_provider(&self) -> Option<Arc<dyn BulkDataProvider>> {
        self.bulkdata_provider.clone()
    }

    #[must_use]
    pub fn log_provider(&self) -> Option<Arc<dyn LogProvider>> {
        self.log_provider.clone()
    }

    #[must_use]
    pub fn updates(&self) -> Option<Updates> {
        self.update_provider.clone()
    }

    #[must_use]
    pub fn area_id(&self) -> Option<&str> {
        self.area_id.as_deref()
    }

    /// Returns who owns the entity.
    #[must_use]
    pub const fn origin(&self) -> &Origin {
        &self.origin
    }

    /// Returns a lightweight entity reference for this app.
    #[must_use]
    pub const fn entity_ref(&self) -> &EntityRef {
        &self.entity_ref
    }
}
