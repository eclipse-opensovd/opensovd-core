// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Data provider building blocks.
//!
//! This module provides traits and implementations for constructing SOVD data providers.

mod builder;
mod constant;
mod resource;

pub use builder::{BuildError, BuiltDataProvider, DataProviderBuilder};
pub use constant::{Constant, ConstantError};
pub use resource::{DataResource, ReadableDataResource, WriteableDataResource};

/// Schema of a data value of type `T`, with the schemas of other types inlined.
fn value_schema<T: schemars::JsonSchema>() -> schemars::Schema {
    schemars::generate::SchemaSettings::draft2020_12()
        .with(|settings| settings.inline_subschemas = true)
        .into_generator()
        .into_root_schema_for::<T>()
}
