use crate::{
    ConfigError, HttpError, Method, Request, Response, RouteError, Server,
    middleware::{Handler, Middleware, Next},
    router::{self, Route},
};
use std::{future::Future, io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::net::TcpListener;

/// Server limits and the address actually passed to `TcpListener::bind`.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// Bind address. Port zero requests an OS-assigned port.
    pub listen_addr: SocketAddr,
    /// Maximum buffered request bytes. Defaults to 1 MiB.
    pub max_body_bytes: usize,
    /// Deadline for reading headers and, separately, body plus handler execution.
    pub request_timeout: Duration,
    /// Maximum time one response write may stay blocked because the client
    /// stopped reading. The connection is then closed and its slot released.
    /// Progress resets the deadline, so long streams keep working.
    pub write_timeout: Duration,
    /// Maximum time to drain existing connections on shutdown.
    pub shutdown_timeout: Duration,
    /// Maximum number of concurrently accepted connections.
    pub max_connections: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 3000)),
            max_body_bytes: 1024 * 1024,
            request_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(30),
            shutdown_timeout: Duration::from_secs(10),
            max_connections: 1024,
        }
    }
}

/// Factory for independent application instances; no global singleton.
pub struct FoxFactory;

impl FoxFactory {
    /// Validate configuration and create a new app without binding any sockets.
    pub fn create(config: ServerConfig) -> Result<App, ConfigError> {
        if config.max_body_bytes == 0 || config.max_body_bytes > isize::MAX as usize {
            return Err(ConfigError(
                "max_body_bytes must be between 1 and isize::MAX",
            ));
        }
        if config.request_timeout.is_zero()
            || config.write_timeout.is_zero()
            || config.shutdown_timeout.is_zero()
        {
            return Err(ConfigError(
                "request, write and shutdown timeouts must be positive",
            ));
        }
        let now = std::time::Instant::now();
        if now.checked_add(config.request_timeout).is_none()
            || now.checked_add(config.write_timeout).is_none()
            || now.checked_add(config.shutdown_timeout).is_none()
        {
            return Err(ConfigError("timeouts exceed the supported clock range"));
        }
        if config.max_connections == 0
            || config.max_connections > tokio::sync::Semaphore::MAX_PERMITS
        {
            return Err(ConfigError(
                "max_connections is outside the supported range",
            ));
        }
        Ok(App {
            config,
            routes: Vec::new(),
            middleware: Vec::new(),
            middleware_info: Vec::new(),
            observability: None,
            custom_telemetry: false,
            openapi_path: None,
            #[cfg(feature = "health")]
            health: None,
            telemetry: Arc::new(crate::telemetry::Conventions),
            #[cfg(feature = "plugins")]
            plugins: Default::default(),
        })
    }
}

/// An owned application builder with a Fox router and middleware pipeline.
pub struct App {
    pub(crate) config: ServerConfig,
    pub(crate) routes: Vec<Route>,
    pub(crate) middleware: Vec<Middleware>,
    /// Parallel to `middleware`: what `App::describe` reports for each one.
    pub(crate) middleware_info: Vec<crate::inspect::MiddlewareDescription>,
    pub(crate) observability: Option<crate::observe::Observability>,
    /// Whether `App::telemetry` (or a plugin) replaced the default hook.
    pub(crate) custom_telemetry: bool,
    /// Where `JsonApi::mount_with_openapi` serves the OpenAPI document.
    pub(crate) openapi_path: Option<String>,
    #[cfg(feature = "health")]
    pub(crate) health: Option<Arc<crate::health::HealthState>>,
    pub(crate) telemetry: Arc<dyn crate::telemetry::Telemetry>,
    #[cfg(feature = "plugins")]
    pub(crate) plugins: crate::plugins::Registry,
}

impl App {
    /// Enable bounded transport observations, including failures before middleware.
    pub fn observability(mut self, observer: crate::observe::Observability) -> Self {
        self.observability = Some(observer);
        self
    }

    #[cfg(feature = "health")]
    fn health_state(&mut self) -> Arc<crate::health::HealthState> {
        self.health.get_or_insert_with(Default::default).clone()
    }

    /// Register a readiness check. Names must be unique; see
    /// [`HealthCheck::name`](crate::health::HealthCheck::name). Checks may be
    /// added before or after [`App::health_endpoints`].
    #[cfg(feature = "health")]
    pub fn health_check(
        mut self,
        check: impl crate::health::HealthCheck,
    ) -> Result<Self, ConfigError> {
        self.add_health_check(check)?;
        Ok(self)
    }

    #[cfg(feature = "health")]
    pub(crate) fn add_health_check(
        &mut self,
        check: impl crate::health::HealthCheck,
    ) -> Result<(), ConfigError> {
        self.health_state().add(Arc::new(check))
    }

    /// Mount the liveness and readiness endpoints described by `config`.
    ///
    /// Liveness answers `200` while the process serves requests. Readiness
    /// runs the registered checks and answers `200` (`pass` or `degraded`) or
    /// `503` (`fail`, or draining after shutdown was requested). `HEAD` is
    /// answered like `GET`. Fails if the configuration is out of range, the
    /// endpoints are already mounted, or a path conflicts with another route.
    #[cfg(feature = "health")]
    pub fn health_endpoints(
        mut self,
        config: crate::health::HealthConfig,
    ) -> Result<Self, ConfigError> {
        let state = self.health_state();
        let (live, ready) = (config.liveness_path.clone(), config.readiness_path.clone());
        state.configure(config)?;
        const PATH_ERROR: ConfigError = ConfigError(
            "health endpoint paths must be valid routes that do not conflict with existing routes",
        );
        self = self
            .route(Method::GET, &live, |_| async { crate::health::liveness() })
            .map_err(|_| PATH_ERROR)?;
        self.name_last_route("fox.health.liveness");
        self = self
            .route(Method::GET, &ready, move |_| {
                let state = state.clone();
                async move { crate::health::readiness(&state).await }
            })
            .map_err(|_| PATH_ERROR)?;
        self.name_last_route("fox.health.readiness");
        Ok(self)
    }

    /// Name the route registered last (`router::register` appends).
    pub(crate) fn name_last_route(&mut self, name: &str) {
        if let Some(route) = self.routes.last_mut() {
            route.name = Some(name.to_owned());
        }
    }

    /// Install a request telemetry hook such as `fox_otel`'s; replaces the
    /// default [`crate::telemetry::Conventions`] and any hook installed by a
    /// plugin, whether that plugin was registered before or after this call.
    /// Handlers always run inside the conventional `http.request` span.
    pub fn telemetry(mut self, telemetry: impl crate::telemetry::Telemetry) -> Self {
        self.telemetry = Arc::new(telemetry);
        self.custom_telemetry = true;
        #[cfg(feature = "plugins")]
        {
            self.plugins.app_telemetry = true;
        }
        self
    }

    /// Register an async route. Paths are exact and never gain an `/api` prefix.
    ///
    /// `:name` matches one nonempty segment. Among routes of the requested
    /// method, literal segments take precedence over parameters independently
    /// of registration order; routes of other methods never hide a match.
    pub fn route<F, Fut>(
        mut self,
        method: Method,
        path: &str,
        handler: F,
    ) -> Result<Self, RouteError>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response, HttpError>> + Send + 'static,
    {
        self.add_route(method, path, handler)?;
        Ok(self)
    }

    pub(crate) fn add_route<F, Fut>(
        &mut self,
        method: Method,
        path: &str,
        handler: F,
    ) -> Result<(), RouteError>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response, HttpError>> + Send + 'static,
    {
        let handler: Handler = Arc::new(move |request| Box::pin(handler(request)));
        router::register(&mut self.routes, Route::new(method, path, handler)?)
    }

    /// Append a global asynchronous middleware, including for 404/405 responses.
    pub fn middleware<F, Fut>(mut self, middleware: F) -> Self
    where
        F: Fn(Request, Next) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response, HttpError>> + Send + 'static,
    {
        self.add_middleware(middleware);
        self
    }

    pub(crate) fn add_middleware<F, Fut>(&mut self, middleware: F)
    where
        F: Fn(Request, Next) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response, HttpError>> + Send + 'static,
    {
        self.middleware.push(Arc::new(move |request, next| {
            Box::pin(middleware(request, next))
        }));
        self.middleware_info
            .push(crate::inspect::MiddlewareDescription {
                name: std::any::type_name::<F>().to_owned(),
                plugin: None,
            });
    }

    /// Bind the configured address before returning. Binding errors propagate.
    /// Call `Server::local_addr` to obtain the bound address, then serve requests.
    ///
    /// With the `plugins` feature, registered plugins are then started in
    /// order (see [`crate::plugins`]). If one fails, those already started
    /// are shut down, the listener is closed and the
    /// [`PluginError`](crate::plugins::PluginError) is returned inside an
    /// [`io::Error`] (kind `Other`; use `get_ref` and `downcast_ref` to read it).
    ///
    /// If this future is cancelled while plugins start, or the returned
    /// `Server` is dropped, or its `serve_until` future is cancelled, before
    /// plugins were shut down, a bounded best-effort
    /// shutdown (within `shutdown_timeout`) is spawned on the current Tokio
    /// runtime and a warning is logged. It cannot run once the runtime
    /// itself is shutting down, so prefer awaiting `serve_until`.
    pub async fn bind(self) -> io::Result<Server> {
        let listener = TcpListener::bind(self.config.listen_addr).await?;
        let app = Arc::new(self);
        // Armed before plugins start, so a cancelled `bind` still shuts down
        // the plugins that already started.
        #[cfg(feature = "plugins")]
        let guard = crate::plugins::ShutdownGuard(app.clone());
        #[cfg(feature = "plugins")]
        app.plugins
            .start(app.config.shutdown_timeout, None)
            .await
            .map_err(io::Error::other)?;
        Ok(Server {
            listener,
            #[cfg(feature = "plugins")]
            _plugin_guard: guard,
            app,
        })
    }

    /// Turn the app into an in-process [`Dispatcher`] for transports other than
    /// Fox's HTTP server, such as `fox-lambda`. `listen_addr` is not used.
    ///
    /// With the `plugins` feature, an app with plugins also needs
    /// `Dispatcher::start` before it answers requests, and
    /// `Dispatcher::shutdown` when the transport stops.
    pub fn into_dispatcher(self) -> Dispatcher {
        Dispatcher {
            app: Arc::new(self),
        }
    }

    pub(crate) async fn dispatch(
        &self,
        inner: http::Request<crate::Bytes>,
        peer_addr: SocketAddr,
    ) -> Result<Response, HttpError> {
        let (handler, params) = router::resolve(&self.routes, inner.method(), inner.uri().path())?;
        #[cfg(feature = "plugins")]
        let mut inner = inner;
        #[cfg(feature = "plugins")]
        if !self.plugins.services.is_empty() {
            inner
                .extensions_mut()
                .insert(crate::plugins::ServiceRegistry(
                    self.plugins.services.clone(),
                ));
        }
        let next = Next {
            middleware: Arc::new(self.middleware.clone()),
            index: 0,
            handler,
        };
        next.run(Request {
            inner,
            params,
            peer_addr,
        })
        .await
    }
}

/// Runs buffered requests through an [`App`] without sockets, for transports
/// such as AWS Lambda. Cheap to clone; build it once and reuse it.
///
/// Each request gets the same pipeline as on [`Server`]: telemetry span and
/// hook, observability and `x-request-id`, `max_body_bytes` (413),
/// `request_timeout` (408), panics as 500, middleware for 404/405 and `HEAD`
/// answered like `GET` without a body. With the `streaming` feature, SSE
/// responses are collected into one body until their senders drop, their
/// lifetime ends or the request deadline passes; WebSockets need a
/// connection and fail with 500.
#[derive(Clone)]
pub struct Dispatcher {
    pub(crate) app: Arc<App>,
}

impl Dispatcher {
    /// The limits the app was created with.
    pub fn config(&self) -> &ServerConfig {
        &self.app.config
    }

    /// Handle one request. `peer` is what [`Request::peer_addr`] reports.
    pub async fn dispatch(
        &self,
        request: http::Request<crate::Bytes>,
        peer: SocketAddr,
    ) -> Response {
        if let Some(response) = self.unavailable() {
            return response;
        }
        crate::server::handle_buffered(&self.app, request, peer, None).await
    }

    /// Like [`Dispatcher::dispatch`], but the request also ends at `deadline`
    /// when that comes before `request_timeout`: a slower handler gets 408,
    /// and a buffered SSE response returns the events sent so far. Use it
    /// when the transport has a hard end, such as a Lambda invocation.
    pub async fn dispatch_until(
        &self,
        request: http::Request<crate::Bytes>,
        peer: SocketAddr,
        deadline: std::time::Instant,
    ) -> Response {
        if let Some(response) = self.unavailable() {
            return response;
        }
        crate::server::handle_buffered(&self.app, request, peer, Some(deadline)).await
    }

    /// `503` while the app's plugins are not running (see `Dispatcher::start`).
    fn unavailable(&self) -> Option<Response> {
        #[cfg(feature = "plugins")]
        if !self.app.plugins.ready() {
            tracing::error!(
                "plugins are not running: call Dispatcher::start before dispatching; answering 503"
            );
            return Some(HttpError::service_unavailable("plugins are not running").into_response());
        }
        None
    }
}

impl std::fmt::Debug for Dispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dispatcher")
            .field("routes", &self.app.routes.len())
            .finish()
    }
}
