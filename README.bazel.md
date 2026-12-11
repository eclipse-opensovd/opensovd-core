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

`//:opensovd-gateway` is the gateway binary target. The root package also
exposes library aliases, described below; other package-local targets are
internal. Hosts with C or C++ components also use `//opensovd-ffi:opensovd_ffi`,
`//opensovd-ffi:c_api` and `//opensovd-ffi:cpp_api`. There are no Bazel test
targets. Tests run through Cargo, see the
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
`bash opensovd-cli/gateway/tests/build_stamp_test.sh`. CI runs this check too.

## Library Targets

The root package exposes the workspace libraries `opensovd-client`,
`opensovd-core`, `opensovd-extra`, `opensovd-models`, `opensovd-providers` and
`opensovd-server`, plus shared third-party crates such as `tokio`, `axum` and
`jsonwebtoken`, as public aliases:

```starlark
deps = [
    "@opensovd_core//:opensovd-client",
    "@opensovd_core//:tokio",
]
```

Using the same targets as Core preserves compatible Rust crate identities when
exchanging types with Core libraries. Consumers must provide compatible Rust
and C/C++ toolchains.

CI also builds `tests/bazel_consumer` as a separate module with a local path
override for Core, exercising the checked-out sources as an external dependency.

## S-CORE Compatibility

- Bazel compatibility declared as >=8.6.0.
- The Rust toolchain and the `rules_rust` override apply only to builds of
  this repository; an integrating module brings its own.
- No crate-universe lockfile is shipped. See
  [Consuming Core from Another Module](#consuming-core-from-another-module).

## Consuming Core from Another Module

`rules_rust` 0.71.1 and later reject a crate universe in a non-root module
that has no lockfile, and Core ships none. A consuming module fetches Core as
a source archive and declares the `crate_index` hub itself, pointing at the
archive's Cargo.lock and its own lockfile:

```starlark
http_archive = use_repo_rule("@bazel_tools//tools/build_defs/repo:http.bzl", "http_archive")

http_archive(
    name = "opensovd_core",
    integrity = "sha256-...",
    strip_prefix = "opensovd-core-<commit>",
    urls = ["https://github.com/eclipse-opensovd/opensovd-core/archive/<commit>.tar.gz"],
)

# A wrapper .bzl that re-exports rules_rust's crate extension, so this hub
# stays separate from other crate universes.
core_crates = use_extension("//bazel/crates:core_extension.bzl", "crate")
core_crates.from_cargo(
    name = "crate_index",
    cargo_lockfile = "@opensovd_core//:Cargo.lock",
    lockfile = "//bazel/crates:core.lock.json",
    manifests = ["@opensovd_core//:Cargo.toml"],
    skip_cargo_lockfile_overwrite = True,
)
use_repo(core_crates, "crate_index")
```

Keep the `from_cargo` settings in sync with this repository's MODULE.bazel
when bumping the archive. A working example is
[eclipse-score/diagnostics](https://github.com/eclipse-score/diagnostics):
[MODULE.bazel](https://github.com/eclipse-score/diagnostics/blob/main/MODULE.bazel)
and
[bazel/crates/core_extension.bzl](https://github.com/eclipse-score/diagnostics/blob/main/bazel/crates/core_extension.bzl).
