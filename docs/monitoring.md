# Monitoring on OpenShift

How to see the metrics of an RMT service, and get alerts from them, on the B.C. government's [Private Cloud](https://digital.gov.bc.ca/technology/cloud/private/intro/) OpenShift. Use the monitoring that the platform provides, rather than running your own Prometheus and Grafana.

| Need | Use |
|---|---|
| Metrics of the service, and alerts | OpenShift's [user-defined monitoring](https://github.com/bcgov/platform-developer-docs/blob/main/src/docs/app-monitoring/user-defined-monitoring.md), which is Prometheus |
| Dashboards, and CPU, memory and storage | [Sysdig](https://digital.gov.bc.ca/technology/cloud/private/products-tools/sysdig/) |
| Traces | Not covered here |

The platform's documents are the authority on both tools, and [are listed below](#platform-documents). The YAML on this page has not been applied to a cluster, so try it in `dev` first.

## How the metrics get there

RMT [pushes its telemetry](telemetry.md) and has no `/metrics` endpoint, but Prometheus and Sysdig both fetch metrics from one. An [OpenTelemetry Collector](https://opentelemetry.io/docs/collector/) in your namespace joins the two, with no change to the service's code:

1. The service sends to the collector, on port 4318.
2. The collector serves the metrics at `/metrics`, on port 8889.
3. Prometheus and Sysdig fetch them from there.

Set this on the service:

```yaml
env:
  - name: OTEL_EXPORTER_OTLP_ENDPOINT
    value: http://otel-collector:4318
```

## The collector

This configuration serves the metrics, and discards the traces. It needs the `traces` pipeline: without one, the service logs that [its export fails](telemetry.md#when-the-collector-is-unavailable).

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: otel-collector
data:
  config.yaml: |
    receivers:
      otlp:
        protocols:
          http:
            endpoint: 0.0.0.0:4318
    exporters:
      prometheus:
        endpoint: 0.0.0.0:8889
      nop:
    service:
      pipelines:
        metrics:
          receivers: [otlp]
          exporters: [prometheus]
        traces:
          receivers: [otlp]
          exporters: [nop]
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: otel-collector
spec:
  # One only: each replica would serve a part of the metrics.
  replicas: 1
  selector:
    matchLabels:
      app: otel-collector
  template:
    metadata:
      labels:
        app: otel-collector
      annotations:
        # For Sysdig.
        prometheus.io/scrape: "true"
        prometheus.io/port: "8889"
        prometheus.io/path: /metrics
    spec:
      containers:
        - name: collector
          image: otel/opentelemetry-collector:0.167.0
          args: ["--config=/etc/otelcol/config.yaml"]
          ports:
            - containerPort: 4318
            - name: metrics
              containerPort: 8889
          resources:
            requests:
              cpu: 10m
              memory: 64Mi
            limits:
              memory: 256Mi
          volumeMounts:
            - name: config
              mountPath: /etc/otelcol
      volumes:
        - name: config
          configMap:
            name: otel-collector
---
apiVersion: v1
kind: Service
metadata:
  name: otel-collector
  labels:
    app: otel-collector
spec:
  selector:
    app: otel-collector
  ports:
    - name: otlp
      port: 4318
    - name: metrics
      port: 8889
```

## Prometheus

A `ServiceMonitor` tells Prometheus to fetch the metrics. Prometheus sets the `job` and `instance` labels to the collector's, and renames those of the service to `exported_job` and `exported_instance`. `honorLabels` does not prevent that, because OpenShift [overrides it](https://github.com/openshift/cluster-monitoring-operator/blob/main/assets/prometheus-user-workload/prometheus.yaml). `metricRelabelings` puts the service's labels back, and the [alerts](#alerts) need that.

```yaml
apiVersion: monitoring.coreos.com/v1
kind: ServiceMonitor
metadata:
  name: otel-collector
spec:
  selector:
    matchLabels:
      app: otel-collector
  endpoints:
    - port: metrics
      interval: 30s
      metricRelabelings:
        - sourceLabels: [exported_job]
          regex: (.+)
          targetLabel: job
        - sourceLabels: [exported_instance]
          regex: (.+)
          targetLabel: instance
        - action: labeldrop
          regex: exported_(job|instance)
```

A namespace usually denies traffic that no `NetworkPolicy` allows. This one lets your services send to the collector, and Prometheus fetch from it. Give your services' pods the label that it selects, or change it.

```yaml
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: otel-collector
spec:
  podSelector:
    matchLabels:
      app: otel-collector
  policyTypes: [Ingress]
  ingress:
    - from:
        - podSelector:
            matchLabels:
              sends-telemetry: "true"
      ports:
        - port: 4318
    - from:
        - namespaceSelector:
            matchLabels:
              kubernetes.io/metadata.name: openshift-user-workload-monitoring
      ports:
        - port: 8889
```

If your services also deny outgoing traffic, allow theirs to the collector too.

In the web console, open **Observe** > **Metrics** and query `http_server_request_duration_seconds_count`. [Metrics](telemetry.md#metrics) lists what is measured and its labels, whose dots become underscores here, such as `http_response_status_code`. [Health checks](service-lifecycle.md#health-checks) are not measured.

## Alerts

These two are a start. Tune their thresholds to the service, whose `job` label is its package name, `rmt` here.

```yaml
apiVersion: monitoring.coreos.com/v1
kind: PrometheusRule
metadata:
  name: rmt
spec:
  groups:
    - name: rmt
      rules:
        - alert: HighErrorRate
          expr: |
            sum(rate(http_server_request_duration_seconds_count{job="rmt", http_response_status_code=~"5.."}[5m]))
              / sum(rate(http_server_request_duration_seconds_count{job="rmt"}[5m])) > 0.05
          for: 10m
          labels:
            severity: critical
          annotations:
            message: More than 5% of requests are failing.
        - alert: SlowRequests
          expr: |
            histogram_quantile(0.95,
              sum by (le) (rate(http_server_request_duration_seconds_bucket{job="rmt"}[5m]))) > 1
          for: 10m
          labels:
            severity: warning
          annotations:
            message: 1 request in 20 takes over 1 second.
```

To choose who is notified, follow [control alert receivers](https://github.com/bcgov/platform-developer-docs/blob/main/src/docs/app-monitoring/user-defined-monitoring.md#control-alert-receivers).

## Sysdig

1. Everyone in the team [signs in to Sysdig](https://app.sysdigcloud.com/api/oauth/openid/bcdevops) once.
2. Create one `SysdigTeam` object in the `-tools` namespace of your project set, as [set up a team](https://github.com/bcgov/platform-developer-docs/blob/main/src/docs/app-monitoring/sysdig-monitor-setup-team.md) describes.
3. In Sysdig, copy a dashboard template and filter it to your namespace, as [create dashboards](https://github.com/bcgov/platform-developer-docs/blob/main/src/docs/app-monitoring/sysdig-monitor-create-monitoring-dashboards.md) describes.

CPU, memory and storage need no collector. The annotations on the collector's pods are for the metrics of the service.

## Platform documents

| Document | What it covers |
|---|---|
| [Private Cloud hosting](https://digital.gov.bc.ca/technology/cloud/private/intro/) | The platform and its shared tools |
| [Sysdig Monitor](https://digital.gov.bc.ca/technology/cloud/private/products-tools/sysdig/) | What the service is, and how to get help |
| [Onboarding to Sysdig](https://github.com/bcgov/platform-developer-docs/blob/main/src/docs/app-monitoring/sysdig-monitor-onboarding.md) | The steps, in order |
| [Set up a team](https://github.com/bcgov/platform-developer-docs/blob/main/src/docs/app-monitoring/sysdig-monitor-setup-team.md) | The `SysdigTeam` object and its roles |
| [Create dashboards](https://github.com/bcgov/platform-developer-docs/blob/main/src/docs/app-monitoring/sysdig-monitor-create-monitoring-dashboards.md) | Dashboard templates |
| [Advanced metrics](https://github.com/bcgov/platform-developer-docs/blob/main/src/docs/app-monitoring/sysdig-monitor-set-up-advanced-functions.md) | PromQL, and the annotations that Sysdig reads |
| [User-defined monitoring](https://github.com/bcgov/platform-developer-docs/blob/main/src/docs/app-monitoring/user-defined-monitoring.md) | `ServiceMonitor`, alert rules and receivers |
| [Sysdig team operator](https://github.com/bcgov/platform-services-sysdig) | The source of what creates the teams |
