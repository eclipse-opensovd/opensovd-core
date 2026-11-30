// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

// Benchmark code uses expect/unwrap for setup since criterion doesn't support Result returns
#![expect(clippy::expect_used, clippy::arithmetic_side_effects)]

mod fixture;

use std::collections::BTreeMap;
use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use fixture::{authenticator, authorizer, make_token};
use opensovd_extra::JwtAuthenticator;
use opensovd_server::{Access, Authenticator, Authorizer, Principal};

const DATA_ROUTE: &str = "/v1/components/{component_id}/data/{data_id}";
const AREA_ROUTE: &str = "/v1/areas/{area_id}";

fn request(token: &str) -> http::request::Parts {
    http::Request::get("/v1/components/ecu/data/voltage")
        .header(http::header::AUTHORIZATION, format!("Bearer {token}"))
        .body(())
        .expect("Failed to build request")
        .into_parts()
        .0
}

fn authenticate(authenticator: &JwtAuthenticator, parts: &http::request::Parts) -> Principal {
    authenticator
        .authenticate(parts)
        .expect("Authentication failed")
        .expect("No principal")
}

fn bench_authenticate_es256(c: &mut Criterion) {
    let authenticator = authenticator();
    let parts = request(&make_token());

    c.bench_function("auth/authenticate_es256", |b| {
        b.iter(|| authenticate(&authenticator, &parts));
    });
}

/// The cost follows the number of route patterns the policy tries: none
/// without a principal, a few for a data read, all of them for an area.
fn bench_authorize_rego(c: &mut Criterion) {
    let authorizer = authorizer();
    let reader = authenticate(&authenticator(), &request(&make_token()));
    let data = BTreeMap::from([("component_id", "ecu"), ("data_id", "voltage")]);
    let cases = [
        ("anonymous", DATA_ROUTE, data.clone(), None, false),
        ("data_read", DATA_ROUTE, data, Some(&reader), true),
        (
            "area",
            AREA_ROUTE,
            BTreeMap::from([("area_id", "cabin")]),
            Some(&reader),
            true,
        ),
    ];

    for (name, route, params, principal, allowed) in cases {
        let access = Access {
            method: "GET",
            route: Some(route),
            params,
            principal,
        };
        assert_eq!(authorizer.authorize(&access), allowed, "{name}");
        c.bench_function(&format!("auth/authorize_rego/{name}"), |b| {
            b.iter(|| authorizer.authorize(black_box(&access)));
        });
    }
}

criterion_group!(benches, bench_authenticate_es256, bench_authorize_rego);
criterion_main!(benches);
