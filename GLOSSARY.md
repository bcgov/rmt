# RMT

The language RMT uses for its operational contracts, which GMT and PMT are meant to share.

## Language

**Request ID**:
The identity of one HTTP request handled by one service. Two services never share one, and a retried request gets a new one.
_Avoid_: Trace ID, call ID

**Correlation ID**:
The identity of a whole operation, created by the first service it reaches and carried unchanged through every later service and message.
_Avoid_: Trace ID, transaction ID, operation ID
