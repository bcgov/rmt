# Changelog

What changed in each version of RMT, newest first. [Releases](docs/releases.md#breaking-changes) says what counts as a breaking change.

## 0.1.0 - 2026-12-29

The first version of RMT, a template for microservices in Rust.

### Added

- An HTTP service on Axum and Tokio, which starts without any settings or infrastructure
- Settings from environment variables, validated at startup, with a `.env` file for local runs
- JSON logs on stdout with stable field names, and a request ID and correlation ID on every request
- Error responses in the RFC 9457 format
- Limits on the time and the body size of a request, and paths, headers and bodies kept out of logs
- Liveness and readiness checks, and a graceful shutdown with an optional delay
- Traces and metrics pushed over OpenTelemetry's protocol, off by default, with a local collector to look at them
- An HTTP client for calling other services, with time limits and bounded retries, which passes on the correlation ID and the trace
- An OpenAPI 3.1 description generated from the code, served at `GET /openapi.json` and kept in the repository
- A container image for `amd64` and `arm64`, and a Docker Compose file to run it locally
- `make` targets for formatting, linting, tests and dependency scanning, which continuous integration runs
- A test that fails if the changelog and the package version disagree
- `make changelog`, which drafts the notes of a version from the titles of merged pull requests
- A workflow that checks a version tag, and creates its Gitea release with the notes from the changelog
