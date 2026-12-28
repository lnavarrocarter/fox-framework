# Deployment: Docker, Compose, Kubernetes, systemd and LXC

[Guide](index.md) | [Español](../es/deploy.md)

**Status:** templates under `deploy/`, tracked in
[#115](https://github.com/lnavarrocarter/fox-framework/issues/115) (Docker and
Compose), [#116](https://github.com/lnavarrocarter/fox-framework/issues/116)
(Kubernetes and Helm) and
[#118](https://github.com/lnavarrocarter/fox-framework/issues/118) (VPS,
systemd and LXC). Per the [adapter ADR](adapters.md) they are templates, not
crates. AWS Lambda is [#117](https://github.com/lnavarrocarter/fox-framework/issues/117).

Every template runs the same service, `deploy/app` (package
`fox-deploy-example`, binary `fox-app`): a Fox app with
[health endpoints](health.md), and the reference example of an app built
from [plugins](plugin-api.md#plugins-for-the-integration-crates): `otel`,
`sql`, `redis` (each when its variable below is set) and `events` (an
in-process bus). `src/main.rs` alone reads the environment; `pub fn app` in
`src/lib.rs` builds the app without I/O, so `fox inspect deploy/app` lists
its plugins without connecting. Copy it as the starting point for your own
service, or keep the templates and change the package and binary names.

## Configuration

The app reads its settings from the environment, so the same binary runs
everywhere:

| Variable | Default | Meaning |
| --- | --- | --- |
| `FOX_ADDR` | `127.0.0.1:8080` | Listen address (`0.0.0.0:8080` in the image) |
| `FOX_SERVICE_NAME` | `fox-app` | Service name in telemetry |
| `FOX_SHUTDOWN_GRACE_SECONDS` | `5` | Readiness fails this long before the listener closes (0–300) |
| `FOX_SHUTDOWN_TIMEOUT_SECONDS` | `10` | Then open connections get this long to finish (≤ 3600) |
| `DATABASE_URL` | unset | PostgreSQL; adds the `sql` plugin and the `postgres` readiness check |
| `REDIS_URL` | unset | Redis; adds the `redis` plugin and the `redis` readiness check |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | OTLP/HTTP collector base URL; adds the `otel` plugin |
| `RUST_LOG` | `info` | Log filter |

PostgreSQL connects lazily (`Connect::Lazy`): the app starts and stays
unready until the database answers. Redis connects when the server binds and
is retried for up to 30 s; if it never answers, the started plugins stop in
reverse order and the process exits with an error.

## Graceful shutdown

`fox_framework::shutdown_signal()` resolves on `SIGTERM` (Docker, Kubernetes,
systemd) or `SIGINT` (Ctrl-C). Passed to `Server::serve_until`, it starts the
drain described in [health](health.md#graceful-shutdown):

1. `/readyz` answers `503 {"status":"fail","draining":true}` at once;
   `/healthz` stays `200`.
2. The listener stays open for `FOX_SHUTDOWN_GRACE_SECONDS`, so load
   balancers notice and stop routing new requests.
3. The listener closes and open connections get
   `FOX_SHUTDOWN_TIMEOUT_SECONDS` to finish.
4. The plugins stop in reverse order within what is left of
   `FOX_SHUTDOWN_TIMEOUT_SECONDS`: the event bus drains, Redis and the
   PostgreSQL pool close, and telemetry is flushed last (at least 5 s). The
   app exits 0, or non-zero if a plugin failed.

Every orchestrator must wait longer than grace + timeout + 5 s before killing
the process: Compose `stop_grace_period: 25s`, the chart's
`terminationGracePeriodSeconds` (computed), systemd `TimeoutStopSec=30`.

## Docker

[`deploy/docker/Dockerfile`](../../deploy/docker/Dockerfile) builds with the
toolchain pinned in `rust-toolchain.toml` and runs on distroless (`cc`,
Debian 13): glibc and CA certificates, no shell or package manager, user
65532. TLS uses rustls, so the image needs no OpenSSL. The image is about
45 MB.

```sh
docker build -f deploy/docker/Dockerfile -t fox-app .
docker run --rm -p 127.0.0.1:8080:8080 fox-app
```

Build arguments `APP_PACKAGE` and `APP_BIN` select your own package and
binary. The image has no shell or curl, so its `HEALTHCHECK` runs
`fox-app probe /readyz`, a tiny HTTP client built into the example app; keep
that subcommand (or an equivalent) in your app, or drop the `HEALTHCHECK`
when an orchestrator probes over HTTP.

The root `Dockerfile` is the older single-example image used by `validate`;
use the one in `deploy/docker` for services.

## Docker Compose

[`deploy/docker/compose.yaml`](../../deploy/docker/compose.yaml) runs the app
with PostgreSQL 17, Redis 7 and an OpenTelemetry collector whose
[configuration](../../deploy/docker/otel-collector.yaml) logs received
traces and metrics. Copy `deploy/docker/env.example` to `deploy/docker/.env`
and set the passwords first; the defaults are for a laptop only.

```sh
docker compose -f deploy/docker/compose.yaml up --build --wait
curl -s http://127.0.0.1:8080/readyz
docker compose -f deploy/docker/compose.yaml down -v
```

The app waits for healthy PostgreSQL and Redis, publishes its port on
`127.0.0.1` only, and runs with a read-only filesystem, no capabilities and
`no-new-privileges`. `readyz` answers
`{"status":"pass","checks":{"postgres":"pass","redis":"pass"}}`. It also works
with Podman (`podman system service` plus `docker compose`, or
`podman compose`).

## Kubernetes and Helm

The chart in [`deploy/helm/fox`](../../deploy/helm/fox/Chart.yaml) needs
Kubernetes 1.30 or later (the native `preStop` sleep action is beta and on by default from 1.30) and contains a Deployment, Service, ConfigMap,
optional Secret, HorizontalPodAutoscaler, PodDisruptionBudget, ServiceAccount
and optional Ingress.

```sh
helm upgrade --install fox deploy/helm/fox -f deploy/helm/fox/values-prod.yaml --set image.repository=registry.example.com/fox-app --set image.tag=1.0.0
```

- **Probes:** startup and liveness on `/healthz`, readiness on `/readyz`.
- **Shutdown:** `shutdown.grace` and `shutdown.drain` become
  `FOX_SHUTDOWN_GRACE_SECONDS` and `FOX_SHUTDOWN_TIMEOUT_SECONDS`, and
  `terminationGracePeriodSeconds` is their sum plus `shutdown.preStopSleep`
  plus 5 s. The app's own grace period already keeps the pod serving while
  endpoints update, so `preStopSleep` (Kubernetes' native sleep action; the
  image has no shell) defaults to 0.
- **Configuration:** `config` becomes a ConfigMap loaded as environment;
  changing it rolls the pods. Secrets (`DATABASE_URL`, `REDIS_URL`) come from
  `existingSecret`, created by your secret manager (`values-prod.yaml`), or
  from `secrets`, rendered into a chart-owned Secret.
- **Hardening:** non-root user 65532, read-only root filesystem, all
  capabilities dropped, no privilege escalation, `RuntimeDefault` seccomp, no
  service account token.
- **Availability:** HPA on CPU (2–10 replicas by default), a PDB with
  `maxUnavailable: 1`, rolling updates with `maxUnavailable: 0`, and
  replicas spread across nodes.
- **Environments:** `values-dev.yaml` (one replica, no HPA or PDB, debug
  logs) and `values-prod.yaml` (existing Secret, OTLP endpoint, Ingress with
  TLS, larger HPA).

CI runs `helm lint --strict`, renders the default, dev, prod and
inline-secret variants, and validates them with kubeconform against the
Kubernetes 1.30 and 1.31 schemas.

## VPS with systemd

[`deploy/systemd/fox-app.service`](../../deploy/systemd/fox-app.service) runs
the binary behind a reverse proxy, reading settings and secrets from
`/etc/fox/fox-app.env` ([example](../../deploy/systemd/fox-app.env), mode
0640).

```sh
cargo build --release --locked -p fox-deploy-example
sudo install -m 0755 target/release/fox-app /usr/local/bin/fox-app
sudo install -m 0644 deploy/systemd/fox-app.service /etc/systemd/system/
sudo install -d -m 0750 /etc/fox
sudo install -m 0640 deploy/systemd/fox-app.env /etc/fox/fox-app.env
sudo systemctl daemon-reload
sudo systemctl enable --now fox-app
```

The unit uses `DynamicUser`, an empty capability set, `ProtectSystem=strict`,
private `/tmp`, devices and users, kernel and cgroup protection, the
`@system-service` system call set without `@privileged` and `@resources`,
`MemoryDenyWriteExecute` and IPv4/IPv6/Unix sockets only.
`systemd-analyze security` rates it 1.1 ("OK"); CI fails above 2.0.
`KillSignal=SIGTERM` starts the drain and `TimeoutStopSec=30` leaves room
for it.

Put [Caddy](../../deploy/systemd/Caddyfile) (automatic HTTPS) or
[nginx](../../deploy/systemd/nginx.conf) in front. Both keep `/healthz` and
`/readyz` off the public site, and nginx forwards WebSocket upgrades for the
`streaming` feature. Caddy's active health check on `/readyz` stops sending
traffic to an instance that is draining.

## LXC on Proxmox

[`deploy/lxc/proxmox-create.sh`](../../deploy/lxc/proxmox-create.sh) creates
an unprivileged container with nesting enabled (systemd's sandboxing needs
it) and installs the same unit and environment file. A drop-in makes the app
listen on `0.0.0.0:8080` inside the container for the host's proxy.

```sh
CTID=210 TEMPLATE=local:vztmpl/debian-13-standard_13.1-1_amd64.tar.zst deploy/lxc/proxmox-create.sh target/release/fox-app /root/fox-app.env
```

Build the binary for the container's distribution: on Debian 13, or copy it
out of the image (`docker create`, then `docker cp <id>:/usr/local/bin/app`),
whose builder is Debian 13 too. The script refuses to reuse an existing
container id and waits until `/readyz` passes.

## Validation

The `deploy-templates` CI job builds the image, starts the Compose stack
until every service is healthy, checks `/readyz`, stops the app and requires
exit status 0 after a `SIGTERM` drain, lints and validates the chart, runs
`systemd-analyze verify` and `security` on the unit and `shellcheck` on the
LXC script. The LXC script is not run in CI (it needs a Proxmox host).

## Limits

- The templates build and run the example service; your app needs its own
  package name, binary and environment.
- Images are not pushed anywhere and no chart repository is published.
- TLS terminates at the proxy, the Ingress or a load balancer: the Fox server
  speaks plain HTTP/1.1.
