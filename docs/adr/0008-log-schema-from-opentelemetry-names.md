# Name log fields after OpenTelemetry, in flat JSON, and leave paths out

Each log line is one flat JSON object on stdout. The fields about the service and the HTTP request use OpenTelemetry's stable names with underscores instead of dots, such as `service_name` for `service.name`. `trace_id` and `span_id` are the names that OpenTelemetry gives them in JSON logs. The mapping back is mechanical, the names do not depend on Rust, so GMT and PMT can share them, and a flat line needs no extra parsing in Loki, Elasticsearch or Splunk. The [README](../../README.md#logging) lists the fields and their mapping. Both they and the `message` values are a contract. Other fields, such as `error`, `upstream` and `location`, have short names of their own, although OpenTelemetry has names for some of what they hold.

The logs and the traces never have a request's real path, or a method that OpenTelemetry does not know. A client chooses both: a path often holds personal data, such as an email address or a case number, and either can be long enough to fill the logs. A request is identified by the pattern of its route instead, so a new route is safe without any code. This departs from OpenTelemetry's HTTP conventions, which require `url.path` on a server span and expect the whole `url.full` on a client span.

## Considered Options

- **OpenTelemetry's dotted names**: need no mapping, but stores differ on what a dot in a name means. Elasticsearch reads it as nesting, and Loki turns it into an underscore.
- **The Elastic Common Schema**: suits Elasticsearch best, but its names have dots too, and it is being merged into OpenTelemetry's conventions.
- **An `event` field with a fixed name for each kind of line**: `message` is already a fixed text for each, so the two would say the same. OpenTelemetry's conventions for events were not stable either.
- **An environment field**: the service cannot know its environment without a new setting, and a wrong one would mislabel every line. The platform or the collector knows it, and adds it.
- **The real path, cut at a length limit**: says which unknown URL got a 404, but still holds personal data.

## Consequences

- Whatever reads the earlier names, `service`, `target`, `method`, `status` and `request`, stops working. All of them changed at once, while the template was at 0.1.0.
- Rewording a `message` breaks alerts as renaming a field does.
- A request line does not say which unknown URL got a 404. A proxy's access log can.
- Tools that expect OpenTelemetry's HTTP conventions find no path on a span.
- `service_version` is the version of the Cargo package, so it only tells releases apart if each one raises it.
- A collector that sends these lines on over OTLP has to map the names.
