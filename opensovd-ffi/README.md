<!--
SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
SPDX-License-Identifier: Apache-2.0
-->

# opensovd-ffi

A versioned C ABI and a header-only C++17 binding that let C and C++ components register read-only data resources with OpenSOVD Core.

- `include/opensovd.h`: the C ABI, generated from `src/lib.rs` by cbindgen. Do not edit it.
- `include/opensovd.hpp`: the C++17 binding with RAII over the C handles.

Core stays the host: a Rust binary links this crate and Core, and the components are linked into the same process. The binding has no server API and no dependency on any application framework.

## Usage

The host creates a `Registry`, lends it to the components and moves each entity's readers into a data provider:

```rust,ignore
let mut registry = opensovd_ffi::Registry::new();
unsafe { my_component_register(registry.as_ffi()) };
for entity in registry.entities() {
    let provider = registry.drain_into(&entity, DataProviderBuilder::new()).build()?;
    topology.write().await.add_app(App::new(&entity, &entity).with_data_provider(provider));
}
```

A C++ component implements `opensovd::DataReader` and completes each `ReadRequest` with the JSON value:

```cpp
class Version final : public opensovd::DataReader {
    void Read(opensovd::ReadRequest request) override { request.Complete(R"({"value":"1.0.0"})"); }
};

extern "C" void my_component_register(opensovd_registry* registry) {
    opensovd::ReaderOptions options;
    options.entity = "my-app";
    options.id = "version";
    options.name = "Version";
    options.category = "identData";
    opensovd::Register(registry, options, std::make_shared<Version>());
}
```

## Contract

- Versioning: `opensovd_abi_version()` returns `OPENSOVD_ABI_VERSION`. `opensovd_data_reader` starts with `struct_size`, so fields can be added at the end. `tests/consumer.c` pins the v1 layout and values.
- Registration: Core copies all strings during `opensovd_data_register`. On success it owns `context` and calls `release` exactly once, after the reader is dropped and its last read completed. On failure the caller keeps `context`. The registry is only lent; do not keep it or use it from two threads at once.
- Reads: `start` runs on a Core thread and must return promptly. The component completes each request exactly once with `opensovd_read_complete`, on any thread, also from within `start`. The request is invalid afterwards. For `OPENSOVD_READ_OK` the data is the JSON value, borrowed for the call and copied by Core.
- Cancellation: when Core drops a read before it completed, for example after `timeout_ms`, it calls `cancel`. The request stays valid and must still be completed, typically with `OPENSOVD_READ_CANCELLED`. `cancel` can race with completion, so ignore unknown requests.
- Bounded work: at most `max_pending` reads per reader are in flight. A read beyond that fails as busy without a call to `start`. A component can also complete with `OPENSOVD_READ_BUSY`.
- Threads: `context` and the callbacks must be usable from any thread. Core never calls a callback with a lock of its own held.
- No unwinding across the boundary: a Rust panic aborts the process, and callbacks must not throw. The C++ binding catches exceptions from `DataReader::Read` and fails the read; `ReadRequest` fails itself when destroyed uncompleted.

## Errors

Use `OPENSOVD_READ_NOT_FOUND` or `opensovd::ReadStatus::kNotFound` when the requested data is not available; it maps to `DataError::NotFound` (HTTP 404). Core's `DataError` has no variants for busy, timeout, cancellation or domain errors yet, see eclipse-opensovd/opensovd-core#288. Other failed reads map to `DataError::Internal` (HTTP 500), with the cause in the message, for example `reader error 0x31` for `OPENSOVD_READ_ERROR` with code 0x31.

## Checks

```sh
mise run test:ffi
mise run lint:ffi-header
```

`test:ffi` builds `tests/consumer.c` and `tests/consumer.cpp`, serves their readers with Core and reads them over HTTP. `lint:ffi-header` checks the generated header with cbindgen 0.29.2 (`cargo install cbindgen --version 0.29.2 --locked`); `generate-header.sh` without `--check` rewrites it.
