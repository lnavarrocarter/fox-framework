use fox_framework::{
    FoxFactory, Method, ServerConfig,
    streaming::{Message, Realtime, SseEvent, StreamLimits, WebSocketOrigins},
};
use std::{sync::Arc, time::Duration};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let realtime = Realtime::new(StreamLimits::default())?;
    let origins = Arc::new(WebSocketOrigins::new(vec!["http://127.0.0.1:3000".into()])?);
    let events = realtime.clone();
    let app = FoxFactory::create(ServerConfig::default())?
        .route(Method::GET, "/events", move |_| {
            let realtime = events.clone();
            async move {
                let (response, sender) = realtime.sse()?;
                tokio::spawn(async move {
                    for sequence in 0..5 {
                        let event = SseEvent::json(&serde_json::json!({ "sequence": sequence }));
                        let result = match event {
                            Ok(event) => sender.send(event).await,
                            Err(error) => Err(error),
                        };
                        if let Err(error) = result {
                            eprintln!("event producer ended: {error}");
                            return;
                        }
                        tokio::select! {
                            _ = sender.closed() => return,
                            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                        }
                    }
                });
                Ok(response)
            }
        })?
        .route(Method::GET, "/socket", move |request| {
            let realtime = realtime.clone();
            let origins = origins.clone();
            async move {
                realtime.websocket(request, &origins, |mut socket| async move {
                    while let Some(message) = socket.receive().await? {
                        match message {
                            Message::Text(_) | Message::Binary(_) => socket.send(message).await?,
                            Message::Close(_) => {
                                socket.close().await?;
                                break;
                            }
                            _ => {}
                        }
                    }
                    Ok(())
                })
            }
        })?;
    let server = app.bind().await?;
    println!("Realtime example at http://{}", server.local_addr()?);
    server
        .serve_until(async {
            if let Err(error) = tokio::signal::ctrl_c().await {
                eprintln!("shutdown signal failed: {error}");
            }
        })
        .await?;
    Ok(())
}
