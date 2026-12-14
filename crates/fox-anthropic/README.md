# fox-anthropic

The Anthropic Messages API (Claude) as a
[Fox](https://github.com/lnavarrocarter/fox-framework) `ChatModel`:

- system prompts, tool use and SSE streaming;
- typed errors, including `Overloaded` (529) and `RateLimited` (429) with the
  `retry-after` hint;
- retries of non-streaming calls on transient errors only;
- `gen_ai.*` spans without prompt or response content;
- a `GET /v1/models` health check.

The model id is configurable (`claude-opus-5-5` by default; also
`claude-sonnet-5-5`, `claude-haiku-5-5`, `claude-fable-5-2`). The API key is
explicit, sent as a sensitive header and redacted from `Debug`.

```rust
use fox_anthropic::{Anthropic, AnthropicConfig};
use fox_framework::models::{ChatModel, ChatRequest, Message};

let claude = Anthropic::new(AnthropicConfig::new(api_key).model("claude-sonnet-5-5"))?;
let reply = claude.chat(ChatRequest::new(vec![Message::user("Hello")])).await?;
```

See the guide: [English](../../docs/en/models.md) · [Español](../../docs/es/models.md).

Tests replay recorded responses against a local HTTP double. A live smoke test
runs only with `FOX_LIVE_ANTHROPIC=1` and `ANTHROPIC_API_KEY`.
