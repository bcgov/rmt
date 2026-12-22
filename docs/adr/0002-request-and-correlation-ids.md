# Accept the caller's correlation ID, but never its request ID

Every request has a request ID and a correlation ID, as defined in the [glossary](../../GLOSSARY.md). The service always generates the request ID and ignores an incoming `X-Request-ID`, because a request ID identifies one request handled by one service: reusing the caller's would give two services, or two attempts at the same call, the same ID. It accepts an incoming `X-Correlation-ID`, because that ID exists to be shared across services, but only if it is a single value of 1 to 128 characters from `A-Z a-z 0-9 . _ -`. Otherwise a caller could write text of any content or length into the logs.

An absent, invalid or repeated correlation ID is replaced by a generated one. A bad value never fails the request and is never logged. Generated IDs are lower-case UUID v7, and every response returns both.

## Considered Options

- **Accept both IDs from the caller**: common in proxies and services, and what `dataOps` does, but it makes the request ID ambiguous, and accepting any value lets callers control log content.
- **A single ID**: simpler, leaving correlation across services to the trace ID that arrives with the Observability milestone. Rejected because messages need a correlation ID that does not depend on tracing.

## Consequences

- A request ID set by a proxy in front of the service does not appear in the service's logs. Use the correlation ID to connect the two.
- A caller can choose or reuse a correlation ID, so it is not proof of origin and is not guaranteed to be unique.
- UUID v7 contains its creation time, which callers can read.
