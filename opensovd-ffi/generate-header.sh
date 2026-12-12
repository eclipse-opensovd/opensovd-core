#!/usr/bin/env bash
# SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
# SPDX-License-Identifier: Apache-2.0

# Writes include/opensovd.h from the Rust sources, or checks it with --check.
set -euo pipefail
dir="$(cd "$(dirname "$0")" && pwd)"
if [[ "$(cbindgen --version)" != "cbindgen 0.29.2" ]]; then
    echo "Install the pinned generator: cargo install cbindgen --version 0.29.2 --locked" >&2
    exit 1
fi
args=()
if [[ "${1:-}" == "--check" ]]; then
    args+=(--verify)
elif [[ $# -ne 0 ]]; then
    echo "Usage: $0 [--check]" >&2
    exit 1
fi
cbindgen "$dir" --config "$dir/cbindgen.toml" --output "$dir/include/opensovd.h" "${args[@]}"
