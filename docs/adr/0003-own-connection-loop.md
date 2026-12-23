# Run our own connection loop instead of `axum::serve`

The service accepts connections in its own loop, built on `hyper` and `hyper-util`, so that it can limit how long a client takes to send a request's headers. `axum::serve` neither sets the timer that Hyper's header timeout needs nor lets us set it, so a client that sends headers slowly could hold a connection open forever, before the [request timeout](../../GLOSSARY.md) even starts.

## Considered Options

- **`axum::serve`, relying on a reverse proxy**: less code, but unsafe whenever the service is reached directly.
- **The `auto` server in `hyper-util`**: also serves HTTP/2, which the service does not offer, and adds the `h2` crate.

## Consequences

- Graceful shutdown must be built on this loop, because Axum's built-in version belongs to `axum::serve`.
- The same timer closes idle keep-alive connections, so a proxy's idle timeout should be shorter than the header timeout.
