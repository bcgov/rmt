# Logging

The service logs to stdout, from the moment it starts, as one flat JSON object per line. There is no other format. Every line has these fields:

| Field | Value |
|---|---|
| `timestamp` | When the line was written, in RFC 3339 and UTC |
| `level` | `ERROR`, `WARN`, `INFO`, `DEBUG` or `TRACE` |
| `message` | What happened, as a fixed text in the service's own lines |
| `service_name` | The Cargo package name |
| `service_version` | The Cargo package version |
| `logger` | The module that wrote the line |

If [telemetry](telemetry.md) is on, every line written during a request, except a [health check](service-lifecycle.md#health-checks), also has these:

| Field | Value |
|---|---|
| `trace_id` | The [trace ID](../GLOSSARY.md), 32 lower-case hex digits |
| `span_id` | The ID of the request's [server span](telemetry.md#traces), 16 lower-case hex digits. A line written inside a span of your own has it too, not that span's. |

A request whose caller says that it is [not sampled](telemetry.md#trace-context) has them too, because another service may have logged the same trace ID. No span with its `span_id` is exported.

The names and the values of `message` are a contract, which dashboards and alerts can rely on: to rename a field or reword a message breaks them. [ADR 0008](adr/0008-log-schema-from-opentelemetry-names.md) explains the names. A field that does not apply is absent, never `null`, and the order of the fields has no meaning.

- **Raise the version in `Cargo.toml` for each [release](releases.md).** Otherwise `service_version` is the same before and after, and tells nothing.
- **No line says which environment it is from**, such as production or test. The platform or the collector knows it, and adds it, for example as `deployment.environment.name`.

A line can have more fields, also top-level and in `snake_case`:

| Event | Level | `message` | Extra fields |
|---|---|---|---|
| The service is ready | `INFO` | `listening` | `address` |
| A variable is invalid | `ERROR` | `invalid configuration` | `variable`, `expected` |
| The thread that writes the log cannot be started | `ERROR` | `cannot start log writer` | `error` |
| The port cannot be opened | `ERROR` | `cannot open port` | `address`, `error` |
| A request ends | See [Request lines](#request-lines) | `http request` | `http_request_method`, `http_route`, `http_response_status_code`, `duration_ms`, `error` |
| A connection fails, or its [headers time out](http.md#header-timeout) | `DEBUG` | `connection closed` | `error` |
| `SIGTERM` or `SIGINT` starts a [graceful shutdown](service-lifecycle.md#graceful-shutdown) | `INFO` | `shutting down` | `signal` |
| Every request has finished, and the service exits | `INFO` | `stopped` | None |
| The shutdown timeout expires | `WARN` | `shutdown timed out` | `connections`: how many were cut off |
| A second signal arrives | `WARN` | `shutdown interrupted` | `signal`, `connections` |
| Code panics | `ERROR` | `panic` | `error`, `location` |
| A [call to an upstream](http-client.md#retries) that was retried ends | `WARN` | `upstream call retried` | `upstream`: its host and port. `attempts`. `http_response_status_code`, or `error` if the call failed |
| [Exporting telemetry](telemetry.md#when-the-collector-is-unavailable) starts to fail | `WARN` | `telemetry export failed` | `error` |
| An export succeeds after a failure | `INFO` | `telemetry export recovered` | None |
| The [flush on shutdown](service-lifecycle.md#graceful-shutdown) fails or runs out of time | `WARN` | `telemetry flush failed` | `error` |
| Lines were [dropped](#dropped-lines) | `WARN` | `log lines dropped` | `count`: how many |

After any of these three startup errors the service exits with code 1 and prints nothing on stderr. Before a failed start or a panic ends the process, it waits at most 1 second for stdout to take its lines. A start on which no thread can be started at all is different. Its line reaches a regular file, which is written without a limit, and on Linux a pipe or a terminal. Anything else, such as a socket to a system's log collector, does not get it.

`LOG_LEVEL` hides every line less severe than its value, from the service and its libraries alike. `RUST_LOG` has no effect. Two kinds of lines from libraries are hidden at every level: the OpenTelemetry library's own, because it would write one for every failed export, and Axum's about [rejected requests](#secrets-in-logs), which can quote them.

Do not use `timestamp`, `level`, `message`, `service_name`, `service_version`, `logger`, `request_id`, `correlation_id`, `trace_id` or `span_id` as a field name in a log call: the line would have the same key twice.

## Mapping to OpenTelemetry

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

Keep every other field as an attribute with its own name. That includes `duration_ms`: OpenTelemetry's durations are in seconds, as in the [metrics](telemetry.md#metrics).

## Dropped lines

No request waits for stdout. Every line goes into a queue, which a thread of its own writes. So the service keeps serving, and answers its [health checks](service-lifecycle.md#health-checks), even if whatever reads stdout stops, such as a stalled log collector.

Up to 4 MiB of lines can wait, about 9,000 request lines or more. When the queue is full, the newest lines are dropped, until those that wait have been written. A `log lines dropped` line then follows them, with the number in `count`. So the lines from the start of a stall are kept, in order.

Lines are lost:

- When stdout is not read, or is read more slowly than the service logs, for long enough to fill the queue. `LOG_LEVEL=error` also hides the `log lines dropped` line that says so.
- When the process exits and cannot write what waits: stdout is stalled or too slow, or the platform kills the process.
- When a single line is longer than 4 MiB.
- When writing to stdout fails, such as when whatever reads it has gone. Nothing reports this.

These are therefore operational logs, **not an audit trail**. Keep records that must not be lost somewhere that can refuse the request if it cannot store them.

## Request lines

Every request logs exactly one line, including those for unknown paths and wrong methods. The exceptions are a line that is [dropped](#dropped-lines), and a request that a [shutdown](service-lifecycle.md#graceful-shutdown) cuts off but cannot cancel before the process exits:

```json
{"correlation_id":"checkout-42","level":"INFO","logger":"rmt::request_log","request_id":"01a29f82-de98-708f-9998-7f62ba247e9f","service_name":"rmt","service_version":"0.1.0","timestamp":"2026-12-22T12:00:00.000000Z","duration_ms":0.327,"http_request_method":"GET","http_response_status_code":200,"http_route":"/","message":"http request"}
```

- The level is `ERROR` for a 5xx status, except the 503 from `/readyz` during a [shutdown](service-lifecycle.md#graceful-shutdown), which is expected and logged at `INFO` with no `error`. It is `DEBUG` for a successful [health check](service-lifecycle.md#health-checks) and `INFO` for any other.
- `duration_ms` is in milliseconds, with up to three decimals, and ends when the response is ready to send, not when its body has been sent.
- If the client disconnects, or a [shutdown](service-lifecycle.md#graceful-shutdown) cuts the request off, before the response is ready, the level is `WARN` and there is no `http_response_status_code`.
- `error` is present only when a handler returned an unexpected error, panicked or timed out, or when [a call to an upstream](http-client.md#when-a-call-fails) failed. For an unexpected error it has the full chain of causes, outermost first, separated by `: `. A returned error has no separate line, but a [panic](#panics) does.
- `http_request_method` is the method, or `_OTHER` for one that OpenTelemetry does not know, by the same rule as in the [metrics](telemetry.md#metrics).
- `http_route` is the pattern of the matched route, such as `/orders/{id}`, also with [telemetry](telemetry.md) off. It is absent if no route matches, and for a service added with `nest_service`, for which Axum gives no pattern.
- The real path, the query string, headers and bodies are not in the line, because they [may hold personal data or secrets](#secrets-in-logs).

A malformed HTTP request, such as one with oversized headers, is rejected by the HTTP library before it reaches the service. It gets a bare 4xx response, with no request line and no IDs.

## Request and correlation IDs

Every line written during a request, including those from handlers, has the request's two IDs. Every response returns them. They are defined in the [glossary](../GLOSSARY.md), and [ADR 0002](adr/0002-request-and-correlation-ids.md) explains how they are handled.

| Field | Response header | From the caller |
|---|---|---|
| `request_id` | `X-Request-ID` | Ignored: the service always generates it |
| `correlation_id` | `X-Correlation-ID` | Kept if it is a single value of 1 to 128 characters from `A-Z a-z 0-9 . _ -` |

An absent, invalid or repeated correlation ID is replaced by a generated one. A bad value does not fail the request and is never logged. Generated IDs are lower-case UUID v7.

A task started with `tokio::spawn` does not inherit the IDs. Add `.instrument(tracing::Span::current())` to its future to keep them.

## Panics

Every panic logs one `ERROR` line, which can be [dropped](#dropped-lines) like any other, with the panic message in `error` and its source location in `location`. Rust's plain-text panic output is not printed.

```json
{"correlation_id":"checkout-42","level":"ERROR","logger":"rmt::logging","request_id":"01a29f82-de98-708f-9998-7f62ba247e9f","service_name":"rmt","service_version":"0.1.0","timestamp":"2026-12-22T12:00:00.000000Z","error":"index out of bounds: the len is 0 but the index is 0","location":"src/main.rs:58:9","message":"panic"}
```

- A panic in a handler returns a 500 [error response](http.md#error-responses), and the service keeps running. Its request line is also at `ERROR`, with `the handler panicked` in `error`. This is the only case with two `ERROR` lines.
- A panic outside a request has no `request_id` or `correlation_id`.
- A panic message is logged as it is, so [keep secrets out of it](#secrets-in-logs).

## Secrets in logs

The service never logs or traces a request's path, query string or body, or a method that OpenTelemetry does not know, and never logs its headers, at any `LOG_LEVEL`. Nor does it log or trace the path or query string of a URL that it calls. A new route needs no code for this: requests are identified by its pattern. The exceptions are a valid [correlation ID](#request-and-correlation-ids) and the trace ID of a valid [`traceparent`](telemetry.md#trace-context). A span also gets the rest of the caller's [trace context](telemetry.md#trace-context). Tests check this, but they cannot check the code you add, and nothing is redacted. So there is one rule:

**Never put a secret, or request data that may hold one, in any of these places:**

| Place | Where it goes |
|---|---|
| An error or any of its causes | `error` has the text of the whole chain when a handler returns an unexpected error, and the cause when [a call to an upstream](http-client.md#when-a-call-fails) fails |
| A panic message | `error` has it as it is. This includes the errors that `unwrap` and `expect` print. |
| Your own log calls | Every field and message is logged as it is |
| Your own spans | The name and every field are sent to the collector as they are, if [telemetry](telemetry.md) is on |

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

## Accepted risks

Nothing is redacted, so sensitive data can still reach the logs or traces in these ways. Judge them before you use the template for a system that holds such data.

| Risk | Why it is accepted | What you can do |
|---|---|---|
| The text of an error or a panic can hold the input of a library, and `error` has it as it is | Without the cause, most failures cannot be diagnosed, and automatic redaction is unreliable | Replace an error whose input may be secret, as shown above |
| A caller can put a personal number, such as a tax number, in a [correlation ID](#request-and-correlation-ids), which is logged and traced | The ID exists to follow a caller's operation through the services | Agree with callers what it holds, or replace it at a proxy |
| Any client can send a [`traceparent`](telemetry.md#trace-context), and so choose the trace ID that is logged, or keep its request out of the traces. With it, a `tracestate` of the client's own text reaches the collector | A trace has to continue from the services that call this one | Remove the trace context headers at a proxy if your clients are not trusted |
