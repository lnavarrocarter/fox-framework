# Redis: caché, rate limiting compartido y pub/sub

[Guía](index.md) | [English](../en/redis.md)

**Estado:** disponible en el crate `fox-redis`. Seguimiento en
[#108](https://github.com/lnavarrocarter/fox-framework/issues/108); sigue el
[ADR de adaptadores](adapters.md).

`fox-redis` da a una aplicación Fox tres cosas sobre un servidor Redis:

- una **caché** JSON tipada con TTL;
- un **almacén de cuotas compartido** para el [rate limiter](web-controls.md)
  por IP del núcleo, para que varios procesos apliquen una sola cuota;
- **pub/sub** acotado, la base de los eventos y las salas de sockets de H11
  ([#114](https://github.com/lnavarrocarter/fox-framework/issues/114)).

Las sesiones de `auth` siguen en SQLite: hacerlas intercambiables es
[#124](https://github.com/lnavarrocarter/fox-framework/issues/124).

## Conexión

```rust
use fox_redis::{Redis, RedisConfig};
use std::time::Duration;

let mut config = RedisConfig::new("rediss://:password@cache.internal:6380", "shop:");
config.require_tls = true;
config.command_timeout = Duration::from_millis(500);
let redis = Redis::connect(config).await?;
```

No se lee nada del entorno. `RedisConfig::validate` (que también ejecuta
`connect`) exige:

| Campo | Por defecto | Límites |
| --- | --- | --- |
| `url` | — | `redis://`, `rediss://` (TLS), `redis+unix://`, `unix://` |
| `require_tls` | `false` | Con `true`, solo `rediss://` |
| `key_prefix` | — | 1–64 bytes de `A-Z a-z 0-9 : _ . -` |
| `connect_timeout` | 5 s | 1 ms – 60 s |
| `command_timeout` | 2 s | 1 ms – 60 s, por intento |
| `reconnect_retries` | 6 | ≤ 100 |
| `max_value_bytes` | 1 MiB | 1 B – 512 MiB, para valores de caché y mensajes |
| `retry` | 3 intentos, backoff de 50 ms a 1 s, 5 s en total | `RetryConfig` del núcleo |
| `bulkhead` | 256 concurrentes, sin cola | `BulkheadConfig` del núcleo |
| `subscription_buffer` | 1024 | 1 – 1.000.000 mensajes |

Las contraseñas de la URL (en el usuario o en `?password=`) se sustituyen por
`***` en `Debug` y en `RedisConfig::redacted_url`. Los errores nunca incluyen
la URL, las claves ni los valores.

TLS usa `rustls` con los certificados raíz de webpki, como exige el ADR.

### Por qué el crate `redis` y una conexión multiplexada

`fox-redis` usa [`redis`](https://crates.io/crates/redis) 1.x con su
`ConnectionManager`: una conexión multiplexada que encadena comandos
concurrentes y se reconecta sola. Es el cliente Rust más usado, soporta
`rustls`, scripts en el servidor y pub/sub, y no necesita un pool aparte. En
lugar de un tamaño de pool, el `Bulkhead` del núcleo limita los comandos en
curso. La alternativa era `fred`, que trae su propia capa de pool y
reconexión y duplicaría las políticas de resiliencia del núcleo.

## Caché

```rust
redis.set("product:42", &product, Duration::from_secs(300)).await?;
let cached: Option<Product> = redis.get("product:42").await?;
let existed = redis.delete("product:42").await?;
```

- Los valores son JSON; un valor que no se decodifica como el tipo pedido da
  `RedisError::Serialization`.
- El TTL es obligatorio, entre 1 ms y 365 días.
- Los valores mayores que `max_value_bytes` se rechazan al escribir y al leer.
- Las claves tienen 1–512 bytes sin caracteres de control y se guardan como
  `{key_prefix}c:{clave}`.

## Rate limiting compartido

El [`RateLimiter`](web-controls.md) del núcleo acepta cualquier `QuotaStore`:

```rust
use fox_framework::web::{RateLimitConfig, RateLimiter};

let limiter = RateLimiter::with_store(RateLimitConfig::default(), redis.quota_store())?;
let app = app.middleware(move |request, next| {
    let limiter = limiter.clone();
    async move { limiter.run(request, next).await }
});
```

- Cada IP tiene un token bucket, `{key_prefix}q:{ip}`, con la capacidad y la
  recarga del limitador.
- La admisión es un único script Lua atómico que usa el reloj del servidor
  Redis, así que todos los procesos coinciden en la hora. Los buckets inactivos
  caducan cuando volverían a estar llenos; `max_keys` no aplica.
- El script nunca se reintenta, así que una petición consume como mucho un
  token.
- Si Redis falla o no responde a tiempo, el limitador responde **503** (falla
  cerrado) y registra el error sin detalles en la respuesta.

## Pub/sub

```rust
let mut subscription = redis.subscribe(&["orders"]).await?;
redis.publish("orders", &OrderPlaced { id: 7 }).await?;
while let Some(message) = subscription.recv().await {
    let event: OrderPlaced = message.json()?;
}
```

- Los canales se guardan como `{key_prefix}ch:{nombre}`; `Message::channel`
  es el nombre sin el prefijo.
- Cada suscripción usa su propia conexión. Hasta `subscription_buffer`
  mensajes esperan en memoria; si el buffer está lleno, o un payload supera
  `max_value_bytes`, el mensaje se descarta y se cuenta en
  `Subscription::dropped()`. El pub/sub de Redis no garantiza entrega: la
  entrega duradera corresponde al bus de eventos de H11.
- `publish` nunca se reintenta, así que cada llamada envía el mensaje como
  mucho una vez, y devuelve cuántos suscriptores lo recibieron.
- La suscripción termina (`recv` devuelve `None`) cuando se cae su conexión o
  se cierra el cliente. Hay que volver a suscribirse para seguir.

## Resiliencia, telemetría y salud

- Cada comando pasa por las políticas de [resiliencia](resilience.md) del
  núcleo con el nombre `redis`: un timeout por intento, el bulkhead y
  reintentos solo para comandos idempotentes (`GET`, `SET`, `DEL`) y solo ante
  timeouts y errores de conexión, nunca ante rechazos del servidor.
- Cada comando corre en un span `db.redis` con target `fox::redis`:
  `otel.kind=client`, `db.system=redis`, `db.system.name=redis`,
  `db.operation.name` (`GET`, `SET`, `DEL`, `PUBLISH`, `SUBSCRIBE`, `EVALSHA`,
  `PING`), `server.address`, `server.port`, y `error.type` más
  `otel.status_code=ERROR` si falla. Nunca se registran claves, valores ni
  nombres de canal.
- `redis.health_check()` devuelve un [`HealthCheck`](health.md) llamado
  `redis` que envía `PING`; `.optional()`, `.named(..)` y `.with_timeout(..)`
  lo ajustan.

```rust
let app = app
    .health_check(redis.health_check())?
    .health_endpoints(HealthConfig::default())?;
```

## Apagado

`redis.close()` rechaza comandos nuevos con `RedisError::Closed` y termina
todas las suscripciones. Los comandos en curso terminan, y la conexión se
cierra cuando se suelta el último clon del cliente. Llámalo cuando
`serve_until` haya terminado.

## Pruebas

Los tests unitarios no usan red. Los tests de integración de
`crates/fox-redis/tests` solo corren con `FOX_IT_REDIS=1` (y
`FOX_IT_REDIS_URL`, por defecto `redis://127.0.0.1:6379`); el CI los ejecuta
en el job `redis` contra un contenedor de servicio Redis 7.
