// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! A reader's token with the authenticator and authorizer that accept it.

use std::sync::LazyLock;

use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use opensovd_extra::{JwtAuthenticator, RegorusAuthorizer};

const BENCH_ISSUER: &str = "OpenSOVD";
const KID: &str = "bench";

static SIGNING_KEY: LazyLock<EncodingKey> = LazyLock::new(|| {
    let pkcs8 = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)
        .and_then(|key| key.to_pkcs8v1())
        .expect("Failed to generate key");
    EncodingKey::from_ec_der(pkcs8.as_ref())
});

const REGO_POLICY_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../examples/server/auth/sovd_authz.rego"
);
const REGO_DATA_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../examples/server/auth/sovd_data.json"
);

pub fn make_token() -> String {
    let now = jsonwebtoken::get_current_timestamp();
    let claims = serde_json::json!({
        "sub": "bench@example.com",
        "exp": now + 3600,
        "iat": now,
        "iss": BENCH_ISSUER,
        "roles": ["reader"],
        "scope": "read",
    });
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(KID.to_owned());
    encode(&header, &claims, &SIGNING_KEY).expect("Failed to encode JWT")
}

pub fn authenticator() -> JwtAuthenticator {
    let mut jwk =
        Jwk::from_encoding_key(&SIGNING_KEY, Algorithm::ES256).expect("Failed to build JWK");
    jwk.common.key_id = Some(KID.to_owned());
    JwtAuthenticator::new(&JwkSet { keys: vec![jwk] }, BENCH_ISSUER, &[])
        .expect("Failed to load JWKS")
}

pub fn authorizer() -> RegorusAuthorizer {
    RegorusAuthorizer::from_paths(&[REGO_POLICY_PATH], &[REGO_DATA_PATH])
        .expect("Failed to load rego policy")
}
