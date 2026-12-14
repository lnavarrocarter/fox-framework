# Agentes: bucles de herramientas acotados sobre cualquier modelo

[Guía](index.md) | [English](../en/agents.md)

**Estado:** disponible en el crate `fox-agents`. Seguimiento en
[#111](https://github.com/lnavarrocarter/fox-framework/issues/111); se apoya en
el [contrato de modelos](models.md).

Un `Agent` ejecuta un `ChatModel` en bucle. Cada paso envía la transcripción y
las definiciones de herramientas; cuando el modelo pide herramientas, el agente
las valida y ejecuta, devuelve los resultados y vuelve a llamar al modelo. La
ejecución termina cuando el modelo responde sin herramientas o cuando se
alcanza un límite. Funciona con todos los proveedores: Anthropic, Ollama,
GitHub Models o cualquier endpoint compatible con OpenAI.

## Herramientas

Una herramienta es un nombre, una descripción, un JSON Schema para sus
argumentos y un handler async en Rust que devuelve JSON. El schema es
explícito, o se deriva de un tipo serde con la feature opcional `schemars`:

```rust
use fox_agents::{Agent, Tool, ToolError};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Deserialize)]
struct Lookup {
    sku: String,
}

let stock = Tool::typed(
    "stock",
    "Units in stock for a SKU",
    json!({"type": "object", "properties": {"sku": {"type": "string"}}, "required": ["sku"]}),
    |args: Lookup| async move {
        if args.sku.is_empty() {
            return Err(ToolError::new("unknown SKU"));
        }
        Ok(json!({"sku": args.sku, "units": 12}))
    },
)?;

let agent = Agent::new(Arc::new(claude))
    .name("inventory")
    .system("Answer inventory questions with the stock tool.")
    .tool(stock)?;
let run = agent.run("How many units of FOX-1 are left?").await?;
println!("{} ({} steps, {} tokens)", run.output, run.steps, run.usage.total());
```

Con `features = ["schemars"]`, `Tool::derived::<Args>(name, description,
handler)` construye el schema a partir de un tipo que deriva
`schemars::JsonSchema`.

## Seguridad

- **Primero la validación.** Los argumentos se comprueban contra el JSON
  Schema de la herramienta antes de llamar al hook de aprobación y al handler.
  Los argumentos inválidos, las herramientas desconocidas y las llamadas que
  superan el límite por paso se convierten en resultados de error.
- **Aprobación.** `Agent::approval` registra un hook async que se llama en cada
  llamada a herramienta con el nombre, el id de la llamada, los argumentos
  validados y el paso. Devuelve `Approval::Allow` o `Approval::Deny(motivo)`;
  una denegación se envía al modelo como resultado de error, y un hook que
  falla deniega.
- **Los fallos son resultados.** Un error, timeout o panic de una herramienta
  se convierte en un resultado de error (`is_error: true`) al que el modelo
  puede reaccionar. Los handlers corren en sus propias tareas, así que un
  panic nunca aborta la ejecución ni el proceso. Los mensajes de `ToolError`
  llegan al modelo: no pongas secretos en ellos.
- **Sin ejecución de código.** El agente solo llama a los handlers Rust que
  registras; nunca ejecuta código escrito por el modelo.
- **Truncado.** Las llamadas a herramientas de una respuesta cortada por
  `max_tokens` no se ejecutan.

## Límites

| Límite | Por defecto | Rango | Al superarlo |
| --- | --- | --- | --- |
| `max_steps` (llamadas al modelo) | 10 | 1 – 100 | `AgentError::StepLimit` |
| `max_total_tokens` | 200 000 | ≥ 1 | `AgentError::TokenLimit` |
| `deadline` (toda la ejecución) | 5 min | 1 ms – 1 h | `AgentError::Deadline` |
| `max_parallel_tools` | 4 | 1 – 64 | las llamadas esperan turno |
| `max_tool_calls_per_step` | 16 | 1 – 128 | las extra reciben resultados de error |
| `tool_timeout` | 30 s | 1 ms – 10 min | resultado de error `tool timed out` |
| `max_tool_output_bytes` | 64 KiB | 1 B – 1 MiB | resultado de error |
| `max_tokens_per_step` | 4096 | 1 – 1 000 000 | se envía como `max_tokens` |

Las llamadas de un paso corren en paralelo hasta `max_parallel_tools`; sus
resultados se devuelven en el orden de las llamadas, en un único mensaje. El
límite de tokens cuenta los tokens de entrada y salida que informa el
proveedor. Si el plazo vence mientras se ejecutan herramientas, los handlers y
hooks de aprobación sin terminar se cancelan y cada una de sus llamadas recibe
un resultado de error `deadline expired`, así la transcripción del fallo se
puede volver a enviar a un proveedor. Soltar el future de una ejecución también
los cancela.

## Resultados

`run` y `run_messages` devuelven `AgentRun { transcript, output, usage, steps }`
con el texto final en `output`. `run_typed::<T>(prompt, &schema)` añade el
schema al prompt de sistema, luego interpreta la respuesta final como JSON, la
valida contra el schema y la deserializa en `T`; si no, falla con
`AgentError::InvalidOutput`. Los fallos son `AgentFailure { error, transcript,
usage, steps }`, para poder inspeccionar o registrar la conversación hasta ese
punto. Los errores del modelo (`AgentError::Model`), los rechazos (`Refused`) y
las respuestas truncadas (`Truncated`) detienen la ejecución. Los reintentos de
errores transitorios ocurren dentro del proveedor.

## Telemetría

Una ejecución abre un span `gen_ai.invoke_agent` con `gen_ai.agent.name`,
`gen_ai.provider.name`, `gen_ai.request.model`, los contadores de pasos y de
llamadas a herramientas y el uso de tokens. Cada llamada a herramienta abre un
span `gen_ai.execute_tool` con `gen_ai.tool.name`, `gen_ai.tool.call.id` y un
resultado (`ok`, `error`, `denied`, `invalid_arguments`, `unknown_tool`,
`timeout`, `panic`, `output_too_large`). Cada llamada al modelo es un span hijo
`gen_ai.chat` del proveedor. Nunca se registran prompts, argumentos ni
resultados.

## Tests

Los tests del agente usan un modelo falso con guion y cubren los límites de
pasos, tokens y plazo, la denegación de aprobación, los errores, timeouts y
panics de herramientas, la ejecución en paralelo y la salida tipada. No
necesitan red.
