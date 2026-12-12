# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Opt-in end-to-end test of the gateway in front of a real classic diagnostic adapter (CDA).

Runs only when OPENSOVD_E2E_CDA_URL holds the full API base URL of a running CDA,
such as http://localhost:20002/vehicle/v15. OPENSOVD_E2E_CDA_LIMIT bounds how many
components and capabilities are visited (default 5). Everything is requested through
the gateway, except the reference list of the CDA.
"""

import os
from urllib.parse import urlsplit

import httpx
import pytest
from fixtures import default_binary_args

CDA_URL = os.environ.get("OPENSOVD_E2E_CDA_URL", "").rstrip("/")
LIMIT = int(os.environ.get("OPENSOVD_E2E_CDA_LIMIT") or 5)
# The CDA talks to a simulated ECU, which can be slow.
TIMEOUT = 60.0
CAPABILITIES = ("data", "faults", "operations", "configurations", "locks")

pytestmark = [
    pytest.mark.cda,
    pytest.mark.skipif(
        not CDA_URL, reason="OPENSOVD_E2E_CDA_URL is not set (no CDA to test against)"
    ),
]


@pytest.fixture(scope="module")
def cda_host():
    return urlsplit(CDA_URL).netloc


@pytest.fixture(scope="module")
def binary_args(request, tmp_path_factory):
    """Run the gateway with the CDA as its only upstream."""
    config = tmp_path_factory.mktemp("cda") / "upstreams.toml"
    config.write_text(f'[[upstream]]\nurl = "{CDA_URL}"\n')
    return default_binary_args(request.config, "--upstream-config", str(config))


@pytest.fixture(scope="module")
def checked_get(client, cda_host):
    """GET through the gateway, and check that nothing leaks the CDA's address."""

    def get(url):
        response = client.get(url, timeout=TIMEOUT)
        assert cda_host not in response.text, f"{url}: body names {cda_host}"
        for name, value in response.headers.items():
            assert cda_host not in value, f"{url}: header {name} names {cda_host}"
        return response

    return get


def assert_served(response, url):
    """A 2xx, or a SOVD error for a resource the ECU lacks, but no gateway failure."""
    assert response.status_code not in (502, 504), f"{url}: {response.status_code}"
    assert response.status_code < 500 or response.status_code == 501, (
        f"{url}: {response.status_code}"
    )


def links(body, keys):
    """The string values of the given keys at the top level of a reply."""
    return {key: body[key] for key in keys if isinstance(body.get(key), str)}


@pytest.fixture(scope="module")
def components(client, checked_get):
    response = checked_get("/v1/components")
    assert response.status_code == 200
    return response.json()["items"]


def test_components_list_the_ecus_of_the_cda(components):
    direct = httpx.get(f"{CDA_URL}/components", timeout=TIMEOUT)
    assert direct.status_code == 200
    expected = {item["id"] for item in direct.json()["items"]}
    assert expected, "the CDA lists no components"
    assert expected <= {item["id"] for item in components}


def test_links_of_components_point_at_the_gateway(client, checked_get, cda_host, components):
    for item in components[:LIMIT]:
        href = item["href"]
        assert href.startswith(client.base_url), href
        response = checked_get(href)
        assert response.status_code == 200, href
        found = links(response.json(), ("href", *CAPABILITIES))
        assert found.get("href", href).startswith(client.base_url), found
        for name, link in found.items():
            assert link.startswith(client.base_url), f"{href}: {name} is {link}"
        for name, link in list(found.items())[:LIMIT]:
            if name == "href":
                continue
            answer = checked_get(link)
            assert_served(answer, link)
            assert cda_host not in answer.headers.get("location", ""), link


def test_data_list_and_read(client, checked_get, components):
    for item in components[:LIMIT]:
        body = checked_get(item["href"]).json()
        if not isinstance(body.get("data"), str):
            continue
        listing = checked_get(body["data"])
        assert listing.status_code == 200, body["data"]
        ids = [entry["id"] for entry in listing.json()["items"] if "id" in entry]
        if not ids:
            continue
        reads = [checked_get(f"{body['data']}/{data_id}") for data_id in ids[:LIMIT]]
        for read in reads:
            assert_served(read, body["data"])
        assert any(read.is_success for read in reads), [read.status_code for read in reads]
        return
    pytest.skip(f"none of the first {LIMIT} components has data")
