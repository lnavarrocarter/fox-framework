# Proveedores de modelos: Anthropic, Ollama, GitHub Models y compatibles con OpenAI

[Guía](index.md) | [English](../en/models.md)

**Estado:** disponible. Seguimiento en
[#110](https://github.com/lnavarrocarter/fox-framework/issues/110); sigue el
[ADR de adaptadores](adapters.md). Los agentes construidos encima están en
[agentes](agents.md).

Fox tiene un único contrato neutral para modelos de chat, `ChatModel`, en la
feature `models` del núcleo. Los proveedores lo implementan, así los handlers y
los [agentes](agents.md) pueden cambiar de proveedor sin cambiar código:

| Proveedor | Dónde | `gen_ai.provider.name` |
| --- | --- | --- |
| Compatible con OpenAI (OpenAI, vLLM, LiteLLM, gateways) | feature `ai` del núcleo: `fox_framework::ai::ChatClient` | configurable, `openai` por defecto |
| Anthropic (Claude) | crate `fox-anthropic` | `anthropic` |
| Ollama (local) | crate `fox-ollama` | `ollama` |
| GitHub Models (la opción "Copilot") | crate `fox-github-models` | `github` |

## El contrato

La feature `models` no añade dependencias aparte de `tokio` y `tracing`. Define:

- `ChatRequest`: prompt de sistema, mensajes con roles (`User`, `Assistant`),
  definiciones de herramientas con JSON Schema, política de elección de
  herramientas, `max_tokens`, temperatura y secuencias de parada. `validate()`
  rechaza formas inválidas antes de cualquier llamada de red.
- Partes de `Message`: texto, llamadas a herramientas, resultados de
  herramientas y bloques opacos del proveedor (por ejemplo los bloques de
  razonamiento de Anthropic, que se reenvían sin cambios al mismo proveedor y
  los demás ignoran).
- `ChatResponse`: el mensaje del asistente, un `StopReason` (`EndTurn`,
  `MaxTokens`, `ToolUse`, `StopSequence`, `Refusal`, `Other`), `Usage` (tokens
  de entrada y salida) y el modelo que respondió.
- `ChatStream`: un stream acotado de `StreamEvent` (`TextDelta`, `ToolCall`
  completos, bloques `Opaque` completos del proveedor y un `Finished` final con
  motivo de parada y uso). `collect()` conserva el orden del stream, así un
  turno recibido por streaming se puede reenviar. Soltar el stream cancela la
  petición.
- `ModelError`: fallos tipados que nunca contienen prompts, respuestas ni texto
  de error del proveedor. `RateLimited` y `Overloaded` conservan la pista
  `retry-after` del proveedor (con tope de una hora).
- `generate_data`: generación de datos tipados con cualquier proveedor,
  validada por el mismo motor de plantillas de confianza que el
  [cliente de datos IA](ai.md).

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

El id del modelo es configurable. Los ids actuales de Claude incluyen
`claude-opus-5-5` (por defecto), `claude-sonnet-5-5`, `claude-haiku-5-5` y
`claude-fable-5-2`; úsalos tal cual, sin sufijos de fecha. El crate envía
`anthropic-version: 2026-10-21` por defecto (`api_version` lo cambia) y una
cabecera `anthropic-beta` opcional. Las peticiones usan la Messages API con
herramientas; el streaming usa Server-Sent Events. Notas para los modelos
actuales:

- Rechazan los parámetros de muestreo en esa versión de la API: deja
  `temperature` sin definir.
- `ToolChoice::Required` se traduce a `{"type": "any"}`, que los modelos más
  nuevos rechazan; prefiere `Auto` con una instrucción clara.
- Un motivo de parada `refusal` se traduce a `StopReason::Refusal`.

El estado `529` se traduce a `Overloaded` y `429` a `RateLimited`, cada uno con
su `retry-after`. Los eventos `error` a mitad del stream se convierten en los
mismos errores tipados. La API key se envía como `x-api-key`, marcada como
sensible y oculta en `Debug`. El health check lista modelos con
`GET /v1/models`.

## Ollama

```rust
use fox_ollama::{Ollama, OllamaConfig};

let llama = Ollama::new(OllamaConfig::new("llama3.2"))?;
```

El cliente habla con `/api/chat` en `http://127.0.0.1:11434` por defecto (HTTP
plano solo se permite hacia una IP de loopback; los servidores remotos
requieren HTTPS). Soporta llamadas a herramientas (con ids sintéticos `call_0`,
`call_1`…) y streaming NDJSON. `ToolChoice::Required` se trata como `Auto`. Un
token bearer opcional permite usar proxies con autenticación. El health check
llama a `GET /api/tags`.

## GitHub Models (la opción "Copilot")

```rust
use fox_github_models::{GitHubModels, GitHubModelsConfig};

let token = std::env::var("GITHUB_TOKEN")?;
let model = GitHubModels::new(GitHubModelsConfig::new(token, "openai/gpt-4.1"))?;
```

GitHub Models ofrece un endpoint compatible con OpenAI en
`https://models.github.ai/inference/chat/completions`. Se autentica con un
token de GitHub con el permiso `models: read`: un token personal de acceso
granular, o `GITHUB_TOKEN` en Actions con `permissions: models: read`.
`organization` atribuye el uso a una organización. El crate solo configura el
`ChatClient` del núcleo, así que el código de peticiones, streaming,
herramientas y reintentos es el mismo que para cualquier endpoint compatible
con OpenAI.

## Endpoints compatibles con OpenAI

```rust
use fox_framework::ai::{ChatClient, ChatConfig};

let mut config = ChatConfig::new("https://api.openai.com/v1/chat/completions", "gpt-4.1");
config.api_key = Some(std::env::var("OPENAI_API_KEY")?);
config.health_url = Some("https://api.openai.com/v1/models".into());
let client = ChatClient::new(config)?;
```

La API existente de `DataClient` no cambia.

## Políticas

Todos los proveedores comparten el mismo transporte
(`fox_framework::ai::transport`):

| Política | Por defecto | Rango |
| --- | --- | --- |
| Cuerpo de la petición | 4 MiB | 1 B – 16 MiB |
| Cuerpo de la respuesta o stream completo | 8 MiB | 1 B – 64 MiB |
| Timeout por intento (y cabeceras del stream) | 120 s | 1 ms – 10 min |
| Pausa entre fragmentos del stream | 60 s | 1 ms – 10 min |
| Llamadas simultáneas; las extra fallan con `Saturated` | 16 | 1 – 1024 |
| Eventos de stream en búfer | 64 | 1 – 1024 |

Los reintentos usan el `RetryConfig` de [resiliencia](resilience.md) del núcleo
(3 intentos, backoff exponencial con jitter por defecto). Se aplican **solo** a
llamadas sin streaming y solo a errores transitorios: `429`, `503`/`529`, otros
`5xx`, timeouts y fallos de transporte. Los errores de autenticación, de
validación y otros `4xx` fallan de inmediato. Las redirecciones y los proxies
están desactivados, los crates nunca leen credenciales del entorno y nunca se
leen los cuerpos de respuestas fallidas.

## Telemetría

Cada llamada abre un span cliente `gen_ai.chat` (target `fox::gen_ai`) según
las convenciones GenAI de OpenTelemetry: `gen_ai.operation.name`,
`gen_ai.provider.name` (y el antiguo `gen_ai.system`),
`gen_ai.request.model`, `gen_ai.request.max_tokens`, `gen_ai.response.model`,
`gen_ai.response.finish_reasons`, `gen_ai.usage.input_tokens` y
`gen_ai.usage.output_tokens`, además de `error.type` si falla. Nunca se
registran prompts, respuestas ni argumentos de herramientas. Ver
[telemetría](telemetry.md).

## Tests

Los tests unitarios reproducen respuestas grabadas de Anthropic, Ollama y
compatibles con OpenAI (incluidos streams, llamadas a herramientas, errores y
`429`) contra un doble HTTP local; no usan la red y la CI no ejecuta ningún
servidor Ollama. Los smoke tests en vivo solo corren si se activan:

```sh
FOX_LIVE_ANTHROPIC=1 ANTHROPIC_API_KEY=... cargo test -p fox-anthropic live_anthropic
FOX_LIVE_GITHUB_MODELS=1 GITHUB_TOKEN=... cargo test -p fox-github-models live_github_models
```
