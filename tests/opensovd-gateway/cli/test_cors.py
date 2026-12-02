# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Tests for the --cors-* CLI options (CORS validation)."""

import pytest


@pytest.mark.parametrize(
    "args",
    [
        pytest.param(
            ["--cors-origin", "*", "--cors-credentials"],
            id="wildcard-origin-with-credentials",
        ),
        pytest.param(
            ["--cors-origin", "http://localhost", "--cors-header", "*", "--cors-credentials"],
            id="wildcard-header-with-credentials",
        ),
        pytest.param(
            ["--cors-origin", "*", "--cors-header", "*", "--cors-credentials"],
            id="wildcard-both-with-credentials",
        ),
    ],
)
def test_cors_validation_rejects_wildcard_with_credentials(run_gateway, args):
    """Test that wildcard origins/headers with credentials are rejected.

    tower-http panics at runtime when credentials are combined with wildcard
    origins or headers. The CLI validates this upfront and exits with an error.
    """
    code, out = run_gateway(*args)
    assert code == 2
    assert "error:" in out
    assert "wildcard '*'" in out
    assert "credentials" in out
