# Container image

`make docker-build` builds a small image of the service for your machine's architecture, or [another](#architectures), named after the Cargo package in lower case. Docker does not allow a package name that starts or ends with `-` or `_`, or that contains `-_`, `_-` or `___`. The build needs Docker with BuildKit, the default builder since Docker 23:

```sh
make docker-build
docker run --rm -p 127.0.0.1:8080:8080 rmt
```

| Property | Value |
|---|---|
| Base | `gcr.io/distroless/cc-debian13:nonroot`, which has glibc but no shell |
| User | `65532`, not root. It is a number, so that Kubernetes can enforce `runAsNonRoot`. |
| Main process | The service itself, so it receives `SIGTERM` directly |
| Variables set | Only `HTTP_HOST=0.0.0.0`, because `127.0.0.1` cannot be reached from outside the container. Every other [default](configuration.md) is the same. |

- It also runs with a read-only filesystem, no capabilities and no privilege escalation: `--read-only --cap-drop=ALL --security-opt=no-new-privileges`.
- `docker stop` allows 10 seconds by default, less than the default shutdown timeout. See [choosing the shutdown timeout](service-lifecycle.md#choosing-the-shutdown-timeout).
- Every build checks for newer base images, to get their security fixes. Two builds of one commit can therefore differ.
- The Rust version is in both `rust-toolchain.toml` and `Dockerfile`. Change them together: the build fails if they differ.
- The build fails if `Cargo.lock` does not match `Cargo.toml`.
- Compiled dependencies are kept in Docker's build cache, so a change to the source recompiles only the service.
- `.dockerignore` lists the only files that a build can read. Add to it anything else that the program is compiled from, such as `build.rs`.
- Do not set `panic = "abort"` in `Cargo.toml`. A [panic in a handler](logging.md#panics) would then stop the service instead of returning a 500.

## Architectures

The image can be built for `amd64` and `arm64`. To build for the one that is not your machine's, name it:

```sh
make docker-build PLATFORM=linux/arm64
```

- `PLATFORM` is `linux/amd64` or `linux/arm64`. Any other value fails.
- The image gets the architecture as its tag, such as `rmt:arm64`, so it does not replace the image for your own machine. `make test-integration` without `PLATFORM` always tests the latter.
- The program is cross-compiled, so building needs no emulation. Running the image on a machine of another architecture does.
- The TLS library of the [HTTP client](http-client.md) compiles C code. The cross-compiler and the target's C library, which the build installs, are enough for it. Another crate may need more, such as the target's version of a system library.
- Continuous integration builds the `arm64` image but never runs it. Run `make test-integration` on an `arm64` machine to test it.

## Docker Compose

`make up` builds the image and starts it in the background, with the same settings as `make run`, except for `HTTP_HOST` and `OTEL_EXPORTER_OTLP_ENDPOINT`, which the container needs to be different. `make down` stops and removes it. Both work without a `.env`.

```sh
make up
curl -i http://127.0.0.1:8080/
make down
```

`make up` returns once the container is running, and fails if the service exits at once, such as with an invalid `LOG_LEVEL`. To see why, read the service's log. The container is named after the Cargo package, in lower case:

```sh
docker logs rmt-service-1
```

Compose itself rejects some invalid values of `HTTP_PORT`. `make up` then prints the reason, and does not start or change a container.

`compose.yaml` defines the service's container, and the [local collector](telemetry.md#local-collector):

- **Settings** come from the shell and [`.env`](configuration.md#local-values), by the same rules as for `make run`. Each one is passed on only if it is set, so [add every new setting](configuration.md#local-values) to the file. Anything else in `.env`, such as `DOCKER_HOST`, is checked but ignored.
- **`HTTP_HOST`** is always `0.0.0.0` in the container, whatever `.env` says.
- **`HTTP_PORT`** is the port both in the container and on your machine. It is published only on `127.0.0.1`, so your network cannot reach it.
- **Security**: it has a read-only filesystem, no capabilities, no privilege escalation and no bind mounts.
- **`OTEL_EXPORTER_OTLP_ENDPOINT`**, if set, becomes `http://collector.invalid.:4318` in the container, whatever its value: the [local collector](telemetry.md#local-collector) on a network that they share. No other host can have this name, also while the collector is stopped. If it is not set, the container does not get it, and telemetry is off.
- **Stopping**: it has 30 seconds (`stop_grace_period`) before Docker kills it. Raise this if `HTTP_SHUTDOWN_DELAY_MS` plus `HTTP_SHUTDOWN_TIMEOUT_MS` comes close to it. See [choosing the shutdown timeout](service-lifecycle.md#choosing-the-shutdown-timeout).

Use the `make` commands rather than `docker compose` directly, which would read `.env` by its own rules.

## Integration tests

`make test-integration` builds the image and tests the real container, on its own and through the [Compose file](#docker-compose), with the `docker` command and a published port. The tests are in `tests/container.rs`, and cover only what packaging can break. They are marked `#[ignore]`, so `make test` and `make check` skip them and need no Docker. They use free ports and unique names, so they can run next to your own containers, including the one from `make up`.

## Not included

| Not included | Why |
|---|---|
| Publishing the image | The registry, tags and credentials depend on the service, and nothing uses the template's own image |
| Kubernetes manifests | They depend on the platform that runs the service |
| Image scanning | It needs another tool, and a rule for which findings block a release. `make deny` still covers the crates. |
| A Docker health check | Platforms call [`/livez` and `/readyz`](service-lifecycle.md#health-checks) over HTTP, and the image has no shell or HTTP client to run a check with |
