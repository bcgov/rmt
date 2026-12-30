# RMT

The language RMT uses for its operational contracts, which GMT and PMT are meant to share.

## Language

**Request ID**:
The identity of one HTTP request handled by one service. Two services never share one, and a retried request gets a new one.
_Avoid_: Trace ID, call ID

**Correlation ID**:
The identity of a whole operation, created by the first service it reaches and carried unchanged through every later service and message.
_Avoid_: Trace ID, transaction ID, operation ID

**Telemetry**:
The traces and metrics that a service sends out about its own behaviour. Logs are not part of it.
_Avoid_: Observability, which also covers logs; instrumentation, which is the code that produces it

**Trace ID**:
The identity of one recorded call tree across services, continued from the caller when it sends one. One operation can span several traces, and a trace may not be recorded at all.
_Avoid_: Correlation ID, request ID

**Request timeout**:
The longest a service may take from receiving a request's headers to having its response ready.
_Avoid_: Deadline, which suggests a limit shared across services

**Request body limit**:
The largest request body, in bytes, that a service accepts.
_Avoid_: Payload limit, upload limit

**API description**:
The document that tells clients which requests a service accepts and what it returns.
_Avoid_: Spec, which also means the plan for a change; Swagger, an old name of the format; schema, which describes one body

**Upstream**:
Another service that this one calls over HTTP to do its work.
_Avoid_: Dependency, which also covers databases and code libraries; backend

**Attempt**:
One request sent to an upstream. A call has at least one, and each retry adds another.
_Avoid_: Call, which is all the attempts together; try

**Attempt timeout**:
The longest one attempt may take, from opening the connection to reading the whole response body.
_Avoid_: Request timeout, which limits a request that the service receives

**Call timeout**:
The longest a whole call to an upstream may take, including every attempt and the waits between them.
_Avoid_: Request timeout, deadline, total timeout

**Liveness**:
Whether a service can still answer requests at all. The remedy for losing it is a restart, so it never depends on another service.
_Avoid_: Health, which does not say whether to restart or send traffic elsewhere

**Readiness**:
Whether one instance of a service should receive new traffic now. The remedy for losing it is to send traffic elsewhere, not a restart.
_Avoid_: Health, availability

**Graceful shutdown**:
Stopping a service so that requests it has already received can still finish.
_Avoid_: Draining, clean exit

**Shutdown delay**:
How long a service that has been told to stop keeps accepting requests while reporting that it is not ready, so that traffic can move elsewhere first.
_Avoid_: Grace period, which platforms use for the whole time they allow for stopping

**Shutdown timeout**:
The longest a service waits for received requests to finish once it has stopped accepting new ones.
_Avoid_: Grace period, request timeout

**Breaking change**:
A change that breaks something the README or a guide that it lists promises, so that whoever relies on it has to act.
_Avoid_: Major change, which names a version number that `0.x` does not raise

**Integration test**:
A test of the service in the form in which it is deployed, or together with a real dependency.
_Avoid_: End-to-end test, or using the term for a test that starts the compiled program on its own
