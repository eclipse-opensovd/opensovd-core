# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Validation of the --tls-* options; every case must exit before listening."""


def test_key_requires_cert(run_gateway, tls_certs):
    code, out = run_gateway("--tls-key", str(tls_certs["server_key"]))
    assert code == 2
    assert "--tls-cert" in out


def test_cert_requires_key(run_gateway, tls_certs):
    code, out = run_gateway("--tls-cert", str(tls_certs["server_crt"]))
    assert code == 2
    assert "--tls-key" in out


def test_client_ca_requires_cert(run_gateway, tls_certs):
    code, out = run_gateway("--tls-client-ca", str(tls_certs["ca_crt"]))
    assert code == 2
    assert "--tls-cert" in out


def test_client_auth_requires_client_ca(run_gateway):
    code, out = run_gateway("--tls-client-auth", "optional")
    assert code == 2
    assert "--tls-client-ca" in out


def test_cert_requires_https_url(run_gateway, tls_certs):
    code, out = run_gateway(
        "--url",
        "http://127.0.0.1:0/sovd",
        "--tls-cert",
        str(tls_certs["server_crt"]),
        "--tls-key",
        str(tls_certs["server_key"]),
    )
    assert code == 1
    assert "https://" in out
