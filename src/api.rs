//! Explicit typed JSON routes and OpenAPI 3.1 from the engine's type registry.

use crate::{
    App, HttpError, Method, Request, Response, RouteError, StatusCode, json,
    middleware::Handler,
    router::{self, Route},
    template::Engine,
};
use serde_json::{Map, Value, json as value};
use std::{collections::BTreeSet, error::Error, fmt, future::Future, sync::Arc};

/// Invalid documented API registration.
#[derive(Debug)]
pub struct ApiError(String);

impl fmt::Display for ApiError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}
impl Error for ApiError {}
impl From<RouteError> for ApiError {
    fn from(error: RouteError) -> Self {
        Self(error.to_string())
    }
}

/// One explicit operation. Both validators use the engine's registered data type.
pub struct Operation {
    /// Stable unique identifier; ASCII letters, digits, dot, underscore or hyphen.
    pub id: String,
    /// Registered HTTP method.
    pub method: Method,
    /// Fox route with optional `:name` path parameters.
    pub path: String,
    /// Required JSON body validator; `None` means no request body.
    pub request: Option<Arc<Engine>>,
    /// Validator for the successful JSON response.
    pub response: Arc<Engine>,
    /// Successful JSON status, default 200; 204 and 205 cannot carry JSON.
    pub success_status: StatusCode,
}

impl Operation {
    /// Describe a JSON operation without registering or binding any route.
    pub fn new(
        id: impl Into<String>,
        method: Method,
        path: impl Into<String>,
        request: Option<Arc<Engine>>,
        response: Arc<Engine>,
    ) -> Self {
        Self {
            id: id.into(),
            method,
            path: path.into(),
            request,
            response,
            success_status: StatusCode::OK,
        }
    }
}

struct Documented {
    path: String,
    shape: String,
    method: String,
    parameters: Vec<String>,
    operation: Operation,
}

/// Opt-in documented routes. Ordinary `App::route` registrations remain unchanged.
#[derive(Default)]
pub struct JsonApi {
    operations: Vec<Documented>,
    routes: Vec<Route>,
    ids: BTreeSet<String>,
}

fn rejection(status: StatusCode, code: &'static str) -> Response {
    let mut response =
        json(&value!({"error":code})).expect("serializing a literal JSON string cannot fail");
    *response.status_mut() = status;
    response
}

fn json_media(request: &Request) -> bool {
    request
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.split(';').next())
        .map(str::trim)
        .is_some_and(|media| {
            let media = media.to_ascii_lowercase();
            let Some(subtype) = media.strip_prefix("application/") else {
                return false;
            };
            subtype == "json"
                || subtype.strip_suffix("+json").is_some_and(|prefix| {
                    !prefix.is_empty()
                        && prefix.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte)
                        })
                })
        })
}

impl JsonApi {
    /// Create an empty, unmounted catalog; there is no automatic documentation URL.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a handler with request/response validation and explicit metadata.
    ///
    /// Invalid JSON is 400, unsupported media 415 and type mismatches 422.
    /// Invalid handler output is a sanitized 500. No dummy template is rendered.
    pub fn route<F, Fut>(mut self, operation: Operation, handler: F) -> Result<Self, ApiError>
    where
        F: Fn(Request, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, HttpError>> + Send + 'static,
    {
        if operation.id.is_empty()
            || !operation
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            || self.ids.contains(&operation.id)
            || !operation.success_status.is_success()
            || matches!(operation.success_status.as_u16(), 204 | 205)
        {
            return Err(ApiError(
                "invalid or duplicate operation identifier/status".into(),
            ));
        }
        let method = operation.method.as_str().to_ascii_lowercase();
        if !matches!(
            method.as_str(),
            "get" | "put" | "post" | "delete" | "options" | "head" | "patch" | "trace"
        ) {
            return Err(ApiError(
                "HTTP method is not supported by OpenAPI 3.1".into(),
            ));
        }
        let mut parameters = Vec::new();
        let path = operation
            .path
            .split('/')
            .map(|segment| {
                if let Some(name) = segment.strip_prefix(':') {
                    parameters.push(name.to_owned());
                    format!("{{{name}}}")
                } else {
                    segment.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        let shape = operation
            .path
            .split('/')
            .map(|segment| {
                if segment.starts_with(':') {
                    ":"
                } else {
                    segment
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        if self
            .operations
            .iter()
            .any(|existing| existing.shape == shape && existing.path != path)
        {
            return Err(ApiError(
                "path parameter names must agree across operations".into(),
            ));
        }
        let input = operation.request.clone();
        let output = operation.response.clone();
        let status = operation.success_status;
        let handler = Arc::new(handler);
        let handler: Handler = Arc::new(move |request| {
            let input = input.clone();
            let output = output.clone();
            let handler = handler.clone();
            Box::pin(async move {
                let data = if let Some(input) = input {
                    if !json_media(&request) {
                        return Ok(rejection(
                            StatusCode::UNSUPPORTED_MEDIA_TYPE,
                            "unsupported_json_media",
                        ));
                    }
                    let data = match serde_json::from_slice::<Value>(request.body()) {
                        Ok(data) => data,
                        Err(_) => return Ok(rejection(StatusCode::BAD_REQUEST, "invalid_json")),
                    };
                    if input.validate_data(&data).is_err() {
                        tracing::debug!("typed JSON request rejected");
                        return Ok(rejection(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "validation_failed",
                        ));
                    }
                    data
                } else {
                    if !request.body().is_empty() {
                        return Ok(rejection(StatusCode::BAD_REQUEST, "unexpected_body"));
                    }
                    Value::Null
                };
                let data = handler(request, data).await?;
                if output.validate_data(&data).is_err() {
                    return Err(HttpError::internal(
                        "typed JSON response does not match registered schema",
                    ));
                }
                let mut response = json(&data)?;
                *response.status_mut() = status;
                Ok(response)
            })
        });
        let mut route = Route::new(operation.method.clone(), &operation.path, handler)?;
        route.name = Some(operation.id.clone());
        router::register(&mut self.routes, route)?;
        self.ids.insert(operation.id.clone());
        self.operations.push(Documented {
            path,
            shape,
            method,
            parameters,
            operation,
        });
        Ok(self)
    }

    /// Mount only explicitly registered operations, rejecting existing route conflicts.
    pub fn mount(self, mut app: App) -> Result<App, RouteError> {
        for route in self.routes {
            router::register(&mut app.routes, route)?;
        }
        Ok(app)
    }

    /// Mount the operations like [`JsonApi::mount`] and serve their OpenAPI
    /// 3.1 document (see [`JsonApi::document`]) with `GET path`.
    ///
    /// [`App::describe`] reports `path` as the app's OpenAPI document. An app
    /// serves at most one document this way; a second call fails, as does a
    /// path that conflicts with an existing route.
    pub fn mount_with_openapi(
        self,
        app: App,
        path: &str,
        title: &str,
        version: &str,
    ) -> Result<App, RouteError> {
        if app.openapi_path.is_some() {
            return Err(RouteError(
                "an OpenAPI document is already mounted on this app".into(),
            ));
        }
        let document = Arc::new(self.document(title, version));
        // Only these operations are in the document this app serves.
        let mut api = self;
        for route in &mut api.routes {
            route.openapi = true;
        }
        let mut app = api.mount(app)?.route(Method::GET, path, move |_| {
            let document = document.clone();
            async move { json(&*document) }
        })?;
        app.name_last_route("fox.openapi");
        app.openapi_path = Some(path.to_owned());
        Ok(app)
    }

    /// Generate OpenAPI 3.1 without publishing a route.
    ///
    /// Link record definitions into components, using the very same registries
    /// used by runtime validation. Unregistered application routes are not inferred.
    pub fn document(&self, title: &str, version: &str) -> Value {
        let mut paths = Map::new();
        let mut schemas = Map::new();
        schemas.insert(
            "FoxError".into(),
            value!({
                "type":"object","properties":{"error":{"type":"string"}},
                "required":["error"],"additionalProperties":false
            }),
        );
        for documented in &self.operations {
            let operation = &documented.operation;
            let response = link_schema(
                &operation.response.data_schema(),
                &format!("op{}_{}_response", operation.id.len(), operation.id),
                &mut schemas,
            );
            let mut responses = Map::new();
            responses.insert(
                operation.success_status.as_str().into(),
                value!({
                    "description":"Validated JSON response",
                    "content":{"application/json":{"schema":response}}
                }),
            );
            for (status, description) in [
                ("400", "Malformed JSON or unexpected body"),
                ("408", "Transport deadline"),
                ("413", "Transport body limit"),
                ("415", "Unsupported JSON media"),
                ("422", "Request type validation"),
                ("429", "Optional host rate limit"),
                ("503", "Optional host saturation"),
                ("default", "HTTP or internal error"),
            ] {
                let content = if matches!(status, "408" | "413") {
                    value!({"text/plain":{"schema":{"type":"string"}}})
                } else {
                    value!({
                        "application/json":{"schema":{"$ref":"#/components/schemas/FoxError"}},
                        "text/plain":{"schema":{"type":"string"}}
                    })
                };
                responses.insert(
                    status.into(),
                    value!({"description":description,"content":content}),
                );
            }
            let mut metadata = value!({
                "operationId":operation.id,
                "parameters": documented.parameters.iter().map(|name| value!({
                    "name":name,"in":"path","required":true,"schema":{"type":"string"}
                })).collect::<Vec<_>>(),
                "responses":responses
            });
            if let Some(input) = &operation.request {
                let schema = link_schema(
                    &input.data_schema(),
                    &format!("op{}_{}_request", operation.id.len(), operation.id),
                    &mut schemas,
                );
                metadata["requestBody"] = value!({
                    "required":true,"content":{"application/json":{"schema":schema}}
                });
            }
            paths
                .entry(documented.path.clone())
                .or_insert_with(|| value!({}))[&documented.method] = metadata;
        }
        value!({
            "openapi":"3.1.0", "info":{"title":title,"version":version},
            "paths":paths,"components":{"schemas":schemas}
        })
    }
}

fn link_schema(schema: &Value, prefix: &str, components: &mut Map<String, Value>) -> Value {
    fn rewrite(value: &mut Value, prefix: &str) {
        match value {
            Value::Object(object) => {
                if let Some(Value::String(reference)) = object.get_mut("$ref")
                    && let Some(name) = reference.strip_prefix("#/$defs/")
                {
                    *reference = format!("#/components/schemas/{prefix}_{name}");
                }
                for child in object.values_mut() {
                    rewrite(child, prefix);
                }
            }
            Value::Array(array) => {
                for child in array {
                    rewrite(child, prefix);
                }
            }
            _ => {}
        }
    }
    let mut root = schema.clone();
    if let Some(object) = root.as_object_mut() {
        object.remove("$schema");
        if let Some(Value::Object(definitions)) = object.remove("$defs") {
            for (name, mut definition) in definitions {
                rewrite(&mut definition, prefix);
                components.insert(format!("{prefix}_{name}"), definition);
            }
        }
    }
    rewrite(&mut root, prefix);
    root
}
