// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Use the gateway through its public API, as an embedding application does.

use std::ffi::OsStr;

use opensovd_core::{Component, Topology};
use opensovd_gateway::{Gateway, cli};
use opensovd_models::data::DataCategory;
use opensovd_providers::data::{Constant, DataProviderBuilder};

#[tokio::test]
async fn application_supplies_a_topology_and_handles_configuration_errors() {
    let provider = DataProviderBuilder::new()
        .read_data(
            "version",
            "Version",
            &DataCategory::IdentData,
            Constant::new("1.0.0").unwrap(),
        )
        .build()
        .unwrap();
    let topology = Topology::default();
    topology
        .write()
        .await
        .add_component(Component::new("component", "Component").with_data_provider(provider));
    let file = std::env::temp_dir().join(format!("{}-embedded.toml", std::process::id()));
    std::fs::write(&file, "[[upstream]]\nurl = \"https://127.0.0.1:1/sovd\"\n").unwrap();
    let options = cli::try_parse_from([
        OsStr::new("gateway"),
        OsStr::new("--url"),
        OsStr::new("http://127.0.0.1:0/sovd"),
        OsStr::new("--upstream-config"),
        file.as_os_str(),
    ])
    .unwrap();
    let error = Gateway::new(options)
        .topology(topology)
        .shutdown(std::future::pending())
        .run()
        .await
        .unwrap_err();
    std::fs::remove_file(&file).unwrap();
    assert!(format!("{error:#}").contains("http:// URL"), "{error:#}");
}
