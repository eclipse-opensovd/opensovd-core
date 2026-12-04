# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Tests for the /version-info endpoint."""

from helpers import validate_schema


def test_version_info(client):
    """Test that /version-info returns SOVD info without schema."""
    response = client.get("/version-info")
    assert response.status_code == 200
    data = response.json()
    assert "sovd_info" in data
    assert "schema" not in data
    assert len(data["sovd_info"]) > 0
    info = data["sovd_info"][0]
    assert "version" in info
    assert "base_uri" in info


def test_version_info_with_schema(client):
    """Test that /version-info returns valid schema when requested."""
    response = client.get("/version-info", params={"include-schema": "true"})
    assert response.status_code == 200
    data = response.json()
    assert "sovd_info" in data
    validate_schema(data)
