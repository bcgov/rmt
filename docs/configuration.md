# Configuration

The service reads its settings from environment variables once, at startup. It starts without any of them set.

| Variable | Valid values | Default |
|---|---|---|
| `HTTP_HOST` | An IPv4 or IPv6 address, such as `0.0.0.0` or `::1`. Hostnames, including `localhost`, are invalid. | `127.0.0.1` |
| `HTTP_PORT` | A whole number from 1 to 65535 | `8080` |
| `HTTP_REQUEST_TIMEOUT_MS` | A whole number from 1 to 3600000, in milliseconds. See [timeouts](http.md#timeouts). | `10000` |
| `HTTP_REQUEST_BODY_LIMIT_BYTES` | A whole number from 1 to 1073741824 (1 GiB), in bytes. See [request body limit](http.md#request-body-limit). | `1048576` (1 MiB) |
| `HTTP_SHUTDOWN_DELAY_MS` | A whole number from 0 to 3600000, in milliseconds. See [choosing the shutdown delay](service-lifecycle.md#choosing-the-shutdown-delay). | `0` |
| `HTTP_SHUTDOWN_TIMEOUT_MS` | A whole number from 1 to 3600000, in milliseconds. See [graceful shutdown](service-lifecycle.md#graceful-shutdown). | `20000` |
| `LOG_LEVEL` | `error`, `warn`, `info`, `debug` or `trace`, in lower case | `info` |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | `http://host[:port][/path]`, where the host is a name or an IP address. `https://`, credentials, a query and a fragment are invalid. See [telemetry](telemetry.md). | None: telemetry is off |

Every setting follows the same rules:

- Only an absent variable gets its default. An empty value is invalid, and so is one with surrounding whitespace.
- If any value is invalid, the service exits with code 1 before it opens a port.
- Each invalid variable is [logged](logging.md) on its own `ERROR` line, with its name in `variable` and the format it needs in `expected`. The rejected value, which may be secret, is never logged.

```json
{"level":"ERROR","logger":"rmt","service_name":"rmt","service_version":"0.1.0","timestamp":"2026-12-22T12:00:00.000000Z","expected":"must be an IPv4 or IPv6 address","message":"invalid configuration","variable":"HTTP_HOST"}
{"level":"ERROR","logger":"rmt","service_name":"rmt","service_version":"0.1.0","timestamp":"2026-12-22T12:00:00.000010Z","expected":"must be a whole number from 1 to 65535","message":"invalid configuration","variable":"HTTP_PORT"}
```

Name a new variable after the capability it configures, not after the service: see [ADR 0001](adr/0001-environment-variable-names.md).

## Local values

To keep local settings between runs, copy the example and edit it:

```sh
cp .env.example .env
```

`make run` and [`make up`](container-image.md#docker-compose) load `.env` if it exists, and its values override those set in the shell. The service itself never reads the file, and Git ignores it.

Each line must be empty, a comment starting with `#`, or `NAME=value` with the name in upper case. Anything else stops the command with the line number, as plain text on stderr, because the error comes from the script rather than the service. Values are literal: quotes, spaces, `$` and a trailing `# note` are all part of the value, so invalid values reach the service's validation unchanged. With `make up`, Compose [checks `HTTP_PORT` first](container-image.md#docker-compose), and a set `OTEL_EXPORTER_OTLP_ENDPOINT` is [replaced](telemetry.md#local-collector).

Add each new setting to `.env.example` with a value that is safe to publish, commented out if it has no default, and to `environment` in `compose.yaml`. Otherwise it never reaches the container that `make up` starts.
