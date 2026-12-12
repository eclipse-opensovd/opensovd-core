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

# Forward what the gateway does not serve to the upstreams in upstreams.toml,
# such as a classic diagnostic adapter (CDA), see "Upstream Options"
opensovd-gateway --mock --upstream-config upstreams.toml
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

Upstreams are optional: without `--upstream-config`, the gateway answers every request itself. With it, requests the gateway does not serve itself go to an upstream SOVD server listed in the file, such as a [classic diagnostic adapter](https://github.com/eclipse-opensovd/classic-diagnostic-adapter) (CDA), after auth. The path below the gateway's API version, without a trailing slash, and the query, are appended to the `url` of the upstream: `/sovd/v1/components/flxc1000/faults?x=1` goes to `http://localhost:20002/vehicle/v15/components/flxc1000/faults?x=1`. Method, headers (but hop-by-hop ones) and body pass unchanged, and the upstream's response is not returned verbatim: its status and headers are kept, but its references to itself are replaced.
Links to the upstream's API refer to the gateway, so clients discover the upstream's resources through the gateway and its auth: `Location`, and in JSON bodies the members that ISO 17978-3 types as `uri-reference`, such as `href`, `base_uri` and the links to the collections of an entity, if they start with a URL or the path of the upstream's API. Nothing else changes: keys, error messages and data values, including the `data` of a data resource, stay as the upstream wrote them, as does a body that is no valid JSON.

The gateway asks each upstream for its components, apps and areas at start, and keeps them in its topology as entities of that upstream. `GET /components`, `GET /apps` and `GET /areas` are answered by the gateway from that topology, so they list the upstream's entities next to the gateway's own without asking the upstream, and are the same for every client. The gateway's own entity wins when both have an id, and then the upstreams in the order of the file; the entity that lost is skipped and logged with both owners. The lists are requested without a token, so an upstream has to list its entities without one: an upstream that refuses, is unreachable, or does not answer in time is not listed, or keeps the entities it had at the last refresh, and the failure is logged. Subcomponents of an upstream are not asked for yet.

`GET /` adds the links of the upstream's own root, pointing at the gateway, which keeps what it advertises itself. An upstream without a root adds nothing. The server-level resource collections, such as `/data` and `/faults`, go to the upstream, as the gateway holds none but `/updates` with an update provider.

| Request below `{base}/v1`                                          | Answered by |
|--------------------------------------------------------------------|-------------|
| `/components/{id}/**`, `/apps/{id}/**`, `/areas/{id}/**` of an entity an upstream owns | upstream that owns it |
| `/functions`, `/functions/**`                                      | upstream |
| `/locks`, `/locks/{lock_id}` (vehicle level)                       | gateway, on all upstreams |
| `/authorize`                                                       | gateway     |
| `/x-*`, `/x-*/**` (custom collections)                             | upstream |
| Everything else, including all paths below held entities           | gateway     |

The gateway answers `/authorize` itself and never forwards it: with 404, as clients get tokens from their issuer, unless an embedding application serves it with `Auth::with_authorize`. The upstreams and their routes are logged at startup, at debug level. An upstream that is not available answers **504** with the `server-unavailable` vendor code for requests into its entities, which stay listed. An upstream that answers what the gateway cannot read answers **502** with the `upstream-invalid-response` vendor code. With `--auth-policy`, a forwarded request on a path the gateway does not route has no `route` in the policy input.

A vehicle lock applies to everything the gateway serves from its upstreams, so it holds on all of them: `POST /locks` acquires a lock from each upstream, in the configured order, and answers with one id of the gateway, which keeps no state about locks. If an upstream refuses, including one without locks, or cannot be reached, the locks acquired so far are released and its answer is the answer, with the `upstream-error` vendor code if it is no SOVD error. `POST /locks` fails on a lock that an upstream holds outside the gateway, which `GET /locks` lists as a lock of one part. Entities the gateway serves itself are not locked yet. A `break_lock` that some upstreams grant and another refuses leaves the locks those broke broken, as SOVD has no way to ask first. [Vehicle locks across upstreams](../../docs/vehicle-locks.md) describes how a lock behaves, with examples and how clients recover.

An upstream may also be reached over a Unix domain socket, as `unix:<socket>[:<base path>]`, such as `unix:///run/cda.sock:/vehicle/v15`: the socket is an absolute path, or `@name` for an abstract socket on Linux, and may contain `:` but not `:/`, which starts the base path. The base path, which may be left out, is the path of the upstream's API as in an `http://` URL. Requests, responses, and errors are the same as for an `http://` upstream, and both kinds can be mixed.

With several `[[upstream]]` tables in the file, all of them serve their entities and list them. An entity id has to be unique across the upstreams. The first one in the file that has an id owns it, and everything else in the table goes to the first upstream. A request into an entity goes to its owner, which the topology names, so no upstream is asked which has it.

The topology is refreshed from all upstreams, in one write, when a request names an entity the gateway does not know, at most once every 5 seconds, and then that request is answered as usual, with 404 if the entity is still unknown. With `--upstream-refresh-interval`, it is also refreshed periodically; that is off by default. An entity an upstream removed stays listed until a refresh no longer has it, and one that moved goes to its old owner until then. The gateway passes the client's token on unchanged and stores none, so every upstream has to accept the same token and see the same `sub`, as locks are owned by it. How an upstream validates the token is up to its implementor. The locks of an entity stay with the entity.

| Option              | Description                                                                 |
|---------------------|-----------------------------------------------------------------------------|
| `--upstream-config` | TOML file that lists the upstreams, see [Upstream configuration file](#upstream-configuration-file) (`SOVD_UPSTREAM_CONFIG`) |
| `--upstream-refresh-interval` | Seconds between two periodic refreshes of the upstreams' entities, default 0 for none (`SOVD_UPSTREAM_REFRESH_INTERVAL`) |

#### Upstream configuration file

`--upstream-config <file>` is the only way to configure upstreams. Each `[[upstream]]` table is one upstream, and their order in the file is the order of the upstreams, which decides between equal entity ids as described above.

```toml
[[upstream]]
url = "http://localhost:20002/vehicle/v15"

[[upstream]]
url = "unix:///run/other.sock:/sovd"
connect_timeout = 2
discovery_timeout = 3
```

| Key                 | Description                                                                 |
|---------------------|-----------------------------------------------------------------------------|
| `url`               | Required. Base URL of the upstream's API, `http://` or `unix:<socket>[:<base path>]`, without a query |
| `connect_timeout`   | Seconds to wait for a connection to the upstream, default 5 |
| `discovery_timeout` | Seconds the upstream gets to answer `/` and each of the lists `/components`, `/apps` and `/areas`, default 5 |

Forwarded requests have no timeout. Unknown keys, a missing `url`, a timeout that is no whole number of seconds, a URL that is not `http://` or has a query, and an upstream listed twice are errors at startup that name the file and the entry.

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

## Testing against a real CDA

`tests/opensovd-gateway/cli/test_cda_e2e.py` runs the gateway with a real classic diagnostic adapter as its only upstream and checks, through the gateway only, that the CDA's ECUs are listed, that the links in the replies point at the gateway and answer, that one data list and one data read work, and that no reply names the CDA's host and port. It is skipped unless `OPENSOVD_E2E_CDA_URL` is set.

Start the CDA test container from the classic-diagnostic-adapter repository, which runs the services `ecu-sim` and `cda` (CDA on port 20002):

```bash
docker compose -f testcontainer/docker-compose.yml up -d ecu-sim cda
OPENSOVD_E2E_CDA_URL=http://localhost:20002/<base path> mise run test:integration gateway -- -m cda
```

`OPENSOVD_E2E_CDA_URL` is the full API base URL of the CDA. `OPENSOVD_E2E_CDA_LIMIT` (default 5) bounds the number of components and capabilities visited.

## Contributing

See [CONTRIBUTING.md](../../CONTRIBUTING.md) for guidelines.

## License

This project is licensed under the Apache License 2.0.
