//! Bounded rooms, broadcast and presence for WebSocket and SSE connections.
//!
//! A [`Rooms`] registry tracks connections ([`RoomConnection`]) and the rooms
//! they joined. Every connection owns a bounded outbound queue of
//! [`RoomEvent`]s; a slow consumer either loses messages or is disconnected,
//! as [`SlowConsumer`] decides, so one stalled peer never blocks a broadcast.
//! Joins pass an optional authorization hook, and every limit is finite.
//!
//! Rooms deliver within one process by default. To fan out across instances,
//! attach a [`RoomBackplane`] with [`Rooms::attach_backplane`]; messages and
//! presence events from other instances are delivered locally, and this
//! instance's own messages are recognised by instance id and skipped.
//!
//! ```no_run
//! use fox_framework::streaming::{
//!     Message, Realtime, StreamLimits, WebSocketOrigins,
//!     rooms::{Identity, RoomEvent, Rooms, RoomsConfig},
//! };
//!
//! # fn demo(request: fox_framework::Request) -> Result<fox_framework::Response, fox_framework::HttpError> {
//! let realtime = Realtime::new(StreamLimits::default()).unwrap();
//! let origins = WebSocketOrigins::new(["https://app.example".to_owned()]).unwrap();
//! let rooms = Rooms::new(RoomsConfig::default()).unwrap();
//! realtime.websocket(request, &origins, move |mut socket| async move {
//!     let mut connection = rooms.connect(Identity::anonymous()).map_err(|_| {
//!         fox_framework::streaming::StreamError::Limit
//!     })?;
//!     connection.join("lobby").map_err(|_| fox_framework::streaming::StreamError::Limit)?;
//!     loop {
//!         tokio::select! {
//!             incoming = socket.receive() => match incoming? {
//!                 Some(Message::Text(text)) => {
//!                     let _ = connection.send("lobby", text.as_str()).await;
//!                 }
//!                 Some(Message::Close(_)) | None => break,
//!                 Some(_) => {}
//!             },
//!             event = connection.recv() => match event {
//!                 Some(RoomEvent::Message { data, .. }) => socket.send(Message::text(&*data)).await?,
//!                 Some(_) => {}
//!                 None => break, // disconnected as a slow consumer
//!             },
//!         }
//!     }
//!     Ok(())
//! })
//! # }
//! ```

use crate::ConfigError;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fmt,
    future::Future,
    hash::{BuildHasher, Hasher},
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::mpsc;

/// `tracing` target of room events.
pub const TARGET: &str = "fox::rooms";

/// Upper bound for every count limit in [`RoomsConfig`].
pub const MAX_LIMIT: usize = 1_000_000;

/// Upper bound for [`RoomsConfig::max_message_bytes`] (1 MiB).
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// Room names are 1–128 bytes without control characters.
pub const MAX_ROOM_NAME_BYTES: usize = 128;

/// What happens when a connection's outbound queue is full.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SlowConsumer {
    /// Drop the event for that connection and count it in
    /// [`RoomConnection::dropped`]. The connection stays in its rooms.
    #[default]
    DropMessage,
    /// Remove the connection from every room and close its queue, so
    /// [`RoomConnection::recv`] returns `None` once the queue is drained.
    Disconnect,
}

/// Finite room limits. Every count must be between 1 and [`MAX_LIMIT`].
#[derive(Clone, Debug)]
pub struct RoomsConfig {
    /// Live connections in this registry.
    pub max_connections: usize,
    /// Rooms with at least one local member.
    pub max_rooms: usize,
    /// Local members of one room.
    pub max_members_per_room: usize,
    /// Rooms one connection may join.
    pub max_rooms_per_connection: usize,
    /// Events queued per connection, at most 4096.
    pub queue_capacity: usize,
    /// Largest message payload accepted by [`Rooms::broadcast`], up to
    /// [`MAX_MESSAGE_BYTES`].
    pub max_message_bytes: usize,
    /// Policy for a full outbound queue.
    pub slow_consumer: SlowConsumer,
}

impl Default for RoomsConfig {
    fn default() -> Self {
        Self {
            max_connections: 10_000,
            max_rooms: 10_000,
            max_members_per_room: 1_000,
            max_rooms_per_connection: 32,
            queue_capacity: 64,
            max_message_bytes: 64 * 1024,
            slow_consumer: SlowConsumer::DropMessage,
        }
    }
}

impl RoomsConfig {
    /// Check the documented bounds.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let counts = [
            self.max_connections,
            self.max_rooms,
            self.max_members_per_room,
            self.max_rooms_per_connection,
        ];
        if counts.iter().any(|count| !(1..=MAX_LIMIT).contains(count))
            || !(1..=4096).contains(&self.queue_capacity)
            || !(1..=MAX_MESSAGE_BYTES).contains(&self.max_message_bytes)
        {
            return Err(ConfigError("invalid finite room limits"));
        }
        Ok(())
    }
}

/// Who opened a connection, used by the authorization hook and presence.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    /// A display or login name. `None` for anonymous connections.
    pub user: Option<String>,
    /// A role label for authorization (for example `owner` or `reader`).
    pub role: Option<String>,
}

impl Identity {
    /// An anonymous connection.
    pub fn anonymous() -> Self {
        Self::default()
    }

    /// A named user without a role.
    pub fn user(name: impl Into<String>) -> Self {
        Self {
            user: Some(name.into()),
            role: None,
        }
    }
}

#[cfg(feature = "auth")]
impl From<&crate::auth::Principal> for Identity {
    /// The user name and current role of an authenticated session.
    fn from(principal: &crate::auth::Principal) -> Self {
        let user = principal.user();
        let role = serde_json::to_value(user.role)
            .ok()
            .and_then(|role| role.as_str().map(str::to_owned));
        Self {
            user: Some(user.name.clone()),
            role,
        }
    }
}

/// A connection as seen by other members: its id plus its [`Identity`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Member {
    /// Unique connection id, `<instance>-<n>`.
    pub id: String,
    /// Who opened the connection.
    pub identity: Identity,
}

/// An event delivered to a connection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RoomEvent {
    /// A message broadcast to `room`. `from` is the sending connection's id,
    /// or `None` for server broadcasts.
    Message {
        /// The room.
        room: Arc<str>,
        /// Sending connection id, if any.
        from: Option<Arc<str>>,
        /// The payload, shared between recipients.
        data: Arc<str>,
    },
    /// `member` joined `room` (never sent to the joining connection itself).
    Joined {
        /// The room.
        room: Arc<str>,
        /// The new member.
        member: Member,
    },
    /// `member` left `room` or disconnected.
    Left {
        /// The room.
        room: Arc<str>,
        /// The departed member.
        member: Member,
    },
}

/// Why a room operation was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RoomError {
    /// The room name is empty, too long or contains control characters.
    InvalidRoom,
    /// The authorization hook denied the join.
    Forbidden,
    /// A finite limit (connections, rooms, members, size) was reached.
    Limit,
    /// The connection is not a member of the room it sends to.
    NotMember,
    /// The connection was disconnected (slow consumer or registry closed).
    Disconnected,
    /// Publishing to the backplane failed; local members still received
    /// the event.
    Backplane,
}

impl fmt::Display for RoomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidRoom => "invalid room name",
            Self::Forbidden => "room join denied",
            Self::Limit => "room limit reached",
            Self::NotMember => "not a member of the room",
            Self::Disconnected => "connection disconnected",
            Self::Backplane => "room backplane publish failed",
        })
    }
}

impl Error for RoomError {}

/// A boxed future returned by [`RoomBackplane`] methods.
pub type BackplaneFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// An event crossing instances through a [`RoomBackplane`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BackplaneMessage {
    /// Id of the publishing [`Rooms`] instance, used to skip own messages.
    pub instance: String,
    /// The room.
    pub room: String,
    /// What happened.
    pub event: BackplaneEvent,
}

/// The payload of a [`BackplaneMessage`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BackplaneEvent {
    /// A broadcast message.
    Message {
        /// Sending connection id, if any.
        from: Option<String>,
        /// The payload.
        data: String,
    },
    /// A member joined on another instance.
    Joined {
        /// The member.
        member: Member,
    },
    /// A member left on another instance.
    Left {
        /// The member.
        member: Member,
    },
}

/// Why a backplane operation failed. Details stay in the adapter's logs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackplaneError;

impl fmt::Display for BackplaneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("room backplane unavailable")
    }
}

impl Error for BackplaneError {}

/// Cross-instance fan-out for [`Rooms`], for example over Redis pub/sub
/// (`fox_redis::RedisRoomBackplane`).
///
/// Delivery is at most once: a message published while an instance is
/// disconnected from the backplane is not replayed.
pub trait RoomBackplane: Send + Sync + 'static {
    /// Publish one event to every instance, including this one (which skips
    /// it by instance id).
    fn publish(&self, message: BackplaneMessage)
    -> BackplaneFuture<'_, Result<(), BackplaneError>>;

    /// Start receiving events from every instance. The receiver should stay
    /// open across transient backplane failures; it ends only when the
    /// backplane shuts down.
    fn subscribe(
        &self,
    ) -> BackplaneFuture<'_, Result<mpsc::Receiver<BackplaneMessage>, BackplaneError>>;
}

type Authorize = dyn Fn(&Member, &str) -> bool + Send + Sync;

struct Entry {
    member: Member,
    sender: mpsc::Sender<RoomEvent>,
    rooms: HashSet<Arc<str>>,
    dropped: Arc<AtomicU64>,
}

#[derive(Default)]
struct State {
    connections: HashMap<u64, Entry>,
    rooms: HashMap<Arc<str>, HashSet<u64>>,
    /// Slow consumers removed by `fan_out`, announced by `settle` once the
    /// fan-out that evicted them is over.
    evicted: Vec<(Member, Vec<Arc<str>>)>,
}

struct Inner {
    config: RoomsConfig,
    instance: String,
    next: AtomicU64,
    state: Mutex<State>,
    authorize: Option<Box<Authorize>>,
    backplane: OnceLock<Arc<dyn RoomBackplane>>,
}

/// A registry of rooms and connections. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct Rooms(Arc<Inner>);

impl fmt::Debug for Rooms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rooms")
            .field("instance", &self.0.instance)
            .field("config", &self.0.config)
            .finish_non_exhaustive()
    }
}

impl Rooms {
    /// Validate `config` and create an empty, process-local registry.
    pub fn new(config: RoomsConfig) -> Result<Self, ConfigError> {
        Self::build(config, None)
    }

    /// Like [`Rooms::new`], with a hook deciding whether a member may join a
    /// room. Denied joins return [`RoomError::Forbidden`].
    pub fn with_authorization(
        config: RoomsConfig,
        authorize: impl Fn(&Member, &str) -> bool + Send + Sync + 'static,
    ) -> Result<Self, ConfigError> {
        Self::build(config, Some(Box::new(authorize)))
    }

    fn build(config: RoomsConfig, authorize: Option<Box<Authorize>>) -> Result<Self, ConfigError> {
        config.validate()?;
        Ok(Self(Arc::new(Inner {
            config,
            instance: instance_id(),
            next: AtomicU64::new(1),
            state: Mutex::new(State::default()),
            authorize,
            backplane: OnceLock::new(),
        })))
    }

    /// This registry's instance id, attached to backplane messages.
    pub fn instance(&self) -> &str {
        &self.0.instance
    }

    /// The validated limits.
    pub fn config(&self) -> &RoomsConfig {
        &self.0.config
    }

    /// Fan events out through `backplane`: subscribe, then deliver every
    /// event from other instances to local members in a background task.
    /// Can be attached once; later calls return [`RoomError::Limit`].
    ///
    /// Needs a Tokio runtime. The task ends when the backplane's receiver
    /// ends or the last [`Rooms`] clone is dropped.
    pub async fn attach_backplane(
        &self,
        backplane: Arc<dyn RoomBackplane>,
    ) -> Result<(), RoomError> {
        if self.0.backplane.get().is_some() {
            return Err(RoomError::Limit);
        }
        let mut receiver = backplane
            .subscribe()
            .await
            .map_err(|_| RoomError::Backplane)?;
        if self.0.backplane.set(backplane).is_err() {
            return Err(RoomError::Limit);
        }
        let weak = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            while let Some(message) = receiver.recv().await {
                let Some(inner) = weak.upgrade() else { break };
                let rooms = Rooms(inner);
                if message.instance == rooms.0.instance {
                    continue;
                }
                rooms.deliver_remote(message);
            }
            tracing::debug!(target: TARGET, "room backplane receiver ended");
        });
        Ok(())
    }

    /// Register a connection. Fails with [`RoomError::Limit`] when
    /// `max_connections` are live. The connection leaves every room when
    /// dropped.
    pub fn connect(&self, identity: Identity) -> Result<RoomConnection, RoomError> {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        let member = Member {
            id: format!("{}-{id}", self.0.instance),
            identity,
        };
        let (sender, receiver) = mpsc::channel(self.0.config.queue_capacity);
        let dropped = Arc::new(AtomicU64::new(0));
        let mut state = self.lock();
        if state.connections.len() >= self.0.config.max_connections {
            return Err(RoomError::Limit);
        }
        state.connections.insert(
            id,
            Entry {
                member: member.clone(),
                sender,
                rooms: HashSet::new(),
                dropped: dropped.clone(),
            },
        );
        Ok(RoomConnection {
            rooms: self.clone(),
            id,
            member,
            receiver,
            dropped,
        })
    }

    /// Broadcast a server message to every member of `room`, here and (with
    /// a backplane) on other instances. Returns how many local members it
    /// was queued for. An unknown or empty room is not an error.
    pub async fn broadcast(&self, room: &str, data: &str) -> Result<usize, RoomError> {
        self.publish_message(room, None, data).await
    }

    /// Local members of `room`, in no particular order. Members on other
    /// instances are not listed; they announce themselves with
    /// [`RoomEvent::Joined`] events instead.
    pub fn members(&self, room: &str) -> Vec<Member> {
        let state = self.lock();
        state
            .rooms
            .get(room)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| state.connections.get(id))
                    .map(|entry| entry.member.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Rooms with at least one local member.
    pub fn room_count(&self) -> usize {
        self.lock().rooms.len()
    }

    /// Live connections in this registry.
    pub fn connection_count(&self) -> usize {
        self.lock().connections.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // A panic while holding the lock leaves the maps consistent (every
        // mutation is a single insert/remove), so recover the guard.
        self.0
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn join(&self, id: u64, room: &str) -> Result<(), RoomError> {
        valid_room(room)?;
        let member = {
            let state = self.lock();
            let entry = state.connections.get(&id).ok_or(RoomError::Disconnected)?;
            if entry.rooms.contains(room) {
                return Ok(());
            }
            entry.member.clone()
        };
        if let Some(authorize) = &self.0.authorize
            && !authorize(&member, room)
        {
            tracing::debug!(target: TARGET, "room join denied");
            return Err(RoomError::Forbidden);
        }
        let room: Arc<str> = Arc::from(room);
        {
            let mut state = self.lock();
            let config = &self.0.config;
            let rooms_now = state.rooms.len();
            let members_now = state.rooms.get(&room).map_or(0, HashSet::len);
            let entry = state
                .connections
                .get_mut(&id)
                .ok_or(RoomError::Disconnected)?;
            if entry.rooms.contains(&room) {
                return Ok(());
            }
            if entry.rooms.len() >= config.max_rooms_per_connection
                || members_now >= config.max_members_per_room
                || (members_now == 0 && rooms_now >= config.max_rooms)
            {
                return Err(RoomError::Limit);
            }
            entry.rooms.insert(room.clone());
            state.rooms.entry(room.clone()).or_default().insert(id);
            self.fan_out(
                &mut state,
                &room,
                Some(id),
                RoomEvent::Joined {
                    room: room.clone(),
                    member: member.clone(),
                },
            );
        }
        self.settle();
        self.spawn_publish(BackplaneMessage {
            instance: self.0.instance.clone(),
            room: room.to_string(),
            event: BackplaneEvent::Joined { member },
        });
        Ok(())
    }

    fn leave(&self, id: u64, room: &str) -> bool {
        let member = {
            let mut state = self.lock();
            let Some(entry) = state.connections.get_mut(&id) else {
                return false;
            };
            if !entry.rooms.remove(room) {
                return false;
            }
            let member = entry.member.clone();
            let room = Self::detach(&mut state, id, room);
            self.fan_out(
                &mut state,
                &room,
                None,
                RoomEvent::Left {
                    room: room.clone(),
                    member: member.clone(),
                },
            );
            member
        };
        self.settle();
        self.spawn_publish(BackplaneMessage {
            instance: self.0.instance.clone(),
            room: room.to_owned(),
            event: BackplaneEvent::Left { member },
        });
        true
    }

    /// Remove `id` from the room's member set (dropping the room when it is
    /// empty) and return the shared room name.
    fn detach(state: &mut State, id: u64, room: &str) -> Arc<str> {
        let shared = state
            .rooms
            .get_key_value(room)
            .map(|(name, _)| name.clone())
            .unwrap_or_else(|| Arc::from(room));
        if let Some(members) = state.rooms.get_mut(room) {
            members.remove(&id);
            if members.is_empty() {
                state.rooms.remove(room);
            }
        }
        shared
    }

    /// Remove a connection and announce its departure from every room.
    fn disconnect(&self, id: u64) {
        let departed = {
            let mut state = self.lock();
            let Some(entry) = state.connections.remove(&id) else {
                return;
            };
            let mut departed = Vec::new();
            for room in entry.rooms {
                let room = Self::detach(&mut state, id, &room);
                self.fan_out(
                    &mut state,
                    &room,
                    None,
                    RoomEvent::Left {
                        room: room.clone(),
                        member: entry.member.clone(),
                    },
                );
                departed.push(room);
            }
            (entry.member, departed)
        };
        let (member, rooms) = departed;
        self.settle();
        for room in rooms {
            self.spawn_publish(BackplaneMessage {
                instance: self.0.instance.clone(),
                room: room.to_string(),
                event: BackplaneEvent::Left {
                    member: member.clone(),
                },
            });
        }
    }

    async fn publish_message(
        &self,
        room: &str,
        from: Option<(u64, &str)>,
        data: &str,
    ) -> Result<usize, RoomError> {
        valid_room(room)?;
        if data.len() > self.0.config.max_message_bytes {
            return Err(RoomError::Limit);
        }
        let shared_room: Arc<str> = Arc::from(room);
        let delivered = {
            let mut state = self.lock();
            if let Some((id, _)) = from {
                let entry = state.connections.get(&id).ok_or(RoomError::Disconnected)?;
                if !entry.rooms.contains(room) {
                    return Err(RoomError::NotMember);
                }
            }
            self.fan_out(
                &mut state,
                &shared_room,
                from.map(|(id, _)| id),
                RoomEvent::Message {
                    room: shared_room.clone(),
                    from: from.map(|(_, member)| Arc::from(member)),
                    data: Arc::from(data),
                },
            )
        };
        self.settle();
        if let Some(backplane) = self.0.backplane.get() {
            backplane
                .publish(BackplaneMessage {
                    instance: self.0.instance.clone(),
                    room: room.to_owned(),
                    event: BackplaneEvent::Message {
                        from: from.map(|(_, member)| member.to_owned()),
                        data: data.to_owned(),
                    },
                })
                .await
                .map_err(|_| RoomError::Backplane)?;
        }
        Ok(delivered)
    }

    fn deliver_remote(&self, message: BackplaneMessage) {
        if valid_room(&message.room).is_err() {
            return;
        }
        let room: Arc<str> = Arc::from(message.room.as_str());
        let event = match message.event {
            BackplaneEvent::Message { from, data } => {
                if data.len() > self.0.config.max_message_bytes {
                    tracing::warn!(target: TARGET, "dropped an oversized backplane message");
                    return;
                }
                RoomEvent::Message {
                    room: room.clone(),
                    from: from.map(Arc::from),
                    data: Arc::from(data),
                }
            }
            BackplaneEvent::Joined { member } => RoomEvent::Joined {
                room: room.clone(),
                member,
            },
            BackplaneEvent::Left { member } => RoomEvent::Left {
                room: room.clone(),
                member,
            },
        };
        {
            let mut state = self.lock();
            self.fan_out(&mut state, &room, None, event);
        }
        self.settle();
    }

    /// Announce slow consumers that `fan_out` disconnected: a `Left` event
    /// to the remaining local members of each of their rooms (which may in
    /// turn evict further slow consumers, handled by the next round) and a
    /// `Left` on the backplane, so other instances drop the member too.
    fn settle(&self) {
        loop {
            let evicted = std::mem::take(&mut self.lock().evicted);
            if evicted.is_empty() {
                return;
            }
            {
                let mut state = self.lock();
                for (member, rooms) in &evicted {
                    for room in rooms {
                        self.fan_out(
                            &mut state,
                            room,
                            None,
                            RoomEvent::Left {
                                room: room.clone(),
                                member: member.clone(),
                            },
                        );
                    }
                }
            }
            for (member, rooms) in evicted {
                for room in rooms {
                    self.spawn_publish(BackplaneMessage {
                        instance: self.0.instance.clone(),
                        room: room.to_string(),
                        event: BackplaneEvent::Left {
                            member: member.clone(),
                        },
                    });
                }
            }
        }
    }

    /// Queue `event` for every local member of `room` except `skip`, applying
    /// the slow-consumer policy. Returns how many members it was queued for.
    fn fan_out(&self, state: &mut State, room: &str, skip: Option<u64>, event: RoomEvent) -> usize {
        let Some(members) = state.rooms.get(room) else {
            return 0;
        };
        let mut delivered = 0;
        let mut slow = Vec::new();
        for id in members {
            if Some(*id) == skip {
                continue;
            }
            let Some(entry) = state.connections.get(id) else {
                continue;
            };
            match entry.sender.try_send(event.clone()) {
                Ok(()) => delivered += 1,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    entry.dropped.fetch_add(1, Ordering::Relaxed);
                    if self.0.config.slow_consumer == SlowConsumer::Disconnect {
                        slow.push(*id);
                    }
                }
                Err(mpsc::error::TrySendError::Closed(_)) => slow.push(*id),
            }
        }
        for id in slow {
            // Drop the entry (and its sender) so the connection's receiver
            // ends. Its Left events are sent by `settle` after this fan-out,
            // locally and on the backplane.
            if let Some(entry) = state.connections.remove(&id) {
                tracing::warn!(target: TARGET, "disconnected a slow room consumer");
                let rooms = entry
                    .rooms
                    .iter()
                    .map(|room| Self::detach(state, id, room))
                    .collect();
                state.evicted.push((entry.member, rooms));
            }
        }
        delivered
    }

    fn spawn_publish(&self, message: BackplaneMessage) {
        let Some(backplane) = self.0.backplane.get().cloned() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            if backplane.publish(message).await.is_err() {
                tracing::warn!(target: TARGET, "room presence publish failed");
            }
        });
    }
}

/// One registered connection: its queue of [`RoomEvent`]s and its rooms.
/// Dropping it leaves every room.
pub struct RoomConnection {
    rooms: Rooms,
    id: u64,
    member: Member,
    receiver: mpsc::Receiver<RoomEvent>,
    dropped: Arc<AtomicU64>,
}

impl fmt::Debug for RoomConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoomConnection")
            .field("member", &self.member)
            .field("dropped", &self.dropped())
            .finish_non_exhaustive()
    }
}

impl RoomConnection {
    /// This connection as other members see it.
    pub fn member(&self) -> &Member {
        &self.member
    }

    /// Join `room`, subject to the authorization hook and limits. Other
    /// members receive [`RoomEvent::Joined`]. Joining twice is a no-op.
    pub fn join(&self, room: &str) -> Result<(), RoomError> {
        self.rooms.join(self.id, room)
    }

    /// Leave `room`. Returns whether this connection was a member.
    pub fn leave(&self, room: &str) -> bool {
        self.rooms.leave(self.id, room)
    }

    /// Broadcast `data` to the other members of `room` (and, with a
    /// backplane, other instances). The sender must be a member and does not
    /// receive its own message. Returns how many local members it was queued
    /// for.
    pub async fn send(&self, room: &str, data: &str) -> Result<usize, RoomError> {
        self.rooms
            .publish_message(room, Some((self.id, &self.member.id)), data)
            .await
    }

    /// The next event, or `None` once the connection was disconnected (as a
    /// slow consumer) and its queue is drained. Cancel-safe.
    pub async fn recv(&mut self) -> Option<RoomEvent> {
        self.receiver.recv().await
    }

    /// Events dropped because this connection's queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl Drop for RoomConnection {
    fn drop(&mut self) {
        self.rooms.disconnect(self.id);
    }
}

fn valid_room(room: &str) -> Result<(), RoomError> {
    if room.is_empty() || room.len() > MAX_ROOM_NAME_BYTES || room.chars().any(char::is_control) {
        Err(RoomError::InvalidRoom)
    } else {
        Ok(())
    }
}

/// A per-process random id (not cryptographic) that distinguishes
/// instances on a shared backplane.
fn instance_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos()),
    );
    hasher.write_u32(std::process::id());
    format!("{:016x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_validated() {
        assert!(RoomsConfig::default().validate().is_ok());
        for config in [
            RoomsConfig {
                max_connections: 0,
                ..RoomsConfig::default()
            },
            RoomsConfig {
                queue_capacity: 5000,
                ..RoomsConfig::default()
            },
            RoomsConfig {
                max_message_bytes: MAX_MESSAGE_BYTES + 1,
                ..RoomsConfig::default()
            },
        ] {
            assert!(config.validate().is_err());
        }
    }

    #[test]
    fn instance_ids_differ() {
        assert_ne!(instance_id(), instance_id());
    }
}
