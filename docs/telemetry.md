# Telemetry

The service can push [telemetry](../GLOSSARY.md) to an [OpenTelemetry](https://opentelemetry.io) collector. It sends [traces](#traces) and [metrics](#metrics). Set the collector's address to turn it on:

```sh
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318 make run
```

- Traces go to `/v1/traces` below that address and metrics to `/v1/metrics`, over OTLP: HTTP with protobuf. [ADR 0004](adr/0004-push-telemetry-over-otlp.md) explains the choice.
- Spans are sent every 5 seconds, or sooner if 512 are waiting. At most 2048 wait: more are dropped.
- Metrics are sent every 60 seconds. They are totals since the process started, so the next export makes up for a failed one.
- A collector that is down or slow [does not affect requests](#when-the-collector-is-unavailable). At a shutdown, it can [delay the exit](service-lifecycle.md#graceful-shutdown) by up to 5 seconds.
- Exports ignore proxy variables such as `HTTP_PROXY`.
- Other `OTEL_*` variables are unsupported and do not change what is exported.

To look at what is sent, start the [local collector](#local-collector).

Every export names the service that sent it:

| Attribute | Value |
|---|---|
| `service.name` | The Cargo package name, the same as `service_name` in the [logs](logging.md) |
| `service.version` | The Cargo package version, the same as `service_version` |
| `service.instance.id` | A random UUID for each process |
| `telemetry.sdk.language`, `telemetry.sdk.name`, `telemetry.sdk.version` | The OpenTelemetry library |

## Traces

Every request has one server span, except [health checks](service-lifecycle.md#health-checks) and requests that the caller marks as [not sampled](#trace-context). Each [attempt](../GLOSSARY.md) to call an upstream has a [client span](#spans-of-calls-to-upstreams) below it. The server span is named by the method and the route's pattern, such as `GET /orders/{id}`, or only by the method if no route matches. Like `duration_ms` in the [request line](logging.md#request-lines), it ends when the response is ready to send.

| Attribute | Value |
|---|---|
| `http.request.method` | The method, or `_OTHER` for one that OpenTelemetry does not know. The span's name then has `HTTP` instead. |
| `http.route` | The route's pattern. Absent if no route matches. |
| `http.response.status_code` | The status. Absent if the request was cancelled. |
| `error.type` | Only for the failures in the next table |
| `url.scheme` | Always `http`, also behind a proxy that handles TLS |
| `network.protocol.version` | `1.1` or `1.0` |
| `request_id`, `correlation_id` | The [IDs](logging.md#request-and-correlation-ids) in the logs and the response |

OpenTelemetry's HTTP conventions require `url.path`, and keep a method that they do not know in `http.request.method_original`. The span has neither, because a client [chooses both](logging.md#secrets-in-logs).

| Outcome | `error.type` | Span status |
|---|---|---|
| A status below 500 | Absent | Unset |
| 5xx, including a [timeout](http.md#request-timeout) | The status, such as `500` | Error |
| The client disconnected, or a [shutdown](service-lifecycle.md#graceful-shutdown) cut the request off | `cancelled` | Error |

To add a span of your own, use `tracing`. It becomes part of the request's trace, with its fields as attributes:

```rust
let span = tracing::info_span!("load order", order = id);
let order = load_order(id).instrument(span).await?;
```

- Spans of `INFO` and above are exported, whatever `LOG_LEVEL` is. With telemetry on, less severe ones are disabled, so log lines inside them still have the request's IDs, but `Span::current()` is the span around them. Do not name one as the `parent:` of a span: it would start a trace of its own, even for a request that is not sampled.
- Log lines are not copied into the trace.
- A span that the service creates never has a path, a query string, a method that OpenTelemetry does not know, a header other than a valid correlation ID, the [trace context](#trace-context) and the host and port of a `Host` header that a [call to an upstream](#spans-of-calls-to-upstreams) sets, the body, the client's address, the user agent or the text of an error, unless you add it. [Keep secrets out](logging.md#secrets-in-logs) of the names and fields of your spans.
- A task started with `tokio::spawn` needs `.instrument(tracing::Span::current())` for its spans to be in the trace. Without it, they start a trace of their own, and are exported even if the request is [not sampled](#trace-context).

### Spans of calls to upstreams

With [telemetry](#telemetry) on, every [attempt](../GLOSSARY.md) of a [call to an upstream](http-client.md) has one client span, so a call that is [retried](http-client.md#retries) has several. As for server spans, none is exported for a [health check](service-lifecycle.md#health-checks) or a caller that is [not sampled](#trace-context). It is named by the method, such as `GET`, and its names and attributes follow OpenTelemetry's HTTP conventions, except that `url.full` has no path and the made-up name of a method is left out. It ends when the whole response body has arrived, or when the attempt fails.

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
| The request that made the call was cancelled, such as by its [timeout](http.md#request-timeout) | `cancelled` | Error |
| Anything else, such as a certificate that is not trusted or a response that is not HTTP | `_OTHER` | Error |

A 4xx is an error here although the handler may expect it, such as a 404. An attempt that fails after its headers arrived has both `http.response.status_code` and the `error.type` of the failure.

### Trace context

A request with a valid `traceparent` header, as [W3C Trace Context](https://www.w3.org/TR/trace-context/) defines it, continues its caller's trace: its span has the caller's trace ID, and the caller's span as its parent.

| Request | What happens |
|---|---|
| No `traceparent`, an invalid one or more than one | It starts a new trace. The request does not fail, and nothing is logged about the header. |
| Its `traceparent` says that the caller is not sampled | No span is exported, including your own in the request's trace, and [upstreams are told the same](http-client.md#what-an-upstream-receives). It is still in the [metrics](#metrics), and its [log lines](logging.md) have the IDs. |

- `tracestate` is sent to the collector with the span, and is never logged. Only its first 32 members are kept, and it is dropped if they are over 1024 bytes. The OpenTelemetry library cannot read every entry that W3C allows, such as a key with 14 characters after `@`: such an entry is left out, and the others are kept.
- `baggage` is ignored.
- Any client can send these headers, and so choose a trace ID or keep its request out of the traces. Remove them at a proxy if your clients are not trusted.
- The service does not add them to responses. It sends them [to upstreams](http-client.md#what-an-upstream-receives).

## Metrics

There are two metrics, both standard histograms of OpenTelemetry, in seconds. Their bucket boundaries are the recommended ones: 0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1, 2.5, 5, 7.5 and 10. The count of each also gives the rates of its traffic and errors.

| Metric | Measures |
|---|---|
| `http.server.request.duration` | How long the [requests](#requests-to-the-service) that the service receives take |
| `http.client.request.duration` | How long each [attempt](../GLOSSARY.md) to [call an upstream](#attempts-to-call-upstreams) takes |

Neither has other labels than those below. The real path, the IDs and anything else that differs between requests would add a time series for each value.

Each metric has a time series for each of up to 2000 combinations of label values, which is the OpenTelemetry library's default. Measurements with any further combination are added together in one more series, which has only the label `otel.metric.overflow`, so a metric has at most 2001.

### Requests to the service

| Label | Value |
|---|---|
| `http.request.method` | The method, or `_OTHER` for one that OpenTelemetry does not know |
| `http.route` | The route's pattern. Absent if no route matches, so unknown paths add no time series. |
| `http.response.status_code` | The status. Absent if the request was cancelled. |
| `url.scheme` | Always `http` |
| `error.type` | The same as in [traces](#traces): absent for a status below 500 |

- Every request is measured, except [health checks](service-lifecycle.md#health-checks), also if it is not sampled.
- A duration ends when the response is ready to send, like `duration_ms` in the [request line](logging.md#request-lines).

### Attempts to call upstreams

| Label | Value |
|---|---|
| `http.request.method` | The method, or `_OTHER` for one that OpenTelemetry does not know |
| `server.address`, `server.port` | The host and port of the URL, or of a `Host` header that the handler set, such as for a virtual host. Never a path or query string. |
| `http.response.status_code` | The status. Absent if no response arrived. |
| `network.protocol.version` | The version of the response, such as `1.1`. Absent if no response arrived. |
| `error.type` | The same as in the [spans of calls](#spans-of-calls-to-upstreams), such as `503`, `timeout` or `cancelled` |

- Every attempt is measured, so a call that is [retried](http-client.md#retries) adds several. So are attempts that the caller is [not sampled](#trace-context) for, and those from a [health check](service-lifecycle.md#health-checks) or outside a request.
- A duration ends when the whole response body has arrived, or when the attempt fails. The waits between attempts are not part of it.
- Each host and port has its own time series. A handler that called addresses or sent `Host` headers chosen by its callers could use up all 2000, and later ones would lose their labels.
- The requests that send telemetry to the collector are not measured.

## Local collector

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

To run a collector on OpenShift, and see the metrics there, see [monitoring on OpenShift](monitoring.md).

## When the collector is unavailable

The service starts, `/readyz` succeeds and requests are served as usual, whether the collector is down, rejects exports or accepts connections and never answers.

However long an outage lasts, it is two lines in the [logs](logging.md). A shutdown during one also logs [`telemetry flush failed`](service-lifecycle.md#graceful-shutdown).

1. `telemetry export failed`, at `WARN`, with the reason in `error`. It is written when an export fails after a success, or when the first one fails. An export also fails if the collector answers with success but reports that it rejected some of it, or with a body that is not an OTLP response. For a rejection, `error` has only the count: the collector's message can quote what you sent, so look for it in the collector's logs. Each attempt can take up to 10 seconds, and retries can make one export take up to 20.
2. `telemetry export recovered`, at `INFO`, when an export next succeeds.

Nothing is logged until something is sent, so a service that has had no requests says nothing about its collector. Traces and metrics share these lines. A collector that accepts one of them and always rejects the other, such as one that takes only traces, therefore logs both lines again and again.

What is lost:

| Signal | Lost |
|---|---|
| Traces | The spans of every failed export, or those that the collector rejects. Up to 2048 more wait in a queue, and further spans are dropped, without a log line. |
| Metrics | Nothing for a failed export while the process runs, because the next one has the totals since the start. If it exits before an export succeeds, what has not been sent. Data points that the collector rejects are lost if it keeps rejecting them. |

## Not included in telemetry

| Not included | Why |
|---|---|
| `https://`, credentials or other headers for the collector | A collector next to the service can add them. See [ADR 0005](adr/0005-tls-for-outgoing-calls.md). |
| A `/metrics` endpoint | It would need a second port or be open to every client, and traces would still need OTLP |
| Settings for sampling, intervals and queue sizes | Every request is recorded unless the caller says otherwise, and a collector can sample |
| Exported logs | They are on stdout, where platforms already collect them |
