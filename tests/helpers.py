# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""OpenSOVD-core test helpers: startup-banner pattern, URL mapping, --url args, schema check."""

import re

import jsonschema

# The OpenSOVD server announces its bound address on stdout in this form:
#   Listening addr=127.0.0.1:7690 type=tcp base=/sovd
LISTENING_PATTERN = re.compile(r"Listening addr=(\S+) type=(tcp|unix|abstract|tls) base=(\S+)")


def listening_url(match: re.Match) -> str:
    """Build a base URL string from a LISTENING_PATTERN match.

    The match is expected to capture (addr, transport, base) in groups 1-3.
    """
    addr, transport, base = match.group(1), match.group(2), match.group(3)
    if transport == "tcp":
        return f"http://{addr}{base}"
    if transport == "tls":
        return f"https://{addr}{base}"
    return f"http://localhost{base}"


def default_binary_args(*extra: str) -> list[str]:
    """Build binary args: an ephemeral-port URL, https when serving TLS, plus extras."""
    scheme = "https" if "--tls-cert" in extra else "http"
    return ["--url", f"{scheme}://127.0.0.1:0/sovd", *extra]


def validate_schema(data: dict) -> None:
    """Validate response data against the schema it carries."""
    assert "schema" in data, "expected schema with include-schema=true"
    jsonschema.validate(instance=data, schema=data["schema"], cls=jsonschema.Draft202012Validator)
