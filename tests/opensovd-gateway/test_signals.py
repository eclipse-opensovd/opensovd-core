# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Tests for signal handling (graceful shutdown)."""

import os
import signal
import socket
import sys
import time

import pytest
from fixtures import LISTENING_PATTERN, default_binary_args
from opensovd_e2e import spawn_process

pytestmark = pytest.mark.skipif(
    sys.platform == "win32", reason="Unix signals not supported on Windows"
)

# Signals to test for graceful shutdown - SIGINT/SIGTERM are Unix-only
SHUTDOWN_SIGNALS = [(signal.SIGINT, "SIGINT"), (signal.SIGTERM, "SIGTERM")]

# How long the gateway waits for open connections after the first signal.
SHUTDOWN_GRACE = 5.0


@pytest.fixture
def gateway(request, crate_binary):
    """Function-scoped gateway for signal testing (will be terminated)."""
    proc = spawn_process(
        request.config, default_binary_args(request.config), LISTENING_PATTERN, crate=crate_binary
    )
    yield proc
    proc.close()


def connect(gateway, request: bytes) -> socket.socket:
    """Send `request` on a new connection and give the gateway time to read it."""
    addr, transport = gateway.match.group(1), gateway.match.group(2)
    if transport != "tcp":
        pytest.skip(f"needs a plain TCP listener, not {transport}")
    host, port = addr.rsplit(":", 1)
    connection = socket.create_connection((host.strip("[]"), int(port)))
    connection.sendall(request)
    time.sleep(0.5)
    return connection


@pytest.fixture
def stalled_request(gateway):
    """A connection whose request never completes."""
    with connect(gateway, b"GET /sovd/version-info HTTP/1.1\r\nHost: localhost\r\n") as connection:
        yield connection


@pytest.mark.parametrize(("sig", "name"), SHUTDOWN_SIGNALS)
def test_graceful_shutdown(gateway, sig, name):
    """Test that the gateway shuts down gracefully on signals."""
    # Send signal to the gateway process
    gateway.process.send_signal(sig)

    # Wait for shutdown log with signal name
    gateway.wait_for(f"Shutdown signal signal={name}", timeout_seconds=5.0)

    # Wait for process to exit
    gateway.process.wait(timeout=5.0)

    # Verify clean exit
    assert gateway.process.returncode == 0


@pytest.mark.usefixtures("stalled_request")
def test_shutdown_ends_after_grace_period(gateway):
    """Test that a stalled request delays the shutdown by the grace period."""
    start = time.monotonic()
    gateway.process.send_signal(signal.SIGTERM)

    gateway.process.wait(timeout=SHUTDOWN_GRACE * 2)
    elapsed = time.monotonic() - start

    assert gateway.process.returncode == 0
    assert 'Shutdown forced reason="grace period ended"' in gateway.stdout
    assert SHUTDOWN_GRACE <= elapsed < SHUTDOWN_GRACE * 1.5


@pytest.mark.usefixtures("stalled_request")
@pytest.mark.parametrize(("sig", "name"), SHUTDOWN_SIGNALS)
def test_second_signal_ends_shutdown(gateway, sig, name):
    """Test that a second signal ends the wait for a stalled request."""
    gateway.process.send_signal(signal.SIGTERM)
    gateway.wait_for("Shutdown signal signal=SIGTERM", timeout_seconds=5.0)

    gateway.process.send_signal(sig)

    gateway.wait_for(f"Shutdown signal signal={name}", timeout_seconds=SHUTDOWN_GRACE / 2)
    gateway.wait_for('Shutdown forced reason="second signal"', timeout_seconds=1.0)
    gateway.process.wait(timeout=SHUTDOWN_GRACE / 2)
    assert gateway.process.returncode == 0


def test_blocked_file_read_does_not_delay_exit(request, crate_binary, tmp_path):
    """Test that a file read that never returns does not keep the gateway alive."""
    os.mkfifo(tmp_path / "pipe")
    args = default_binary_args(request.config, "--serve-dir", f"/ui:{tmp_path}")
    with (
        spawn_process(request.config, args, LISTENING_PATTERN, crate=crate_binary) as gateway,
        connect(gateway, b"GET /ui/pipe HTTP/1.1\r\nHost: localhost\r\n\r\n"),
    ):
        gateway.process.send_signal(signal.SIGTERM)
        gateway.wait_for("Shutdown signal signal=SIGTERM", timeout_seconds=5.0)

        gateway.process.send_signal(signal.SIGTERM)

        gateway.process.wait(timeout=SHUTDOWN_GRACE / 2)
        assert gateway.process.returncode == 0
