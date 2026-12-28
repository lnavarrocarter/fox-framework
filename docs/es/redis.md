# Redis: caché, rate limiting compartido y pub/sub

[Guía](index.md) | [English](../en/redis.md)

**Estado:** disponible en el crate `fox-redis`. Seguimiento en
[#108](https://github.com/lnavarrocarter/fox-framework/issues/108); sigue el
[ADR de adaptadores](adapters.md).

`fox-redis` da a una aplicación Fox tres cosas sobre un servidor Redis:

- una **caché** JSON tipada con TTL;
- un **almacén de cuotas compartido** para el [rate limiter](web-controls.md)
  por IP del núcleo, para que varios procesos apliquen una sola cuota;
- **pub/sub** acotado, más un backplane con reconexión para las
  [salas](rooms.md) de sockets (feature `rooms`);
- **streams** con grupos de consumidores, usados por el broker de
  [eventos](events.md);
- un **almacén de sesiones** para la feature [`auth`](auth.md) del núcleo
  (feature `sessions`,
  [#124](https://github.com/lnavarrocarter/fox-framework/issues/124)).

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
| `bulkhead` | 256 concurrentes, 4096 en cola hasta 1 s | `BulkheadConfig` del núcleo |
| `subscription_buffer` | 1024 | 1 – 1.000.000 mensajes |

En `Debug` y en `RedisConfig::redacted_url`, la contraseña de la URL y todos
los valores de la query salvo `db`, `protocol` e `insecure` se sustituyen por
`***`, así que también se ocultan `?pass=` y `?user=` de las URL de socket
unix. Los errores nunca incluyen la URL, las claves ni los valores.

**Dimensionar el bulkhead:** los comandos se encadenan en una sola conexión,
así que el bulkhead limita cuántos esperan a Redis a la vez. Un comando que
encuentra llenos tanto los huecos en curso como la cola falla con
`RedisError::Overloaded`; detrás del rate limiter compartido eso es un 503
aunque Redis esté sano. Configura `max_concurrent + max_queue` para cubrir
como mínimo el pico de peticiones concurrentes del proceso.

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
  caducan cuando volverían a estar llenos, con un máximo de 30 días
  (`MAX_BUCKET_TTL`): con recargas tan lentas que llenar el bucket tarda más,
  un bucket inactivo 30 días vuelve a empezar lleno. `max_keys` no aplica.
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
  entrega duradera corresponde a los [streams](#streams) y al
  [bus de eventos](events.md).
- `publish` nunca se reintenta, así que cada llamada envía el mensaje como
  mucho una vez, y devuelve cuántos suscriptores lo recibieron.
- La suscripción es dueña de su conexión, así que sigue funcionando aunque se
  suelte el cliente que la creó. Termina (`recv` devuelve `None`) cuando se cae
  su conexión o se llama a `close()` en ese cliente. Hay que volver a
  suscribirse para seguir; el backplane de salas (`RedisRoomBackplane`,
  feature `rooms`) lo hace solo, con backoff: ver [salas](rooms.md).

## Streams

Redis Streams con grupos de consumidores, la contraparte duradera del pub/sub
y el transporte del broker de [eventos](events.md):

```rust
redis.stream_group("orders", "billing").await?;
redis.stream_add("orders", &[("id", b"7".as_slice())], 100_000).await?;
let mut consumer = redis.stream_consumer("orders", "billing", "billing-1")?;
let entries = consumer.read(64, Duration::from_secs(5)).await?;
let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
consumer.ack(&ids).await?;
let stale = consumer.claim_stale(Duration::from_secs(60), 64).await?;
```

- Los streams se guardan como `{key_prefix}st:{nombre}`. `stream_add`
  (`XADD` con `MAXLEN ~`) nunca se reintenta; dar a las entradas una clave de
  idempotencia.
- `stream_group` crea el grupo desde la primera entrada (y el stream si hace
  falta); un grupo existente no se toca.
- `StreamConsumer::read` bloquea (hasta 60 s) en su propia conexión, así
  nunca frena otros comandos; un bloqueo cero vuelve al instante (sin
  `BLOCK 0`, que Redis trataría como infinito). Un consumidor relee primero sus entradas sin
  confirmar y luego las nuevas. `ack` (`XACK`) y `claim_stale` (`XAUTOCLAIM`,
  una pasada) son idempotentes y se reintentan.

## Sesiones de auth

Con la feature `sessions`, `RedisSessionStore` guarda las sesiones y los
desafíos de login pendientes de la feature [`auth`](auth.md#almacenes-de-sesiones)
del núcleo, para que varias instancias las compartan. Usuarios, roles y
contenido siguen en SQLite, y cada solicitud recarga el usuario desde ahí.

```rust
let store = RedisSessionStore::new(redis.clone(), "auth")?
    .max_sessions_per_user(64)?;
let auth = Auth::open(AuthConfig::secure(path, origin).session_store(store)).await?;
```

- Requiere Redis 7. Las claves viven bajo `{key_prefix}s:{namespace}:` y solo
  contienen digests SHA-256 en hex de los tokens e ids numéricos de usuario:
  `t:<digest>` por sesión o desafío, `pending` (sorted set de desafíos),
  `u:<id>` (sorted set de las sesiones de un usuario) y `x:<digest>` (una
  lápida de diez minutos, ver abajo). Tokens en claro, nombres y contraseñas
  nunca llegan a Redis. El valor de una sesión guarda su digest CSRF, el id de
  usuario y la época de sesión.
- Cada clave caduca con su propio TTL de Redis (`PX`), así que nunca se
  devuelve una sesión caducada. Las puntuaciones de los índices son instantes
  de caducidad del reloj del servidor, el mismo de los TTL, así que los
  scripts descartan exactamente los miembros caducados antes de contar,
  aunque un índice mezcle TTL distintos (por ejemplo durante un cambio de
  `session_ttl`). Los índices caducan en relativo al servidor, al menos tanto
  como su miembro más largo.
- Crear un desafío, promoverlo a sesión, revocar una sesión y borrar las de un
  usuario son scripts Lua, así que cada uno es atómico. Un desafío inicia
  sesión como mucho una vez, incluso con logins concurrentes en varias
  instancias.
- Los scripts Lua no se deshacen, así que los que añaden datos declaran flags
  `#!lua` sin `allow-oom`: si Redis no tiene memoria, los rechaza antes de que
  expulsen o consuman nada. Los scripts de revocación solo borran y siguen
  ejecutándose entonces.
- Los desafíos pendientes están acotados por `AuthLimits::pending_challenges`
  y las sesiones de cada usuario por `max_sessions_per_user` (1–10.000, por
  defecto 64). Solo cuentan las entradas vivas; al llenarse se expulsa la que
  caduca antes. El límite por usuario es propio de este almacén; el de SQLite
  por defecto no lo tiene.
- El script de promoción escribe la sesión con su TTL completo, así que una vez
  ejecutado nada más puede hacer fallar el login. Un bulkhead lleno lo rechaza
  antes de enviarlo (`AuthError::Busy`, el desafío sigue pendiente). Cualquier
  otro fallo es ambiguo, por ejemplo un timeout después de que Redis recibiera
  el script, que incluso puede ejecutarse después de comandos más nuevos si la
  conexión se restablece. El almacén ejecuta entonces una transacción `MULTI`
  que borra y desindexa la sesión nueva y escribe una lápida que el script
  comprueba primero, así que cualquier orden termina sin la sesión. Si esa
  limpieza también falla (queda registrado), la sesión sobrante es inerte,
  porque su token nunca llegó a un navegador, y ocupa un hueco por usuario
  hasta que se expulsa o caduca. El desafío puede quedar consumido en ambos
  casos, y una sesión que la promoción expulsó por el límite por usuario no
  vuelve.
- El script que promueve un desafío compara digests CSRF con igualdad simple
  de cadenas. `Auth` ya los comparó en tiempo constante, y son digests de los
  secretos, no los secretos.
- Las consultas y revocaciones se reintentan ante fallos de transporte; los
  scripts de desafío y promoción no. Los spans se llaman `SESSION_GET`,
  `SESSION_CHALLENGE`, `SESSION_PROMOTE`, `SESSION_CLEANUP`, `SESSION_REVOKE`
  y `SESSION_REVOKE_USER`, sin claves. Los fallos llegan a `Auth` como
  `AuthError::Busy` (bulkhead lleno) o `AuthError::Internal`.
- La revocación en sí es la época de sesión en SQLite (ver
  [auth](auth.md#almacenes-de-sesiones)); borrar aquí las sesiones de un
  usuario es limpieza.
- Los scripts tocan claves derivadas de sus argumentos, así que el almacén
  necesita un único primario (standalone o Sentinel), no Redis Cluster. La
  salud es el `redis.health_check()` que ya tiene el cliente.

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

## Como plugin

Con la feature `plugin`, `fox_redis::plugin::RedisPlugin` (`redis`) abre,
comprueba y cierra el cliente como un [plugin](plugin-api.md#plugins-para-los-crates-de-integración):

```rust,ignore
use fox_framework::plugins::Started;
use fox_redis::{Redis, RedisConfig, plugin::{RedisPlugin, RedisPluginConfig}};

let redis = RedisPluginConfig::new(RedisConfig::new(redis_url, "app:"));
let app = FoxFactory::create(config)?
    .plugin(RedisPlugin::new(redis)?)?
    .route(Method::GET, "/greeting", |request| async move {
        let redis = request.service::<Started<Redis>>()?.get()?.clone();
        let greeting: Option<String> = redis
            .get("greeting")
            .await
            .map_err(|_| HttpError::internal("cache unavailable"))?;
        Ok(text(greeting.unwrap_or_default()))
    })?;
```

`RedisPluginConfig` contiene el `RedisConfig`, un `start_timeout` (30 s por
defecto, como mucho 10 min) durante el que `start` reintenta la conexión con
backoff, y `readiness` (`Required`, `Optional` u `Off`) para el check `redis`.
`shutdown` llama a `close()`. Los errores nunca incluyen la URL.

## Pruebas

Los tests unitarios no usan red. Los tests de integración de
`crates/fox-redis/tests` solo corren con `FOX_IT_REDIS=1` (y
`FOX_IT_REDIS_URL`, por defecto `redis://127.0.0.1:6379`); el CI los ejecuta
en el job `redis` contra un contenedor de servicio Redis 7; `tests/plugin.rs` sirve
allí una app con el plugin.
