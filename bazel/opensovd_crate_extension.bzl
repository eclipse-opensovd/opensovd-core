# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

"""Crate-universe extension with an identity owned by Core."""

load("@rules_rust//crate_universe:extensions.bzl", _crate = "crate")

# Usages of rules_rust's own crate extension from different modules share one
# namespace, so Core's crate_index would clash with a consumer's hub of the
# same name. A Core-defined extension keeps Core's hub separate without
# use_extension(isolate = True), which needs an experimental flag.
crate = _crate
