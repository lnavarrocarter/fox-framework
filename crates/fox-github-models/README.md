# fox-github-models

GitHub Models — the "Copilot" option — as a
[Fox](https://github.com/lnavarrocarter/fox-framework) `ChatModel`.

GitHub Models serves an OpenAI-compatible endpoint authenticated with a GitHub
token that has `models: read` (a fine-grained personal access token, or
`GITHUB_TOKEN` in Actions with `permissions: models: read`). This crate only
configures the core OpenAI-compatible `ChatClient`, so tools, streaming,
retries and spans are shared with every OpenAI-compatible provider.

```rust
use fox_github_models::{GitHubModels, GitHubModelsConfig};
use fox_framework::models::{ChatModel, ChatRequest, Message};

let model = GitHubModels::new(GitHubModelsConfig::new(token, "openai/gpt-4.1"))?;
let reply = model.chat(ChatRequest::new(vec![Message::user("Hello")])).await?;
```

Set `organization` to attribute usage to an organization. The token is
redacted from `Debug`.

See the guide: [English](../../docs/en/models.md) · [Español](../../docs/es/models.md).

A live smoke test runs only with `FOX_LIVE_GITHUB_MODELS=1` and `GITHUB_TOKEN`.
