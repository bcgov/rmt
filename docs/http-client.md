# HTTP client

A handler calls an [upstream](../GLOSSARY.md) through the client in `src/http_client.rs`, over `http://` or `https://`. The shipped service calls nothing, so it has no upstream and no setting for one.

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
- A call makes up to 3 [attempts](../GLOSSARY.md): see [retries](#retries).
- Each attempt has a [span](telemetry.md#spans-of-calls-to-upstreams) and is [measured](telemetry.md#attempts-to-call-upstreams), and tells the upstream [which operation it belongs to](#what-an-upstream-receives).
- Redirects are returned, not followed, so that credentials do not reach an unexpected host.
- Proxy variables such as `HTTP_PROXY` have no effect.
- Certificates are always verified, against those that the system trusts. The client has no way to turn this off.
- **No automated test makes a successful `https://` call or checks that certificates are verified.** Nothing proves that a trusted certificate works, or that an untrusted one is rejected and not retried. Only a TLS handshake that stalls is tested. Add these tests before a service relies on `https://`.

## What an upstream receives

So that the logs and spans of an upstream connect to those of the service, each attempt adds these headers:

| Header | Value | Sent |
|---|---|---|
| `X-Correlation-ID` | The [correlation ID](logging.md#request-and-correlation-ids) of the request | By a call made within a request |
| `traceparent` | The trace ID, the ID of the attempt's own [span](telemetry.md#spans-of-calls-to-upstreams) and whether the trace is sampled | With [telemetry](telemetry.md) on |
| `tracestate` | What was kept of the caller's [`tracestate`](telemetry.md#trace-context) | With `traceparent`, if there is something to say |

- When the client sends `X-Correlation-ID` or `traceparent`, it replaces one that the handler added. Otherwise the handler's is sent as it is.
- `traceparent` and `tracestate` go together: a client that sends `traceparent` also removes the handler's `tracestate`, even if it has none to send in its place.
- The service's own request ID is never sent: see [ADR 0002](adr/0002-request-and-correlation-ids.md).
- If the caller is [not sampled](telemetry.md#trace-context), no span of the call is exported, and `traceparent` says that it is not sampled.
- A call from a [health check](service-lifecycle.md#health-checks) sends only `X-Correlation-ID`.
- A task started with `tokio::spawn` needs `.instrument(tracing::Span::current())`. Without it, its calls send no `X-Correlation-ID` and start traces of their own.

To keep internal IDs from an upstream, such as a third party, turn the headers off for its client. Its calls still have their spans, and headers that the handler adds are still sent:

```rust
let client = Client::new(Limits::default(), metrics).without_context_headers();
```

## Limits of a call

These always apply. Each upstream's client can have others, set in code. The `metrics` here and above are those of the service: see [add an upstream](#add-an-upstream).

| Field of `Limits` | Covers | Default |
|---|---|---|
| `connection_timeout` | Opening a connection, including the TLS handshake. Part of the attempt. | 1 second |
| `attempt_timeout` | One [attempt](../GLOSSARY.md), including reading the whole body | 2 seconds |
| `call_timeout` | The whole call, with every attempt and wait | 7 seconds |
| `response_body` | The size of the response body, in bytes | 1048576 (1 MiB) |
| `attempts` | The number of [attempts](../GLOSSARY.md), including the first. 1 turns [retries](#retries) off. | 3 |

```rust
let limits = Limits { attempt_timeout: Duration::from_secs(5), ..Limits::default() };
let client = Client::new(limits, metrics);
```

**Keep `call_timeout` below [`HTTP_REQUEST_TIMEOUT_MS`](http.md#request-timeout)**, 10 seconds by default. Otherwise that timeout expires first, and the caller gets a 503 without the cause in the logs. Nothing checks this. If a handler makes several calls one after another, their call timeouts add up.

## Retries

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

The [call timeout](../GLOSSARY.md) limits all of it:

- A retry starts only if its wait ends before the call timeout. Otherwise the call returns the last response or error at once.
- The call timeout cuts the last attempt short if it expires first. The call then fails, even if an earlier attempt got a response.

When the attempts run out, the call returns the last response as a normal response, or the last error.

A call that was retried logs one line at `WARN` when it ends, also if it succeeds or is cancelled, so that a weakening upstream shows even with [telemetry](telemetry.md) off. A call with one attempt does not.

```json
{"correlation_id":"checkout-42","level":"WARN","logger":"rmt::http_client","request_id":"01a29f82-de98-708f-9998-7f62ba247e9f","service_name":"rmt","service_version":"0.1.0","timestamp":"2026-12-22T12:00:00.000000Z","attempts":2,"http_response_status_code":200,"message":"upstream call retried","upstream":"127.0.0.1:9000"}
```

The library may also send a request again by itself: if a reused connection turns out to be closed before any of the request was sent, it opens a new one. This cannot be turned off, and does not count as an attempt.

[ADR 0006](adr/0006-bounded-retries-without-circuit-breaker.md) explains why there is no circuit breaker or retry budget.

## When a call fails

`?` in a handler turns a failed call into an [error response](http.md#error-responses):

| Failure | Status |
|---|---|
| The connection, attempt or call timeout expired | 504 |
| Any other, such as a refused connection, a body over the limit or a status that `require_success` rejects | 502 |

The cause is never in the response. It is in `error` of the [request line](logging.md#request-lines). If a call that was [retried](#retries) got no response, the `error` of its warning has the cause too. A status that `require_success` rejects is a response, so the warning has only its `http_response_status_code`.

The cause looks like this:

```text
call to 127.0.0.1:9000 failed: the attempt timed out
```

It names the upstream's host and port, unless the URL is invalid. It never has the path, query string or credentials of the URL, a header or a body.

To handle a failure yourself, match on `CallError`. To add context to one, change its text: wrapped in another error, it becomes a 500.

## Add an upstream

1. Add its base URL to `src/config.rs` as a [setting](configuration.md). Name it after the capability, such as `INVENTORY_URL`, as [ADR 0001](adr/0001-environment-variable-names.md) requires. Validate it at startup, and reject credentials, because they belong in a setting of their own:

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

2. Add the variable to the table in [configuration](configuration.md), `.env.example` and `compose.yaml`. See [local values](configuration.md#local-values).
3. Create one `Client` for the upstream at startup, in `src/main.rs`, and give it to the handlers that need it. Pass it the metrics that the router gets, `telemetry.as_ref().map(Telemetry::metrics)`, so that its attempts are [measured](telemetry.md#attempts-to-call-upstreams). They are `None` with telemetry off. For a third party, consider [turning off the headers](#what-an-upstream-receives) that have internal IDs. Clones share their connections. `Client::new` panics if the system has no trusted certificates.
4. Remove the lint exception on `mod http_client` in `src/main.rs`, which is there only because the shipped service does not use the client. Then delete what the compiler reports as unused.

An upstream that fails does not change [`/readyz`](service-lifecycle.md#health-checks): taking every instance out of service would turn a partial failure into a full outage.

## Not included in the HTTP client

| Not included | Why |
|---|---|
| A circuit breaker or a retry budget | A service needs one only for some upstreams. See [ADR 0006](adr/0006-bounded-retries-without-circuit-breaker.md). |
| Streamed request or response bodies | The attempt timeout and the body limit cover the whole body |
| HTTP/2 | HTTP/1.1 is enough for a few calls at a time |
| Private certificate authorities and client certificates | They depend on the service and where it runs |

[ADR 0005](adr/0005-tls-for-outgoing-calls.md) explains why the client supports TLS although [telemetry](telemetry.md) does not.
