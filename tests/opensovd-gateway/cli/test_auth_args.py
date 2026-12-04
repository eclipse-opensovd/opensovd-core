# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Command-line checks for the auth options."""

import json

import jwt
from cryptography.hazmat.primitives.asymmetric import ec


def test_private_key_is_refused(run_gateway, tmp_path):
    private = ec.generate_private_key(ec.SECP256R1())
    jwk = jwt.get_algorithm_by_name("ES256").to_jwk(private, as_dict=True)
    jwks = tmp_path / "jwks.json"
    jwks.write_text(json.dumps({"keys": [{**jwk, "kid": "ec"}]}))
    code, out = run_gateway("--auth-jwks", str(jwks), "--auth-issuer", "OpenSOVD")
    assert code == 1
    assert "private key ec" in out


def test_policy_requires_jwks(run_gateway, tmp_path, monkeypatch):
    monkeypatch.delenv("SOVD_AUTH_JWKS", raising=False)
    policy = tmp_path / "policy.rego"
    policy.write_text("package sovd.authz\n")
    code, out = run_gateway("--auth-policy", str(policy))
    assert code == 2
    assert "--auth-jwks" in out


def test_jwks_requires_issuer(run_gateway, tmp_path, monkeypatch):
    monkeypatch.delenv("SOVD_AUTH_ISSUER", raising=False)
    jwks = tmp_path / "jwks.json"
    jwks.write_text('{"keys": []}')
    code, out = run_gateway("--auth-jwks", str(jwks))
    assert code == 2
    assert "--auth-issuer" in out


def test_issuer_requires_jwks(run_gateway, monkeypatch):
    monkeypatch.delenv("SOVD_AUTH_JWKS", raising=False)
    code, out = run_gateway("--auth-issuer", "issuer")
    assert code == 2
    assert "--auth-jwks" in out


def test_audience_requires_jwks(run_gateway, monkeypatch):
    monkeypatch.delenv("SOVD_AUTH_JWKS", raising=False)
    code, out = run_gateway("--auth-audience", "sovd")
    assert code == 2
    assert "--auth-jwks" in out


def test_issuer_must_not_be_empty(run_gateway):
    code, out = run_gateway("--auth-issuer", "")
    assert code == 2
    assert "--auth-issuer" in out


def test_policy_env_requires_jwks(run_gateway, tmp_path, monkeypatch):
    monkeypatch.delenv("SOVD_AUTH_JWKS", raising=False)
    policy = tmp_path / "policy.rego"
    policy.write_text("package sovd.authz\n")
    monkeypatch.setenv("SOVD_AUTH_POLICY", str(policy))
    code, out = run_gateway()
    assert code == 2
    assert "--auth-jwks" in out


def test_policy_data_requires_policy(run_gateway, tmp_path, monkeypatch):
    monkeypatch.delenv("SOVD_AUTH_POLICY", raising=False)
    data = tmp_path / "data.json"
    data.write_text("{}")
    code, out = run_gateway("--auth-policy-data", str(data))
    assert code == 2
    assert "--auth-policy" in out
