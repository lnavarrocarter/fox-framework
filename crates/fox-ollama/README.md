# fox-ollama

Ollama's local `/api/chat` as a
[Fox](https://github.com/lnavarrocarter/fox-framework) `ChatModel`:

- tool calls and NDJSON streaming;
- loopback HTTP by default, HTTPS required for remote servers;
- an optional bearer token for authenticating proxies (redacted from `Debug`);
- `gen_ai.*` spans and a `GET /api/tags` health check.

```rust
use fox_ollama::{Ollama, OllamaConfig};
use fox_framework::models::{ChatModel, ChatRequest, Message};

let llama = Ollama::new(OllamaConfig::new("llama3.2"))?;
let reply = llama.chat(ChatRequest::new(vec![Message::user("Hello")])).await?;
```

See the guide: [English](../../docs/en/models.md) · [Español](../../docs/es/models.md).

Tests replay recorded responses against a local HTTP double; no Ollama server
is needed.
