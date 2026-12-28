# Despliegue: Docker, Compose, Kubernetes, systemd y LXC

[Guía](index.md) | [English](../en/deploy.md)

**Estado:** plantillas en `deploy/`, seguidas en
[#115](https://github.com/lnavarrocarter/fox-framework/issues/115) (Docker y
Compose), [#116](https://github.com/lnavarrocarter/fox-framework/issues/116)
(Kubernetes y Helm) y
[#118](https://github.com/lnavarrocarter/fox-framework/issues/118) (VPS,
systemd y LXC). Según el [ADR de adaptadores](adapters.md) son plantillas, no
crates. AWS Lambda es [#117](https://github.com/lnavarrocarter/fox-framework/issues/117).

Todas las plantillas ejecutan el mismo servicio, `deploy/app` (paquete
`fox-deploy-example`, binario `fox-app`): una app Fox con
[endpoints de salud](health.md), y el ejemplo de referencia de una app
construida con [plugins](plugin-api.md#plugins-para-los-crates-de-integración):
`otel`, `sql`, `redis` (cada uno cuando su variable de abajo está definida) y
`events` (un bus en proceso). Solo `src/main.rs` lee el entorno; `pub fn app`
en `src/lib.rs` construye la app sin E/S, así que `fox inspect deploy/app`
lista sus plugins sin conectarse. Cópialo como punto de partida de tu servicio,
o conserva las plantillas y cambia los nombres de paquete y binario.

## Configuración

La app lee su configuración del entorno, así que el mismo binario funciona en
todas partes:

| Variable | Por defecto | Significado |
| --- | --- | --- |
| `FOX_ADDR` | `127.0.0.1:8080` | Dirección de escucha (`0.0.0.0:8080` en la imagen) |
| `FOX_SERVICE_NAME` | `fox-app` | Nombre del servicio en la telemetría |
| `FOX_SHUTDOWN_GRACE_SECONDS` | `5` | Readiness falla durante este tiempo antes de cerrar el listener (0–300) |
| `FOX_SHUTDOWN_TIMEOUT_SECONDS` | `10` | Después, las conexiones abiertas tienen este tiempo para terminar (≤ 3600) |
| `DATABASE_URL` | sin definir | PostgreSQL; añade el plugin `sql` y la comprobación `postgres` |
| `REDIS_URL` | sin definir | Redis; añade el plugin `redis` y la comprobación `redis` |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | sin definir | URL base del colector OTLP/HTTP; añade el plugin `otel` |
| `RUST_LOG` | `info` | Filtro de logs |

PostgreSQL se conecta de forma diferida (`Connect::Lazy`): la app arranca y
sigue sin estar lista hasta que la base responde. Redis se conecta cuando el
servidor hace bind y se reintenta durante hasta 30 s; si nunca responde, los
plugins arrancados se detienen en orden inverso y el proceso sale con un
error.

## Apagado ordenado

`fox_framework::shutdown_signal()` se resuelve con `SIGTERM` (Docker,
Kubernetes, systemd) o `SIGINT` (Ctrl-C). Pasado a `Server::serve_until`,
inicia el drenado descrito en [salud](health.md#apagado-ordenado):

1. `/readyz` responde `503 {"status":"fail","draining":true}` de inmediato;
   `/healthz` sigue en `200`.
2. El listener sigue abierto durante `FOX_SHUTDOWN_GRACE_SECONDS`, para que
   los balanceadores lo noten y dejen de enviar peticiones nuevas.
3. El listener se cierra y las conexiones abiertas tienen
   `FOX_SHUTDOWN_TIMEOUT_SECONDS` para terminar.
4. Los plugins se detienen en orden inverso dentro de lo que queda de
   `FOX_SHUTDOWN_TIMEOUT_SECONDS`: el bus de eventos se drena, Redis y el pool
   de PostgreSQL se cierran y la telemetría se vacía al final, con al menos
   5 s propios. Después la app sale con estado 0, o distinto de 0 si un
   plugin (como el flush) falló.

Todo orquestador debe esperar más que gracia + timeout + 5 s antes de matar
el proceso: Compose `stop_grace_period: 25s`, el `terminationGracePeriodSeconds`
del chart (calculado), systemd `TimeoutStopSec=30`.

## Docker

[`deploy/docker/Dockerfile`](../../deploy/docker/Dockerfile) compila con la
toolchain fijada en `rust-toolchain.toml` y ejecuta sobre distroless (`cc`,
Debian 13): glibc y certificados CA, sin shell ni gestor de paquetes, usuario
65532. TLS usa rustls, así que la imagen no necesita OpenSSL. Pesa unos
45 MB.

```sh
docker build -f deploy/docker/Dockerfile -t fox-app .
docker run --rm -p 127.0.0.1:8080:8080 fox-app
```

Los argumentos de build `APP_PACKAGE` y `APP_BIN` eligen tu propio paquete y
binario. La imagen no tiene shell ni curl, así que su `HEALTHCHECK` ejecuta
`fox-app probe /readyz`, un cliente HTTP mínimo incluido en la app de
ejemplo; conserva ese subcomando (o uno equivalente) en tu app, o quita el
`HEALTHCHECK` cuando un orquestador compruebe por HTTP.

El `Dockerfile` de la raíz es la imagen antigua de un solo ejemplo que usa
`validate`; para servicios usa el de `deploy/docker`.

## Docker Compose

[`deploy/docker/compose.yaml`](../../deploy/docker/compose.yaml) ejecuta la
app con PostgreSQL 17, Redis 7 y un colector OpenTelemetry cuya
[configuración](../../deploy/docker/otel-collector.yaml) registra las trazas
y métricas recibidas. Copia `deploy/docker/env.example` a
`deploy/docker/.env` y cambia las contraseñas antes; los valores por defecto
son solo para un portátil.

```sh
docker compose -f deploy/docker/compose.yaml up --build --wait
curl -s http://127.0.0.1:8080/readyz
docker compose -f deploy/docker/compose.yaml down -v
```

La app espera a que PostgreSQL y Redis estén sanos, publica su puerto solo en
`127.0.0.1` y se ejecuta con el sistema de archivos de solo lectura, sin
capabilities y con `no-new-privileges`. `readyz` responde
`{"status":"pass","checks":{"postgres":"pass","redis":"pass"}}`. También
funciona con Podman (`podman system service` más `docker compose`, o
`podman compose`).

## Kubernetes y Helm

El chart de [`deploy/helm/fox`](../../deploy/helm/fox/Chart.yaml) requiere
Kubernetes 1.30 o posterior (la acción `sleep` nativa de `preStop` es beta y está activa por defecto desde 1.30) y contiene un Deployment, Service, ConfigMap,
Secret opcional, HorizontalPodAutoscaler, PodDisruptionBudget, ServiceAccount
e Ingress opcional.

```sh
helm upgrade --install fox deploy/helm/fox -f deploy/helm/fox/values-prod.yaml --set image.repository=registry.example.com/fox-app --set image.tag=1.0.0
```

- **Sondas:** startup y liveness en `/healthz`, readiness en `/readyz`.
- **Apagado:** `shutdown.grace` y `shutdown.drain` pasan a ser
  `FOX_SHUTDOWN_GRACE_SECONDS` y `FOX_SHUTDOWN_TIMEOUT_SECONDS`, y
  `terminationGracePeriodSeconds` es su suma más `shutdown.preStopSleep` más
  5 s. El propio periodo de gracia de la app mantiene el pod sirviendo
  mientras se actualizan los endpoints, así que `preStopSleep` (la acción
  `sleep` nativa de Kubernetes; la imagen no tiene shell) vale 0 por defecto.
- **Configuración:** `config` se convierte en un ConfigMap cargado como
  entorno; cambiarlo reinicia los pods. Los secretos (`DATABASE_URL`,
  `REDIS_URL`) vienen de `existingSecret`, creado por tu gestor de secretos
  (`values-prod.yaml`), o de `secrets`, renderizado en un Secret del chart.
- **Endurecimiento:** usuario no root 65532, sistema de archivos raíz de
  solo lectura, todas las capabilities eliminadas, sin escalada de
  privilegios, seccomp `RuntimeDefault` y sin token de service account.
- **Disponibilidad:** HPA por CPU (2–10 réplicas por defecto), un PDB con
  `maxUnavailable: 1`, actualizaciones con `maxUnavailable: 0` y réplicas
  repartidas entre nodos.
- **Entornos:** `values-dev.yaml` (una réplica, sin HPA ni PDB, logs debug) y
  `values-prod.yaml` (Secret existente, endpoint OTLP, Ingress con TLS, HPA
  más grande).

El CI ejecuta `helm lint --strict`, renderiza las variantes por defecto, dev,
prod y con secreto en línea, y las valida con kubeconform contra los
esquemas de Kubernetes 1.30 y 1.31.

## VPS con systemd

[`deploy/systemd/fox-app.service`](../../deploy/systemd/fox-app.service)
ejecuta el binario detrás de un proxy inverso y lee configuración y secretos
de `/etc/fox/fox-app.env` ([ejemplo](../../deploy/systemd/fox-app.env), modo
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

La unidad usa `DynamicUser`, un conjunto de capabilities vacío,
`ProtectSystem=strict`, `/tmp`, dispositivos y usuarios privados, protección
del kernel y de cgroups, el conjunto de llamadas `@system-service` sin
`@privileged` ni `@resources`, `MemoryDenyWriteExecute` y solo sockets
IPv4/IPv6/Unix. `systemd-analyze security` la califica con 1.1 ("OK"); el CI
falla por encima de 2.0. `KillSignal=SIGTERM` inicia el drenado y
`TimeoutStopSec=30` le deja margen.

Pon [Caddy](../../deploy/systemd/Caddyfile) (HTTPS automático) o
[nginx](../../deploy/systemd/nginx.conf) delante. Ambos dejan `/healthz` y
`/readyz` fuera del sitio público, y nginx reenvía los upgrades a WebSocket
de la feature `streaming`. La comprobación activa de Caddy sobre `/readyz`
deja de enviar tráfico a una instancia que está drenando.

## LXC en Proxmox

[`deploy/lxc/proxmox-create.sh`](../../deploy/lxc/proxmox-create.sh) crea un
contenedor sin privilegios con nesting activado (el sandboxing de systemd lo
necesita) e instala la misma unidad y el mismo archivo de entorno. Un drop-in
hace que la app escuche en `0.0.0.0:8080` dentro del contenedor para el proxy
del host.

```sh
CTID=210 TEMPLATE=local:vztmpl/debian-13-standard_13.1-1_amd64.tar.zst deploy/lxc/proxmox-create.sh target/release/fox-app /root/fox-app.env
```

Compila el binario para la distribución del contenedor: en Debian 13, o
cópialo desde la imagen (`docker create` y luego
`docker cp <id>:/usr/local/bin/app`), cuyo builder también es Debian 13. El
script se niega a reutilizar un id de contenedor existente y espera a que
`/readyz` pase.

## Validación

El job de CI `deploy-templates` construye la imagen, levanta el stack de
Compose hasta que todos los servicios están sanos, comprueba `/readyz`,
detiene la app y exige estado de salida 0 tras drenar con `SIGTERM`, valida
el chart, ejecuta `systemd-analyze verify` y `security` sobre la unidad y
`shellcheck` sobre el script LXC. El script LXC no se ejecuta en el CI
(necesita un host Proxmox).

## Límites

- Las plantillas construyen y ejecutan el servicio de ejemplo; tu app
  necesita su propio nombre de paquete, binario y entorno.
- Las imágenes no se publican en ningún registro ni hay repositorio de charts.
- TLS termina en el proxy, el Ingress o un balanceador: el servidor Fox habla
  HTTP/1.1 sin cifrar.
