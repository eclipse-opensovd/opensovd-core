// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Data provider benchmarks.

// Benchmark code uses expect for setup/readability in non-production paths.
#![expect(clippy::expect_used)]

use criterion::{Criterion, criterion_group, criterion_main};
use opensovd_core::DataProvider;
use opensovd_models::data::DataCategory;
use opensovd_providers::data::{Constant, DataProviderBuilder};

fn make_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
}

fn build_provider() -> Box<dyn DataProvider> {
    Box::new(
        DataProviderBuilder::new()
            .read_data(
                "voltage",
                "Battery Voltage",
                &DataCategory::CurrentData,
                Constant::new(12.6).expect("constant"),
            )
            .build()
            .expect("build provider"),
    )
}

fn bench_data_read(c: &mut Criterion) {
    let provider = build_provider();
    let rt = make_runtime();

    c.bench_function("provider/data_read", |b| {
        b.to_async(&rt).iter(|| async {
            std::hint::black_box(provider.data_read("voltage", false).await.expect("read"));
        });
    });
}

criterion_group!(provider_benches, bench_data_read);
criterion_main!(provider_benches);
