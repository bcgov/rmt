# Handling requests

The limits on a request, and the format of an error.

## Timeouts

| Timeout | Limit | What happens |
|---|---|---|
| Request | `HTTP_REQUEST_TIMEOUT_MS`, 10 seconds by default | The client gets a 503 [error response](#error-responses) |
| Header | 30 seconds | The connection is closed without a response |

Neither can be switched off.

### Request timeout

The request timeout runs from when the headers have arrived until the response is ready to send, like `duration_ms` in the [request line](logging.md#request-lines). It includes the time a handler spends reading the request body, but not the time taken to send the response body, so long downloads and streams still work.

Cancellation is cooperative: it takes effect only when the handler yields control to Tokio, at an `.await` that has to wait. It does not undo or stop everything:

- A write may have finished although the client got a 503. Design handlers that write data so that a retry is safe.
- A task started with `tokio::spawn` keeps running.
- Blocking code cannot be interrupted. A handler that does not yield can exceed the timeout and still complete successfully.

### Header timeout

The header timeout limits how long a client takes to send a request's headers. It also closes connections that send nothing, or stay idle for 30 seconds between requests. [ADR 0003](adr/0003-own-connection-loop.md) explains why the service runs its own connection loop to do this.

Set the idle timeout of a reverse proxy to less than 30 seconds. Otherwise the proxy can reuse a connection just as the service closes it, and return a 502.

## Request body limit

A handler can never read more of a request body than `HTTP_REQUEST_BODY_LIMIT_BYTES`, 1 MiB by default. The limit covers every route, however the handler reads the body. It replaces Axum's own limit of 2 MB, and cannot be switched off.

| Request | What happens |
|---|---|
| Its `Content-Length` is over the limit | It is rejected before the handler runs |
| It declares no length, and its body passes the limit | Reading the body fails at that point, so the handler may already have done some work |

Both give the client the same 413 [error response](#error-responses), whether an extractor reads the body or the handler uses `?` on a raw read. A handler that catches the error itself chooses its own response, but if it returns the rejection of an Axum extractor as it is, the client still gets the standard 413.

If a handler sets a smaller limit of its own, such as with `to_bytes(body, 1024)`, `?` turns that error into a 500, like any other unexpected error.

## Error responses

Unknown paths, wrong methods, handlers that return an `Error`, panic or [time out](#request-timeout), requests over the [body limit](#request-body-limit), and 4xx or 5xx responses with an empty body all get the same [RFC 9457](https://www.rfc-editor.org/rfc/rfc9457) format, with content type `application/problem+json`:

```json
{"request_id":"01a29f82-de98-708f-9998-7f62ba247e9f","status":404,"title":"Not Found"}
```

| Field | Value |
|---|---|
| `title` | The standard phrase for the status |
| `status` | The HTTP status |
| `request_id` | The [request ID](logging.md#request-and-correlation-ids), the same as in `X-Request-ID` |
| `detail` | Optional: an explanation written for the client |

There is no `type`, which the RFC defines as `about:blank`. Add one when clients must tell apart two errors with the same status. The correlation ID is only in the `X-Correlation-ID` header. A 405 also has an `Allow` header.

To fail a request, return `Error` from the handler, and [declare its status](api-description.md#describe-a-new-endpoint):

| Variant | Status | Use |
|---|---|---|
| `Error::NotFound` | 404 | Something the client asked for does not exist. Can have a `detail`. |
| `Error::MethodNotAllowed` | 405 | The router returns it for wrong methods |
| `Error::BodyTooLarge` | 413 | The service returns it when a request passes the [body limit](#request-body-limit) |
| `Error::Timeout` | 503 | The service returns it when the [request timeout](#request-timeout) expires |
| `Error::ShuttingDown` | 503 | Only `/readyz` returns it, during a [shutdown](service-lifecycle.md#graceful-shutdown). Has a `detail`. |
| `Error::UpstreamFailed` | 502 | [A call to an upstream failed](http-client.md#when-a-call-fails). `?` on the call returns it. |
| `Error::UpstreamTimeout` | 504 | [An upstream was too slow](http-client.md#when-a-call-fails). `?` on the call returns it. |
| `Error::Internal` | 500 | Any unexpected error. `?` converts to it. |

```rust
async fn greeting() -> Result<String, Error> {
    Ok(std::fs::read_to_string("greeting.txt")?)
}
```

The client learns nothing about the cause of a 500, 502 or 504, which is in the `error` field of the [request line](logging.md#request-lines). If a call to an upstream got no response after a retry, its [warning](http-client.md#retries) has the cause too.

A handler that returns a bare `StatusCode`, such as `StatusCode::NOT_FOUND`, also gets this format, and keeps its other headers. Prefer `Error`, and add a variant when a route needs another status: it records the cause, while the request line of a bare 500 has no `error` field.

These error responses are sent unchanged:

- A response that already has a body, including the plain text of an Axum extractor that rejects its input, such as invalid UTF-8. The exception is an extractor that passes the [body limit](#request-body-limit), which gets the standard 413. A streamed body of unknown length counts as one, even if it turns out to be empty.
- A status without a standard phrase, such as 499, because it has no `title`.
- The bare 4xx for a [malformed HTTP request](logging.md#request-lines), which never reaches the service.
