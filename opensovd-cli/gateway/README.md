<!--
SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
SPDX-License-Identifier: Apache-2.0
-->

# OpenSOVD Gateway

> HTTP gateway server for OpenSOVD vehicle diagnostics.

[![CI](https://github.com/eclipse-opensovd/opensovd-core/actions/workflows/ci.yaml/badge.svg?event=push&branch=main)](https://github.com/eclipse-opensovd/opensovd-core/actions/workflows/ci.yaml?query=event%3Apush+branch%3Amain)
[![Coverage](https://img.shields.io/endpoint?url=https://eclipse-opensovd.github.io/opensovd-core/gateway/x86_64-unknown-linux-gnu/coverage/badge.json)](https://eclipse-opensovd.github.io/opensovd-core/gateway/x86_64-unknown-linux-gnu/coverage/html/)
[![GHCR](https://img.shields.io/badge/ghcr.io-opensovd--gateway-blue?logo=github)](https://ghcr.io/eclipse-opensovd/opensovd-gateway)
[![Chat](https://img.shields.io/badge/chat-slack-blue?logo=slack)](https://app.slack.com/client/T02MS1M89UH/C0958MQNGP2)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](../../LICENSE)
[![Good First Issues](https://img.shields.io/github/issues-search/eclipse-opensovd/opensovd-core?query=is%3Aopen%20label%3A%22good%20first%20issue%22%20label%3Abin%3Agateway&label=good%20first%20issues&color=blue)](https://github.com/eclipse-opensovd/opensovd-core/issues?q=is%3Aopen%20label%3A%22good%20first%20issue%22%20label%3Abin%3Agateway)

Exposes [OpenSOVD](https://github.com/eclipse-opensovd/opensovd-core) diagnostic services over HTTP, implementing the [SOVD](https://www.iso.org/standard/86587.html) REST API.

## Usage

```bash
# Listen on 127.0.0.1:7690 (default)
opensovd-gateway

# Listen on all interfaces
opensovd-gateway --url http://0.0.0.0:8080/sovd

# Listen on a Unix socket
opensovd-gateway --unix-socket /tmp/opensovd.sock

# Listen on an abstract Unix socket (Linux)
opensovd-gateway --unix-socket @opensovd

# Enable mock topology for testing
opensovd-gateway --mock

# Announce via mDNS on the diagnostic port
opensovd-gateway --url http://0.0.0.0:7690/sovd --mdns-id ABC123456789 --mdns-interface eth1

# Forward what the gateway does not serve to a classic diagnostic adapter (CDA)
opensovd-gateway --mock --upstream-url http://localhost:20002/vehicle/v15

# The same over a Unix domain socket: unix:<socket>[:<base path>]
opensovd-gateway --mock --upstream-url unix:///run/cda.sock:/vehicle/v15
```

Mock data comes from the shared `opensovd-mocks` crate used across examples and tests.

## Options

Every option can also be set through an environment variable named after it, such as `SOVD_TLS_CLIENT_CA` for `--tls-client-ca`. The command line takes precedence. Repeatable options take a comma-separated list, flags take `true` or `false`.

| Option          | Description                                          |
|-----------------|------------------------------------------------------|
| `--url`         | Server URL with base URI path (default: `http://127.0.0.1:7690/sovd`) |
| `--unix-socket` | Unix socket path (`@` prefix for abstract sockets)   |
| `--mock`        | Enable mock entities for testing                     |
| `--serve-dir`   | Serve static files (`PATH:DIRECTORY`)                |

### CORS Options

| Option               | Description                        |
|----------------------|------------------------------------|
| `--cors-origin`      | Allowed origins (`*` for any)      |
| `--cors-method`      | Allowed methods (`*` for any)      |
| `--cors-header`      | Allowed headers (`*` for any)      |
| `--cors-credentials` | Allow credentials                  |
| `--cors-max-age`     | Preflight cache duration (seconds) |

### TLS Options

| Option              | Description                                                        |
|---------------------|--------------------------------------------------------------------|
| `--tls-cert`        | Server certificate chain (PEM); requires an `https://` `--url`     |
| `--tls-key`         | Server private key (PEM)                                           |
| `--tls-client-ca`   | Client CA bundle (PEM), repeatable; enables mTLS                   |
| `--tls-client-auth` | `required` (default) rejects clients without a certificate; `optional` accepts them |

An `https://` `--url` without `--tls-cert` only advertises https, for a TLS-terminating proxy in front of the gateway.

### mDNS Options

Announces the gateway as `_sovd._tcp` with the `identification` and `accessurl` TXT records. Loopback addresses are rejected. `0.0.0.0` announces all IPv4 addresses, `[::]` all addresses the listener accepts. UDP port 5353 must be open.

| Option             | Description                                                   |
|--------------------|---------------------------------------------------------------|
| `--mdns-id`        | Vehicle identification to announce, e.g. the VIN              |
| `--mdns-host`      | Host label published as `HOST.local` (default: derived from the identification) |
| `--mdns-interface` | Announce only on these interfaces, repeatable                 |

### Upstream Options

The upstream is optional: without `--upstream-url`, or with an empty `SOVD_UPSTREAM_URL`, the gateway answers every request itself. With it, requests the gateway does not serve itself go to an upstream SOVD server, such as a [classic diagnostic adapter](https://github.com/eclipse-opensovd/classic-diagnostic-adapter) (CDA), after auth. The path below the gateway's API version, without a trailing slash, and the query, are appended to the URL: `/sovd/v1/components/flxc1000/faults?x=1` goes to `http://localhost:20002/vehicle/v15/components/flxc1000/faults?x=1`. Method, headers (but hop-by-hop ones) and body pass unchanged, and the upstream's response is not returned verbatim: its status and headers are kept, but its references to itself are replaced.
Links to the upstream's API refer to the gateway, so clients discover the upstream's resources through the gateway and its auth: `Location`, and in JSON bodies the members that ISO 17978-3 types as `uri-reference`, such as `href`, `base_uri` and the links to the collections of an entity, if they start with a URL or the path of the upstream's API. Nothing else changes: keys, error messages and data values, including the `data` of a data resource, stay as the upstream wrote them, as does a body that is no valid JSON.

`GET /components` and `GET /apps` list the upstream's entities next to the gateway's, whose entity wins when both have an id. If the upstream is unreachable or does not answer the list in time, the gateway lists its own entities.

`GET /` adds the links of the upstream's own root, pointing at the gateway, which keeps what it advertises itself. An upstream without a root adds nothing. The server-level resource collections, such as `/data` and `/faults`, go to the upstream, as the gateway holds none but `/updates` with an update provider.

| Request below `{base}/v1`                                          | Answered by |
|--------------------------------------------------------------------|-------------|
| `/components/{id}/**`, `/apps/{id}/**` with an `id` the gateway does not hold | upstream |
| `/functions`, `/functions/**`                                      | upstream |
| `/locks`, `/locks/{lock_id}` (vehicle level)                       | gateway, on all upstreams |
| `/authorize`                                                       | gateway     |
| `/x-*`, `/x-*/**` (custom collections)                             | upstream |
| Everything else, including all paths below held entities           | gateway     |

The gateway answers `/authorize` itself and never forwards it: with 404, as clients get tokens from their issuer, unless an embedding application serves it with `Auth::with_authorize`. The upstreams and their routes are logged at startup, at debug level. An upstream that is not available answers **504** with the `server-unavailable` vendor code: one that cannot be reached, that does not answer in time, before the one that has an entity or when none has it, or that does not start its response to a forwarded request within `--upstream-request-timeout`. An upstream that answers what the gateway cannot read answers **502** with the `upstream-invalid-response` vendor code. With `--auth-policy`, a forwarded request on a path the gateway does not route has no `route` in the policy input.

A vehicle lock applies to everything the gateway serves from its upstreams, so it holds on all of them: `POST /locks` acquires a lock from each upstream, in the configured order, and answers with one id of the gateway, which keeps no state about locks. If an upstream refuses, including one without locks, or cannot be reached, the locks acquired so far are released and its answer is the answer, with the `upstream-error` vendor code if it is no SOVD error. `POST /locks` fails on a lock that an upstream holds outside the gateway, which `GET /locks` lists as a lock of one part. Entities the gateway serves itself are not locked yet. A `break_lock` that some upstreams grant and another refuses leaves the locks those broke broken, as SOVD has no way to ask first. [Vehicle locks across upstreams](../../docs/vehicle-locks.md) describes how a lock behaves, with examples and how clients recover.

An upstream may also be reached over a Unix domain socket, as `unix:<socket>[:<base path>]`, such as `unix:///run/cda.sock:/vehicle/v15`: the socket is an absolute path, or `@name` for an abstract socket on Linux, and may contain `:` but not `:/`, which starts the base path. The base path, which may be left out, is the path of the upstream's API as in an `http://` URL. Requests, responses, and errors are the same as for an `http://` upstream, and both kinds can be mixed.

With several upstreams, by repeating `--upstream-url` or separating the URLs by commas, all of them serve their entities and list them. An entity id has to be unique across the upstreams. The first one that has an id answers for it, and one before it that refuses the client or fails answers instead, as it may have the entity too, and everything else in the table goes to the first upstream. Entities may come and go at runtime. The gateway passes the client's token on unchanged and stores none, so every upstream has to accept the same token and see the same `sub`, as locks are owned by it. How an upstream validates the token is up to its implementor. The locks of an entity stay with the entity.

| Option                  | Description                                                                 |
|-------------------------|-----------------------------------------------------------------------------|
| `--upstream-url`             | Base URL of an upstream API, `http://` or `unix:<socket>[:<base path>]`, repeatable or comma-separated (`SOVD_UPSTREAM_URL`, comma-separated only) |
| `--upstream-config`          | TOML file that lists the upstreams instead of `--upstream-url`, see [Upstream configuration file](#upstream-configuration-file) (`SOVD_UPSTREAM_CONFIG`) |
| `--upstream-connect-timeout` | Seconds to wait for a connection to the upstream, default 5 (`SOVD_UPSTREAM_CONNECT_TIMEOUT`) |
| `--upstream-discovery-timeout` | Seconds an upstream gets to answer `/`, `/components` and `/apps`, and the look for the owner of an entity, default 5 (`SOVD_UPSTREAM_DISCOVERY_TIMEOUT`). Other requests have `--upstream-request-timeout` |
| `--upstream-request-timeout` | Seconds an upstream gets for the head of its response to a forwarded request, including sending the request body, default 60, 0 for none (`SOVD_UPSTREAM_REQUEST_TIMEOUT`). Without it in time the gateway answers **504** with the `server-unavailable` vendor code. A response body that follows, such as server-sent events, is not cut |

#### Upstream configuration file

`--upstream-config <file>` reads the upstreams from a TOML file instead of `--upstream-url`, and the two cannot be combined. Each `[[upstream]]` table is one upstream, and their order in the file is the order of the upstreams, which decides between equal entity ids as described above.

```toml
[[upstream]]
url = "http://localhost:20002/vehicle/v15"

[[upstream]]
url = "unix:///run/other.sock:/sovd"
connect_timeout = 2
discovery_timeout = 3
request_timeout = 0
```

`url` is required and takes the same values as `--upstream-url`. The timeouts are optional, in seconds, and replace `--upstream-connect-timeout`, `--upstream-discovery-timeout` and `--upstream-request-timeout` for that upstream, which still apply to the upstreams that leave them out. As for the option, a `request_timeout` of 0 means none. Unknown keys, a missing `url` and a timeout that is no whole number of seconds are errors at startup, as is an upstream given twice.

### Auth Options

Tokens are verified with the JSON Web Key Set from `--auth-jwks` and must name their key with `kid`; with `--auth-audience`, their `aud` must name one of the audiences. Only RSA keys of 2048 to 8192 bits, P-256, P-384 and Ed25519 keys are used, others are skipped with a warning; a symmetric or private key, two usable keys with the same `kid` or no usable key stops the gateway. Without `--auth-policy`, every valid token is allowed. The policy decides with `data.sovd.authz.allow` on `method` (HEAD reported as GET), `route` (the matched template relative to the mount path, e.g. `/v1/components/{component_id}`), decoded `params` and, for authenticated callers, `principal` (`subject`, `roles`, `scopes`, `claims`). See [the example policy](../../examples/server/auth/sovd_authz.rego).

| Option               | Description                                                    |
|----------------------|----------------------------------------------------------------|
| `--auth-jwks`        | JSON Web Key Set file with the token signing keys              |
| `--auth-issuer`      | The `iss` claim tokens must carry; required with `--auth-jwks` |
| `--auth-audience`    | Accepted `aud` claim, repeatable                               |
| `--auth-policy`      | Rego policy file, repeatable; requires `--auth-jwks`           |
| `--auth-policy-data` | JSON data file for the policy, repeatable                      |

With gateway auth, whoever issues tokens has to be covered by `--auth-jwks`, `--auth-issuer` and `--auth-audience`, and `/authorize` is checked like any other request. The default security plugin of the CDA issues HS256 tokens without `kid`, which never pass.

## Contributing

See [CONTRIBUTING.md](../../CONTRIBUTING.md) for guidelines.

## License

This project is licensed under the Apache License 2.0.
