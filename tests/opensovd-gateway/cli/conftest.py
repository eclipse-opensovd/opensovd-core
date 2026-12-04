# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Shared fixtures for the command-line tests."""

import subprocess

import pytest
from opensovd_e2e import ProcessUnderTest, spawn_process


class GatewayRun:
    """Runs the gateway until it exits.

    The last process stays in `process`, where the failure report finds its output.
    """

    def __init__(self, config: pytest.Config, crate: str) -> None:
        self.config = config
        self.crate = crate
        self.process: ProcessUnderTest | None = None

    def __call__(self, *args: str) -> tuple[int, str]:
        proc = spawn_process(self.config, list(args), None, crate=self.crate)
        self.process = proc
        assert proc.process is not None
        try:
            code = proc.process.wait(timeout=10.0)
        except subprocess.TimeoutExpired:
            pytest.fail("gateway did not exit", pytrace=False)
        finally:
            proc.close()
        return code, proc.stdout


@pytest.fixture
def run_gateway(request, crate_binary) -> GatewayRun:
    """Run the gateway until it exits; returns its exit code and output."""
    return GatewayRun(request.config, crate_binary)
