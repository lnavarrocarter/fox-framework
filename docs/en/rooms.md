# Rooms, broadcast and presence over sockets

[Guide](index.md) | [Español](../es/rooms.md)

**Status:** available in the core `streaming` feature (no new dependencies),
with a Redis backplane in `fox-redis` (feature `rooms`). Tracked in
[#114](https://github.com/lnavarrocarter/fox-framework/issues/114).

`fox_framework::streaming::rooms` adds rooms on top of the bounded
[SSE and WebSocket transports](realtime.md): connections join and leave
named rooms, messages are broadcast to every member, and members see who
joins and leaves. Every queue and count is finite.

## A chat endpoint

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

`RoomConnection::send` reaches the other members; the sender never receives
its own message. `Rooms::broadcast` sends a server message (`from: None`) to
every member. Dropping the connection leaves every room and announces
`RoomEvent::Left`. With SSE, read `connection.recv()` and write each event
with `SseSender::send`.

## Limits and slow consumers

| `RoomsConfig` field | Default | Bounds |
| --- | --- | --- |
| `max_connections` | 10,000 | 1 – 1,000,000 |
| `max_rooms` | 10,000 | 1 – 1,000,000 (rooms with a local member) |
| `max_members_per_room` | 1,000 | 1 – 1,000,000 |
| `max_rooms_per_connection` | 32 | 1 – 1,000,000 |
| `queue_capacity` | 64 | 1 – 4,096 events per connection |
| `max_message_bytes` | 64 KiB | 1 B – 1 MiB |
| `slow_consumer` | `DropMessage` | `DropMessage` or `Disconnect` |

Broadcasting never waits for a reader. When a connection's queue is full,
`DropMessage` discards the event for that connection and counts it in
`RoomConnection::dropped`; `Disconnect` removes the connection from every
room and closes its queue, so `recv` returns `None` after the queued events
and the handler can close the socket. Room names are 1–128 bytes without
control characters. Limits answer `RoomError::Limit`.

## Authorization

`Rooms::with_authorization` takes a hook called on every join with the
member (connection id plus `Identity`) and the room; `false` answers
`RoomError::Forbidden`. With the `auth` feature, `Identity::from(&principal)`
carries the session's user name and role:

```rust
use fox_framework::streaming::rooms::{Identity, Rooms, RoomsConfig};

let rooms = Rooms::with_authorization(RoomsConfig::default(), |member, room| {
    !room.starts_with("staff:") || member.identity.role.as_deref() == Some("owner")
})?;
// In the handler, after `auth.authenticate(&request)?`:
let connection = rooms.connect(Identity::from(&principal))?;
```

## Presence

`Rooms::members(room)` lists the room's local members. Other members receive
`RoomEvent::Joined` when someone joins (not the joiner itself) and
`RoomEvent::Left` when someone leaves or disconnects. A connection
disconnected as a slow consumer leaves `members` immediately; right after the
broadcast that evicted it, the remaining members (local and, through the
backplane, on other instances) receive its `RoomEvent::Left`. Those events go
through the same queues and policy, so an eviction can evict another slow
consumer in turn, never a reader that keeps up.

## Several instances: the backplane

A `RoomBackplane` carries broadcasts and presence events between processes.
Without one, rooms are process-local. `fox-redis` (feature `rooms`) provides
`RedisRoomBackplane` over one pub/sub channel:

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

- Every `Rooms` has a random instance id, attached to what it publishes; it
  skips its own messages when they come back, so nobody sees a message twice.
- Unlike `Redis::subscribe`, the backplane's subscription survives connection
  drops: it resubscribes with exponential backoff and full jitter (100 ms up
  to 10 s, `with_backoff` to change) until the client is closed.
- Delivery across instances is at most once: messages published during a
  disconnection are lost, and `members` lists only local members; remote
  members are known through their `Joined`/`Left` events.
- Remote events go through the same per-connection queues and slow-consumer
  policy. A failed backplane publish returns `RoomError::Backplane` after
  local members already received the message.

Implement `RoomBackplane` (two boxed-future methods, `publish` and
`subscribe`) for another broker.

## Observability

Room events are logged under the `fox::rooms` target (denied joins, slow
consumers disconnected, backplane failures) without payloads or room names.
The Redis backplane logs resubscriptions under `fox::redis`.
