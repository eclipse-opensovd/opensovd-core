// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Builds the C and C++ components that tests/http.rs links and serves.

use std::env;
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    for path in ["include", "tests/consumer.c", "tests/consumer.cpp"] {
        println!("cargo::rerun-if-changed={path}");
    }
    // No cargo metadata: the archives are linked only into the tests, by #[link].
    cc::Build::new()
        .file("tests/consumer.c")
        .include("include")
        .std("c11")
        .warnings_into_errors(true)
        .cargo_metadata(false)
        .try_compile("opensovd_ffi_c_consumer")?;
    cc::Build::new()
        .cpp(true)
        .file("tests/consumer.cpp")
        .include("include")
        .std("c++17")
        .warnings_into_errors(true)
        .cargo_metadata(false)
        .try_compile("opensovd_ffi_cpp_consumer")?;
    println!("cargo::rustc-link-search=native={}", env::var("OUT_DIR")?);
    let stdlib = match (
        env::var("CARGO_CFG_TARGET_VENDOR")?.as_str(),
        env::var("CARGO_CFG_TARGET_ENV")?.as_str(),
    ) {
        ("apple", _) => Some("c++"),
        (_, "msvc") => None,
        _ => Some("stdc++"),
    };
    if let Some(stdlib) = stdlib {
        println!("cargo::rustc-link-arg-tests=-l{stdlib}");
    }
    Ok(())
}
