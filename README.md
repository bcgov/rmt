# RMT — Rust Microservice Template

RMT is an opinionated, incrementally developed foundation for building reliable, observable, and maintainable microservices in Rust.

It complements the Go Microservice Template (GMT) and Python Microservice Template (PMT), sharing common engineering standards while embracing idiomatic Rust practices.

## Objectives

- Provide a consistent foundation for new Rust microservices.
- Reduce repetitive infrastructure implementation.
- Promote reliability, security, observability, and testability.
- Enable human developers and AI agents to follow established architectural patterns.
- Allow infrastructure capabilities to be adopted independently, according to project requirements.

## Design Principles

- Keep the foundation simple.
- Standardize behaviour, not implementation.
- Prefer idiomatic Rust.
- Reuse established libraries instead of reinventing infrastructure.
- Follow test-driven development.
- Avoid premature abstractions and unnecessary dependencies.
- Introduce capabilities incrementally.
- Use secure and observable defaults.
- Validate architectural decisions through automated tests.

## Current Status

Design phase. No runnable Rust application exists yet.

## First Milestone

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

### Run

```sh
cargo run
```

### Verify

```sh
curl -i http://127.0.0.1:8080/
```

Expected response:

```http
HTTP/1.1 200 OK
Content-Type: text/plain; charset=utf-8

Hello, world!
```

### Test

```sh
cargo test
```

Write the first test in a `#[cfg(test)]` module in `src/main.rs` before implementing the handler. Send `GET /` through the Axum router in memory so the test can run without binding a port. Verify the response status, content type, and exact response body.

## Roadmap

Implement each milestone independently while preserving existing functionality.

- [ ] **Minimal HTTP service**
  - HTTP server and greeting endpoint
  - Automated tests

- [ ] **Configuration**
  - Environment-based configuration
  - Sensible defaults
  - Configuration validation

- [ ] **Structured logging and error handling**
  - JSON logs
  - Request and correlation IDs
  - Consistent error handling
  - Sensitive data protection

- [ ] **Observability**
  - OpenTelemetry integration
  - Distributed tracing
  - Request latency and error metrics
  - Optional telemetry collector

- [ ] **Service lifecycle**
  - Health checks
  - Readiness and liveness endpoints
  - Graceful shutdown

- [ ] **Deployment and quality assurance**
  - Container image
  - Continuous integration
  - Formatting and linting
  - Dependency and vulnerability scanning
  - Integration tests

- [ ] **Resilient communication**
  - HTTP client
  - Timeouts
  - Bounded retries
  - Exponential backoff and jitter
  - Circuit breakers where justified

- [ ] **Redis Streams**
  - Message production and consumption
  - Consumer groups
  - Message acknowledgement
  - Pending message recovery
  - Idempotency
  - Dead-letter queues
  - Trace context propagation

- [ ] **PostgreSQL**
  - Connection pooling
  - Database migrations
  - Transaction management

- [ ] **S3-compatible storage**
  - Object upload and retrieval
  - Configurable endpoints
  - Error handling and retry policies

- [ ] **Project generation**
  - Evaluate Copier integration
  - Configurable infrastructure capabilities
  - Versioned templates
  - Template lifecycle management

## Cross-Language Consistency

RMT, GMT, and PMT should share common operational contracts for:

- Configuration
- Logging
- Tracing and metrics
- Error handling
- Service lifecycle
- Messaging and resilience
- Security
- Testing and deployment

Each template should implement these contracts using established libraries, conventions, and features appropriate to its language.

Where practical, shared conformance tests should verify equivalent behaviour across all three templates.

## AI-Assisted Development

RMT is designed to support AI-assisted software development without depending on a specific model or agent.

Architecture, engineering conventions, and implementation decisions should be documented through:

- `AGENTS.md`
- Architecture Decision Records (ADRs)
- Reference implementations
- Automated tests
- Complementary skills maintained in SkillStack

Agents should reuse existing capabilities rather than regenerate infrastructure code or introduce alternative architectural patterns without justification.

The template must remain usable independently of AI agents.

## Scope

RMT is not intended to become a new application framework.

Infrastructure integrations should remain optional. Reusable libraries and abstractions should be introduced only when justified by demonstrated requirements.

The objective is to provide a reliable engineering foundation that allows developers and AI agents to focus on business requirements rather than repeatedly solving infrastructure problems.
