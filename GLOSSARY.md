# RMT

The language RMT uses for its operational contracts, which GMT and PMT are meant to share.

## Language

**Request ID**:
The identity of one HTTP request handled by one service. Two services never share one, and a retried request gets a new one.
_Avoid_: Trace ID, call ID

**Correlation ID**:
The identity of a whole operation, created by the first service it reaches and carried unchanged through every later service and message.
_Avoid_: Trace ID, transaction ID, operation ID

**Request timeout**:
The longest a service may take from receiving a request's headers to having its response ready.
_Avoid_: Deadline, which suggests a limit shared across services

**Request body limit**:
The largest request body, in bytes, that a service accepts.
_Avoid_: Payload limit, upload limit
