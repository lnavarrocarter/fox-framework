#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "ai")]
pub mod ai;
#[cfg(feature = "server")]
pub mod api;
#[cfg(feature = "server")]
mod app;
#[cfg(feature = "auth")]
pub mod auth;
pub mod diagnostics;
#[cfg(feature = "server")]
mod error;
#[cfg(feature = "health")]
pub mod health;
#[cfg(feature = "server")]
pub mod inspect;
#[cfg(feature = "server")]
pub mod middleware;
#[cfg(feature = "models")]
pub mod models;
#[cfg(feature = "server")]
pub mod observe;
#[cfg(feature = "plugins")]
pub mod plugins;
#[cfg(feature = "server")]
pub mod render;
#[cfg(feature = "server")]
mod request;
#[cfg(feature = "resilience")]
pub mod resilience;
#[cfg(feature = "server")]
mod response;
#[cfg(feature = "server")]
mod router;
#[cfg(feature = "server")]
mod server;
#[cfg(feature = "site")]
pub mod site;
#[cfg(feature = "streaming")]
pub mod streaming;
#[cfg(feature = "server")]
pub mod telemetry;
pub mod template;
#[cfg(feature = "server")]
pub mod web;

#[cfg(feature = "server")]
pub use app::{App, Dispatcher, FoxFactory, ServerConfig};
#[cfg(feature = "server")]
pub use bytes::Bytes;
#[cfg(feature = "server")]
pub use error::{ConfigError, HttpError, RouteError};
#[cfg(feature = "server")]
pub use http::{HeaderMap, Method, StatusCode, Uri};
#[cfg(feature = "server")]
pub use middleware::Next;
#[cfg(feature = "server")]
pub use request::Request;
#[cfg(feature = "server")]
pub use response::{Response, json, text};
#[cfg(feature = "server")]
pub use server::{Server, shutdown_signal};
