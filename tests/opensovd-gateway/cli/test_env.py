# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Tests for options set through their SOVD_* environment variables."""

import sys

import pytest
from fixtures import LISTENING_PATTERN
from opensovd_e2e import spawn_process

URL = ["--url", "http://127.0.0.1:0/sovd"]


def run(request, crate_binary, *args):
    proc = spawn_process(request.config, list(args), None, crate=crate_binary)
    assert proc.process is not None
    try:
        proc.process.wait(timeout=10.0)
        return proc.process.returncode, proc.stdout
    finally:
        proc.close()


def test_cors_credentials(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_CORS_ORIGIN", "*")
    monkeypatch.setenv("SOVD_CORS_CREDENTIALS", "true")
    code, out = run(request, crate_binary, *URL)
    assert code == 2
    assert "wildcard '*'" in out


def test_list_is_comma_separated(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_CORS_ORIGIN", "http://a.example,*")
    monkeypatch.setenv("SOVD_CORS_CREDENTIALS", "true")
    code, out = run(request, crate_binary, *URL)
    assert code == 2
    assert "wildcard '*'" in out


def test_command_line_takes_precedence(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_CORS_ORIGIN", "*")
    monkeypatch.setenv("SOVD_CORS_CREDENTIALS", "true")
    args = [*URL, "--cors-origin", "http://a.example"]
    spawn_process(request.config, args, LISTENING_PATTERN, crate=crate_binary).close()


def test_tls_client_auth(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_TLS_CLIENT_AUTH", "optional")
    code, out = run(request, crate_binary, *URL)
    assert code == 2
    assert "--tls-client-ca" in out


def test_trusted_proxy_list_is_comma_separated(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_TRUSTED_PROXY", "127.0.0.0/8,::1,192.168.1.1")
    spawn_process(request.config, URL, LISTENING_PATTERN, crate=crate_binary).close()


def test_invalid_trusted_proxy(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_TRUSTED_PROXY", "10.0.0.0/8,nonsense")
    code, out = run(request, crate_binary, *URL)
    assert code == 2
    assert "--trusted-proxy" in out


def test_serve_dir(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_SERVE_DIR", "nocolon")
    code, out = run(request, crate_binary, *URL)
    assert code == 1
    assert "PATH:DIRECTORY" in out


def test_mock(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_MOCK", "true")
    proc = spawn_process(request.config, URL, LISTENING_PATTERN, crate=crate_binary)
    try:
        assert "Mock topology enabled" in proc.stdout
    finally:
        proc.close()


def test_flag_set_to_false_stays_off(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_MOCK", "false")
    proc = spawn_process(request.config, URL, LISTENING_PATTERN, crate=crate_binary)
    try:
        assert "Mock topology enabled" not in proc.stdout
    finally:
        proc.close()


def test_flag_takes_only_true_or_false(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_MOCK", "1")
    code, out = run(request, crate_binary, *URL)
    assert code == 2
    assert "--mock" in out


@pytest.mark.skipif(sys.platform == "win32", reason="Unix sockets only")
def test_unix_socket(request, crate_binary, monkeypatch):
    monkeypatch.setenv("SOVD_UNIX_SOCKET", "/nonexistent/gw.sock")
    code, out = run(request, crate_binary)
    assert code == 1
    assert "unix socket /nonexistent/gw.sock" in out
