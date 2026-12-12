# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Tests for the --trusted-proxy CLI option."""

import pytest
from fixtures import default_binary_args

FORWARDING = {
    "Forwarded": "host=api.example.com;proto=https",
    "X-Forwarded-Prefix": "/evil",
}


@pytest.fixture(
    scope="module",
    params=[
        pytest.param(["127.0.0.0/8"], id="trusted"),
        pytest.param(["10.0.0.0/8"], id="untrusted"),
        pytest.param([], id="default"),
    ],
)
def proxies(request):
    return request.param


@pytest.fixture(scope="module")
def binary_args(request, proxies):
    args = ["--mock"]
    for proxy in proxies:
        args += ["--trusted-proxy", proxy]
    return default_binary_args(request.config, *args)


def test_forwarding_headers_only_count_for_trusted_peers(client, proxies):
    response = client.get("/v1/components", headers=FORWARDING)
    assert response.status_code == 200
    href = response.json()["items"][0]["href"]
    if proxies == ["127.0.0.0/8"]:
        assert href.startswith("https://api.example.com/sovd/v1/components/")
    else:
        assert href.startswith(f"http://{client.addr}/sovd/v1/components/")


def test_invalid_trusted_proxy_is_a_usage_error(request, crate_binary):
    from opensovd_e2e import spawn_process

    args = default_binary_args(request.config, "--trusted-proxy", "proxy.example")
    proc = spawn_process(request.config, args, None, crate=crate_binary)
    try:
        assert proc.process is not None
        proc.process.wait(timeout=10.0)
        assert proc.process.returncode == 2
        assert "--trusted-proxy" in proc.stdout
    finally:
        proc.close()
