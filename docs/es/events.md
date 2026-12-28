# Eventos: bus tipado, outbox transaccional y brokers

[Guía](index.md) | [English](../en/events.md)

**Estado:** disponible en el crate `fox-events`. Seguimiento en
[#113](https://github.com/lnavarrocarter/fox-framework/issues/113); sigue el
[ADR de adaptadores](adapters.md); NATS JetStream llegó a `main` después de
2.0.0-beta.1 con
[#129](https://github.com/lnavarrocarter/fox-framework/issues/129).

`fox-events` ofrece a una aplicación Fox:

- **eventos tipados**: tipos serde con nombre y versión estables;
- un **bus de eventos** en proceso con colas acotadas por suscriptor,
  concurrencia acotada de handlers, reintentos con backoff mediante las
  políticas de [resiliencia](resilience.md) del núcleo, un **sumidero de
  dead letters** y un cierre que drena;
- un **outbox transaccional** sobre [`fox-sql`](sql.md) (features `postgres`
  y `mysql`) con un relay que reclama filas con `SKIP LOCKED`;
- **Redis Streams** con grupos de consumidores (feature `redis`), mediante
  [`fox-redis`](redis.md);
- **NATS JetStream** con consumidores pull durables (feature `nats`),
  mediante `async-nats`.

| Feature | Añade |
| --- | --- |
| *(ninguna)* | `Event`, `Envelope`, `EventBus`, sumideros de dead letters, `Publisher` |
| `postgres` / `mysql` | módulo `outbox` sobre `fox-sql` (MySQL 8, MariaDB 10.6+) |
| `redis` | módulo `redis`: `RedisStreamPublisher`, `RedisStreamConsumer` |
| `nats` | módulo `nats`: `Nats`, `JetStreamPublisher`, `JetStreamConsumer`, `CorePublisher` |

## Garantía de entrega: al menos una vez

Todos los caminos entregan **al menos una vez**. Un handler puede ver el mismo
sobre otra vez tras un reintento, una caída antes del acuse, un relay que
publicó pero no pudo marcar la fila, o una entrada de Redis reclamada a un
consumidor muerto. Los handlers deben ser idempotentes: `Envelope::id` es la
clave de idempotencia, así que hay que registrar los ids procesados (por
ejemplo en una columna única) o hacer que el efecto sea repetible. Nada es
exactamente una vez, y el orden solo se conserva por suscriptor con
`max_concurrency: 1`.

## Eventos y sobres

```rust
use fox_events::{Envelope, Event};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct OrderPlaced {
    id: u64,
}

impl Event for OrderPlaced {
    const NAME: &'static str = "order.placed";
    const VERSION: u32 = 1;
}

let envelope = Envelope::new(&OrderPlaced { id: 7 })?.with_id("order-7-placed")?;
let order: OrderPlaced = envelope.decode()?;
```

Un `Envelope` lleva `id`, `name`, `version`, `occurred_at_ms` y el `payload`
JSON. Los nombres tienen 1–128 bytes de letras ASCII, dígitos, `.`, `_` o
`-`. `decode` comprueba primero nombre y versión. Cambiar un payload de forma
incompatible solo con una `VERSION` nueva, y seguir manejando la anterior
mientras pueda estar en vuelo (`subscribe_envelopes` ve todas las
versiones). `Debug` nunca imprime el payload.

## El bus

```rust
use fox_events::{BusConfig, EventBus, LogDeadLetters};
use std::sync::Arc;

let bus = EventBus::new(BusConfig::default(), Arc::new(LogDeadLetters))?;
bus.subscribe("billing", |order: OrderPlaced, envelope| async move {
    // Use envelope.id to skip duplicates.
    charge(order.id).await?;
    Ok(())
})?;
bus.publish(&OrderPlaced { id: 7 }).await?;
// On shutdown, after the server stopped accepting requests:
bus.shutdown().await?;
```

| Campo de `BusConfig` | Por defecto | Límites |
| --- | --- | --- |
| `queue_capacity` | 1.024 | 1 – 65.536 sobres por suscriptor |
| `max_concurrency` | 16 | 1 – 1.024 handlers en vuelo por suscriptor |
| `handler_timeout` | 30 s | 1 ms – 1 h por intento |
| `retry` | 5 intentos, 100 ms – 10 s, ×2, 120 s en total | `RetryConfig` del núcleo |
| `shutdown_timeout` | 30 s | 1 ms – 1 h |
| `drop_unrouted` | `false` | tratar como manejados los sobres sin suscriptores |

- Cada suscriptor tiene su propia cola acotada y su worker. `publish` espera
  mientras una cola está llena; `try_publish` falla con `EventError::Full`.
- `deliver` publica y espera a que cada suscriptor haya manejado el sobre o
  lo haya enviado a dead letters (reintentos incluidos); Redis Streams lo usa
  para confirmar solo trabajo hecho.
- Como `Publisher` (para el relay del outbox) el bus entrega el sobre a las
  colas de los suscriptores y vuelve sin esperar a los handlers ni a sus
  reintentos, así el `publish_timeout` del relay nunca compite con ellos.
  Desde ahí el sobre vive en memoria: una caída antes de que corra el
  handler lo pierde. Si los handlers deben sobrevivir a reinicios, llevar el
  outbox a Redis Streams o NATS JetStream y consumir desde ahí.
- Un sobre sin suscriptores hace fallar `deliver` y el `Publisher` con
  `EventError::NoSubscribers`, así el outbox reintenta la fila y Redis deja
  la entrada pendiente en vez de descartarla en silencio. Con
  `drop_unrouted: true` esos sobres cuentan como manejados. `publish` simple
  solo devuelve 0.
- Todo fallo (error, timeout o panic) se reintenta con backoff exponencial y
  jitter completo. Tras el último intento el sobre va al `DeadLetterSink` con
  el suscriptor, el número de intentos y el motivo (`handler_error`,
  `timeout`, `panic`, `decode`). Un payload que no se decodifica va a dead
  letters de inmediato.
- Sumideros: `MemoryDeadLetters` (acotado, descarta el más antiguo),
  `LogDeadLetters` (registra solo metadatos) o uno propio (una tabla, una
  cola).
- `shutdown` detiene las publicaciones nuevas (`EventError::Closed`), deja
  drenar cada cola y terminar cada handler, y se rinde con
  `EventError::ShutdownTimeout` tras `shutdown_timeout`. Los sobres
  abandonados ahí se pierden salvo que vengan de una fuente duradera, que los
  vuelve a entregar.

## Outbox transaccional

Escribir el evento en la misma transacción que el cambio de negocio; un relay
lo publica después. Si la transacción se revierte, el evento nunca existió.

```rust
use fox_events::outbox::{Outbox, OutboxConfig};

let outbox = Outbox::new(db.clone(), OutboxConfig::default())?;
outbox.install().await?; // or put outbox.schema() in a migration

let envelope = Envelope::new(&OrderPlaced { id: 7 })?;
let writer = outbox.clone();
db.transaction("place_order", move |tx| {
    Box::pin(async move {
        fox_sql::sqlx::query("INSERT INTO orders (id) VALUES (7)")
            .execute(&mut **tx)
            .await?;
        writer.enqueue(tx, &envelope).await?;
        Ok::<_, fox_sql::SqlError>(())
    })
})
.await?;

// One task per process, until shutdown:
outbox.run(Arc::new(bus.clone()), shutdown_signal).await;
```

- `enqueue` inserta en la transacción del llamador y devuelve `false` si ya
  existe un sobre con el mismo id: el id es la clave de idempotencia
  (`ON CONFLICT DO NOTHING` / `INSERT IGNORE`).
- El relay reclama hasta `batch_size` filas con `SELECT … FOR UPDATE SKIP
  LOCKED` en una transacción corta y las reserva durante `lease`, contando un
  intento. Después las publica en paralelo, cada una dentro de
  `publish_timeout`, **fuera de toda transacción**, y registra los resultados
  en una segunda transacción corta. Pueden correr varios relays a la vez;
  cada uno salta las filas que otro tiene bloqueadas o reservadas.
- Un relay que muere a mitad de lote (o no puede registrar los resultados)
  libera sus filas cuando acaba la reserva; se publican de nuevo, por eso
  `lease` debe superar a `publish_timeout`.
- Una publicación fallida reprograma la fila tras un backoff de `retry`;
  agotados los `retry.max_attempts` intentos la fila queda marcada `failed`,
  con el tipo de error en `last_error` (`timeout`, `no_subscribers`,
  `lease_expired`, …), para un operador.
- `pending()` cuenta las filas por publicar; `purge(older_than, limit)` borra
  filas publicadas antiguas.
- `run` consulta su futuro de cierre entre lotes, así el lote en curso
  termina. Los errores de base de datos se registran y se reintentan.

| Campo de `OutboxConfig` | Por defecto | Límites |
| --- | --- | --- |
| `table` | `fox_outbox` | `[a-z][a-z0-9_]*`, hasta 48 bytes (los nombres de índice derivan de él) |
| `batch_size` | 100 | 1 – 1.000 |
| `poll_interval` | 500 ms | 1 ms – 1 h |
| `publish_timeout` | 10 s | 1 ms – 1 h |
| `lease` | 60 s | mayor que `publish_timeout`, hasta 2 h |
| `retry` | 10 intentos, 1 s – 300 s, ×2 | `RetryConfig` del núcleo |

PostgreSQL usa un índice parcial sobre las filas sin publicar; MySQL 8 y
MariaDB 10.6+ (ambos soportan `SKIP LOCKED`) usan un índice compuesto. El
publicador puede ser el bus, un `RedisStreamPublisher` o cualquier
`Publisher`.

## Redis Streams

```rust
use fox_events::redis::{RedisStreamConsumer, RedisStreamPublisher, StreamConsumerConfig};

let publisher = RedisStreamPublisher::new(redis.clone(), "events", 100_000)?;
outbox.run(Arc::new(publisher), shutdown_signal).await;

// In each consuming service instance:
let consumer = RedisStreamConsumer::new(
    redis,
    bus,
    StreamConsumerConfig::new("events", "billing", "billing-1"),
)
.await?;
consumer.run(shutdown_signal).await;
```

- `RedisStreamPublisher` añade una entrada por sobre (`XADD`, recortado a
  unas `max_len` entradas) con los campos `id`, `name`, `version`,
  `occurred_at_ms` y `payload`.
- `RedisStreamConsumer` crea el grupo si hace falta, lee lotes con
  `XREADGROUP` en una conexión dedicada, entrega cada sobre al bus con
  `deliver` y confirma (`XACK`) solo lo manejado o enviado a dead letters. Un
  consumidor reiniciado con el mismo nombre relee primero sus entradas sin
  confirmar; las entradas inactivas más de `claim_idle` en otros
  consumidores se reclaman (`XAUTOCLAIM`). Las entradas que ningún
  suscriptor maneja quedan pendientes y se reclaman de nuevo tras
  `claim_idle`.
- `block` (cuánto espera una lectura) debe estar entre 1 ms y 60 s: Redis lee
  `BLOCK 0` como "para siempre", así que el cero se rechaza.
- La API de streams (`stream_add`, `stream_group`, `stream_consumer`) vive en
  `fox-redis`; ver [Redis](redis.md#streams).

## NATS JetStream

```rust
use fox_events::nats::{
    JetStreamConsumer, JetStreamConsumerConfig, JetStreamPublisher, Nats, NatsAuth, NatsConfig,
    StreamSettings,
};

let nats = Nats::connect(NatsConfig {
    auth: NatsAuth::Token(token_from_your_secret_store),
    ..NatsConfig::new(["tls://nats.internal:4222"])
})
.await?;
nats.ensure_stream(&StreamSettings::new("EVENTS", "app.events")).await?;
outbox.run(Arc::new(JetStreamPublisher::new(nats.clone(), "app.events")?), shutdown_signal).await;

// In each consuming service instance (they share the durable consumer):
let consumer = JetStreamConsumer::new(
    nats.clone(),
    bus,
    Arc::new(LogDeadLetters),
    JetStreamConsumerConfig::new("EVENTS", "billing"),
)
.await?;
consumer.run(shutdown_signal).await;
nats.close().await?;
```

- `NatsConfig` es explícita: URLs de servidor `nats://` o `tls://` (1 – 32),
  credenciales en `auth` (`Token` o `UserPassword`), `require_tls`,
  certificados raíz adicionales y un certificado de cliente para TLS mutuo,
  nombre de conexión, timeouts de conexión y de petición, límite de
  reconexiones y `client_capacity` (comandos en cola mientras la conexión
  está ocupada o caída). Se rechazan URLs con credenciales incrustadas,
  `Debug` oculta todos los secretos y nada se lee del entorno. TLS es rustls
  con `ring`. `max_reconnects` es al menos 1 o `None` (reintentar siempre);
  `Some(0)` se rechaza porque async-nats lo interpretaría como "siempre".
- `JetStreamPublisher` publica cada sobre como JSON en
  `{prefijo}.{nombre del evento}` con las cabeceras `Nats-Msg-Id` (el id del
  sobre), `Fox-Event-Name` y `Fox-Event-Version`, y espera la confirmación
  del stream (`request_timeout`). El stream descarta un id repetido dentro
  de su `duplicate_window` (2 min por defecto), así que un relay del outbox
  que vuelve a publicar una fila no la duplica; un duplicado cuenta como
  éxito.
- Los nombres de evento pasan a ser tokens del subject, así que un nombre
  con una parte vacía entre puntos (`order.`, `.order`, `order..placed`) se
  rechaza con `EventError::Invalid` antes de enviar nada.
- `Nats::ensure_stream` crea el stream sobre `{prefijo}.>` si no existe
  (almacenamiento en archivo o memoria, réplicas, `max_age`, `max_bytes`);
  un stream existente conserva su configuración. `duplicate_window` no puede
  superar `max_age` (el servidor rechaza ese stream), así que `validate` lo
  rechaza. Los streams también pueden
  gestionarse fuera de la aplicación.
- `JetStreamConsumer` crea (o reutiliza) un consumidor pull durable con
  confirmaciones explícitas, `ack_wait` (60 s) y `max_deliver` (10), lee lo
  que el servidor tiene (hasta `batch_size`), entrega cada sobre al bus con
  `deliver` y confirma solo lo que el bus manejó o envió a dead letters.
  Mientras se maneja un sobre, los que aún esperan en el lote reciben una
  confirmación de progreso cada tercio de `ack_wait`, para que otra
  instancia no los reciba entretanto. Mientras se lee un fetch no se envía
  progreso, así que `ack_wait` debe superar `max_wait` más el
  `request_timeout` de la conexión: `validate` lo comprueba frente a
  `max_wait`, y `JetStreamConsumer::new` frente al `ack_wait` real del
  consumidor, devolviendo `EventError::Invalid`.
- Un sobre que el bus rechaza (sin suscriptores, por ejemplo) recibe una
  confirmación negativa y vuelve tras `redeliver_backoff`. Si el bus se
  cierra, el resto del lote se devuelve igual. En su entrega número
  `max_deliver`, sea cual sea el motivo, va al sumidero de dead letters del
  consumidor con motivo `max_deliver` y se termina, porque el servidor no lo
  volverá a entregar. Los mensajes ilegibles se terminan con un aviso; un
  mensaje sin información de entrega de JetStream va a dead letters con
  motivo `delivery_info`.
- Un consumidor durable existente conserva su configuración y esta manda:
  su `max_deliver` decide cuándo un sobre va a dead letters (un aviso indica
  si difiere de la configuración). Un consumidor sin confirmaciones
  explícitas, o que filtra otros subjects que `filter_subject`, se rechaza
  con `EventError::Invalid`.
- Los sobres que llegaron antes de que fallara la lectura de un lote se
  entregan con normalidad y el error se devuelve cuando el lote está
  resuelto. Cada confirmación está acotada por `request_timeout`; si una
  falla, el resto del lote no se entrega ni se confirma y el servidor lo
  reentrega tras `ack_wait`. Solo los mensajes cuyo número de entregas
  conocido alcanzó `max_deliver` (que el servidor no volverá a entregar) van
  a dead letters, así que no hay duplicados. Cuando `shutdown`
  termina, `run` deja de entregar en el siguiente sobre: el resto del lote
  recibe una confirmación negativa, salvo los sobres en su última entrega,
  que aún se entregan al bus abierto. Un servidor detenido no retiene el
  cierre. La primera confirmación de progreso de un lote sale en
  cuanto se lee.
- Los mensajes que el consumidor nunca vio, por ejemplo traídos por un
  fetch que llegó a su plazo o retenidos por un proceso que murió, los
  reentrega el servidor; tras su última entrega el servidor los descarta y
  no pasan por dead letters aquí. Vigilar el aviso de JetStream
  `$JS.EVENT.ADVISORY.CONSUMER.MAX_DELIVERIES.<stream>.<durable>` (por
  ejemplo con `nats event` o un suscriptor que alerte) para detectarlos.
- `CorePublisher` publica sobre NATS core y hace flush, sin JetStream,
  dentro de `request_timeout` aunque el servidor se detenga. Es **como
  máximo una vez**: nada se almacena y los suscriptores desconectados
  pierden el evento, así que no usarlo detrás del outbox cuando los eventos
  deben sobrevivir.
- `Nats::health_check()` pide a JetStream la información de la cuenta, así
  que readiness falla si el servidor no responde o JetStream está apagado.
  `Nats::close()` drena la conexión.

La feature añade `async-nats` sin sus features por defecto (solo
`jetstream` y `ring`: sin websockets, key-value, object store ni API de
servicios) y cuatro crates que el workspace no tenía (`async-nats`,
`serde_nanos`, `serde_repr`, `tryhard`). Aún no se ofrece autenticación con
nkeys ni `.creds`: `async-nats` 0.53 la trae mediante `nkeys` 0.4 y
`curve25519-dalek` 4, que tiene un aviso abierto (RUSTSEC-2026-0620).

## Como plugin

Con la feature `plugin`, `fox_events::plugin::EventsPlugin` (`events`) ejecuta
el bus y sus tareas como un [plugin](plugin-api.md#plugins-para-los-crates-de-integración):

```rust,ignore
use fox_events::{EventBus, LogDeadLetters, outbox::{Outbox, OutboxConfig}, plugin::{EventsPlugin, EventsPluginConfig, OutboxTable}};
use fox_framework::plugins::Started;
use fox_sql::sqlx::Postgres;

let events = EventsPlugin::new(EventsPluginConfig::default(), Arc::new(LogDeadLetters))?
    .subscribe("billing", |order: OrderPlaced, _envelope| async move {
        bill(order).await?;
        Ok(())
    })?
    .relay_outbox::<Postgres>(OutboxConfig::default(), OutboxTable::Install)?;
let app = FoxFactory::create(config)?
    .plugin(SqlPlugin::<Postgres>::new(sql)?)? // `events` depends on `sql`
    .plugin(events)?
    .route(Method::POST, "/orders", |request| async move {
        let db = request.service::<Started<PgDatabase>>()?.get()?.clone();
        let outbox = request.service::<Started<Outbox<Postgres>>>()?.get()?.clone();
        // db.transaction(…): write the order and outbox.enqueue(tx, &envelope)
        Ok(text("placed"))
    })?;
```

`EventsPlugin::new` crea el bus (`EventsPluginConfig { bus, start_timeout }`),
así que los handlers leen `request.service::<EventBus>()?`. `subscribe`
comprueba los nombres al declararlos y suscribe en `start`. `relay_outbox::<D>`
depende de `sql`, proporciona `Started<Outbox<D>>` y reenvía al bus;
`consume_redis_stream` depende de `redis`. El apagado detiene el relay y los
consumidores y luego drena el bus, dentro del plazo. El plugin aún no ejecuta
NATS.

## Telemetría

Los spans usan el target `fox::events` y las convenciones de mensajería de
OpenTelemetry: `messaging.system` (`fox` para el bus en proceso y el outbox,
`redis` para streams, `nats` para NATS), `messaging.destination.name` (nombre del evento, tabla
del outbox o stream), `messaging.operation.type` (`send`, `receive`,
`process`), `messaging.operation.name`, `messaging.consumer.group.name`,
`messaging.message.id`, `messaging.batch.message_count`, `error.type` y
`otel.status_code`. Nunca se registran payloads ni mensajes de error de los
handlers.

## Tests

Los tests del bus corren en cualquier sitio. Los del outbox necesitan una base
de datos: `FOX_IT_POSTGRES=1` con `FOX_IT_POSTGRES_URL`, y `FOX_IT_MYSQL=1`
con `FOX_IT_MYSQL_URL`. Los de Redis Streams necesitan `FOX_IT_REDIS=1`
(`FOX_IT_REDIS_URL` por defecto `redis://127.0.0.1:6379`). Los de NATS
necesitan un servidor con JetStream (`-js`) y `FOX_IT_NATS=1`
(`FOX_IT_NATS_URL` por defecto `nats://127.0.0.1:4222`). La CI los ejecuta
en los jobs existentes `sql` (PostgreSQL 16, MariaDB 11, MySQL 8.4) y
`redis`; el job `redis` también arranca NATS 2.15 con JetStream.

```sh
FOX_IT_POSTGRES=1 FOX_IT_POSTGRES_URL=postgres://postgres:fox@127.0.0.1:5432/fox \
  cargo test -p fox-events --all-features --test outbox
FOX_IT_REDIS=1 cargo test -p fox-events --all-features --test redis
podman run -d --rm --name nats -p 4222:4222 docker.io/library/nats:2.15 -js
FOX_IT_NATS=1 cargo test -p fox-events --all-features --test nats
FOX_IT_REDIS=1 cargo test -p fox-events --all-features --test plugin redis
```
