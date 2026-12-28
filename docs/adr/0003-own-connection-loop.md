# Run our own connection loop instead of `axum::serve`

The service accepts connections in its own loop, built on `hyper` and `hyper-util`, so that it can limit how long a client takes to send a request's headers. `axum::serve` neither sets the timer that Hyper's header timeout needs nor lets us set it, so a client that sends headers slowly could hold a connection open forever, before the [request timeout](../../GLOSSARY.md) even starts.

## Considered Options

- **`axum::serve`, relying on a reverse proxy**: less code, but unsafe whenever the service is reached directly.
- **The `auto` server in `hyper-util`**: what `axum::serve` uses, and it can set the header timeout too. It exists to choose between HTTP/1 and HTTP/2, and the service offers only HTTP/1.

## Consequences

- Graceful shutdown must be built on this loop, because Axum's built-in version belongs to `axum::serve`. The helper in `hyper-util`, `GracefulShutdown`, does not accept an HTTP/1 connection that allows upgrades, so the loop tells its connections to stop through a Tokio `watch` channel.
- The loop accepts connections on the main thread, which also handles signals, the shutdown delay and the shutdown timeout, and hands them to worker threads. Handlers never run on the main thread, and no thread writes its own log lines, so neither blocking code nor a stalled stdout can keep the port open, or delay the exit beyond the shutdown timeout.
- The same timer closes idle keep-alive connections, so a proxy's idle timeout should be shorter than the header timeout.
