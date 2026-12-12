// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Core types for SOVD topology and data access.

mod bulkdata;
mod data;
mod entity;
mod faults;
mod log;
mod owner;
mod topology;
mod updates;

pub use bulkdata::{
    BulkData, BulkDataError, BulkDataMetadata, BulkDataProvider, CategoryFilter,
    DeletedBulkDataItem,
};
pub use data::{
    CategoryInfo, Data, DataError, DataFilter, DataProvider, DataScope, GroupInfo, Metadata,
    TagInfo,
};
pub use entity::{
    App, AppPath, Area, AreaPath, Component, ComponentPath, EntityKind, EntityPath, EntityRef,
    FunctionPath, InvalidPath, Origin, RemoteOrigin,
};
pub use faults::{Fault, FaultDataError, FaultDetail, FaultError, FaultFilter, FaultProvider};
pub use log::{
    LogConfiguration, LogContext, LogEntry, LogError, LogFilter, LogProvider, LogResult,
    LogSeverity, LogStream,
};
pub use owner::{Collision, EntityOwner, OwnedEntity, OwnerError, OwnerSync};
pub use topology::{Topology, TopologyError, TopologyEvent, TopologyReadGuard, TopologyWriteGuard};
pub use updates::{
    FromRequest, Phase, Status, ToModel, UpdateDescriptor, UpdateError, UpdateFeedback,
    UpdateFeedbackState, UpdateProvider, UpdateRequest, Updates,
};
