// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Topology benchmarks.

// Benchmark code uses expect for setup/readability in non-production paths.
#![expect(clippy::expect_used)]

use criterion::{Criterion, criterion_group, criterion_main};
use opensovd_core::{Component, Topology};

const COMPONENT_COUNT: usize = 10_000;
const LOOKUP_COMPONENT_ID: &str = "c-5000";

fn make_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
}

fn build_topology(rt: &tokio::runtime::Runtime) -> Topology {
    let topology = Topology::new();
    rt.block_on(async {
        let mut t = topology.write().await;
        for index in 0..COMPONENT_COUNT {
            t.add_component(Component::new(
                format!("c-{index}"),
                format!("Component {index}"),
            ));
        }
    });
    topology
}

fn bench_get_component(c: &mut Criterion) {
    let rt = make_runtime();
    let topology = build_topology(&rt);

    c.bench_function("topology/get_component", |b| {
        b.to_async(&rt).iter(|| async {
            let state = topology.read().await;
            std::hint::black_box(
                state
                    .get_component(LOOKUP_COMPONENT_ID)
                    .expect("benchmark target component missing"),
            );
        });
    });
}

criterion_group!(topology_benches, bench_get_component);
criterion_main!(topology_benches);
