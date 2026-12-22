# Name environment variables by capability, not by service

Environment variables are named after the capability they configure, such as `HTTP_PORT`, with no service prefix such as `RMT_PORT`. Kubernetes injects `<SERVICE>_PORT=tcp://…` into pods for each Service in their namespace, so a Service named `rmt` would set `RMT_PORT` to an invalid value and stop the application from starting. Names without the service also stay the same when the template is renamed, and can be shared with GMT and PMT.

## Considered Options

- **`RMT_HOST`, `RMT_PORT`**: collides with Kubernetes as described, and changes with every new service.
- **`HOST`, `PORT`**: short, but generic enough for other tools to set `HOST`, and unclear once a service has several hosts and ports.

## Consequences

A Kubernetes Service named after a capability, such as `http`, still collides. Avoid those names, or set `enableServiceLinks: false` on the pod.
