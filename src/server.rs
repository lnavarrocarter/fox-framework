use crate::{App, Bytes, Response, StatusCode, text};
use http::{HeaderValue, header};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::{
    body::{Body, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{convert::Infallible, future::Future, io, net::SocketAddr, pin::Pin, sync::Arc};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, mpsc, watch},
    task::JoinSet,
    time::timeout,
};

pub(crate) type UpgradeTask = Pin<Box<dyn Future<Output = ()> + Send>>;

#[derive(Clone)]
struct Transport {
    #[cfg(feature = "streaming")]
    lifecycle: crate::streaming::Lifecycle,
}

#[cfg(feature = "streaming")]
type TransportResponse = http::Response<crate::streaming::WireBody>;
#[cfg(not(feature = "streaming"))]
type TransportResponse = Response;

/// A bound server. Readiness means `App::bind` has succeeded.
pub struct Server {
    pub(crate) listener: TcpListener,
    pub(crate) app: Arc<App>,
}

impl Server {
    /// Return the actual bound address, including an OS-assigned port.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Accept HTTP/1.1 connections until `shutdown` resolves, then stop accepting,
    /// gracefully drain connections and enforce the configured shutdown deadline.
    ///
    /// Accept errors, connection-task panics and drain timeouts are returned.
    /// Malformed/disconnected individual clients are logged without stopping
    /// other connections.
    pub async fn serve_until<F: Future<Output = ()>>(self, shutdown: F) -> io::Result<()> {
        let slots = Arc::new(Semaphore::new(self.app.config.max_connections));
        let (stop, _) = watch::channel(false);
        let (_upgrades, mut upgrades) =
            mpsc::channel::<UpgradeTask>(self.app.config.max_connections);
        let mut tasks = JoinSet::new();
        tokio::pin!(shutdown);
        let result = loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => break Ok(()),
                result = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(Err(error)) = result {
                        break Err(io::Error::other(error));
                    }
                }
                Some(upgrade) = upgrades.recv() => {
                    tasks.spawn(upgrade);
                }
                accepted = self.listener.accept() => {
                    let (stream, peer) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => break Err(error),
                    };
                    let Ok(slot) = slots.clone().try_acquire_owned() else {
                        if let Some(observer) = &self.app.observability {
                            observer.connection_rejected();
                        }
                        tracing::warn!(%peer, "connection limit reached; closing client");
                        continue;
                    };
                    let app = self.app.clone();
                    let mut stopping = stop.subscribe();
                    #[cfg(feature = "streaming")]
                    let (expiry, expired) = watch::channel(None);
                    let transport = Transport {
                        #[cfg(feature = "streaming")]
                        lifecycle: crate::streaming::Lifecycle {
                            stop: stop.subscribe(),
                            upgrades: _upgrades.clone(),
                            expiry,
                        },
                    };
                    tasks.spawn(async move {
                        let _slot = slot;
                        #[cfg(feature = "streaming")]
                        let _lifetime = crate::streaming::ConnectionLifetime(transport.lifecycle.expiry.clone());
                        let mut builder = http1::Builder::new();
                        builder.timer(TokioTimer::new()).header_read_timeout(app.config.request_timeout);
                        let observer = app.observability.clone();
                        let service = service_fn(move |request| handle(app.clone(), request, peer, transport.clone()));
                        let connection = builder.serve_connection(TokioIo::new(stream), service);
                        #[cfg(feature = "streaming")]
                        let connection = connection.with_upgrades();
                        tokio::pin!(connection);
                        #[cfg(feature = "streaming")]
                        let deadline = crate::streaming::connection_expired(expired);
                        #[cfg(not(feature = "streaming"))]
                        let deadline = std::future::pending::<()>();
                        tokio::pin!(deadline);
                        let mut draining = false;
                        loop {
                            tokio::select! {
                                result = &mut connection => {
                                    if let Err(error) = result {
                                        if let Some(observer) = &observer {
                                            observer.transport_error();
                                        }
                                        tracing::warn!(%peer, %error, "HTTP connection ended with an error");
                                    }
                                    break;
                                }
                                _ = stopping.changed(), if !draining => {
                                    connection.as_mut().graceful_shutdown();
                                    draining = true;
                                }
                                _ = &mut deadline => {
                                    tracing::warn!("SSE connection lifetime exceeded; closing stalled transport");
                                    break;
                                }
                            }
                        }
                    });
                }
            }
        };
        drop(self.listener);
        stop.send_replace(true);
        upgrades.close();
        while let Ok(upgrade) = upgrades.try_recv() {
            tasks.spawn(upgrade);
        }
        let drained = timeout(self.app.config.shutdown_timeout, async {
            while let Some(result) = tasks.join_next().await {
                result.map_err(io::Error::other)?;
            }
            Ok::<_, io::Error>(())
        })
        .await;
        match drained {
            Ok(drain_result) => {
                result?;
                drain_result
            }
            Err(_) => {
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                result?;
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "connection drain deadline exceeded",
                ))
            }
        }
    }
}

async fn handle(
    app: Arc<App>,
    mut request: http::Request<Incoming>,
    peer: SocketAddr,
    transport: Transport,
) -> Result<TransportResponse, Infallible> {
    let head = request.method() == http::Method::HEAD;
    #[cfg(feature = "streaming")]
    request.extensions_mut().insert(transport.lifecycle.clone());
    let observation = if let Some(observer) = &app.observability {
        let pattern = crate::router::pattern(&app.routes, request.method(), request.uri().path());
        let observation = match observer.begin(request.method(), pattern) {
            Ok(observation) => observation,
            Err(error) => return Ok(finish_response(error.into_response(), head, &transport)),
        };
        request
            .extensions_mut()
            .insert(observation.metadata(pattern));
        Some(observation)
    } else {
        None
    };
    let response = match timeout(app.config.request_timeout, process(&app, request, peer)).await {
        Ok(response) => response,
        Err(_) => {
            tracing::warn!(%peer, "request deadline exceeded");
            closing_response(StatusCode::REQUEST_TIMEOUT)
        }
    };
    let mut response = finish_response(response, head, &transport);
    if let Some(observation) = observation {
        let id = observation.finish(response.status().as_u16());
        response.headers_mut().insert(
            http::HeaderName::from_static("x-request-id"),
            HeaderValue::from_str(&id).expect("generated identifier is a valid header"),
        );
    }
    Ok(response)
}

fn finish_response(
    mut response: Response,
    head: bool,
    _transport: &Transport,
) -> TransportResponse {
    #[cfg(feature = "streaming")]
    let stream = crate::streaming::is_event_stream(&response);
    #[cfg(not(feature = "streaming"))]
    let stream = false;
    if head {
        if stream {
            response.headers_mut().remove(header::CONTENT_LENGTH);
            response.headers_mut().remove(header::TRANSFER_ENCODING);
        } else if !response.headers().contains_key(header::CONTENT_LENGTH)
            && let Some(length) = response.body().size_hint().exact()
        {
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        }
        *response.body_mut() = Full::new(Bytes::new());
    }
    #[cfg(feature = "streaming")]
    {
        crate::streaming::into_wire(
            response,
            head,
            _transport.lifecycle.stop.clone(),
            _transport.lifecycle.expiry.clone(),
        )
    }
    #[cfg(not(feature = "streaming"))]
    response
}

async fn process(app: &App, request: http::Request<Incoming>, peer: SocketAddr) -> Response {
    let (parts, body) = request.into_parts();
    let body = match Limited::new(body, app.config.max_body_bytes)
        .collect()
        .await
    {
        Ok(body) => body.to_bytes(),
        Err(error) => {
            if error.downcast_ref::<LengthLimitError>().is_some() {
                tracing::warn!(%peer, "request body limit exceeded");
                return closing_response(StatusCode::PAYLOAD_TOO_LARGE);
            }
            tracing::warn!(%peer, %error, "failed to read request body");
            return closing_response(StatusCode::BAD_REQUEST);
        }
    };
    match app
        .dispatch(http::Request::from_parts(parts, body), peer)
        .await
    {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

fn closing_response(status: StatusCode) -> Response {
    let mut response = text(status.canonical_reason().unwrap_or("Request rejected"));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}
