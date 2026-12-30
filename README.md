# RMT — Rust Microservice Template

RMT is an opinionated, incrementally developed foundation for building reliable, observable, and maintainable microservices in Rust.

It complements the Go Microservice Template (GMT) and Python Microservice Template (PMT), sharing common engineering standards while embracing idiomatic Rust practices.

## What it has

- An HTTP service on Axum and Tokio, which starts without any settings or infrastructure
- [Settings](docs/configuration.md) from environment variables, validated at startup
- [JSON logs](docs/logging.md) with request and correlation IDs, and secrets kept out of them
- [Traces and metrics](docs/telemetry.md) over OpenTelemetry's protocol, off by default
- One format for [error responses](docs/http.md#error-responses), and limits on the time and size of a request
- [Health checks](docs/service-lifecycle.md#health-checks) and [graceful shutdown](docs/service-lifecycle.md#graceful-shutdown)
- An [HTTP client](docs/http-client.md) with time limits and bounded retries
- An [API description](docs/api-description.md) in OpenAPI, generated from the code
- A [container image](docs/container-image.md) for `amd64` and `arm64`
- A [release process](docs/releases.md) with versions, a changelog and GitHub releases

Next are PostgreSQL, Redis Streams and S3-compatible storage: see the [roadmap](docs/roadmap.md).

## Get started

### Prerequisites

- [rustup](https://rustup.rs), which installs the Rust version pinned in `rust-toolchain.toml` on first use.
- Git, curl, a C compiler, which also links the program, and GNU Make.
- Docker with the Compose plugin, only for the [container image](docs/container-image.md), its tests and the [local collector](docs/telemetry.md#local-collector).
- [cargo-deny](https://embarkstudios.github.io/cargo-deny/), for `make check`:

  ```sh
  cargo install --locked cargo-deny@0.22.3
  ```

[Supported platforms](docs/development.md#supported-platforms) are Linux, macOS, and Windows through WSL 2.

### Run

```sh
make run
```

### Verify

```sh
curl -i http://127.0.0.1:8080/
```

Expected response:

```http
HTTP/1.1 200 OK
Content-Type: text/plain; charset=utf-8
X-Request-ID: 01a29f82-de98-708f-9998-7f62ba247e9f
X-Correlation-ID: 01a29f82-de98-708f-9998-7f63aa66a394

Hello, world!
```

Every request receives a new [request ID](docs/logging.md#request-and-correlation-ids). A valid correlation ID from the caller is preserved.

## Commands

The `Makefile` is the single entry point for developers and continuous integration. Target names should match GMT where the behaviour is equivalent.

| Command | Purpose |
|---|---|
| `make run` | Run the service with Cargo |
| `make test` | Run every test that needs no Docker, including tests of the compiled program |
| `make lint` | Check formatting and run Clippy |
| `make deny` | Scan dependencies for vulnerabilities, licences, banned crates, and sources |
| `make check` | Run `lint`, `test`, and `deny` |
| `make openapi` | Rewrite [`openapi.json`](docs/api-description.md#the-committed-file) from the code |
| `make changelog` | Draft the [changelog](docs/releases.md#prepare-a-release) of the version in `Cargo.toml` from merged pull requests |
| `make docker-build` | Build the [container image](docs/container-image.md) for this machine, or for [another architecture](docs/container-image.md#architectures) with `PLATFORM=linux/arm64` |
| `make up` / `make down` | Start or stop the containerized service with [Docker Compose](docs/container-image.md#docker-compose) |
| `make test-integration` | Build the image and run the [integration tests](docs/container-image.md#integration-tests) against it |
| `make infra-up` / `make infra-down` | Start or stop local dependencies only: the [local collector](docs/telemetry.md#local-collector) |

Run `make check` before opening a pull request, and `make test-integration` too if Docker is available. [Checks](docs/development.md#checks) says what they need and when continuous integration runs them.

## Documentation

These guides describe what the service does and promises. A change that breaks a promise is a [breaking change](docs/releases.md#breaking-changes).

| Guide | What it covers |
|---|---|
| [Configuration](docs/configuration.md) | Every environment variable, and local values in `.env` |
| [Handling requests](docs/http.md) | Timeouts, the request body limit and error responses |
| [Service lifecycle](docs/service-lifecycle.md) | Health checks and graceful shutdown |
| [Logging](docs/logging.md) | Fields, request lines, IDs, and keeping secrets out |
| [Telemetry](docs/telemetry.md) | Traces, metrics and the local collector |
| [Monitoring on OpenShift](docs/monitoring.md) | Metrics, alerts and dashboards on the B.C. government's OpenShift |
| [API description](docs/api-description.md) | `openapi.json`, and how to describe a new endpoint |
| [HTTP client](docs/http-client.md) | Calling another service: limits, retries and failures |
| [Security baseline](docs/security.md) | What is included, and what a service has to add |
| [Container image](docs/container-image.md) | Building it, Docker Compose and the integration tests |
| [Releases](docs/releases.md) | Version numbers, the changelog, how to release, and how a new service starts |
| [Development](docs/development.md) | Platforms, checks and the local workflow |

About the project:

| Document | What it covers |
|---|---|
| [Roadmap](docs/roadmap.md) | Milestones, and how optional capabilities fit in |
| [Goals and scope](docs/goals.md) | Objectives, the other templates, and work with AI agents |
| [Contributing](docs/contributing.md) | How to change RMT: branches, tests and pull requests |
| [Milestone workflow](docs/workflow.md) | How a milestone is planned and built |
| [Decisions](docs/adr) | Why things are as they are |
| [Glossary](GLOSSARY.md) | The terms that these documents use |
| [Changelog](CHANGELOG.md) | What changed in each version |

## Contributing

Start from an issue, work on a branch, and open a pull request that passes `make check`. The [contributing guide](docs/contributing.md) has the steps.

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
