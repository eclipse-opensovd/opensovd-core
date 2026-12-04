# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Tests for the --url CLI option."""

import pytest


@pytest.mark.parametrize(
    "url",
    [
        pytest.param("/sovd", id="without-authority"),
        pytest.param("http://[::1/sovd", id="malformed"),
    ],
)
def test_invalid_url_is_a_usage_error(run_gateway, url):
    code, out = run_gateway("--url", url)
    assert code == 2
    assert "invalid value" in out
    assert "--url" in out
