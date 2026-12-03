# Testing

cargo-nextest runs the Rust unit and integration tests; pytest runs the end-to-end tests against the built binaries.

Run all tests:

```bash
mise run test
```

Each test task writes its report per binary to `target/reports/<binary>/<triple>/<stage>/`: `unit/junit.xml`, `integration/index.html` and `coverage/`.

## Testing with pytest

### Prerequisites

1. Install [uv](https://docs.astral.sh/uv/getting-started/installation/)
2. Install dependencies: `uv sync`

### Options

```bash
# Build and run the gateway (default)
uv run pytest

# Use a pre-built binary (scope to one crate's tests; --opensovd-run applies to every selected test)
uv run pytest tests/opensovd-gateway/ --opensovd-run=target/release/opensovd-gateway

# Run via Docker (--network=host lets the binary use the harness's
# ephemeral-port URL, so multiple sessions can run in parallel; Linux only)
uv run pytest tests/opensovd-gateway/ \
  --opensovd-run="docker run --rm --network=host ghcr.io/eclipse-opensovd/opensovd-gateway:latest"
```

### Example Test

The `gateway` fixture builds and starts the gateway process and waits for it to be ready. The `client` fixture is an HTTP client for that gateway. Both are torn down after the last test of the module.

```python
import signal

def test_graceful_shutdown(gateway, client):
    response = client.get("/version-info")
    assert response.status_code == 200

    gateway.process.send_signal(signal.SIGINT)
    # wait_for blocks until the pattern appears in stdout (times out if not found)
    gateway.wait_for("Shutdown complete")
```

## Testing with curl

### Setup

Start the gateway with mock entities (default: `localhost:7690`). Mock data is provided by the shared `opensovd-mocks` crate:

```bash
cargo run -p opensovd-gateway -- --mock
```

### API Examples

```bash
# List all components
curl -s http://localhost:7690/sovd/v1/components | jq
{
  "items": [
    {
      "id": "ecu",
      "name": "Engine Control Unit",
      "translation_id": "ecu.name",
      "href": "http://localhost:7690/sovd/v1/components/ecu",
      "tags": ["powertrain", "critical"]
    },
    {
      "id": "gateway",
      "name": "Vehicle Gateway",
      "href": "http://localhost:7690/sovd/v1/components/gateway",
      "tags": ["network"]
    }
  ]
}

# List data items for a component
curl -s http://localhost:7690/sovd/v1/components/gateway/data | jq
{
  "items": [
    { "id": "sw.version", "name": "Software Version", "category": "identData" },
    { "id": "sw.build_date", "name": "Build Date", "category": "identData" },
    { "id": "sw.sha1", "name": "Git SHA1", "category": "identData" },
    { "id": "hw.version", "name": "Hardware Version", "category": "identData" },
    { "id": "hw.revision", "name": "Hardware Revision", "category": "identData" },
    { "id": "hw.sn", "name": "Hardware Serial Number", "category": "identData" },
    { "id": "uptime", "name": "System Uptime", "category": "currentData" }
  ]
}

# Read a specific data item
curl -s http://localhost:7690/sovd/v1/components/gateway/data/sw.version | jq
{
  "id": "sw.version",
  "data": {
    "value": "0.1.0-mock"
  }
}

# Read data with schema included (error schema omitted)
curl -s http://localhost:7690/sovd/v1/components/gateway/data/sw.version?include-schema=true | jq 'del(.schema.properties.errors.items)'
{
  "id": "sw.version",
  "data": {
    "value": "0.1.0-mock"
  },
  "schema": {
    "type": "object",
    "properties": {
      "id": {
        "type": "string"
      },
      "data": {
        "type": "object",
        "properties": {
          "value": {
            "type": "string"
          }
        },
        "required": ["value"]
      },
      "errors": {
        "type": ["array", "null"]
      },
      "schema": true
    },
    "required": ["id", "data"]
  }
}
```

### Schema Validation

Validate that data responses conform to their JSON schemas using the Python `jsonschema` CLI:

```bash
uv tool install jsonschema
```

Validate all data for all components:

```bash
BASE=http://localhost:7690/sovd/v1
for comp in $(curl -s $BASE/components | jq -r '.items[].id'); do
  echo "Component: $comp"
  for id in $(curl -s $BASE/components/$comp/data | jq -r '.items[].id'); do
    resp=$(curl -s "$BASE/components/$comp/data/${id}?include-schema=true")
    echo "$resp" | jsonschema <(echo "$resp" | jq '.schema') 2>/dev/null && echo "  ${id}: VALID"
  done
done
```

## Testing with opensovd-cli

The example client exercises the `opensovd-client` API against a running gateway. It supports three transport types: TCP, Unix socket (filesystem path), and abstract Unix socket (Linux only).

### HTTP (TCP)

Start the gateway and run the client:

```bash
# Terminal 1 – start the gateway
cargo run --bin opensovd-gateway -- --mock

# Terminal 2 – run the example client
cargo run --example client
component: ecu (Engine Control Unit)
  data: voltage (Battery Voltage)
  data: temperature (Engine Temperature)
  data: sw.version (Software Version)
  data: sw.build_date (Build Date)
  data: sw.sha1 (Git SHA1)
  data: hw.version (Hardware Version)
  data: hw.revision (Hardware Revision)
  data: hw.sn (Hardware Serial Number)
component: gateway (Vehicle Gateway)
app: engine_control (Engine Control Application)
app: diagnostics (Diagnostic Services)
app: ota_manager (OTA Update Manager)
area: powertrain (Powertrain Domain)
area: network (Network Domain)
```

### Unix Socket

```bash
# Terminal 1
cargo run --bin opensovd-gateway -- --mock --unix-socket /tmp/opensovd.sock

# Terminal 2
cargo run --example client -- --unix-socket /tmp/opensovd.sock --url http://localhost/sovd/v1
```

<!-- Output is identical to the HTTP example above. -->

### Abstract Unix Socket (Linux only)

```bash
# Terminal 1
cargo run --bin opensovd-gateway -- --mock --unix-socket @opensovd

# Terminal 2
cargo run --example client -- --unix-socket @opensovd --url http://localhost/sovd/v1
```

<!-- Output is identical to the HTTP example above. -->

> **Note:** When using Unix sockets the `--url` flag is still required to set the base path (`/sovd/v1`); the host portion is ignored since the connection goes through the socket.

## Testing with cargo

`mise run test:unit gateway` runs the tests of every workspace crate the gateway is built from with cargo-nextest, then their doc tests with `cargo test --doc`. To run them directly:

```bash
# Run all Rust tests
cargo nextest run --workspace

# Run tests for a specific crate
cargo nextest run -p opensovd-server
```

| Type        | Location      | Description                   |
|-------------|---------------|-------------------------------|
| Unit        | `**/src/**`   | In-module tests               |
| Integration | `**/tests/**` | Crate-level integration tests |
