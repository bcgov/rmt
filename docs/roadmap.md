# Roadmap

Implement each milestone independently while preserving existing functionality.

- [x] **Minimal HTTP service**
  - HTTP server and greeting endpoint
  - Automated tests

- [x] **Quality gates**
  - `Makefile` with `run`, `test`, `lint`, and `check`
  - Continuous integration
  - Formatting and linting
  - Dependency and vulnerability scanning

- [x] **Configuration**
  - Environment-based configuration
  - Sensible defaults
  - Configuration validation
  - `.env.example` with local-only values

- [x] **Structured logging and error handling**
  - JSON logs
  - Request and correlation IDs
  - Consistent error handling

- [x] **Minimal security baseline**
  - Request timeouts
  - Request body size limits
  - Secrets and sensitive data kept out of logs

- [x] **Service lifecycle**
  - Health checks
  - Readiness and liveness endpoints
  - Graceful shutdown

- [x] **Deployment**
  - Container image for `amd64` and `arm64`
  - Docker Compose file to run the service locally
  - Integration tests

- [x] **Observability**
  - OpenTelemetry integration
  - Distributed tracing
  - Request latency and error metrics
  - Telemetry flushed on shutdown
  - Optional telemetry collector in Docker Compose

- [x] **Resilient communication**
  - HTTP client
  - Timeouts
  - Bounded retries
  - Exponential backoff and jitter
  - Circuit breakers where justified

- [x] **API description**
  - OpenAPI 3.1 generated from the code, at `GET /openapi.json`
  - Checks that endpoints and responses are described
  - `openapi.json` kept in the repository

- [x] **Releases**
  - Semantic versioning, with a rule for what counts as a breaking change
  - Changelog drafted from pull request titles and edited by a person
  - Check that the tag, `Cargo.toml` and changelog agree
  - GitHub release with its notes, created from a version tag

- [ ] **PostgreSQL**
  - Local instance in Docker Compose
  - Connection pooling
  - Database migrations
  - Transaction management

- [ ] **Redis Streams: core messaging**
  - Message production and consumption
  - Consumer groups
  - Message acknowledgement
  - Trace context propagation

- [ ] **Redis Streams: reliability**
  - Pending message recovery
  - Idempotency
  - Dead-letter queues

- [ ] **S3-compatible storage**
  - Object upload and retrieval
  - Configurable endpoints
  - Error handling and retry policies

Authentication and authorization are deferred until a service requires them.

## Optional Capabilities

Infrastructure capabilities such as Redis Streams, PostgreSQL, and S3-compatible storage should be easy to include in or remove from a service:

- Each capability lives in its own module with its own configuration.
- Capabilities do not depend on each other.
- Capabilities are connected only in the application startup code.

**Open decision:** how a new service selects its capabilities. Options include manually removing unused modules, Cargo features, or a project generator such as Copier. Decide after implementing the first optional capability, and adopt a generator only if manual removal proves insufficient.

## First Milestone

This is how the template started. Later milestones have added to it.

Implement a minimal HTTP service with the following contract:

| Property | Value |
|---|---|
| Host | `127.0.0.1` |
| Port | `8080` |
| Method | `GET` |
| Endpoint | `/` |
| Status | `200 OK` |
| Content-Type | `text/plain; charset=utf-8` |
| Response | `Hello, world!` |

### Initial implementation

Use **Axum** for HTTP routing and **Tokio** as the async runtime. The service should start without environment variables, containers, or external infrastructure.

The first milestone targets this layout.

```text
rmt/
├── AGENTS.md
├── Cargo.toml
├── Cargo.lock
├── README.md
└── src/
    └── main.rs
```

Keep the router, greeting handler, server startup, and tests in `src/main.rs`. Extract modules as later milestones introduce distinct responsibilities.

### Test

```sh
make test
```

Write the first test in a `#[cfg(test)]` module in `src/main.rs` before implementing the handler. Send `GET /` through the Axum router in memory so the test can run without binding a port. Verify the response status, content type, and exact response body.
