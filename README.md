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

The first eleven milestones are complete: a minimal HTTP service that responds to `GET /`, quality gates that developers and continuous integration both run through the `Makefile`, [configuration](#configuration) through validated environment variables, structured [logging](#logging) with consistent [error responses](#error-responses), a [minimal security baseline](#security-baseline), a service lifecycle with [health checks](#health-checks) and [graceful shutdown](#graceful-shutdown), and a tested [container image](#container-image) that [Docker Compose](#docker-compose) runs locally. The service also sends [telemetry](#telemetry): [traces](#traces) and [metrics](#metrics) of durations, with a [local collector](#local-collector) to look at them. There is an [HTTP client](#http-client) for calling other services, with time limits and bounded retries, which [passes on the correlation ID and the trace](#what-an-upstream-receives) and appears in the traces and metrics. An [API description](#api-description) in OpenAPI is generated from the code, and [kept in the repository](#the-committed-file). [Releases](#releases) have a version, a changelog and a Gitea release that a version tag creates; the first is `0.1.0`. Later milestones are listed in the [roadmap](#roadmap).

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

Every request receives a new [request ID](#request-and-correlation-ids). A valid correlation ID from the caller is preserved.

### Test

```sh
make test
```

Write the first test in a `#[cfg(test)]` module in `src/main.rs` before implementing the handler. Send `GET /` through the Axum router in memory so the test can run without binding a port. Verify the response status, content type, and exact response body.

## Configuration

The service reads its settings from environment variables once, at startup. It starts without any of them set.

| Variable | Valid values | Default |
|---|---|---|
| `HTTP_HOST` | An IPv4 or IPv6 address, such as `0.0.0.0` or `::1`. Hostnames, including `localhost`, are invalid. | `127.0.0.1` |
| `HTTP_PORT` | A whole number from 1 to 65535 | `8080` |
| `HTTP_REQUEST_TIMEOUT_MS` | A whole number from 1 to 3600000, in milliseconds. See [timeouts](#timeouts). | `10000` |
| `HTTP_REQUEST_BODY_LIMIT_BYTES` | A whole number from 1 to 1073741824 (1 GiB), in bytes. See [request body limit](#request-body-limit). | `1048576` (1 MiB) |
| `HTTP_SHUTDOWN_DELAY_MS` | A whole number from 0 to 3600000, in milliseconds. See [choosing the shutdown delay](#choosing-the-shutdown-delay). | `0` |
| `HTTP_SHUTDOWN_TIMEOUT_MS` | A whole number from 1 to 3600000, in milliseconds. See [graceful shutdown](#graceful-shutdown). | `20000` |
| `LOG_LEVEL` | `error`, `warn`, `info`, `debug` or `trace`, in lower case | `info` |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | `http://host[:port][/path]`, where the host is a name or an IP address. `https://`, credentials, a query and a fragment are invalid. See [telemetry](#telemetry). | None: telemetry is off |

Every setting follows the same rules:

- Only an absent variable gets its default. An empty value is invalid, and so is one with surrounding whitespace.
- If any value is invalid, the service exits with code 1 before it opens a port.
- Each invalid variable is [logged](#logging) on its own `ERROR` line, with its name in `variable` and the format it needs in `expected`. The rejected value, which may be secret, is never logged.

```json
{"level":"ERROR","logger":"rmt","service_name":"rmt","service_version":"0.1.0","timestamp":"2026-12-22T12:00:00.000000Z","expected":"must be an IPv4 or IPv6 address","message":"invalid configuration","variable":"HTTP_HOST"}
{"level":"ERROR","logger":"rmt","service_name":"rmt","service_version":"0.1.0","timestamp":"2026-12-22T12:00:00.000010Z","expected":"must be a whole number from 1 to 65535","message":"invalid configuration","variable":"HTTP_PORT"}
```

Name a new variable after the capability it configures, not after the service: see [ADR 0001](docs/adr/0001-environment-variable-names.md).

### Local values

To keep local settings between runs, copy the example and edit it:

```sh
cp .env.example .env
```

`make run` and [`make up`](#docker-compose) load `.env` if it exists, and its values override those set in the shell. The service itself never reads the file, and Git ignores it.

Each line must be empty, a comment starting with `#`, or `NAME=value` with the name in upper case. Anything else stops the command with the line number, as plain text on stderr, because the error comes from the script rather than the service. Values are literal: quotes, spaces, `$` and a trailing `# note` are all part of the value, so invalid values reach the service's validation unchanged. With `make up`, Compose [checks `HTTP_PORT` first](#docker-compose), and a set `OTEL_EXPORTER_OTLP_ENDPOINT` is [replaced](#local-collector).

Add each new setting to `.env.example` with a value that is safe to publish, commented out if it has no default, and to `environment` in `compose.yaml`. Otherwise it never reaches the container that `make up` starts.

## Health checks

Two endpoints answer the two questions that a platform asks about an instance:

| Endpoint | Question | If the check fails, the platform should |
|---|---|---|
| `GET /livez` | [Liveness](GLOSSARY.md): can the process still answer requests? | Restart the instance |
| `GET /readyz` | [Readiness](GLOSSARY.md): should this instance receive new traffic now? | Send traffic to other instances |

On success, both return 200 with content type `application/json` and this body:

```json
{"status":"ok"}
```

- **Never check a dependency in `/livez`.** An outage of that dependency would then restart every instance, which does not fix it and makes recovery slower.
- `/readyz` fails only during a [shutdown](#graceful-shutdown), with a 503 [error response](#error-responses) whose `detail` is `the service is shutting down`. `/livez` still succeeds then. Dependency checks arrive with the PostgreSQL [milestone](#roadmap), whose first real check will show what a way to register them needs.
- There is no combined `/health`, because it would not say whether to restart the instance or send traffic elsewhere.
- There is no startup endpoint, because the port opens only when the service is ready.
- Both use `HTTP_PORT`, because a separate port could answer while the main one is stuck. They reveal nothing sensitive, but a proxy can block the paths.
- Successful calls are logged at `DEBUG`, so they do not fill the logs at the default `LOG_LEVEL`. See [request lines](#request-lines).
- They have no [traces](#traces) and are not in the [metrics](#metrics).

## Timeouts

| Timeout | Limit | What happens |
|---|---|---|
| Request | `HTTP_REQUEST_TIMEOUT_MS`, 10 seconds by default | The client gets a 503 [error response](#error-responses) |
| Header | 30 seconds | The connection is closed without a response |

Neither can be switched off.

### Request timeout

The request timeout runs from when the headers have arrived until the response is ready to send, like `duration_ms` in the [request line](#request-lines). It includes the time a handler spends reading the request body, but not the time taken to send the response body, so long downloads and streams still work.

Cancellation is cooperative: it takes effect only when the handler yields control to Tokio, at an `.await` that has to wait. It does not undo or stop everything:

- A write may have finished although the client got a 503. Design handlers that write data so that a retry is safe.
- A task started with `tokio::spawn` keeps running.
- Blocking code cannot be interrupted. A handler that does not yield can exceed the timeout and still complete successfully.

### Header timeout

The header timeout limits how long a client takes to send a request's headers. It also closes connections that send nothing, or stay idle for 30 seconds between requests. [ADR 0003](docs/adr/0003-own-connection-loop.md) explains why the service runs its own connection loop to do this.

Set the idle timeout of a reverse proxy to less than 30 seconds. Otherwise the proxy can reuse a connection just as the service closes it, and return a 502.

## Graceful shutdown

On `SIGTERM` or `SIGINT` (Ctrl-C) the service lets running requests finish before it exits:

1. It logs `shutting down`. For `HTTP_SHUTDOWN_DELAY_MS`, the [shutdown delay](GLOSSARY.md), it still accepts connections and serves requests, but `/readyz` returns 503, and every response has `Connection: close` and closes its connection. Only a response that switches protocols, such as to WebSockets, does not. The delay is 0 by default, which skips this step.
2. It closes the port, so new connections are refused.
3. Idle connections close at once. Running requests continue until their whole response has been sent, including the body.
4. When they have all finished, it sends the [traces](#traces) and [metrics](#metrics) that still wait, if telemetry is on, and exits. Sending both takes at most 5 seconds, or what remains of the shutdown timeout if that is less. If that fails or takes too long, it logs `telemetry flush failed` before `stopped`, and what was not sent is lost. The exit code does not change, because no request was lost.
5. If `HTTP_SHUTDOWN_TIMEOUT_MS` expires first, 20 seconds by default, the process exits without waiting for the rest. The timeout starts when the port closes, and cannot be switched off.

The longest shutdown is therefore the delay plus the timeout, and up to 20 milliseconds of cleanup if requests are cut off or stdout has stalled.

A new connection whose client has sent only part of its first request's headers counts as running, until the [header timeout](#header-timeout) closes it. It has no request line if it is cut off.

A second signal of either kind stops the service immediately, also during the delay or while traces and metrics are being sent.

| How it ends | Log line | Exit code |
|---|---|---|
| Every request finished | `stopped` | 0 |
| The timeout expired | `shutdown timed out` | 1 |
| A second signal arrived | `shutdown interrupted` | 1 |

Code 1 means that work may have been lost. A request cut off before its response was ready has one at `WARN`, without an `http_response_status_code`.

These are not waited for:

- Tasks started with `tokio::spawn` or `spawn_blocking`. They stop wherever they are when the process exits.
- Connections that a route has taken over, such as WebSockets.

After an expired timeout or a second signal, traces and metrics that still wait are lost.

Blocking code in a handler cannot be interrupted, but it does not delay the exit. Its request may have no request line.

If nobody reads stdout, for example because a log collector has stalled, the last lines are lost, but the process still exits. It waits for them until the shutdown timeout, and then exits with code 0 if every request finished. A second signal ends the wait with code 1.

After the timeout or a second signal, the process stays for at most 20 milliseconds, so that the requests that it cut off can log their lines. It usually needs far less. Those lines are lost only if blocking code is running, requests are slow to cancel, or stdout has stalled or is too slow.

### Choosing the shutdown delay

Set a delay when a load balancer, reverse proxy or Kubernetes Service sends traffic to the instance. They take a moment to notice that an instance is stopping, and until then a closed port fails the requests they send to it. Leave it at 0 when nothing does, as in local development, so that the service stops at once.

- **Make it longer than the load balancer needs to stop sending traffic.** If it polls `/readyz`, that is about the check's interval multiplied by the failures it needs, plus its timeout. Kubernetes stops sending traffic to a pod that is being deleted without waiting for `/readyz`, but the change takes a few seconds to reach every node: 5 seconds is a common start.
- **A small risk remains for connections that stay idle through the whole delay.** They get no response that could tell the client to close them, so they close when the delay ends. The same applies if the last response on a connection had already started when the signal arrived. A client that sends a request at that same moment gets a connection error. A proxy whose idle timeout is shorter than the delay avoids this.

### Choosing the shutdown timeout

- **Keep the delay plus the timeout below the time that the platform allows.** Leave room for the 20 milliseconds of cleanup, and a margin for scheduling. After the time that it allows, the platform kills the process, with no log line. Kubernetes allows 30 seconds by default (`terminationGracePeriodSeconds`), which leaves room for the default timeout of 20 and a delay of a few seconds. Docker allows only 10: raise it with `docker stop --timeout`, or lower the shutdown timeout. The [Compose file](#docker-compose) allows 30.
- **Keep it above `HTTP_REQUEST_TIMEOUT_MS`**, so that every handler can finish or time out. A longer request timeout is allowed, but a slow request can then be cut off. The request timeout does not cover sending the response body, so a long download can be cut off with any values.

## Request body limit

A handler can never read more of a request body than `HTTP_REQUEST_BODY_LIMIT_BYTES`, 1 MiB by default. The limit covers every route, however the handler reads the body. It replaces Axum's own limit of 2 MB, and cannot be switched off.

| Request | What happens |
|---|---|
| Its `Content-Length` is over the limit | It is rejected before the handler runs |
| It declares no length, and its body passes the limit | Reading the body fails at that point, so the handler may already have done some work |

Both give the client the same 413 [error response](#error-responses), whether an extractor reads the body or the handler uses `?` on a raw read. A handler that catches the error itself chooses its own response, but if it returns the rejection of an Axum extractor as it is, the client still gets the standard 413.

If a handler sets a smaller limit of its own, such as with `to_bytes(body, 1024)`, `?` turns that error into a 500, like any other unexpected error.

## Logging

The service logs to stdout, from the moment it starts, as one flat JSON object per line. There is no other format. Every line has these fields:

| Field | Value |
|---|---|
| `timestamp` | When the line was written, in RFC 3339 and UTC |
| `level` | `ERROR`, `WARN`, `INFO`, `DEBUG` or `TRACE` |
| `message` | What happened, as a fixed text in the service's own lines |
| `service_name` | The Cargo package name |
| `service_version` | The Cargo package version |
| `logger` | The module that wrote the line |

If [telemetry](#telemetry) is on, every line written during a request, except a [health check](#health-checks), also has these:

| Field | Value |
|---|---|
| `trace_id` | The [trace ID](GLOSSARY.md), 32 lower-case hex digits |
| `span_id` | The ID of the request's [server span](#traces), 16 lower-case hex digits. A line written inside a span of your own has it too, not that span's. |

A request whose caller says that it is [not sampled](#trace-context) has them too, because another service may have logged the same trace ID. No span with its `span_id` is exported.

The names and the values of `message` are a contract, which dashboards and alerts can rely on: to rename a field or reword a message breaks them. [ADR 0008](docs/adr/0008-log-schema-from-opentelemetry-names.md) explains the names. A field that does not apply is absent, never `null`, and the order of the fields has no meaning.

- **Raise the version in `Cargo.toml` for each [release](#releases).** Otherwise `service_version` is the same before and after, and tells nothing.
- **No line says which environment it is from**, such as production or test. The platform or the collector knows it, and adds it, for example as `deployment.environment.name`.

A line can have more fields, also top-level and in `snake_case`:

| Event | Level | `message` | Extra fields |
|---|---|---|---|
| The service is ready | `INFO` | `listening` | `address` |
| A variable is invalid | `ERROR` | `invalid configuration` | `variable`, `expected` |
| The thread that writes the log cannot be started | `ERROR` | `cannot start log writer` | `error` |
| The port cannot be opened | `ERROR` | `cannot open port` | `address`, `error` |
| A request ends | See [Request lines](#request-lines) | `http request` | `http_request_method`, `http_route`, `http_response_status_code`, `duration_ms`, `error` |
| A connection fails, or its [headers time out](#header-timeout) | `DEBUG` | `connection closed` | `error` |
| `SIGTERM` or `SIGINT` starts a [graceful shutdown](#graceful-shutdown) | `INFO` | `shutting down` | `signal` |
| Every request has finished, and the service exits | `INFO` | `stopped` | None |
| The shutdown timeout expires | `WARN` | `shutdown timed out` | `connections`: how many were cut off |
| A second signal arrives | `WARN` | `shutdown interrupted` | `signal`, `connections` |
| Code panics | `ERROR` | `panic` | `error`, `location` |
| A [call to an upstream](#retries) that was retried ends | `WARN` | `upstream call retried` | `upstream`: its host and port. `attempts`. `http_response_status_code`, or `error` if the call failed |
| [Exporting telemetry](#when-the-collector-is-unavailable) starts to fail | `WARN` | `telemetry export failed` | `error` |
| An export succeeds after a failure | `INFO` | `telemetry export recovered` | None |
| The [flush on shutdown](#graceful-shutdown) fails or runs out of time | `WARN` | `telemetry flush failed` | `error` |
| Lines were [dropped](#dropped-lines) | `WARN` | `log lines dropped` | `count`: how many |

After any of these three startup errors the service exits with code 1 and prints nothing on stderr. Before a failed start or a panic ends the process, it waits at most 1 second for stdout to take its lines. A start on which no thread can be started at all is different. Its line reaches a regular file, which is written without a limit, and on Linux a pipe or a terminal. Anything else, such as a socket to a system's log collector, does not get it.

`LOG_LEVEL` hides every line less severe than its value, from the service and its libraries alike. `RUST_LOG` has no effect. Two kinds of lines from libraries are hidden at every level: the OpenTelemetry library's own, because it would write one for every failed export, and Axum's about [rejected requests](#secrets-in-logs), which can quote them.

Do not use `timestamp`, `level`, `message`, `service_name`, `service_version`, `logger`, `request_id`, `correlation_id`, `trace_id` or `span_id` as a field name in a log call: the line would have the same key twice.

### Mapping to OpenTelemetry

A collector that reads these lines can turn them into OpenTelemetry's log records:

| Field | In OpenTelemetry |
|---|---|
| `timestamp` | `Timestamp` |
| `level` | `SeverityText` |
| `message` | `Body` |
| `logger` | The name of the instrumentation scope |
| `service_name` | The resource attribute `service.name` |
| `service_version` | The resource attribute `service.version` |
| `trace_id` | `TraceId` |
| `span_id` | `SpanId` |
| `http_request_method` | The attribute `http.request.method` |
| `http_route` | The attribute `http.route` |
| `http_response_status_code` | The attribute `http.response.status_code` |

Keep every other field as an attribute with its own name. That includes `duration_ms`: OpenTelemetry's durations are in seconds, as in the [metrics](#metrics).

### Dropped lines

No request waits for stdout. Every line goes into a queue, which a thread of its own writes. So the service keeps serving, and answers its [health checks](#health-checks), even if whatever reads stdout stops, such as a stalled log collector.

Up to 4 MiB of lines can wait, about 9,000 request lines or more. When the queue is full, the newest lines are dropped, until those that wait have been written. A `log lines dropped` line then follows them, with the number in `count`. So the lines from the start of a stall are kept, in order.

Lines are lost:

- When stdout is not read, or is read more slowly than the service logs, for long enough to fill the queue. `LOG_LEVEL=error` also hides the `log lines dropped` line that says so.
- When the process exits and cannot write what waits: stdout is stalled or too slow, or the platform kills the process.
- When a single line is longer than 4 MiB.
- When writing to stdout fails, such as when whatever reads it has gone. Nothing reports this.

These are therefore operational logs, **not an audit trail**. Keep records that must not be lost somewhere that can refuse the request if it cannot store them.

### Request lines

Every request logs exactly one line, including those for unknown paths and wrong methods. The exceptions are a line that is [dropped](#dropped-lines), and a request that a [shutdown](#graceful-shutdown) cuts off but cannot cancel before the process exits:

```json
{"correlation_id":"checkout-42","level":"INFO","logger":"rmt::request_log","request_id":"01a29f82-de98-708f-9998-7f62ba247e9f","service_name":"rmt","service_version":"0.1.0","timestamp":"2026-12-22T12:00:00.000000Z","duration_ms":0.327,"http_request_method":"GET","http_response_status_code":200,"http_route":"/","message":"http request"}
```

- The level is `ERROR` for a 5xx status, except the 503 from `/readyz` during a [shutdown](#graceful-shutdown), which is expected and logged at `INFO` with no `error`. It is `DEBUG` for a successful [health check](#health-checks) and `INFO` for any other.
- `duration_ms` is in milliseconds, with up to three decimals, and ends when the response is ready to send, not when its body has been sent.
- If the client disconnects, or a [shutdown](#graceful-shutdown) cuts the request off, before the response is ready, the level is `WARN` and there is no `http_response_status_code`.
- `error` is present only when a handler returned an unexpected error, panicked or timed out, or when [a call to an upstream](#when-a-call-fails) failed. For an unexpected error it has the full chain of causes, outermost first, separated by `: `. A returned error has no separate line, but a [panic](#panics) does.
- `http_request_method` is the method, or `_OTHER` for one that OpenTelemetry does not know, by the same rule as in the [metrics](#metrics).
- `http_route` is the pattern of the matched route, such as `/orders/{id}`, also with [telemetry](#telemetry) off. It is absent if no route matches, and for a service added with `nest_service`, for which Axum gives no pattern.
- The real path, the query string, headers and bodies are not in the line, because they [may hold personal data or secrets](#secrets-in-logs).

A malformed HTTP request, such as one with oversized headers, is rejected by the HTTP library before it reaches the service. It gets a bare 4xx response, with no request line and no IDs.

### Request and correlation IDs

Every line written during a request, including those from handlers, has the request's two IDs. Every response returns them. They are defined in the [glossary](GLOSSARY.md), and [ADR 0002](docs/adr/0002-request-and-correlation-ids.md) explains how they are handled.

| Field | Response header | From the caller |
|---|---|---|
| `request_id` | `X-Request-ID` | Ignored: the service always generates it |
| `correlation_id` | `X-Correlation-ID` | Kept if it is a single value of 1 to 128 characters from `A-Z a-z 0-9 . _ -` |

An absent, invalid or repeated correlation ID is replaced by a generated one. A bad value does not fail the request and is never logged. Generated IDs are lower-case UUID v7.

A task started with `tokio::spawn` does not inherit the IDs. Add `.instrument(tracing::Span::current())` to its future to keep them.

### Panics

Every panic logs one `ERROR` line, which can be [dropped](#dropped-lines) like any other, with the panic message in `error` and its source location in `location`. Rust's plain-text panic output is not printed.

```json
{"correlation_id":"checkout-42","level":"ERROR","logger":"rmt::logging","request_id":"01a29f82-de98-708f-9998-7f62ba247e9f","service_name":"rmt","service_version":"0.1.0","timestamp":"2026-12-22T12:00:00.000000Z","error":"index out of bounds: the len is 0 but the index is 0","location":"src/main.rs:58:9","message":"panic"}
```

- A panic in a handler returns a 500 [error response](#error-responses), and the service keeps running. Its request line is also at `ERROR`, with `the handler panicked` in `error`. This is the only case with two `ERROR` lines.
- A panic outside a request has no `request_id` or `correlation_id`.
- A panic message is logged as it is, so [keep secrets out of it](#secrets-in-logs).

### Secrets in logs

The service never logs or traces a request's path, query string or body, or a method that OpenTelemetry does not know, and never logs its headers, at any `LOG_LEVEL`. Nor does it log or trace the path or query string of a URL that it calls. A new route needs no code for this: requests are identified by its pattern. The exceptions are a valid [correlation ID](#request-and-correlation-ids) and the trace ID of a valid [`traceparent`](#trace-context). A span also gets the rest of the caller's [trace context](#trace-context). Tests check this, but they cannot check the code you add, and nothing is redacted. So there is one rule:

**Never put a secret, or request data that may hold one, in any of these places:**

| Place | Where it goes |
|---|---|
| An error or any of its causes | `error` has the text of the whole chain when a handler returns an unexpected error, and the cause when [a call to an upstream](#when-a-call-fails) fails |
| A panic message | `error` has it as it is. This includes the errors that `unwrap` and `expect` print. |
| Your own log calls | Every field and message is logged as it is |
| Your own spans | The name and every field are sent to the collector as they are, if [telemetry](#telemetry) is on |

Errors are the easiest to miss, because a library's error text can contain its input. Parsing errors often do:

```rust
// `stored` is a value that the service saved earlier: "hunter2"
let pin: u16 = serde_json::from_str(&stored)?;
// Logged: invalid type: string "hunter2", expected u16 at line 1 column 9
```

When the input may be secret, replace such an error with one that you write, instead of using `?` on it or adding it as a cause:

```rust
let pin: u16 = serde_json::from_str(&stored).map_err(|_| "the stored PIN is not a number")?;
```

Axum writes a line at `TRACE` when an extractor rejects a request, and its text can quote the input: `Path` a segment of the path, and `Json` and `Query`, if you enable their Axum features, the body and the query string. So these lines, with the target `axum::rejection`, are hidden at every `LOG_LEVEL`. The response to the client still says why. A handler that takes the rejection itself, such as with `Result<Path<u16>, PathRejection>`, must not use `?` on it: `error` in the request line would then quote the input.

### Accepted risks

Nothing is redacted, so sensitive data can still reach the logs or traces in these ways. Judge them before you use the template for a system that holds such data.

| Risk | Why it is accepted | What you can do |
|---|---|---|
| The text of an error or a panic can hold the input of a library, and `error` has it as it is | Without the cause, most failures cannot be diagnosed, and automatic redaction is unreliable | Replace an error whose input may be secret, as shown above |
| A caller can put a personal number, such as a tax number, in a [correlation ID](#request-and-correlation-ids), which is logged and traced | The ID exists to follow a caller's operation through the services | Agree with callers what it holds, or replace it at a proxy |
| Any client can send a [`traceparent`](#trace-context), and so choose the trace ID that is logged, or keep its request out of the traces. With it, a `tracestate` of the client's own text reaches the collector | A trace has to continue from the services that call this one | Remove the trace context headers at a proxy if your clients are not trusted |

## Telemetry

The service can push [telemetry](GLOSSARY.md) to an [OpenTelemetry](https://opentelemetry.io) collector. It sends [traces](#traces) and [metrics](#metrics). Set the collector's address to turn it on:

```sh
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318 make run
```

- Traces go to `/v1/traces` below that address and metrics to `/v1/metrics`, over OTLP: HTTP with protobuf. [ADR 0004](docs/adr/0004-push-telemetry-over-otlp.md) explains the choice.
- Spans are sent every 5 seconds, or sooner if 512 are waiting. At most 2048 wait: more are dropped.
- Metrics are sent every 60 seconds. They are totals since the process started, so the next export makes up for a failed one.
- A collector that is down or slow [does not affect requests](#when-the-collector-is-unavailable). At a shutdown, it can [delay the exit](#graceful-shutdown) by up to 5 seconds.
- Exports ignore proxy variables such as `HTTP_PROXY`.
- Other `OTEL_*` variables are unsupported and do not change what is exported.

To look at what is sent, start the [local collector](#local-collector).

Every export names the service that sent it:

| Attribute | Value |
|---|---|
| `service.name` | The Cargo package name, the same as `service_name` in the [logs](#logging) |
| `service.version` | The Cargo package version, the same as `service_version` |
| `service.instance.id` | A random UUID for each process |
| `telemetry.sdk.language`, `telemetry.sdk.name`, `telemetry.sdk.version` | The OpenTelemetry library |

### Traces

Every request has one server span, except [health checks](#health-checks) and requests that the caller marks as [not sampled](#trace-context). Each [attempt](GLOSSARY.md) to call an upstream has a [client span](#spans-of-calls-to-upstreams) below it. The server span is named by the method and the route's pattern, such as `GET /orders/{id}`, or only by the method if no route matches. Like `duration_ms` in the [request line](#request-lines), it ends when the response is ready to send.

| Attribute | Value |
|---|---|
| `http.request.method` | The method, or `_OTHER` for one that OpenTelemetry does not know. The span's name then has `HTTP` instead. |
| `http.route` | The route's pattern. Absent if no route matches. |
| `http.response.status_code` | The status. Absent if the request was cancelled. |
| `error.type` | Only for the failures in the next table |
| `url.scheme` | Always `http`, also behind a proxy that handles TLS |
| `network.protocol.version` | `1.1` or `1.0` |
| `request_id`, `correlation_id` | The [IDs](#request-and-correlation-ids) in the logs and the response |

OpenTelemetry's HTTP conventions require `url.path`, and keep a method that they do not know in `http.request.method_original`. The span has neither, because a client [chooses both](#secrets-in-logs).

| Outcome | `error.type` | Span status |
|---|---|---|
| A status below 500 | Absent | Unset |
| 5xx, including a [timeout](#request-timeout) | The status, such as `500` | Error |
| The client disconnected, or a [shutdown](#graceful-shutdown) cut the request off | `cancelled` | Error |

To add a span of your own, use `tracing`. It becomes part of the request's trace, with its fields as attributes:

```rust
let span = tracing::info_span!("load order", order = id);
let order = load_order(id).instrument(span).await?;
```

- Spans of `INFO` and above are exported, whatever `LOG_LEVEL` is. With telemetry on, less severe ones are disabled, so log lines inside them still have the request's IDs, but `Span::current()` is the span around them. Do not name one as the `parent:` of a span: it would start a trace of its own, even for a request that is not sampled.
- Log lines are not copied into the trace.
- A span that the service creates never has a path, a query string, a method that OpenTelemetry does not know, a header other than a valid correlation ID, the [trace context](#trace-context) and the host and port of a `Host` header that a [call to an upstream](#spans-of-calls-to-upstreams) sets, the body, the client's address, the user agent or the text of an error, unless you add it. [Keep secrets out](#secrets-in-logs) of the names and fields of your spans.
- A task started with `tokio::spawn` needs `.instrument(tracing::Span::current())` for its spans to be in the trace. Without it, they start a trace of their own, and are exported even if the request is [not sampled](#trace-context).

#### Spans of calls to upstreams

With [telemetry](#telemetry) on, every [attempt](GLOSSARY.md) of a [call to an upstream](#http-client) has one client span, so a call that is [retried](#retries) has several. As for server spans, none is exported for a [health check](#health-checks) or a caller that is [not sampled](#trace-context). It is named by the method, such as `GET`, and its names and attributes follow OpenTelemetry's HTTP conventions, except that `url.full` has no path and the made-up name of a method is left out. It ends when the whole response body has arrived, or when the attempt fails.

| Attribute | Value |
|---|---|
| `http.request.method` | The method, or `_OTHER` for one that OpenTelemetry does not know. The span's name then has `HTTP` instead. |
| `server.address`, `server.port` | The host and port of the URL, or of a `Host` header that the handler set, such as for a virtual host |
| `url.full` | Only the scheme, host and port of the URL, such as `http://inventory:9000`. A port that is the default of the scheme is left out. |
| `http.request.resend_count` | The number of the retry: `1` for the first. Absent for the first attempt. |
| `http.response.status_code` | The status. Absent if no response arrived. |
| `network.protocol.version` | The version of the response, such as `1.1`. Absent if no response arrived. |
| `error.type` | Only for the failures in the next table |

| Outcome | `error.type` | Span status |
|---|---|---|
| A whole response with a status below 400 | Absent | Unset |
| A whole response with a status of 400 or above, including one over 599 | The status, such as `404` | Error |
| The connection, attempt or call timeout expired | `timeout` | Error |
| A connection that cannot be opened, or that is closed or reset | `connection_error` | Error |
| A response body over the limit | `response_body_too_large` | Error |
| The request that made the call was cancelled, such as by its [timeout](#request-timeout) | `cancelled` | Error |
| Anything else, such as a certificate that is not trusted or a response that is not HTTP | `_OTHER` | Error |

A 4xx is an error here although the handler may expect it, such as a 404. An attempt that fails after its headers arrived has both `http.response.status_code` and the `error.type` of the failure.

#### Trace context

A request with a valid `traceparent` header, as [W3C Trace Context](https://www.w3.org/TR/trace-context/) defines it, continues its caller's trace: its span has the caller's trace ID, and the caller's span as its parent.

| Request | What happens |
|---|---|
| No `traceparent`, an invalid one or more than one | It starts a new trace. The request does not fail, and nothing is logged about the header. |
| Its `traceparent` says that the caller is not sampled | No span is exported, including your own in the request's trace, and [upstreams are told the same](#what-an-upstream-receives). It is still in the [metrics](#metrics), and its [log lines](#logging) have the IDs. |

- `tracestate` is sent to the collector with the span, and is never logged. Only its first 32 members are kept, and it is dropped if they are over 1024 bytes. The OpenTelemetry library cannot read every entry that W3C allows, such as a key with 14 characters after `@`: such an entry is left out, and the others are kept.
- `baggage` is ignored.
- Any client can send these headers, and so choose a trace ID or keep its request out of the traces. Remove them at a proxy if your clients are not trusted.
- The service does not add them to responses. It sends them [to upstreams](#what-an-upstream-receives).

### Metrics

There are two metrics, both standard histograms of OpenTelemetry, in seconds. Their bucket boundaries are the recommended ones: 0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1, 2.5, 5, 7.5 and 10. The count of each also gives the rates of its traffic and errors.

| Metric | Measures |
|---|---|
| `http.server.request.duration` | How long the [requests](#requests-to-the-service) that the service receives take |
| `http.client.request.duration` | How long each [attempt](GLOSSARY.md) to [call an upstream](#attempts-to-call-upstreams) takes |

Neither has other labels than those below. The real path, the IDs and anything else that differs between requests would add a time series for each value.

Each metric has a time series for each of up to 2000 combinations of label values, which is the OpenTelemetry library's default. Measurements with any further combination are added together in one more series, which has only the label `otel.metric.overflow`, so a metric has at most 2001.

#### Requests to the service

| Label | Value |
|---|---|
| `http.request.method` | The method, or `_OTHER` for one that OpenTelemetry does not know |
| `http.route` | The route's pattern. Absent if no route matches, so unknown paths add no time series. |
| `http.response.status_code` | The status. Absent if the request was cancelled. |
| `url.scheme` | Always `http` |
| `error.type` | The same as in [traces](#traces): absent for a status below 500 |

- Every request is measured, except [health checks](#health-checks), also if it is not sampled.
- A duration ends when the response is ready to send, like `duration_ms` in the [request line](#request-lines).

#### Attempts to call upstreams

| Label | Value |
|---|---|
| `http.request.method` | The method, or `_OTHER` for one that OpenTelemetry does not know |
| `server.address`, `server.port` | The host and port of the URL, or of a `Host` header that the handler set, such as for a virtual host. Never a path or query string. |
| `http.response.status_code` | The status. Absent if no response arrived. |
| `network.protocol.version` | The version of the response, such as `1.1`. Absent if no response arrived. |
| `error.type` | The same as in the [spans of calls](#spans-of-calls-to-upstreams), such as `503`, `timeout` or `cancelled` |

- Every attempt is measured, so a call that is [retried](#retries) adds several. So are attempts that the caller is [not sampled](#trace-context) for, and those from a [health check](#health-checks) or outside a request.
- A duration ends when the whole response body has arrived, or when the attempt fails. The waits between attempts are not part of it.
- Each host and port has its own time series. A handler that called addresses or sent `Host` headers chosen by its callers could use up all 2000, and later ones would lose their labels.
- The requests that send telemetry to the collector are not measured.

### Local collector

`make infra-up` starts a collector with a user interface on your machine, and returns when it is healthy, which takes about half a minute. It is [`grafana/otel-lgtm`](https://github.com/grafana/docker-otel-lgtm) 0.44.0: an OpenTelemetry collector, Grafana and the stores for traces and metrics. The first start downloads 900 to 970 MB, which unpacks to several GB.

```sh
make infra-up
cp .env.example .env   # If you have none. Then uncomment OTEL_EXPORTER_OTLP_ENDPOINT.
make run               # Or make up.
curl http://127.0.0.1:8080/
```

Open <http://127.0.0.1:3000> and choose **Explore**. Traces are in the **Tempo** data source, where they appear a few seconds after their request. The metrics are in **Prometheus** as `http_server_request_duration_seconds` and, once a service has called an upstream, `http_client_request_duration_seconds`, after up to 60 seconds or when the service stops. `make infra-down` stops and removes the collector.

- The same `.env` works for `make run` and `make up`. With `make up`, a set `OTEL_EXPORTER_OTLP_ENDPOINT` is replaced by the local collector's address, so **it can send only to this collector**. To send the container's telemetry elsewhere, run the image yourself.
- Grafana (port 3000) and OTLP over HTTP (port 4318) are published only on `127.0.0.1`, so your network cannot reach them. Both ports must be free.
- Its data is not kept: `make infra-down` deletes it.
- `make up` and `make down` leave the collector alone, and `make infra-up` and `make infra-down` leave the service alone. The service starts [without the collector](#when-the-collector-is-unavailable).

### When the collector is unavailable

The service starts, `/readyz` succeeds and requests are served as usual, whether the collector is down, rejects exports or accepts connections and never answers.

However long an outage lasts, it is two lines in the [logs](#logging). A shutdown during one also logs [`telemetry flush failed`](#graceful-shutdown).

1. `telemetry export failed`, at `WARN`, with the reason in `error`. It is written when an export fails after a success, or when the first one fails. An export also fails if the collector answers with success but reports that it rejected some of it, or with a body that is not an OTLP response. For a rejection, `error` has only the count: the collector's message can quote what you sent, so look for it in the collector's logs. Each attempt can take up to 10 seconds, and retries can make one export take up to 20.
2. `telemetry export recovered`, at `INFO`, when an export next succeeds.

Nothing is logged until something is sent, so a service that has had no requests says nothing about its collector. Traces and metrics share these lines. A collector that accepts one of them and always rejects the other, such as one that takes only traces, therefore logs both lines again and again.

What is lost:

| Signal | Lost |
|---|---|
| Traces | The spans of every failed export, or those that the collector rejects. Up to 2048 more wait in a queue, and further spans are dropped, without a log line. |
| Metrics | Nothing for a failed export while the process runs, because the next one has the totals since the start. If it exits before an export succeeds, what has not been sent. Data points that the collector rejects are lost if it keeps rejecting them. |

### Not included in telemetry

| Not included | Why |
|---|---|
| `https://`, credentials or other headers for the collector | A collector next to the service can add them. See [ADR 0005](docs/adr/0005-tls-for-outgoing-calls.md). |
| A `/metrics` endpoint | It would need a second port or be open to every client, and traces would still need OTLP |
| Settings for sampling, intervals and queue sizes | Every request is recorded unless the caller says otherwise, and a collector can sample |
| Exported logs | They are on stdout, where platforms already collect them |

## Error responses

Unknown paths, wrong methods, handlers that return an `Error`, panic or [time out](#request-timeout), requests over the [body limit](#request-body-limit), and 4xx or 5xx responses with an empty body all get the same [RFC 9457](https://www.rfc-editor.org/rfc/rfc9457) format, with content type `application/problem+json`:

```json
{"request_id":"01a29f82-de98-708f-9998-7f62ba247e9f","status":404,"title":"Not Found"}
```

| Field | Value |
|---|---|
| `title` | The standard phrase for the status |
| `status` | The HTTP status |
| `request_id` | The [request ID](#request-and-correlation-ids), the same as in `X-Request-ID` |
| `detail` | Optional: an explanation written for the client |

There is no `type`, which the RFC defines as `about:blank`. Add one when clients must tell apart two errors with the same status. The correlation ID is only in the `X-Correlation-ID` header. A 405 also has an `Allow` header.

To fail a request, return `Error` from the handler, and [declare its status](#describe-a-new-endpoint):

| Variant | Status | Use |
|---|---|---|
| `Error::NotFound` | 404 | Something the client asked for does not exist. Can have a `detail`. |
| `Error::MethodNotAllowed` | 405 | The router returns it for wrong methods |
| `Error::BodyTooLarge` | 413 | The service returns it when a request passes the [body limit](#request-body-limit) |
| `Error::Timeout` | 503 | The service returns it when the [request timeout](#request-timeout) expires |
| `Error::ShuttingDown` | 503 | Only `/readyz` returns it, during a [shutdown](#graceful-shutdown). Has a `detail`. |
| `Error::UpstreamFailed` | 502 | [A call to an upstream failed](#when-a-call-fails). `?` on the call returns it. |
| `Error::UpstreamTimeout` | 504 | [An upstream was too slow](#when-a-call-fails). `?` on the call returns it. |
| `Error::Internal` | 500 | Any unexpected error. `?` converts to it. |

```rust
async fn greeting() -> Result<String, Error> {
    Ok(std::fs::read_to_string("greeting.txt")?)
}
```

The client learns nothing about the cause of a 500, 502 or 504, which is in the `error` field of the [request line](#request-lines). If a call to an upstream got no response after a retry, its [warning](#retries) has the cause too.

A handler that returns a bare `StatusCode`, such as `StatusCode::NOT_FOUND`, also gets this format, and keeps its other headers. Prefer `Error`, and add a variant when a route needs another status: it records the cause, while the request line of a bare 500 has no `error` field.

These error responses are sent unchanged:

- A response that already has a body, including the plain text of an Axum extractor that rejects its input, such as invalid UTF-8. The exception is an extractor that passes the [body limit](#request-body-limit), which gets the standard 413. A streamed body of unknown length counts as one, even if it turns out to be empty.
- A status without a standard phrase, such as 499, because it has no `title`.
- The bare 4xx for a [malformed HTTP request](#request-lines), which never reaches the service.

## API description

`GET /openapi.json` returns the [API description](GLOSSARY.md) in [OpenAPI 3.1](https://spec.openapis.org/oas/v3.1.0.html), with content type `application/json`. It is generated from the code: see [ADR 0007](docs/adr/0007-generate-api-description-from-code.md).

**Anyone who can reach the service can read it.** It is always on and has no setting, so block the path at a proxy if your API is not public. There is no documentation page, such as Swagger UI: [open the file in a viewer](#open-it-in-a-viewer) on your machine.

A request for it is like any other: it has an `INFO` [request line](#request-lines), a [span](#traces) and a [measurement](#metrics).

| Part | Contract |
|---|---|
| Endpoints | Every endpoint of the service: `/`, and the [health checks](#health-checks) under the tag `Health checks`. The description does not describe itself, unknown paths or wrong methods. |
| `HEAD` | Every `GET` endpoint is also described for `HEAD`, which gets the same status and headers without a body, so its responses describe no content. No handler declares it. |
| Title and version | The Cargo package's name and version |
| Contact, licence and servers | Absent, because they depend on the service and where it runs |
| Operation ID | The name of the handler's function, followed by `-head` for `HEAD`. **Renaming a handler changes generated clients.** |
| Response headers | Every described response has `X-Request-ID` and `X-Correlation-ID` |
| Request header | Every operation has the optional `X-Correlation-ID`, limited to the [values that are accepted](#request-and-correlation-ids). An invalid one is replaced and does not fail the request. |
| Shared errors | Every operation has 500 and 503, and one with a request body also has 413. A handler that declares one of these itself keeps its declaration. Another operation also answers 413 to a request that declares a body over the [limit](#request-body-limit), which the description leaves out. |
| Error format | One schema, `Problem`, for the [error response](#error-responses), with content type `application/problem+json` |

### The committed file

[`openapi.json`](openapi.json), at the root of the repository, has the same content as `GET /openapi.json`. A pull request therefore shows every change to the description, and a client can be generated without running the service.

`make openapi` rewrites it. `make test`, and so `make check`, fails while it is missing or out of date, and never changes it. Run the command and commit the result after any change to the description, such as to:

- an endpoint, or a type or `///` comment that the description takes from the code;
- the package's name or version in `Cargo.toml`. Run `cargo check` first, so that `Cargo.lock` has the new value: the `make` commands do not change it.

It is formatted over several lines, with the keys of each object in alphabetical order. Do not edit it by hand.

### Open it in a viewer

[Swagger UI](https://github.com/swagger-api/swagger-ui) can show the file from a container on your machine. From the root of the repository:

```sh
docker run --rm -p 127.0.0.1:8081:8080 -v "$PWD/openapi.json:/openapi.json:ro" \
  -e SWAGGER_JSON=/openapi.json swaggerapi/swagger-ui:v5.36.0
```

Open <http://127.0.0.1:8081>, and stop the viewer with Ctrl-C. It is for reading: the description names no server, so **Try it out** does not reach the service.

### Describe a new endpoint

1. Describe the handler with `#[utoipa::path]`:

   ```rust
   /// The stock of a product.
   ///
   /// How many units can be ordered now.
   // A note for developers, which clients do not see.
   #[utoipa::path(
       get,
       path = "/stock/{id}",
       params(("id" = u32, Path, description = "The product's number")),
       responses(
           (status = 200, description = "The units in stock", body = String, content_type = "text/plain; charset=utf-8"),
           (status = 400, description = "The number is not valid", body = String, content_type = "text/plain; charset=utf-8"),
           (status = 404, description = "There is no such product", body = Problem, content_type = PROBLEM_JSON),
       ),
   )]
   async fn stock(Path(id): Path<u32>) -> Result<String, Error> {
       // ...
   }
   ```

2. Register it in `endpoints()` in `src/main.rs`, with `.routes(utoipa_axum::routes!(stock))`.
3. Test each of its responses with `send_described`, the helper in the tests of `src/main.rs`. It takes the request to send, and the path as `#[utoipa::path]` has it:

   ```rust
   let request = request("GET", "/stock/42");
   send_described(router(), "/stock/{id}", request).await;
   ```

4. Run `make openapi`, and commit [`openapi.json`](#the-committed-file) with your change.

- **Clients read the `///` comments** of handlers, types and fields. The first paragraph of a handler's comment is its summary, and the rest its description. Put notes for developers in `//` comments.
- **Declare every response of the handler**, with the content type exactly as it is sent. Declare each one inline, not by reference, or the service panics at startup. Leave out the [shared errors and headers](#api-description), which are added. A handler that [calls an upstream](#when-a-call-fails) declares its 502 and 504, and one with an extractor declares the plain-text rejections, such as the 400 above.
- **Declare a `request_body`** if the handler reads one. Otherwise the description has neither the body nor the 413.
- **Use types for bodies** that derive `ToSchema`, and `Serialize` for those that the service sends. Mark an `Option` field that is left out when empty with `#[schema(nullable = false)]`.
- `endpoints()` starts from `api_description::router()`. Starting from `OpenApiRouter::new()` instead would put utoipa-axum's own title and licence in the description.

### What the checks cannot catch

`make lint` rejects an endpoint added with a `route`, `route_service` or `nest_service` method, which would leave it out of the description: the list is in `clippy.toml`. `send_described` fails if a response has a status or content type that is not described. Neither catches:

- A status or content type that no test triggers.
- A body that differs from its declared type, or a missing or wrong header.
- A request body, parameter or header of the handler that is not declared.
- A method added to a registered route, such as with `routes!(stock).map(|route| route.post(order))`.
- A path that a fallback or a middleware answers.
- Code that turns the lint off.

## HTTP client

A handler calls an [upstream](GLOSSARY.md) through the client in `src/http_client.rs`, over `http://` or `https://`. The shipped service calls nothing, so it has no upstream and no setting for one.

```rust
async fn stock(client: &Client, base_url: &str) -> Result<Bytes, Error> {
    let response = client.get(&format!("{base_url}/stock/42")).send().await?;
    if response.status == StatusCode::NOT_FOUND {
        return Err(Error::NotFound { detail: None });
    }
    Ok(response.require_success()?.body)
}
```

- `send` returns every HTTP status as a normal response, even after the [retries](#retries) run out, with its `status`, `headers` and whole `body`. `require_success` turns any status but a 2xx into an error.
- `request` takes any method but `CONNECT`, and `header` and `body` add to a request. `safe_to_repeat` lets it be [retried](#retries).
- A call makes up to 3 [attempts](GLOSSARY.md): see [retries](#retries).
- Each attempt has a [span](#spans-of-calls-to-upstreams) and is [measured](#attempts-to-call-upstreams), and tells the upstream [which operation it belongs to](#what-an-upstream-receives).
- Redirects are returned, not followed, so that credentials do not reach an unexpected host.
- Proxy variables such as `HTTP_PROXY` have no effect.
- Certificates are always verified, against those that the system trusts. The client has no way to turn this off.
- **No automated test makes a successful `https://` call or checks that certificates are verified.** Nothing proves that a trusted certificate works, or that an untrusted one is rejected and not retried. Only a TLS handshake that stalls is tested. Add these tests before a service relies on `https://`.

### What an upstream receives

So that the logs and spans of an upstream connect to those of the service, each attempt adds these headers:

| Header | Value | Sent |
|---|---|---|
| `X-Correlation-ID` | The [correlation ID](#request-and-correlation-ids) of the request | By a call made within a request |
| `traceparent` | The trace ID, the ID of the attempt's own [span](#spans-of-calls-to-upstreams) and whether the trace is sampled | With [telemetry](#telemetry) on |
| `tracestate` | What was kept of the caller's [`tracestate`](#trace-context) | With `traceparent`, if there is something to say |

- When the client sends `X-Correlation-ID` or `traceparent`, it replaces one that the handler added. Otherwise the handler's is sent as it is.
- `traceparent` and `tracestate` go together: a client that sends `traceparent` also removes the handler's `tracestate`, even if it has none to send in its place.
- The service's own request ID is never sent: see [ADR 0002](docs/adr/0002-request-and-correlation-ids.md).
- If the caller is [not sampled](#trace-context), no span of the call is exported, and `traceparent` says that it is not sampled.
- A call from a [health check](#health-checks) sends only `X-Correlation-ID`.
- A task started with `tokio::spawn` needs `.instrument(tracing::Span::current())`. Without it, its calls send no `X-Correlation-ID` and start traces of their own.

To keep internal IDs from an upstream, such as a third party, turn the headers off for its client. Its calls still have their spans, and headers that the handler adds are still sent:

```rust
let client = Client::new(Limits::default(), metrics).without_context_headers();
```

### Limits of a call

These always apply. Each upstream's client can have others, set in code. The `metrics` here and above are those of the service: see [add an upstream](#add-an-upstream).

| Field of `Limits` | Covers | Default |
|---|---|---|
| `connection_timeout` | Opening a connection, including the TLS handshake. Part of the attempt. | 1 second |
| `attempt_timeout` | One [attempt](GLOSSARY.md), including reading the whole body | 2 seconds |
| `call_timeout` | The whole call, with every attempt and wait | 7 seconds |
| `response_body` | The size of the response body, in bytes | 1048576 (1 MiB) |
| `attempts` | The number of [attempts](GLOSSARY.md), including the first. 1 turns [retries](#retries) off. | 3 |

```rust
let limits = Limits { attempt_timeout: Duration::from_secs(5), ..Limits::default() };
let client = Client::new(limits, metrics);
```

**Keep `call_timeout` below [`HTTP_REQUEST_TIMEOUT_MS`](#request-timeout)**, 10 seconds by default. Otherwise that timeout expires first, and the caller gets a 503 without the cause in the logs. Nothing checks this. If a handler makes several calls one after another, their call timeouts add up.

### Retries

A call that fails for a transient reason is tried again, so that a brief fault does not fail it.

| An attempt ends with | Retried |
|---|---|
| A connection that cannot be opened, or that is closed or reset before the whole response arrives, whatever status it started with | Yes |
| The connection or attempt timeout, whatever status the response started with | Yes |
| Status 429, 502, 503 or 504 | Yes |
| A whole response with any other status, including 500 | No |
| A certificate that is not trusted | No |
| A response body over the limit, or a response that is not valid HTTP | No |

**Only `GET`, `HEAD`, `OPTIONS`, `PUT` and `DELETE` are retried**, because sending them twice has the same effect as sending them once. An upstream that does not keep to this needs `attempts: 1`. A retry can also get another answer, such as a 404 for a `DELETE` that the first attempt had already done.

Mark another request as safe to repeat only if its effect cannot happen twice, such as when the upstream checks an idempotency key:

```rust
let key = HeaderName::from_static("idempotency-key");
let response = client
    .request(Method::POST, &url)
    .header(key, payment_id)
    .body(payment)
    .safe_to_repeat()
    .send()
    .await?;
```

The waits between attempts are random, so that the clients of a struggling upstream do not all return at once:

- Before the first retry, the wait is from 0 up to 100 ms. The upper end doubles for each later retry, and never exceeds 1 second.
- If a response that is retried has a valid `Retry-After`, in seconds or as a date, the wait is at least that long, also beyond 1 second and also if the body that follows is lost. An invalid one is ignored, and so is one that is sent twice.

The [call timeout](GLOSSARY.md) limits all of it:

- A retry starts only if its wait ends before the call timeout. Otherwise the call returns the last response or error at once.
- The call timeout cuts the last attempt short if it expires first. The call then fails, even if an earlier attempt got a response.

When the attempts run out, the call returns the last response as a normal response, or the last error.

A call that was retried logs one line at `WARN` when it ends, also if it succeeds or is cancelled, so that a weakening upstream shows even with [telemetry](#telemetry) off. A call with one attempt does not.

```json
{"correlation_id":"checkout-42","level":"WARN","logger":"rmt::http_client","request_id":"01a29f82-de98-708f-9998-7f62ba247e9f","service_name":"rmt","service_version":"0.1.0","timestamp":"2026-12-22T12:00:00.000000Z","attempts":2,"http_response_status_code":200,"message":"upstream call retried","upstream":"127.0.0.1:9000"}
```

The library may also send a request again by itself: if a reused connection turns out to be closed before any of the request was sent, it opens a new one. This cannot be turned off, and does not count as an attempt.

[ADR 0006](docs/adr/0006-bounded-retries-without-circuit-breaker.md) explains why there is no circuit breaker or retry budget.

### When a call fails

`?` in a handler turns a failed call into an [error response](#error-responses):

| Failure | Status |
|---|---|
| The connection, attempt or call timeout expired | 504 |
| Any other, such as a refused connection, a body over the limit or a status that `require_success` rejects | 502 |

The cause is never in the response. It is in `error` of the [request line](#request-lines). If a call that was [retried](#retries) got no response, the `error` of its warning has the cause too. A status that `require_success` rejects is a response, so the warning has only its `http_response_status_code`.

The cause looks like this:

```text
call to 127.0.0.1:9000 failed: the attempt timed out
```

It names the upstream's host and port, unless the URL is invalid. It never has the path, query string or credentials of the URL, a header or a body.

To handle a failure yourself, match on `CallError`. To add context to one, change its text: wrapped in another error, it becomes a 500.

### Add an upstream

1. Add its base URL to `src/config.rs` as a [setting](#configuration). Name it after the capability, such as `INVENTORY_URL`, as [ADR 0001](docs/adr/0001-environment-variable-names.md) requires. Validate it at startup, and reject credentials, because they belong in a setting of their own:

   ```rust
   fn parse_upstream_url(value: &str) -> Option<String> {
       // `Url` drops surrounding spaces and changes other characters without an error.
       if !value.bytes().all(|byte| byte.is_ascii_graphic()) {
           return None;
       }
       let url = reqwest::Url::parse(value).ok()?;
       let valid = matches!(url.scheme(), "http" | "https")
           && url.username().is_empty()
           && url.password().is_none()
           && url.query().is_none()
           && url.fragment().is_none();
       // Without the last `/`, because the paths added to it start with one.
       valid.then(|| value.trim_end_matches('/').to_owned())
   }
   ```

2. Add the variable to the table in [configuration](#configuration), `.env.example` and `compose.yaml`. See [local values](#local-values).
3. Create one `Client` for the upstream at startup, in `src/main.rs`, and give it to the handlers that need it. Pass it the metrics that the router gets, `telemetry.as_ref().map(Telemetry::metrics)`, so that its attempts are [measured](#attempts-to-call-upstreams). They are `None` with telemetry off. For a third party, consider [turning off the headers](#what-an-upstream-receives) that have internal IDs. Clones share their connections. `Client::new` panics if the system has no trusted certificates.
4. Remove the lint exception on `mod http_client` in `src/main.rs`, which is there only because the shipped service does not use the client. Then delete what the compiler reports as unused.

An upstream that fails does not change [`/readyz`](#health-checks): taking every instance out of service would turn a partial failure into a full outage.

### Not included in the HTTP client

| Not included | Why |
|---|---|
| A circuit breaker or a retry budget | A service needs one only for some upstreams. See [ADR 0006](docs/adr/0006-bounded-retries-without-circuit-breaker.md). |
| Streamed request or response bodies | The attempt timeout and the body limit cover the whole body |
| HTTP/2 | HTTP/1.1 is enough for a few calls at a time |
| Private certificate authorities and client certificates | They depend on the service and where it runs |

[ADR 0005](docs/adr/0005-tls-for-outgoing-calls.md) explains why the client supports TLS although [telemetry](#telemetry) does not.

## Security baseline

The service has [timeouts](#timeouts), a [request body limit](#request-body-limit) and a rule that [keeps secrets out of logs](#secrets-in-logs). These are not included:

| Not included | Why |
|---|---|
| TLS for incoming requests | A reverse proxy usually handles it, along with the certificates |
| Rate limiting | A reverse proxy usually handles it, and sees the traffic to every instance |
| Connection limits | The right number depends on the service and its resources |
| CORS | The allowed origins depend on the service, and only browser clients need it |
| Security response headers, such as `X-Content-Type-Options` | The right set depends on what the service returns, and to whom |

Add the ones your service needs, in a proxy or in the service itself.

## Container image

`make docker-build` builds a small image of the service for your machine's architecture, or [another](#architectures), named after the Cargo package in lower case. Docker does not allow a package name that starts or ends with `-` or `_`, or that contains `-_`, `_-` or `___`. The build needs Docker with BuildKit, the default builder since Docker 23:

```sh
make docker-build
docker run --rm -p 127.0.0.1:8080:8080 rmt
```

| Property | Value |
|---|---|
| Base | `gcr.io/distroless/cc-debian13:nonroot`, which has glibc but no shell |
| User | `65532`, not root. It is a number, so that Kubernetes can enforce `runAsNonRoot`. |
| Main process | The service itself, so it receives `SIGTERM` directly |
| Variables set | Only `HTTP_HOST=0.0.0.0`, because `127.0.0.1` cannot be reached from outside the container. Every other [default](#configuration) is the same. |

- It also runs with a read-only filesystem, no capabilities and no privilege escalation: `--read-only --cap-drop=ALL --security-opt=no-new-privileges`.
- `docker stop` allows 10 seconds by default, less than the default shutdown timeout. See [choosing the shutdown timeout](#choosing-the-shutdown-timeout).
- Every build checks for newer base images, to get their security fixes. Two builds of one commit can therefore differ.
- The Rust version is in both `rust-toolchain.toml` and `Dockerfile`. Change them together: the build fails if they differ.
- The build fails if `Cargo.lock` does not match `Cargo.toml`.
- Compiled dependencies are kept in Docker's build cache, so a change to the source recompiles only the service.
- `.dockerignore` lists the only files that a build can read. Add to it anything else that the program is compiled from, such as `build.rs`.
- Do not set `panic = "abort"` in `Cargo.toml`. A [panic in a handler](#panics) would then stop the service instead of returning a 500.

### Architectures

The image can be built for `amd64` and `arm64`. To build for the one that is not your machine's, name it:

```sh
make docker-build PLATFORM=linux/arm64
```

- `PLATFORM` is `linux/amd64` or `linux/arm64`. Any other value fails.
- The image gets the architecture as its tag, such as `rmt:arm64`, so it does not replace the image for your own machine. `make test-integration` without `PLATFORM` always tests the latter.
- The program is cross-compiled, so building needs no emulation. Running the image on a machine of another architecture does.
- The TLS library of the [HTTP client](#http-client) compiles C code. The cross-compiler and the target's C library, which the build installs, are enough for it. Another crate may need more, such as the target's version of a system library.
- Continuous integration builds the `arm64` image but never runs it. Run `make test-integration` on an `arm64` machine to test it.

### Docker Compose

`make up` builds the image and starts it in the background, with the same settings as `make run`, except for `HTTP_HOST` and `OTEL_EXPORTER_OTLP_ENDPOINT`, which the container needs to be different. `make down` stops and removes it. Both work without a `.env`.

```sh
make up
curl -i http://127.0.0.1:8080/
make down
```

`make up` returns once the container is running, and fails if the service exits at once, such as with an invalid `LOG_LEVEL`. To see why, read the service's log. The container is named after the Cargo package, in lower case:

```sh
docker logs rmt-service-1
```

Compose itself rejects some invalid values of `HTTP_PORT`. `make up` then prints the reason, and does not start or change a container.

`compose.yaml` defines the service's container, and the [local collector](#local-collector):

- **Settings** come from the shell and [`.env`](#local-values), by the same rules as for `make run`. Each one is passed on only if it is set, so [add every new setting](#local-values) to the file. Anything else in `.env`, such as `DOCKER_HOST`, is checked but ignored.
- **`HTTP_HOST`** is always `0.0.0.0` in the container, whatever `.env` says.
- **`HTTP_PORT`** is the port both in the container and on your machine. It is published only on `127.0.0.1`, so your network cannot reach it.
- **Security**: it has a read-only filesystem, no capabilities, no privilege escalation and no bind mounts.
- **`OTEL_EXPORTER_OTLP_ENDPOINT`**, if set, becomes `http://collector.invalid.:4318` in the container, whatever its value: the [local collector](#local-collector) on a network that they share. No other host can have this name, also while the collector is stopped. If it is not set, the container does not get it, and telemetry is off.
- **Stopping**: it has 30 seconds (`stop_grace_period`) before Docker kills it. Raise this if `HTTP_SHUTDOWN_DELAY_MS` plus `HTTP_SHUTDOWN_TIMEOUT_MS` comes close to it. See [choosing the shutdown timeout](#choosing-the-shutdown-timeout).

Use the `make` commands rather than `docker compose` directly, which would read `.env` by its own rules.

### Integration tests

`make test-integration` builds the image and tests the real container, on its own and through the [Compose file](#docker-compose), with the `docker` command and a published port. The tests are in `tests/container.rs`, and cover only what packaging can break. They are marked `#[ignore]`, so `make test` and `make check` skip them and need no Docker. They use free ports and unique names, so they can run next to your own containers, including the one from `make up`.

### Not included

| Not included | Why |
|---|---|
| Publishing the image | The registry, tags and credentials depend on the service, and nothing uses the template's own image |
| Kubernetes manifests | They depend on the platform that runs the service |
| Image scanning | It needs another tool, and a rule for which findings block a release. `make deny` still covers the crates. |
| A Docker health check | Platforms call [`/livez` and `/readyz`](#health-checks) over HTTP, and the image has no shell or HTTP client to run a check with |

## Releases

RMT, and each service built from it, follows [Semantic Versioning](https://semver.org). The version is in `Cargo.toml`, and [`CHANGELOG.md`](CHANGELOG.md) says what changed in each one. [ADR 0009](docs/adr/0009-versions-and-changelog.md) explains these rules.

### Breaking changes

A [breaking change](GLOSSARY.md) breaks anything that this README promises:

| Breaking | Not breaking |
|---|---|
| A change that breaks the HTTP API, environment variables, log fields or messages, metrics or exit codes | An addition, such as an optional variable, a log field or an endpoint |
| A change that breaks `make` targets, the Rust items that this README documents, or defaults, such as a timeout | Updates of dependencies or of the Rust version, and internals that are not documented |

A security fix that breaks a promise is still breaking. A service applies the same rule to what its own README promises.

### Version numbers

| Change | Number to raise at `0.x` | From `1.0.0` |
|---|---|---|
| Breaking | Middle, such as 0.1.3 to 0.2.0 | First |
| A feature | Last, such as 0.1.3 to 0.1.4 | Middle |
| A fix, or anything else | Last | Last |

At `0.x`, a new middle number therefore always means that there are breaking changes to read, which is how Cargo treats such versions too. `1.0.0` is a decision of the maintainer, tied to no milestone.

### Supported version

Only the latest version gets fixes. Every release is tagged on `main`, and there are no release branches or prereleases.

### Changelog

`CHANGELOG.md` has one section for each version, newest first, headed `## X.Y.Z - YYYY-MM-DD`. A section has the parts **Breaking changes**, **Added** and **Fixed**, and leaves out empty ones. Each entry keeps the number of its pull request, except in the first section, which summarises the template. A breaking change says what to do.

`make test` fails, and says what to change, if:

- there is no version section, or the newest heading does not have that form;
- the newest version is not the one in `Cargo.toml`;
- the newest section still has a `TODO`;
- the changelog has an HTML comment (`<!--`), which could hide a section;
- `Cargo.toml` has a multi-line string before the package's version, which the check cannot read reliably.

Between releases, both files keep the last released version. The check is `scripts/check-changelog.sh`. Given a tag, as in `sh scripts/check-changelog.sh v0.1.0`, it also checks that the tag is exactly `vX.Y.Z` with that version.

### Prepare a release

A release starts with a pull request that raises the version. Anyone can prepare it, and a person reviews it:

1. From an up-to-date `main`, with the version tags, create a branch:

   ```sh
   git switch main && git pull --tags
   git switch -c chore/<issue>-release-X.Y.Z
   ```

2. Choose the [version](#version-numbers) from what was merged since the last one, and set it in `Cargo.toml`.
3. Bring the other files up to date with it, in this order. `openapi.json` has the version too:

   ```sh
   cargo check
   make openapi
   make changelog
   ```

4. Edit the new section of `CHANGELOG.md`, as described below.
5. Run `make check`, which fails while a `TODO` is left. Commit `Cargo.toml`, `Cargo.lock`, `openapi.json` and `CHANGELOG.md`, and open the pull request.
6. Just before the merge, check these again, because the tag will cover everything on `main` by then:
   - No other pull request was merged since the draft. Otherwise merge `main` into the release branch, and add an entry by hand for each one, or the notes of no version will have it. Check that the version number still fits.
   - The date in the heading is the day of the merge.

`make changelog` adds a section for the version in `Cargo.toml`, above the others. It lists the pull requests merged into `main` since the last version tag on `main`, or all of them if there is none. It reads them from the local Git history, so it needs no network or token, and sees only what you have fetched:

| Title of the pull request | Part |
|---|---|
| Any type with `!`, such as `feat!:` or `fix(http)!:` | **Breaking changes**, with a `TODO`: say what a user has to do |
| `feat` | **Added** |
| `fix` | **Fixed** |
| Anything else, also if it follows no convention | **Other**, with a `TODO`: move each entry to another part or delete it, then delete this part |

- An entry in the first three parts is the title without its type and scope. Rewrite it for the people who use the service, who have not seen the pull request.
- If the changelog already has the version, the command fails and changes nothing.
- While it runs, it writes `CHANGELOG.md.new`. If that file exists already, the command fails and leaves it alone.
- **Merge pull requests with a merge commit, and keep the first line that Gitea suggests for it.** The titles and numbers come from that line. A merge commit with another text is listed as it is under **Other**, but a squash or a rebase leaves the pull request out.

### Release a version

Once the release pull request is merged, the maintainer tags its merge commit and pushes the tag. Nobody else pushes version tags. Name the commit, because `main` can have moved on since: the notes would lack what was merged later, and so would the next draft.

```sh
git switch main && git pull
git log --first-parent --oneline   # Find the merge commit of the release pull request
git tag vX.Y.Z <merge commit>
git push origin vX.Y.Z
```

The tag starts `.gitea/workflows/release.yaml`. It stops at the first step that fails, and creates the release only as the last one:

1. **Check the tag**, in seconds. It is exactly `vX.Y.Z`, agrees with `Cargo.toml` and the changelog, is on a commit of `main`, and has no release yet. A commit of a merged pull request does not count: only those that `main` itself was at do.
2. **Run the checks of a pull request** on the tagged commit: `make check`, the integration tests and the `arm64` build.
3. **Create the Gitea release.** Its title is the tag, and its notes are that version's section of the changelog, with its heading. No files are attached.

The logic is in `scripts/check-release.sh` and `scripts/create-release.sh`, which `make test` tests. The workflow uses the job's own token, which can read the code and write releases, and nothing else. If Gitea answers with status 403 when the release is created, the maximum permissions for job tokens are too low. They are in the Actions settings of the repository or its owner, and must allow writing releases.

#### When something goes wrong

| What happened | What to do |
|---|---|
| The run failed for a temporary reason, such as a download, and there is no release | Run it again in Gitea |
| The last step failed without an answer from Gitea | Look in Gitea: the release may exist. If it does, nothing is left to do. Otherwise run it again. |
| The tag is wrong or a check fails, and there is no release | Cancel the run if it is still going, because it could create the release just after you delete the tag. Delete the tag with `git push --delete origin vX.Y.Z` and `git tag --delete vX.Y.Z`. Fix the cause, then tag again. |
| The version has a release, but something in it is wrong | Release the fix as a new version |
| Only the notes of a release are wrong | Correct them in both Gitea and the changelog |

**A published version is never moved, reused or overwritten**, because people may already use it. The workflow never changes an existing release either.

### In a new service

A service built from RMT starts its own history:

1. Set the version in `Cargo.toml` to `0.1.0`, run `cargo check`, then `make openapi`.
2. Replace `CHANGELOG.md` with your own. Its first section names the RMT version that the service started from:

   ```markdown
   # Changelog

   ## 0.1.0 - 2027-01-15

   Started from RMT 0.1.0.
   ```

## Roadmap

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
  - Gitea release with its notes, created from a version tag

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

## Developer Experience

### Prerequisites

- [rustup](https://rustup.rs), which installs the Rust version pinned in `rust-toolchain.toml` on first use.
- Git, curl, a C compiler, which also links the program, and GNU Make.
- Docker with the Compose plugin, only for the [container image](#container-image), its tests and the [local collector](#local-collector).
- [cargo-deny](https://embarkstudios.github.io/cargo-deny/), for `make check`:

  ```sh
  cargo install --locked cargo-deny@0.22.3
  ```

### Supported platforms

| Platform | Environment |
|---|---|
| Linux | Native |
| macOS | Native, Intel and Apple Silicon |
| Windows | WSL 2 |

Native Windows shells are not supported. On Windows, clone the repository inside the WSL filesystem rather than under `/mnt/c`, where file access is slower.

To keep behaviour the same on every platform:

- Keep the `Makefile` compatible with GNU Make 3.81, the version included with macOS.
- Avoid options specific to GNU or BSD command-line tools in scripts.
- Enforce LF line endings through `.gitattributes`.
- Use container images that support both `amd64` and `arm64`.

### Commands

The `Makefile` is the single entry point for developers and continuous integration. Target names should match GMT where the behaviour is equivalent.

| Command | Purpose | Milestone |
|---|---|---|
| `make run` | Run the service with Cargo | Quality gates |
| `make test` | Run every test that needs no Docker, including tests of the compiled program | Quality gates |
| `make lint` | Check formatting and run Clippy | Quality gates |
| `make deny` | Scan dependencies for vulnerabilities, licences, banned crates, and sources | Quality gates |
| `make check` | Run `lint`, `test`, and `deny` | Quality gates |
| `make openapi` | Rewrite [`openapi.json`](#the-committed-file) from the code | API description |
| `make changelog` | Draft the [changelog](#prepare-a-release) of the version in `Cargo.toml` from merged pull requests | Releases |
| `make docker-build` | Build the [container image](#container-image) for this machine, or for [another architecture](#architectures) with `PLATFORM=linux/arm64` | Deployment |
| `make up` / `make down` | Start or stop the containerized service with [Docker Compose](#docker-compose) | Deployment |
| `make test-integration` | Build the image and run the [integration tests](#integration-tests) against it | Deployment |
| `make infra-up` / `make infra-down` | Start or stop local dependencies only: the [local collector](#local-collector) | Observability |

Run `make check` before opening a pull request, and `make test-integration` too if Docker is available. Its dependency rules are in `deny.toml`. It needs network access to update the vulnerability database. Continuous integration runs it and `make test-integration`, and builds the `arm64` image, on every pull request to `main`, again on `main` after each merge, and for a [version tag](#release-a-version). It skips a pull request or a merge that changes only Markdown files (`*.md`) other than `CHANGELOG.md`, which a test reads. The others are read by neither the build nor any test. The workflow names those at the root one by one, so a change to a new one there is not skipped until it is added. `make deny` does not run for a skipped change either, so a new advisory is first seen on the next change to another file.

### Local workflow

For daily development, run dependencies in Docker Compose and the service with `make run`. This keeps incremental builds fast and debugging simple. Use `make up` to verify the container itself.

- Docker is not required to run the service or `make check`, until a service uses a containerized dependency.
- Each capability adds its own Docker Compose service with a health check, so it can be removed independently.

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

These contracts are not yet defined. RMT will help define them: each milestone should document the contract it introduces, drawing on existing applications where useful. GMT and PMT can then be aligned with the agreed contracts.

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
