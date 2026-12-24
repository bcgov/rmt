# Push traces and metrics over plain-HTTP OTLP

The service pushes its [telemetry](../../GLOSSARY.md) to one collector, over OTLP with protobuf and `http://` only. `OTEL_EXPORTER_OTLP_ENDPOINT` sets the address, and without it telemetry is off. One pipeline gives traces and metrics the same destination, setting and flush on shutdown, and a collector next to the service can add TLS, credentials and sampling, or pass the data on to Prometheus or a vendor.

The variable has OpenTelemetry's standard name, which names a capability and not a service, as [ADR 0001](0001-environment-variable-names.md) requires, and which GMT and PMT can share. The service reads and validates it like every other setting, instead of leaving it to the OpenTelemetry library.

## Considered Options

- **`GET /metrics` for Prometheus to scrape**: needs no collector for metrics and shows when an instance is down, but adds an unauthenticated endpoint or a second port, and traces would still need OTLP.
- **`https://` endpoints**: would let a service send directly to a vendor, but TLS normally brings in a crate that compiles C, which complicates the `arm64` cross-build.
- **Our own variable names, such as `TELEMETRY_ENDPOINT`**: consistent with the other settings, but unfamiliar to anyone who knows OpenTelemetry.
- **Letting the library read every `OTEL_*` variable**: more settings for free, but they would skip our validation and our rule that an empty value is invalid.

## Consequences

- An `https://` endpoint is rejected at startup. Telemetry that leaves a trusted network needs a collector to encrypt it.
- An empty `OTEL_EXPORTER_OTLP_ENDPOINT` is an error, although OpenTelemetry treats it as unset.
- Other `OTEL_*` variables are unsupported, even if the library still reads some of them.
- Nothing scrapes the service, so an instance that is down must be noticed in another way, such as through its health checks.
