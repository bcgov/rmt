# Service lifecycle

How a platform sees whether the service works, and how the service stops.

## Health checks

Two endpoints answer the two questions that a platform asks about an instance:

| Endpoint | Question | If the check fails, the platform should |
|---|---|---|
| `GET /livez` | [Liveness](../GLOSSARY.md): can the process still answer requests? | Restart the instance |
| `GET /readyz` | [Readiness](../GLOSSARY.md): should this instance receive new traffic now? | Send traffic to other instances |

On success, both return 200 with content type `application/json` and this body:

```json
{"status":"ok"}
```

- **Never check a dependency in `/livez`.** An outage of that dependency would then restart every instance, which does not fix it and makes recovery slower.
- `/readyz` fails only during a [shutdown](#graceful-shutdown), with a 503 [error response](http.md#error-responses) whose `detail` is `the service is shutting down`. `/livez` still succeeds then. Dependency checks arrive with the PostgreSQL [milestone](roadmap.md), whose first real check will show what a way to register them needs.
- There is no combined `/health`, because it would not say whether to restart the instance or send traffic elsewhere.
- There is no startup endpoint, because the port opens only when the service is ready.
- Both use `HTTP_PORT`, because a separate port could answer while the main one is stuck. They reveal nothing sensitive, but a proxy can block the paths.
- Successful calls are logged at `DEBUG`, so they do not fill the logs at the default `LOG_LEVEL`. See [request lines](logging.md#request-lines).
- They have no [traces](telemetry.md#traces) and are not in the [metrics](telemetry.md#metrics).

## Graceful shutdown

On `SIGTERM` or `SIGINT` (Ctrl-C) the service lets running requests finish before it exits:

1. It logs `shutting down`. For `HTTP_SHUTDOWN_DELAY_MS`, the [shutdown delay](../GLOSSARY.md), it still accepts connections and serves requests, but `/readyz` returns 503, and every response has `Connection: close` and closes its connection. Only a response that switches protocols, such as to WebSockets, does not. The delay is 0 by default, which skips this step.
2. It closes the port, so new connections are refused.
3. Idle connections close at once. Running requests continue until their whole response has been sent, including the body.
4. When they have all finished, it sends the [traces](telemetry.md#traces) and [metrics](telemetry.md#metrics) that still wait, if telemetry is on, and exits. Sending both takes at most 5 seconds, or what remains of the shutdown timeout if that is less. If that fails or takes too long, it logs `telemetry flush failed` before `stopped`, and what was not sent is lost. The exit code does not change, because no request was lost.
5. If `HTTP_SHUTDOWN_TIMEOUT_MS` expires first, 20 seconds by default, the process exits without waiting for the rest. The timeout starts when the port closes, and cannot be switched off.

The longest shutdown is therefore the delay plus the timeout, and up to 20 milliseconds of cleanup if requests are cut off or stdout has stalled.

A new connection whose client has sent only part of its first request's headers counts as running, until the [header timeout](http.md#header-timeout) closes it. It has no request line if it is cut off.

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

- **Keep the delay plus the timeout below the time that the platform allows.** Leave room for the 20 milliseconds of cleanup, and a margin for scheduling. After the time that it allows, the platform kills the process, with no log line. Kubernetes allows 30 seconds by default (`terminationGracePeriodSeconds`), which leaves room for the default timeout of 20 and a delay of a few seconds. Docker allows only 10: raise it with `docker stop --timeout`, or lower the shutdown timeout. The [Compose file](container-image.md#docker-compose) allows 30.
- **Keep it above `HTTP_REQUEST_TIMEOUT_MS`**, so that every handler can finish or time out. A longer request timeout is allowed, but a slow request can then be cut off. The request timeout does not cover sending the response body, so a long download can be cut off with any values.
