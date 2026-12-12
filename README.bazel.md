<!--
SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
SPDX-License-Identifier: Apache-2.0
-->

# Bazel Notes

The gateway builds as a native Bazel target through rules_rust and
crate_universe, aligned with the S-CORE Bazel integration approach used by
other Eclipse OpenSOVD components.

```bash
bazel build //:opensovd-gateway
bazel query //...
```

`//:opensovd-gateway` is the gateway binary target. Reusable library targets
and proxy tests are described below. For Cargo tests, see the
[Testing guide](docs/testing.md).

## Build Configuration

- Bazel 8.6.0, pinned through `.bazelversion`.
- The S-CORE Bazel registry followed by the Bazel Central Registry.
- `rules_rust` 0.70.0 as the declared dependency. Builds of this repository
  use a later upstream commit through `git_override`.
- The Rust version from `rust-toolchain.toml`, edition 2024.
- Crates from the root Cargo.toml and Cargo.lock through the Core-owned
  `crate_universe` extension. There is no separate crate-universe lockfile
  and no repin step; Cargo.lock pins the crate versions.

## Rust Target Wrappers

Workspace targets use the wrappers in `bazel/rust_crate.bzl`. Cargo
dependencies are named through `crate_deps` and `proc_macro_crate_deps`,
workspace targets through `deps`:

```starlark
load("//bazel:rust_crate.bzl", "workspace_rust_binary")

workspace_rust_binary(
    name = "my_feature_example",
    srcs = ["my_feature/my_feature.rs"],
    crate_deps = [
        "tokio",
        "tracing",
    ],
    proc_macro_crate_deps = [
        "async-trait",
    ],
    crate_name = "my_feature",
    crate_root = "my_feature/my_feature.rs",
    version = "0.1.1",
    deps = [
        "//opensovd-core:opensovd_core",
    ],
)
```

`crate_deps` and `proc_macro_crate_deps` resolve names against the Cargo
manifest next to the BUILD.bazel file, so the package has to be a workspace
member whose Cargo.toml lists those crates. When a crate's dependencies
change, update its BUILD.bazel.

## Gateway Target

The root `BUILD.bazel` exposes `//:opensovd-gateway` as the public executable.

```bash
bazel build //:opensovd-gateway
```

### Reproducible gateway build metadata

The gateway build script normally falls back to Git for its revision and date.
Git metadata is often unavailable in Bazel sandboxes, especially when this
repository is an external dependency. To supply reproducible metadata, define a
target that produces one environment file with `KEY=VALUE` lines, for example:

```text
OPENSOVD_COMMIT_SHA=f61eeeb4133e5c5a7c3541861489f12e306e4ee4
SOURCE_DATE_EPOCH=1704067200
```

Then point the public build setting at that target (which must be visible to
OpenSOVD):

```bash
bazel build //:my-gateway \
  --@opensovd_core//opensovd-cli/gateway:build_stamp=//my-package:stamp_env
```

The file is a declared build input. Changing it causes the build script to run
again. The default is an empty file, preserving the existing fallback behavior.
`SOURCE_DATE_EPOCH` is a Unix timestamp in seconds; it determines the UTC build
date. The caller is responsible for matching the revision and timestamp to the
OpenSOVD source being built.

Run the build-stamp regression check from the workspace root with
`bash opensovd-cli/gateway/tests/build_stamp_test.sh`.

For an application with its own in-process providers, the public Rust library
`@opensovd_core//:opensovd-gateway-lib` exposes the same gateway runner as the
binary. Construct a topology, parse gateway options with
`opensovd_gateway::cli::try_parse_from`, and run
`opensovd_gateway::Gateway::new(options).topology(topology).run()`. The gateway
supports the same `SOVD_*` settings, federation, authentication, TLS and mDNS as
the binary; it does not initialize tracing. `Gateway::shutdown` supplies a
shutdown future and `Gateway::auth` an application's own `Auth`. A supplied
topology cannot be combined with `--mock`, nor a supplied `Auth` with
`--auth-jwks`.

The Bazel library enables mDNS as well as the other gateway features. Consumers
can construct a topology using `@opensovd_core//:opensovd-core`,
`@opensovd_core//:opensovd-models` and `@opensovd_core//:opensovd-providers`.
They must provide compatible Rust and C/C++ toolchains.

The root package also exposes `opensovd-client`, `opensovd-server`, and
`opensovd-extra`, plus shared third-party crates such as `tokio`, `axum`, and
`jsonwebtoken`, as public aliases. Using the same targets preserves compatible
Rust crate identities when exchanging types with the gateway.

The gateway's default URL is `http://127.0.0.1:7690/sovd`; set `--url` or
`SOVD_URL` to override it.

## Reusable HTTP Upstream Proxy

The gateway's HTTP proxy is exported as `opensovd_extra::UpstreamProxy`. Cargo
consumers enable `http-proxy`, which also enables `federation`:

```toml
opensovd-extra = { git = "https://github.com/eclipse-opensovd/opensovd-core", rev = "<revision-containing-the-extraction>", default-features = false, features = ["http-proxy"] }
```

```rust
use std::time::Duration;
use opensovd_extra::{Federation, Upstream, UpstreamProxy};

let base = "http://cda:20002/vehicle/v15".parse()?;
let proxy = UpstreamProxy::new(&base, Duration::from_secs(5))?;
let upstream = Upstream::new(proxy.into_service());
let federation = Federation::new(vec![upstream], topology)?;
// Takes the upstream's entities into the topology; call it again to refresh them.
federation.sync().await;
let layer = federation.into_layer();
// Install `layer` with `ServerBuilder::inner_layer`, which puts it inside auth.
```

Federation supplies the `ServerUri` request extension, the server's API as its
client reaches it, which the proxy uses to point the links of the upstream at the
server: `Location` and the JSON members that ISO 17978-3 types as `uri-reference`.
Direct service users insert that extension themselves. The proxy speaks plain HTTP
over TCP or a Unix domain socket, with a connect timeout, bounded JSON
decoding and rewriting, and streamed non-JSON responses. Pass an `http://` base
URI without a query; the constructor uses its authority and path only. Configure
routes and discovery timeouts on `Upstream`, not on the proxy.

Bazel consumers add the public target to their Rust target's `deps`:

```starlark
deps = ["@opensovd_core//:opensovd-http-proxy"]
```

The equivalent package target is
`@opensovd_core//opensovd-extra:opensovd_extra_http_proxy`. Its Rust crate name is
`opensovd_extra`; it enables only `federation` and `http-proxy`, not authentication,
TLS, or tracing middleware. No visibility patches are needed for this target;
the workspace's full-featured extra target is also available as
`@opensovd_core//:opensovd-extra`. Consumers still provide their own compatible
Rust toolchain and any other libraries they use directly.

Proxy regression tests and a downstream-style federation usage test run with:

```bash
cargo test -p opensovd-extra --no-default-features --features http-proxy
bazel test //opensovd-extra:http_proxy_test //opensovd-extra:http_proxy_usage_test //opensovd-cli/gateway:upstream_config_test
```

## mDNS Announcer

The public `@opensovd_core//:opensovd-mdns` target exposes the mDNS announcer
as `opensovd_extra`. It enables only the `mdns` feature. When using it together
with the HTTP proxy in the same Rust target, give one dependency a distinct
Rust extern name using the `aliases` attribute:

```starlark
rust_binary(
    # ...
    aliases = {"@opensovd_core//:opensovd-mdns": "opensovd_extra_mdns"},
    deps = [
        "@opensovd_core//:opensovd-http-proxy",
        "@opensovd_core//:opensovd-mdns",
    ],
)
```

The proxy is then available as `opensovd_extra` and the announcer as
`opensovd_extra_mdns`. These are separate builds of the crate, so types from
one variant are not interchangeable with types from the other.

Run the announcer's unit tests and the combined-usage test with:

```bash
bazel test //opensovd-extra:mdns_test //opensovd-extra:mdns_http_proxy_usage_test
```

## S-CORE Compatibility

- Bazel compatibility declared as >=8.6.0.
- The Rust toolchain and the `rules_rust` override apply only to builds of
  this repository; an integrating module brings its own.
- No crate-universe lockfile is shipped. See
  [Consuming Core from Another Module](#consuming-core-from-another-module).

## Consuming Core from Another Module

Core is consumed as a source archive, not through `bazel_dep`. `rules_rust`
0.71.1 and later reject a crate universe in a non-root module that has no
lockfile, and Core ships none. The consuming module fetches the archive and
declares the `crate_index` hub itself, with Core's annotations and patches,
pointing at the archive's Cargo.lock and its own lockfile:

```starlark
http_archive = use_repo_rule("@bazel_tools//tools/build_defs/repo:http.bzl", "http_archive")

http_archive(
    name = "opensovd_core",
    integrity = "sha256-...",
    strip_prefix = "opensovd-core-<commit>",
    urls = ["https://github.com/eclipse-opensovd/opensovd-core/archive/<commit>.tar.gz"],
)

# A wrapper .bzl that re-exports rules_rust's crate extension, so the
# annotations of this hub stay separate from other crate universes.
core_crates = use_extension("//bazel/crates:core_extension.bzl", "crate")
core_crates.render_config(platforms_template = "@opensovd_core//bazel:{triple}")
core_crates.annotation(
    crate = "libc",
    patch_args = ["-p1"],
    patches = ["@opensovd_core//:patches/libc/001-qnx800-target-cfg.patch"],
    version = "=0.2.191",
)
# ... the other annotations from MODULE.bazel (aws-lc-sys, if-addrs,
# socket-pktinfo), with patches prefixed by @opensovd_core.
core_crates.from_cargo(
    name = "crate_index",
    cargo_lockfile = "@opensovd_core//:Cargo.lock",
    lockfile = "//bazel/crates:core.lock.json",
    manifests = ["@opensovd_core//:Cargo.toml"],
    skip_cargo_lockfile_overwrite = True,
    supported_platform_triples = [...],  # as in MODULE.bazel
)
use_repo(core_crates, "crate_index")
```

Keep the annotations and platform triples in sync with this repository's
MODULE.bazel when bumping the archive. A working example is
[eclipse-score/diagnostics](https://github.com/eclipse-score/diagnostics):
[MODULE.bazel](https://github.com/eclipse-score/diagnostics/blob/main/MODULE.bazel)
and
[bazel/crates/core_extension.bzl](https://github.com/eclipse-score/diagnostics/blob/main/bazel/crates/core_extension.bzl).
