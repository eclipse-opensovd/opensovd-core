# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Tests for the --mdns options."""

import sys

import pytest
from helpers import LISTENING_PATTERN
from opensovd_e2e import spawn_process

ID = "OPENSOVDTEST0001"


def test_rejects_loopback(run_gateway):
    args = ["--url", "http://127.0.0.1:0/sovd", "--mdns", ID]
    code, out = run_gateway(*args)
    assert code == 1
    assert "loopback" in out


def test_rejects_https_url_without_tls(run_gateway):
    args = ["--url", "https://0.0.0.0:0/sovd", "--mdns", ID]
    code, out = run_gateway(*args)
    assert code == 1
    assert "--tls-cert" in out


def test_failed_startup_does_not_announce(run_gateway):
    args = ["--url", "http://0.0.0.0:0/sovd", "--mdns", ID]
    code, out = run_gateway(*args, "--serve-dir", "nocolon")
    assert code == 1
    assert "Registering" not in out


@pytest.mark.parametrize("host", ["VIN_1", "-abc", "a.local", "a" * 59])
def test_rejects_invalid_host(run_gateway, host):
    args = ["--url", "http://0.0.0.0:0/sovd", "--mdns", ID, f"--mdns-host={host}"]
    code, out = run_gateway(*args)
    assert code == 1
    assert "invalid mDNS host" in out


def test_rejects_too_long_identification(run_gateway):
    code, out = run_gateway("--url", "http://0.0.0.0:0/sovd", "--mdns", "V" * 241)
    assert code == 1
    assert "mDNS identification is 241 bytes" in out


@pytest.mark.parametrize("name", ["", " ", "eth0,"])
def test_rejects_empty_interface(run_gateway, name):
    code, _ = run_gateway("--mdns", ID, "--mdns-interface", name)
    assert code == 2


def test_requires_identification(run_gateway):
    code, _ = run_gateway("--url", "http://0.0.0.0:0/sovd", "--mdns")
    assert code == 2


@pytest.mark.parametrize("value", ["", " "])
def test_rejects_empty_identification(run_gateway, value):
    code, out = run_gateway("--url", "http://0.0.0.0:0/sovd", "--mdns", value)
    assert code == 2
    assert "identification must not be empty" in out


@pytest.mark.parametrize("value", ["", " "])
def test_empty_env_disables_mdns(request, crate_binary, monkeypatch, value):
    monkeypatch.setenv("SOVD_MDNS", value)
    args = ["--url", "http://0.0.0.0:0/sovd"]
    proc = spawn_process(request.config, args, LISTENING_PATTERN, crate=crate_binary)
    try:
        assert "Registering" not in proc.stdout
    finally:
        proc.close()


def test_options_require_mdns(run_gateway):
    code, _ = run_gateway("--mdns-host", "abc")
    assert code == 2


@pytest.mark.skipif(sys.platform == "win32", reason="Unix sockets only")
def test_conflicts_with_unix_socket(run_gateway, tmp_path):
    code, _ = run_gateway("--mdns", ID, "--unix-socket", str(tmp_path / "gw.sock"))
    assert code == 2


@pytest.mark.skipif(sys.platform == "win32", reason="Unix sockets only")
def test_disabled_env_allows_unix_socket(request, crate_binary, tmp_path, monkeypatch):
    monkeypatch.setenv("SOVD_MDNS", "")
    args = ["--unix-socket", str(tmp_path / "gw.sock")]
    spawn_process(request.config, args, LISTENING_PATTERN, crate=crate_binary).close()


@pytest.mark.parametrize(
    ("name", "value"),
    [("SOVD_MDNS_HOST", "abc"), ("SOVD_MDNS_HOST", "VIN_1"), ("SOVD_MDNS_INTERFACE", ",")],
)
def test_env_options_without_mdns_are_ignored(request, crate_binary, monkeypatch, name, value):
    monkeypatch.setenv(name, value)
    args = ["--url", "http://127.0.0.1:0/sovd"]
    spawn_process(request.config, args, LISTENING_PATTERN, crate=crate_binary).close()


def test_rejects_invalid_env_host_with_mdns(run_gateway, monkeypatch):
    monkeypatch.setenv("SOVD_MDNS_HOST", "VIN_1")
    code, out = run_gateway("--url", "http://0.0.0.0:0/sovd", "--mdns", ID)
    assert code == 1
    assert 'invalid mDNS host "VIN_1"' in out
