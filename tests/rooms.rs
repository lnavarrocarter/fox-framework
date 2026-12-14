#![cfg(feature = "streaming")]

use fox_framework::{
    FoxFactory, Method, ServerConfig,
    streaming::{
        Message, Realtime, StreamError, StreamLimits, WebSocketOrigins,
        rooms::{
            BackplaneError, BackplaneEvent, BackplaneFuture, BackplaneMessage, Identity,
            RoomBackplane, RoomError, RoomEvent, Rooms, RoomsConfig, SlowConsumer,
        },
    },
};
use futures_util::{SinkExt, StreamExt};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::{broadcast, mpsc, oneshot},
    time::timeout,
};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

type Client = tokio_tungstenite::WebSocketStream<TcpStream>;

/// A chat endpoint: every connection joins `lobby`, text frames are
/// broadcast, and room events are written back as `kind:who:data` lines.
async fn serve(rooms: Rooms) -> (SocketAddr, oneshot::Sender<()>) {
    let realtime = Realtime::new(StreamLimits::default()).unwrap();
    let origins = Arc::new(
        WebSocketOrigins::new(Vec::<String>::new())
            .unwrap()
            .allow_non_browser_clients(true),
    );
    let app = FoxFactory::create(ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        shutdown_timeout: Duration::from_secs(2),
        ..ServerConfig::default()
    })
    .unwrap()
    .route(Method::GET, "/chat/:name", move |request| {
        let realtime = realtime.clone();
        let origins = origins.clone();
        let rooms = rooms.clone();
        async move {
            let name = request.param("name").unwrap_or("anonymous").to_owned();
            realtime.websocket(request, &origins, move |mut socket| async move {
                let mut connection = rooms
                    .connect(Identity::user(name))
                    .map_err(|_| StreamError::Limit)?;
                connection.join("lobby").map_err(|_| StreamError::Limit)?;
                socket.send(Message::text("ready")).await?;
                loop {
                    tokio::select! {
                        incoming = socket.receive() => match incoming? {
                            Some(Message::Text(text)) => {
                                connection
                                    .send("lobby", text.as_str())
                                    .await
                                    .map_err(|_| StreamError::Internal)?;
                            }
                            Some(Message::Close(_)) | None => break,
                            Some(_) => {}
                        },
                        event = connection.recv() => {
                            let line = match event {
                                Some(RoomEvent::Message { from, data, .. }) => {
                                    format!("msg:{}:{data}", from.as_deref().unwrap_or("server"))
                                }
                                Some(RoomEvent::Joined { member, .. }) => {
                                    format!("join:{}:", member.identity.user.unwrap_or_default())
                                }
                                Some(RoomEvent::Left { member, .. }) => {
                                    format!("left:{}:", member.identity.user.unwrap_or_default())
                                }
                                None => break,
                            };
                            socket.send(Message::text(line)).await?;
                        }
                    }
                }
                Ok(())
            })
        }
    })
    .unwrap();
    let server = app.bind().await.unwrap();
    let address = server.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    tokio::spawn(server.serve_until(async {
        let _ = stopped.await;
    }));
    (address, stop)
}

async fn client(address: SocketAddr, name: &str) -> Client {
    let request = format!("ws://{address}/chat/{name}")
        .into_client_request()
        .unwrap();
    let (mut socket, _) =
        tokio_tungstenite::client_async(request, TcpStream::connect(address).await.unwrap())
            .await
            .unwrap();
    assert_eq!(next_text(&mut socket).await, "ready");
    socket
}

async fn next_text(socket: &mut Client) -> String {
    loop {
        let message = timeout(Duration::from_secs(3), socket.next())
            .await
            .expect("timed out waiting for a frame")
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            return text.to_string();
        }
    }
}

#[tokio::test]
async fn two_clients_see_presence_and_each_others_messages() {
    let rooms = Rooms::new(RoomsConfig::default()).unwrap();
    let (address, stop) = serve(rooms.clone()).await;

    let mut ana = client(address, "ana").await;
    let mut ben = client(address, "ben").await;
    assert_eq!(next_text(&mut ana).await, "join:ben:");
    assert_eq!(rooms.members("lobby").len(), 2);

    ben.send(Message::text("hola")).await.unwrap();
    let line = next_text(&mut ana).await;
    assert!(
        line.starts_with("msg:") && line.ends_with(":hola"),
        "{line}"
    );

    assert_eq!(rooms.broadcast("lobby", "news").await.unwrap(), 2);
    assert_eq!(next_text(&mut ana).await, "msg:server:news");
    // Ben never receives his own "hola", so the next frame is the broadcast.
    assert_eq!(next_text(&mut ben).await, "msg:server:news");

    ben.close(None).await.unwrap();
    assert_eq!(next_text(&mut ana).await, "left:ben:");
    let mut members = rooms.members("lobby");
    for _ in 0..50 {
        if members.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        members = rooms.members("lobby");
    }
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].identity.user.as_deref(), Some("ana"));
    stop.send(()).unwrap();
}

#[tokio::test]
async fn slow_consumers_lose_messages_or_are_disconnected() {
    let config = RoomsConfig {
        queue_capacity: 2,
        ..RoomsConfig::default()
    };
    let rooms = Rooms::new(config.clone()).unwrap();
    let mut reader = rooms.connect(Identity::user("reader")).unwrap();
    let mut stalled = rooms.connect(Identity::user("stalled")).unwrap();
    reader.join("feed").unwrap();
    stalled.join("feed").unwrap();
    assert!(matches!(
        reader.recv().await,
        Some(RoomEvent::Joined { .. })
    ));
    for n in 0..5 {
        rooms.broadcast("feed", &n.to_string()).await.unwrap();
        assert!(matches!(
            reader.recv().await,
            Some(RoomEvent::Message { .. })
        ));
    }
    // The stalled queue holds two messages; the other three were dropped.
    assert_eq!(stalled.dropped(), 3);
    assert_eq!(reader.dropped(), 0);
    assert_eq!(rooms.members("feed").len(), 2);
    assert!(stalled.recv().await.is_some());

    let rooms = Rooms::new(RoomsConfig {
        slow_consumer: SlowConsumer::Disconnect,
        ..config
    })
    .unwrap();
    let mut reader = rooms.connect(Identity::user("reader")).unwrap();
    let mut stalled = rooms.connect(Identity::user("stalled")).unwrap();
    reader.join("feed").unwrap();
    stalled.join("feed").unwrap();
    assert!(matches!(
        reader.recv().await,
        Some(RoomEvent::Joined { .. })
    ));
    let mut left = Vec::new();
    for n in 0..5 {
        rooms.broadcast("feed", &n.to_string()).await.unwrap();
        loop {
            match reader.recv().await {
                Some(RoomEvent::Message { .. }) => break,
                Some(RoomEvent::Left { member, .. }) => left.push(member),
                other => panic!("unexpected {other:?}"),
            }
        }
    }
    // The remaining member is told that the slow consumer left.
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].identity.user.as_deref(), Some("stalled"));
    let members = rooms.members("feed");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].identity.user.as_deref(), Some("reader"));
    // The queued events drain, then the connection reports disconnection.
    let mut drained = 0;
    while stalled.recv().await.is_some() {
        drained += 1;
    }
    assert_eq!(drained, 2);
    assert_eq!(stalled.join("feed"), Err(RoomError::Disconnected));
    drop(reader);
    assert_eq!(rooms.connection_count(), 0);
}

#[tokio::test]
async fn limits_and_authorization_are_enforced() {
    let rooms = Rooms::with_authorization(
        RoomsConfig {
            max_connections: 2,
            max_rooms: 2,
            max_members_per_room: 1,
            max_rooms_per_connection: 1,
            max_message_bytes: 4,
            ..RoomsConfig::default()
        },
        |member, room| room != "admin" || member.identity.role.as_deref() == Some("owner"),
    )
    .unwrap();
    let a = rooms.connect(Identity::user("a")).unwrap();
    let b = rooms.connect(Identity::user("b")).unwrap();
    assert_eq!(
        rooms.connect(Identity::anonymous()).unwrap_err(),
        RoomError::Limit
    );
    assert_eq!(a.join("admin"), Err(RoomError::Forbidden));
    assert_eq!(a.join(""), Err(RoomError::InvalidRoom));
    assert_eq!(a.join("bad\nname"), Err(RoomError::InvalidRoom));
    a.join("one").unwrap();
    a.join("one").unwrap();
    assert_eq!(a.join("two"), Err(RoomError::Limit), "rooms per connection");
    assert_eq!(b.join("one"), Err(RoomError::Limit), "members per room");
    assert_eq!(b.send("one", "hi").await, Err(RoomError::NotMember));
    assert_eq!(a.send("one", "too long").await, Err(RoomError::Limit));
    assert!(a.leave("one"));
    assert!(!a.leave("one"));
    assert_eq!(rooms.room_count(), 0);

    let owner = Identity {
        user: Some("root".into()),
        role: Some("owner".into()),
    };
    drop(b);
    let root = rooms.connect(owner).unwrap();
    root.join("admin").unwrap();
}

/// A backplane shared by several registries in one process, standing in for
/// Redis pub/sub.
#[derive(Clone)]
struct MemoryBackplane {
    bus: broadcast::Sender<BackplaneMessage>,
    published: Arc<Mutex<Vec<BackplaneMessage>>>,
}

impl MemoryBackplane {
    fn new() -> Self {
        Self {
            bus: broadcast::channel(64).0,
            published: Arc::default(),
        }
    }
}

impl RoomBackplane for MemoryBackplane {
    fn publish(
        &self,
        message: BackplaneMessage,
    ) -> BackplaneFuture<'_, Result<(), BackplaneError>> {
        self.published.lock().unwrap().push(message.clone());
        let _ = self.bus.send(message);
        Box::pin(async { Ok(()) })
    }

    fn subscribe(
        &self,
    ) -> BackplaneFuture<'_, Result<mpsc::Receiver<BackplaneMessage>, BackplaneError>> {
        let mut source = self.bus.subscribe();
        Box::pin(async move {
            let (sender, receiver) = mpsc::channel(64);
            tokio::spawn(async move {
                while let Ok(message) = source.recv().await {
                    if sender.send(message).await.is_err() {
                        break;
                    }
                }
            });
            Ok(receiver)
        })
    }
}

async fn expect(connection: &mut fox_framework::streaming::rooms::RoomConnection) -> RoomEvent {
    timeout(Duration::from_secs(2), connection.recv())
        .await
        .expect("timed out waiting for a room event")
        .expect("connection closed")
}

#[tokio::test]
async fn a_backplane_fans_out_across_instances_without_echo() {
    let backplane = Arc::new(MemoryBackplane::new());
    let east = Rooms::new(RoomsConfig::default()).unwrap();
    let west = Rooms::new(RoomsConfig::default()).unwrap();
    assert_ne!(east.instance(), west.instance());
    east.attach_backplane(backplane.clone()).await.unwrap();
    west.attach_backplane(backplane.clone()).await.unwrap();
    assert_eq!(
        east.attach_backplane(backplane.clone()).await,
        Err(RoomError::Limit)
    );

    let mut ana = east.connect(Identity::user("ana")).unwrap();
    let ben = west.connect(Identity::user("ben")).unwrap();
    ana.join("lobby").unwrap();
    ben.join("lobby").unwrap();
    match expect(&mut ana).await {
        RoomEvent::Joined { member, .. } => {
            assert_eq!(member.identity.user.as_deref(), Some("ben"))
        }
        other => panic!("unexpected {other:?}"),
    }

    assert_eq!(ben.send("lobby", "from west").await.unwrap(), 0);
    match expect(&mut ana).await {
        RoomEvent::Message { from, data, .. } => {
            assert_eq!(&*data, "from west");
            assert_eq!(from.as_deref(), Some(ben.member().id.as_str()));
        }
        other => panic!("unexpected {other:?}"),
    }

    // East's own broadcast reaches Ana once: locally, not again through the
    // backplane.
    assert_eq!(east.broadcast("lobby", "local").await.unwrap(), 1);
    match expect(&mut ana).await {
        RoomEvent::Message { data, .. } => assert_eq!(&*data, "local"),
        other => panic!("unexpected {other:?}"),
    }
    drop(ben);
    match expect(&mut ana).await {
        RoomEvent::Left { member, .. } => assert_eq!(member.identity.user.as_deref(), Some("ben")),
        other => panic!("unexpected {other:?}"),
    }
    assert!(
        timeout(Duration::from_millis(200), ana.recv())
            .await
            .is_err(),
        "no duplicate events"
    );
    let published = backplane.published.lock().unwrap();
    assert!(published.iter().any(|message| matches!(
        &message.event,
        BackplaneEvent::Message { data, .. } if data == "local"
    )));
}

#[tokio::test]
async fn evicted_slow_consumers_leave_on_other_instances_too() {
    let backplane = Arc::new(MemoryBackplane::new());
    let east = Rooms::new(RoomsConfig {
        queue_capacity: 2,
        slow_consumer: SlowConsumer::Disconnect,
        ..RoomsConfig::default()
    })
    .unwrap();
    let west = Rooms::new(RoomsConfig::default()).unwrap();
    east.attach_backplane(backplane.clone()).await.unwrap();
    west.attach_backplane(backplane.clone()).await.unwrap();

    let mut watcher = west.connect(Identity::user("watcher")).unwrap();
    watcher.join("feed").unwrap();
    let stalled = east.connect(Identity::user("stalled")).unwrap();
    stalled.join("feed").unwrap();
    match expect(&mut watcher).await {
        RoomEvent::Joined { member, .. } => {
            assert_eq!(member.identity.user.as_deref(), Some("stalled"))
        }
        other => panic!("unexpected {other:?}"),
    }
    for n in 0..4 {
        east.broadcast("feed", &n.to_string()).await.unwrap();
    }
    assert!(east.members("feed").is_empty());
    // The watcher sees the messages and then the eviction as a Left event,
    // so no ghost member remains on the other instance.
    let mut left = None;
    for _ in 0..6 {
        if let RoomEvent::Left { member, .. } = expect(&mut watcher).await {
            left = Some(member);
            break;
        }
    }
    assert_eq!(left.unwrap().id, stalled.member().id);
    // Dropping the evicted connection later announces nothing twice.
    drop(stalled);
    assert!(
        timeout(Duration::from_millis(200), watcher.recv())
            .await
            .is_err()
    );
    let lefts = backplane
        .published
        .lock()
        .unwrap()
        .iter()
        .filter(|message| matches!(message.event, BackplaneEvent::Left { .. }))
        .count();
    assert_eq!(lefts, 1);
}
