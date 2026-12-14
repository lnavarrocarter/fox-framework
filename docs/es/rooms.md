# Salas, difusión y presencia sobre sockets

[Guía](index.md) | [English](../en/rooms.md)

**Estado:** disponible en la feature `streaming` del núcleo (sin dependencias
nuevas), con un backplane Redis en `fox-redis` (feature `rooms`). Seguimiento
en [#114](https://github.com/lnavarrocarter/fox-framework/issues/114).

`fox_framework::streaming::rooms` añade salas sobre los
[transportes SSE y WebSocket acotados](realtime.md): las conexiones entran y
salen de salas con nombre, los mensajes se difunden a todos los miembros y los
miembros ven quién entra y quién sale. Toda cola y todo conteo es finito.

## Un endpoint de chat

```rust
use fox_framework::streaming::{
    Message, Realtime, StreamError, StreamLimits, WebSocketOrigins,
    rooms::{Identity, RoomEvent, Rooms, RoomsConfig},
};

let realtime = Realtime::new(StreamLimits::default())?;
let origins = WebSocketOrigins::new(["https://app.example".to_owned()])?;
let rooms = Rooms::new(RoomsConfig::default())?;

// Inside a GET route handler:
realtime.websocket(request, &origins, move |mut socket| async move {
    let mut connection = rooms
        .connect(Identity::user("ana"))
        .map_err(|_| StreamError::Limit)?;
    connection.join("lobby").map_err(|_| StreamError::Limit)?;
    loop {
        tokio::select! {
            incoming = socket.receive() => match incoming? {
                Some(Message::Text(text)) => {
                    let _ = connection.send("lobby", text.as_str()).await;
                }
                Some(Message::Close(_)) | None => break,
                Some(_) => {}
            },
            event = connection.recv() => match event {
                Some(RoomEvent::Message { data, .. }) => {
                    socket.send(Message::text(&*data)).await?
                }
                Some(RoomEvent::Joined { member, .. } | RoomEvent::Left { member, .. }) => {
                    socket.send(Message::text(format!("presence:{}", member.id))).await?
                }
                None => break, // disconnected as a slow consumer
            },
        }
    }
    Ok(())
})
```

`RoomConnection::send` llega a los demás miembros; quien envía nunca recibe
su propio mensaje. `Rooms::broadcast` envía un mensaje del servidor
(`from: None`) a todos los miembros. Soltar la conexión la saca de todas las
salas y anuncia `RoomEvent::Left`. Con SSE, leer `connection.recv()` y
escribir cada evento con `SseSender::send`.

## Límites y consumidores lentos

| Campo de `RoomsConfig` | Por defecto | Límites |
| --- | --- | --- |
| `max_connections` | 10.000 | 1 – 1.000.000 |
| `max_rooms` | 10.000 | 1 – 1.000.000 (salas con un miembro local) |
| `max_members_per_room` | 1.000 | 1 – 1.000.000 |
| `max_rooms_per_connection` | 32 | 1 – 1.000.000 |
| `queue_capacity` | 64 | 1 – 4.096 eventos por conexión |
| `max_message_bytes` | 64 KiB | 1 B – 1 MiB |
| `slow_consumer` | `DropMessage` | `DropMessage` o `Disconnect` |

Difundir nunca espera a un lector. Cuando la cola de una conexión está llena,
`DropMessage` descarta el evento para esa conexión y lo cuenta en
`RoomConnection::dropped`; `Disconnect` saca la conexión de todas las salas y
cierra su cola, así `recv` devuelve `None` tras los eventos encolados y el
handler puede cerrar el socket. Los nombres de sala tienen 1–128 bytes sin
caracteres de control. Los límites responden `RoomError::Limit`.

## Autorización

`Rooms::with_authorization` recibe un hook que se llama en cada entrada con
el miembro (id de conexión más `Identity`) y la sala; `false` responde
`RoomError::Forbidden`. Con la feature `auth`, `Identity::from(&principal)`
lleva el nombre y el rol del usuario de la sesión:

```rust
use fox_framework::streaming::rooms::{Identity, Rooms, RoomsConfig};

let rooms = Rooms::with_authorization(RoomsConfig::default(), |member, room| {
    !room.starts_with("staff:") || member.identity.role.as_deref() == Some("owner")
})?;
// In the handler, after `auth.authenticate(&request)?`:
let connection = rooms.connect(Identity::from(&principal))?;
```

## Presencia

`Rooms::members(room)` lista los miembros locales de la sala. Los demás
miembros reciben `RoomEvent::Joined` cuando alguien entra (no quien entra) y
`RoomEvent::Left` cuando alguien sale o se desconecta. Una conexión
desconectada por lenta sale de `members` al instante; justo después de la
difusión que la expulsó, los miembros restantes (locales y, mediante el
backplane, de otras instancias) reciben su `RoomEvent::Left`. Esos eventos
pasan por las mismas colas y la misma política, así que una expulsión puede
expulsar a otro consumidor lento, nunca a un lector que va al día.

## Varias instancias: el backplane

Un `RoomBackplane` lleva difusiones y eventos de presencia entre procesos.
Sin él, las salas son locales al proceso. `fox-redis` (feature `rooms`) ofrece
`RedisRoomBackplane` sobre un canal pub/sub:

```rust
use fox_framework::streaming::rooms::{Rooms, RoomsConfig};
use fox_redis::{Redis, RedisConfig, RedisRoomBackplane};
use std::sync::Arc;

let redis = Redis::connect(RedisConfig::new("redis://127.0.0.1:6379", "app:")).await?;
let rooms = Rooms::new(RoomsConfig::default())?;
rooms
    .attach_backplane(Arc::new(RedisRoomBackplane::new(redis, "rooms")?))
    .await?;
```

- Cada `Rooms` tiene un id de instancia aleatorio que adjunta a lo que
  publica; ignora sus propios mensajes cuando vuelven, así nadie ve un mensaje
  dos veces.
- A diferencia de `Redis::subscribe`, la suscripción del backplane sobrevive a
  caídas de conexión: se vuelve a suscribir con backoff exponencial y jitter
  completo (100 ms hasta 10 s, cambiable con `with_backoff`) hasta que se
  cierra el cliente.
- La entrega entre instancias es como máximo una vez: los mensajes publicados
  durante una desconexión se pierden, y `members` lista solo miembros locales;
  los remotos se conocen por sus eventos `Joined`/`Left`.
- Los eventos remotos pasan por las mismas colas por conexión y la misma
  política de consumidor lento. Un fallo al publicar en el backplane devuelve
  `RoomError::Backplane` cuando los miembros locales ya recibieron el mensaje.

Implementar `RoomBackplane` (dos métodos con futuros en caja, `publish` y
`subscribe`) para otro broker.

## Observabilidad

Los eventos de salas se registran bajo el target `fox::rooms` (entradas
denegadas, consumidores lentos desconectados, fallos del backplane) sin
payloads ni nombres de sala. El backplane Redis registra las
resuscripciones bajo `fox::redis`.
