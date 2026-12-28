# Telemetría: convenciones de tracing y OpenTelemetry

[Guía](index.md) | [English](../en/telemetry.md)

**Estado:** disponible en la feature `server` (convenciones) y en el crate
`fox-otel` (exportador). Seguimiento en [#106](https://github.com/lnavarrocarter/fox-framework/issues/106).

## Convenciones del span de petición

Cada petición se ejecuta dentro de un span de `tracing`. Estos nombres son un
contrato estable: los adaptadores y los dashboards dependen de ellos, y siguen
las convenciones semánticas HTTP de OpenTelemetry.

| Elemento | Valor |
| --- | --- |
| Target | `fox::http` (`telemetry::TARGET`) |
| Nombre del span | `http.request` (`telemetry::REQUEST_SPAN`); `otel.name` es `MÉTODO ruta`, p. ej. `GET /users/:id` |
| `otel.kind` | `server` |
| `http.request.method` | `GET`, `POST`… o `_OTHER` para métodos no estándar |
| `http.route` | El patrón registrado (`/users/:id`) o `unmatched`; **nunca** la ruta real |
| `http.response.status_code` | Estado final, incluido 500 si el handler entra en pánico y 408 si vence el plazo |
| `error.type`, `otel.status_code` | `500`… y `ERROR` en respuestas 5xx; `cancelled` y `ERROR` si el cliente se desconecta o un apagado forzado descarta la petición antes de tener respuesta (entonces no hay código de estado) |
| `fox.request_id` | El `x-request-id` generado, cuando la [observabilidad](http-adapters.md) está activa |

Handlers y middleware se ejecutan dentro del span, así que sus eventos y spans
hijos de `tracing` quedan correlacionados. El span dura hasta que las cabeceras
de la respuesta están listas; el envío de un cuerpo en streaming (SSE, descargas
grandes) ocurre después de cerrarlo.

No se registra la query, cabeceras, cuerpo ni dirección del cliente. Las rutas
son patrones, así que las etiquetas derivadas tienen cardinalidad acotada.

## Contexto de traza W3C

`traceparent` y `tracestate` se validan con las reglas de
[W3C Trace Context](https://www.w3.org/TR/trace-context/):

- `traceparent` debe ser hexadecimal en minúsculas, con ids de traza y padre
  distintos de cero; la versión `ff` se rechaza y las versiones futuras se
  aceptan por prefijo. Varias cabeceras `traceparent` invalidan el contexto.
- `tracestate` se conserva solo con 32 miembros como máximo, 512 bytes como
  máximo y claves y valores válidos; si no, se descarta y la traza continúa.

Los handlers leen el contexto validado con `Request::trace_context()`. El núcleo
no depende de OpenTelemetry: entrega el contexto al hook de telemetría.

## Hook de telemetría

`App::telemetry(hook)` instala una implementación de `telemetry::Telemetry`:

- `start(&RequestStart) -> tracing::Span` crea el span de la petición. Por
  defecto usa `telemetry::request_span`, que aplica las convenciones de arriba.
- `finish(&Span, &RequestEnd)` se ejecuta exactamente una vez por petición con el
  estado y el tiempo transcurrido, después de registrar el estado en el span.
  También se ejecuta si la petición se descarta antes de tener respuesta;
  entonces `RequestEnd::status` es `None`, así que contadores como el de
  peticiones activas nunca quedan descuadrados.

Sin hook las convenciones se aplican igual (`telemetry::Conventions`). Cualquier
subscriber de `tracing`, como el formateador de `tracing-subscriber`, ve los spans.

## Exportar a OpenTelemetry con `fox-otel`

```rust,ignore
let otel = fox_otel::FoxOtel::builder("checkout")
    .endpoint("http://otel-collector:4318")
    .build()?;
tracing_subscriber::registry().with(otel.layer()).init();
let app = FoxFactory::create(config)?.telemetry(otel.telemetry());
// … servir y, cuando el servidor haya drenado:
otel.shutdown()?;
```

- **Trazas:** OTLP/HTTP con protobuf y `rustls`, por lotes. El span de petición
  tiene como padre el `traceparent` recibido, así que la traza continúa entre
  servicios.
- **Métricas:** `http.server.request.duration` (histograma en segundos, con los
  límites de buckets de OTel) por método, ruta, estado y `error.type`; y
  `http.server.active_requests` (contador up/down) por método. Se exportan cada
  60 s por defecto (`metric_interval`).
- **Logs:** con la feature `logs`, `FoxOtel::logs_layer()` exporta los eventos
  de `tracing` como logs OTLP correlacionados con su span.
- **Prometheus:** con la feature `prometheus`, `FoxOtel::mount_prometheus(app,
  "/metrics")` sirve las mismas métricas en formato de texto Prometheus.

La configuración es explícita: `fox-otel` no lee variables de entorno. El
exportador OTLP de origen sigue respetando `OTEL_EXPORTER_OTLP_*HEADERS` y
`*_COMPRESSION` si existen, y el procesador por lotes respeta `OTEL_BSP_*`; el
endpoint, el protocolo y el timeout explícitos siempre prevalecen. Los valores
de cabecera (claves de API) nunca aparecen en `Debug` ni en los errores.

Llama a `force_flush()` o `shutdown()` cuando `serve_until` termine, para que
los spans y métricas pendientes se exporten antes de que el proceso salga.

## Como plugin

Con la feature `plugin`, `fox_otel::plugin::OtelPlugin` (`otel`) hace el
cableado de arriba como un [plugin](plugin-api.md#plugins-para-los-crates-de-integración):

```rust,ignore
use fox_otel::{FoxOtel, plugin::{OtelPlugin, OtelPluginConfig}};

let otel = FoxOtel::builder("checkout")
    .endpoint("http://otel-collector:4318")
    .build()?;
tracing_subscriber::registry().with(otel.layer()).init();
let app = FoxFactory::create(config)?
    .plugin(OtelPlugin::new(otel, OtelPluginConfig::default())?)?;
// serve_until flushes and stops the exporters after the drain.
```

Instala el hook de petición (el `App::telemetry` de la propia app sigue
ganando), proporciona el `FoxOtel` como servicio, sirve texto de Prometheus en
`OtelPluginConfig::prometheus_path` (feature `prometheus`; necesita
`prometheus(true)` en el builder) y al apagar ejecuta `FoxOtel::shutdown` en el
pool bloqueante. El flush tiene al menos `flush_timeout` (5 s por defecto, de
100 ms a 60 s) aunque el drenaje haya agotado `shutdown_timeout`, así el
apagado puede durar eso más; un flush fallido hace fallar `serve_until`. Instala antes `FoxOtel::layer`:
Fox no tiene un subscriber global.
