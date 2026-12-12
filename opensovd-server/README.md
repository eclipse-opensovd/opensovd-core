<!--
SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
SPDX-License-Identifier: Apache-2.0
-->

# OpenSOVD Server

> HTTP server implementing the SOVD (Service-Oriented Vehicle Diagnostics) API.

## Features

- `jsonschema` (default) - JSON Schema support

## Example

```rust,no_run
use opensovd_core::Topology;
use opensovd_server::Server;
use tokio::net::TcpListener;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:7690").await?;
    let topology = Topology::default();

    let server = Server::builder()
        .base_uri("http://127.0.0.1:7690/sovd")?
        .listener(listener)
        .topology(topology)
        .build()?;

    server.serve().await?;
    Ok(())
}
```

## Behind a reverse proxy

Links and `Location` headers use the `Host` header and the scheme of the base URI. To name the client-facing host and scheme instead, list the proxies with `ServerBuilder::trusted_proxies` (IP addresses or CIDRs):

```rust,ignore
Server::builder().trusted_proxies(["10.0.0.0/8".parse()?])
```

Requests from these peers set the host from `host=` of the last `Forwarded` element, else the last `X-Forwarded-Host`, and the scheme from `proto=`, else the last `X-Forwarded-Proto`. Invalid values fall back to `Host` and the configured scheme. Trusted proxies must append their values to incoming forwarding headers, not prepend them. The mount path always comes from the base URI. By default no proxy is trusted and the headers are ignored; a Unix socket peer is never trusted.

## Contributing

See [CONTRIBUTING.md](../CONTRIBUTING.md) for guidelines.

## License

This project is licensed under the Apache License 2.0.
