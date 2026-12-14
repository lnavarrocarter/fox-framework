# Model providers: Anthropic, Ollama, GitHub Models and OpenAI-compatible

[Guide](index.md) | [Español](../es/models.md)

**Status:** available. Tracked in
[#110](https://github.com/lnavarrocarter/fox-framework/issues/110); it follows
the [adapter ADR](adapters.md). Agents built on top are in [agents](agents.md).

Fox has one provider-neutral contract for chat models, `ChatModel`, in the core
`models` feature. Providers implement it, so handlers and
[agents](agents.md) can switch between them without code changes:

| Provider | Where | `gen_ai.provider.name` |
| --- | --- | --- |
| OpenAI-compatible (OpenAI, vLLM, LiteLLM, gateways) | core `ai` feature: `fox_framework::ai::ChatClient` | configurable, `openai` by default |
| Anthropic (Claude) | `fox-anthropic` crate | `anthropic` |
| Ollama (local) | `fox-ollama` crate | `ollama` |
| GitHub Models (the "Copilot" option) | `fox-github-models` crate | `github` |

## The contract

The `models` feature adds no dependencies beyond `tokio` and `tracing`. It
defines:

- `ChatRequest`: system prompt, messages with roles (`User`, `Assistant`), tool
  definitions with a JSON Schema, a tool-choice policy, `max_tokens`,
  temperature and stop sequences. `validate()` rejects bad shapes before any
  network call.
- `Message` parts: text, tool calls, tool results and opaque provider blocks
  (for example Anthropic thinking blocks, which are sent back unchanged to the
  same provider and skipped by the others).
- `ChatResponse`: the assistant message, a `StopReason` (`EndTurn`,
  `MaxTokens`, `ToolUse`, `StopSequence`, `Refusal`, `Other`), `Usage` (input
  and output tokens) and the model that answered.
- `ChatStream`: a bounded stream of `StreamEvent`s (`TextDelta`, complete
  `ToolCall`s, complete `Opaque` provider blocks and a final `Finished` with
  stop reason and usage). `collect()` keeps the streamed order, so a streamed
  turn can be replayed. Dropping the stream cancels the request.
- `ModelError`: typed failures that never carry prompts, responses or upstream
  error text. `RateLimited` and `Overloaded` keep the provider's `retry-after`
  hint (capped at one hour).
- `generate_data`: typed data generation with any provider, validated by the
  same trusted template engine as the [AI data client](ai.md).

```rust
use fox_framework::models::{ChatModel, ChatRequest, Message, ToolDefinition};
use serde_json::json;

async fn ask(model: &dyn ChatModel) -> Result<String, fox_framework::models::ModelError> {
    let request = ChatRequest::new(vec![Message::user("What is the weather in Lima?")])
        .system("Answer briefly.")
        .max_tokens(512)
        .tool(ToolDefinition::new(
            "get_weather",
            "Current weather for a city",
            json!({"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}),
        ));
    let response = model.chat(request).await?;
    Ok(response.text())
}
```

## Anthropic

```rust
use fox_anthropic::{Anthropic, AnthropicConfig};

let key = std::env::var("ANTHROPIC_API_KEY")?;
let claude = Anthropic::new(AnthropicConfig::new(key).model("claude-opus-5-5"))?;
```

The model id is configurable. Current Claude model ids include
`claude-opus-5-5` (the default), `claude-sonnet-5-5`, `claude-haiku-5-5` and
`claude-fable-5-2`; use them exactly, without date suffixes. The crate sends
`anthropic-version: 2026-10-21` by default (`api_version` changes it) and an
optional `anthropic-beta` header. Requests use the Messages API with tool use;
streaming uses Server-Sent Events. Notes for current models:

- They reject sampling parameters on that API version: leave `temperature`
  unset.
- `ToolChoice::Required` maps to `{"type": "any"}`, which the newest models
  reject; prefer `Auto` with a clear instruction.
- A `refusal` stop reason maps to `StopReason::Refusal`.

Status `529` maps to `Overloaded` and `429` to `RateLimited`, each with its
`retry-after`. Mid-stream `error` events become the same typed errors. The API
key is sent as `x-api-key`, marked sensitive and redacted from `Debug`. The
health check lists models with `GET /v1/models`.

## Ollama

```rust
use fox_ollama::{Ollama, OllamaConfig};

let llama = Ollama::new(OllamaConfig::new("llama3.2"))?;
```

The client talks to `/api/chat` on `http://127.0.0.1:11434` by default (plain
HTTP is allowed only to a loopback IP; remote servers need HTTPS). It supports
tool calls (given synthetic ids `call_0`, `call_1`…) and NDJSON streaming.
`ToolChoice::Required` is treated as `Auto`. An optional bearer token supports
authenticating proxies. The health check calls `GET /api/tags`.

## GitHub Models (the "Copilot" option)

```rust
use fox_github_models::{GitHubModels, GitHubModelsConfig};

let token = std::env::var("GITHUB_TOKEN")?;
let model = GitHubModels::new(GitHubModelsConfig::new(token, "openai/gpt-4.1"))?;
```

GitHub Models serves an OpenAI-compatible endpoint at
`https://models.github.ai/inference/chat/completions`. It authenticates with a
GitHub token that has the `models: read` permission: a fine-grained personal
access token, or `GITHUB_TOKEN` in Actions with `permissions: models: read`.
`organization` attributes usage to an organization. The crate only configures
the core `ChatClient`, so the request, streaming, tool and retry code is the
same as for any OpenAI-compatible endpoint.

## OpenAI-compatible endpoints

```rust
use fox_framework::ai::{ChatClient, ChatConfig};

let mut config = ChatConfig::new("https://api.openai.com/v1/chat/completions", "gpt-4.1");
config.api_key = Some(std::env::var("OPENAI_API_KEY")?);
config.health_url = Some("https://api.openai.com/v1/models".into());
let client = ChatClient::new(config)?;
```

The existing `DataClient` API is unchanged.

## Policies

Every provider shares the same transport (`fox_framework::ai::transport`):

| Policy | Default | Range |
| --- | --- | --- |
| Request body | 4 MiB | 1 B – 16 MiB |
| Response body or whole stream | 8 MiB | 1 B – 64 MiB |
| Attempt timeout (and stream headers) | 120 s | 1 ms – 10 min |
| Gap between stream chunks | 60 s | 1 ms – 10 min |
| Calls in flight; extra calls fail with `Saturated` | 16 | 1 – 1024 |
| Buffered stream events | 64 | 1 – 1024 |

Retries use the core [resilience](resilience.md) `RetryConfig` (3 attempts,
exponential backoff with jitter by default). They apply **only** to
non-streaming calls, and only to transient errors: `429`, `503`/`529`, other
`5xx`, timeouts and transport failures. Authentication, validation and other
`4xx` errors fail at once. Redirects and proxies are disabled, credentials are
never read from the environment by the crates, and failed response bodies are
never read.

## Telemetry

Each call opens a `gen_ai.chat` client span (target `fox::gen_ai`) following
the OpenTelemetry GenAI conventions: `gen_ai.operation.name`,
`gen_ai.provider.name` (and the older `gen_ai.system`),
`gen_ai.request.model`, `gen_ai.request.max_tokens`, `gen_ai.response.model`,
`gen_ai.response.finish_reasons`, `gen_ai.usage.input_tokens` and
`gen_ai.usage.output_tokens`, plus `error.type` on failure. Prompts, responses
and tool arguments are never recorded. See [telemetry](telemetry.md).

## Tests

Unit tests replay recorded Anthropic, Ollama and OpenAI-compatible responses
(including streams, tool calls, errors and `429`) against a local HTTP double;
no network is used and CI runs no Ollama server. Live smoke tests run only when
enabled:

```sh
FOX_LIVE_ANTHROPIC=1 ANTHROPIC_API_KEY=... cargo test -p fox-anthropic live_anthropic
FOX_LIVE_GITHUB_MODELS=1 GITHUB_TOKEN=... cargo test -p fox-github-models live_github_models
```
