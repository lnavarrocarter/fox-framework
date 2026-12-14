//! GitHub Models as a Fox [`ChatModel`] — the "Copilot" option.
//!
//! GitHub Models exposes an OpenAI-compatible inference endpoint authenticated
//! with a GitHub token (a fine-grained PAT with the `models: read` permission,
//! or `GITHUB_TOKEN` in Actions with `permissions: models: read`). This crate
//! only configures the core OpenAI-compatible [`ChatClient`]; requests,
//! streaming, tools, retries and spans are the core implementation.
//!
//! ```no_run
//! use fox_github_models::{GitHubModels, GitHubModelsConfig};
//! use fox_framework::models::{ChatModel, ChatRequest, Message};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let token = std::env::var("GITHUB_TOKEN")?;
//! let model = GitHubModels::new(GitHubModelsConfig::new(token, "openai/gpt-4.1"))?;
//! let reply = model.chat(ChatRequest::new(vec![Message::user("Hello")])).await?;
//! println!("{}", reply.text());
//! # Ok(()) }
//! ```

use fox_framework::{
    ai::{ChatClient, ChatConfig, ConfigError, EndpointPolicy, transport::Header},
    health::HealthCheck,
    models::{ChatLimits, ChatModel, ChatRequest, ChatResponse, ChatStream, ModelFuture},
    resilience::RetryConfig,
};
use std::fmt;

/// `gen_ai.provider.name` of this crate.
pub const PROVIDER: &str = "github";

/// Default base URL.
pub const DEFAULT_BASE_URL: &str = "https://models.github.ai";

/// `X-GitHub-Api-Version` sent with each request.
pub const API_VERSION: &str = "2022-11-28";

/// Configuration. `Debug` redacts the token.
#[derive(Clone)]
pub struct GitHubModelsConfig {
    /// GitHub token with `models: read`.
    pub token: String,
    /// Model id in `publisher/name` form, e.g. `openai/gpt-4.1`.
    pub model: String,
    /// Attribute usage to an organization (`/orgs/{org}/inference/...`).
    pub organization: Option<String>,
    /// Base URL (HTTPS).
    pub base_url: String,
    /// Transport policy.
    pub endpoint_policy: EndpointPolicy,
    /// Shared limits.
    pub limits: ChatLimits,
    /// Retries of non-streaming calls on transient errors; `None` disables.
    pub retry: Option<RetryConfig>,
}

impl GitHubModelsConfig {
    /// Defaults with a token and model.
    pub fn new(token: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            model: model.into(),
            organization: None,
            base_url: DEFAULT_BASE_URL.into(),
            endpoint_policy: EndpointPolicy::HttpsOnly,
            limits: ChatLimits::default(),
            retry: Some(RetryConfig::default()),
        }
    }

    /// Check every field without building a client.
    pub fn validate(&self) -> Result<(), ConfigError> {
        GitHubModels::new(self.clone()).map(|_| ())
    }

    /// The equivalent core OpenAI-compatible configuration.
    pub fn chat_config(&self) -> Result<ChatConfig, ConfigError> {
        let base = self.base_url.trim_end_matches('/');
        let endpoint = match &self.organization {
            Some(org) => {
                if org.is_empty()
                    || org.len() > 39
                    || !org.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return Err(ConfigError::Endpoint);
                }
                format!("{base}/orgs/{org}/inference/chat/completions")
            }
            None => format!("{base}/inference/chat/completions"),
        };
        let mut config = ChatConfig::new(endpoint, self.model.clone());
        config.api_key = Some(self.token.clone());
        config.endpoint_policy = self.endpoint_policy;
        config.limits = self.limits.clone();
        config.retry = self.retry.clone();
        config.provider = PROVIDER;
        config.headers = vec![Header::new("x-github-api-version", API_VERSION)];
        config.health_url = Some(format!("{base}/catalog/models"));
        Ok(config)
    }
}

impl fmt::Debug for GitHubModelsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubModelsConfig")
            .field("token", &"[REDACTED]")
            .field("model", &self.model)
            .field("organization", &self.organization)
            .field("base_url", &self.base_url)
            .field("endpoint_policy", &self.endpoint_policy)
            .field("limits", &self.limits)
            .field("retry", &self.retry)
            .finish()
    }
}

/// A GitHub Models chat model (a configured core [`ChatClient`]).
#[derive(Clone, Debug)]
pub struct GitHubModels(ChatClient);

impl GitHubModels {
    /// Validate the configuration and build the client.
    pub fn new(config: GitHubModelsConfig) -> Result<Self, ConfigError> {
        ChatClient::new(config.chat_config()?).map(Self)
    }

    /// A readiness check on the model catalog.
    pub fn health_check(&self) -> impl HealthCheck + use<> {
        self.0
            .health_check(PROVIDER)
            .expect("health URL is always configured")
    }

    /// The underlying OpenAI-compatible client.
    pub fn client(&self) -> &ChatClient {
        &self.0
    }
}

impl ChatModel for GitHubModels {
    fn provider(&self) -> &'static str {
        PROVIDER
    }

    fn model(&self) -> &str {
        self.0.model()
    }

    fn chat(&self, request: ChatRequest) -> ModelFuture<'_, ChatResponse> {
        self.0.chat(request)
    }

    fn stream(&self, request: ChatRequest) -> ModelFuture<'_, ChatStream> {
        self.0.stream(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_builds_the_openai_compatible_endpoint() {
        let mut config = GitHubModelsConfig::new("ghp_secret", "openai/gpt-4.1");
        assert!(!format!("{config:?}").contains("ghp_secret"));
        assert_eq!(
            config.chat_config().unwrap().endpoint,
            "https://models.github.ai/inference/chat/completions"
        );
        config.organization = Some("acme".into());
        assert_eq!(
            config.chat_config().unwrap().endpoint,
            "https://models.github.ai/orgs/acme/inference/chat/completions"
        );
        assert!(config.validate().is_ok());
        config.organization = Some("../x".into());
        assert!(config.validate().is_err());
    }
}
