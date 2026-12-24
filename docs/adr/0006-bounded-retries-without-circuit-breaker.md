# Retry a bounded number of times, without a circuit breaker or retry budget

The HTTP client retries a transient failure of a request that is safe to repeat. A call makes at most 3 attempts by default, waits a random and growing time between them, waits longer if the [upstream](../../GLOSSARY.md) asks with `Retry-After`, and ends by its [call timeout](../../GLOSSARY.md). There is no circuit breaker, which would stop calls to an upstream that keeps failing, and no retry budget, which would stop retries when too many calls need them.

These limits bound what one call costs: at most one request to the upstream for each attempt, and at most the call timeout. That is enough until there is a real upstream to tune for. A circuit breaker or a budget keeps state that all calls share, and needs thresholds that depend on the upstream and its traffic. A template can only guess them, and a wrong guess rejects calls that would have succeeded.

## Considered Options

- **A circuit breaker**: fails fast while an upstream is down, but needs a failure threshold, a time to stay open and a way to probe.
- **A retry budget**: keeps retries to a share of all calls, so that an outage does not triple the traffic, but needs a share and a period that suit the traffic.
- **A library for retries**: reqwest's own does not have our rules for waits and `Retry-After`, and would not let us count the attempts.

## Consequences

- While an upstream is down, every call still tries it, and can take up to its whole call timeout before it fails.
- An outage can multiply the traffic to an upstream by the number of attempts. Retries in several services of one call chain multiply each other.

## When to reopen

Reopen this for a real upstream that shows either problem:

- Its slow failures use up the service's capacity, such as when many requests wait for it at once.
- It cannot recover under our traffic.
