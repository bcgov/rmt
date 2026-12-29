# Security baseline

The service has [timeouts](http.md#timeouts), a [request body limit](http.md#request-body-limit) and a rule that [keeps secrets out of logs](logging.md#secrets-in-logs). These are not included:

| Not included | Why |
|---|---|
| TLS for incoming requests | A reverse proxy usually handles it, along with the certificates |
| Rate limiting | A reverse proxy usually handles it, and sees the traffic to every instance |
| Connection limits | The right number depends on the service and its resources |
| CORS | The allowed origins depend on the service, and only browser clients need it |
| Security response headers, such as `X-Content-Type-Options` | The right set depends on what the service returns, and to whom |

Add the ones your service needs, in a proxy or in the service itself.
