# Agents: bounded tool loops over any model

[Guide](index.md) | [Español](../es/agents.md)

**Status:** available in the `fox-agents` crate. Tracked in
[#111](https://github.com/lnavarrocarter/fox-framework/issues/111); it builds on
the [model contract](models.md).

An `Agent` runs a `ChatModel` in a loop. Each step sends the transcript and the
tool definitions; when the model asks for tools, the agent validates and runs
them, sends the results back and calls the model again. The run ends when the
model answers without tools, or when a limit is reached. It works with every
provider: Anthropic, Ollama, GitHub Models or any OpenAI-compatible endpoint.

## Tools

A tool is a name, a description, a JSON Schema for its arguments and an async
Rust handler that returns JSON. The schema is explicit, or derived from a serde
type with the optional `schemars` feature:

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

With `features = ["schemars"]`, `Tool::derived::<Args>(name, description,
handler)` builds the schema from a type that derives `schemars::JsonSchema`.

## Safety

- **Validation first.** Arguments are checked against the tool's JSON Schema
  before the approval hook and the handler run. Invalid arguments, unknown
  tools and calls beyond the per-step limit become error tool results.
- **Approval.** `Agent::approval` registers an async hook called for every
  tool call with the tool name, call id, validated arguments and step. It
  returns `Approval::Allow` or `Approval::Deny(reason)`; a denial is sent to
  the model as an error tool result, and a failing hook denies.
- **Failures are results.** A tool error, timeout or panic becomes an error
  tool result (`is_error: true`) that the model can react to. Handlers run in
  their own tasks, so a panic never aborts the run or the process. Messages
  from `ToolError` go to the model: keep secrets out of them.
- **No code execution.** The agent only calls the Rust handlers you register;
  it never runs code the model writes.
- **Truncation.** Tool calls in a response cut by `max_tokens` are not run.

## Limits

| Limit | Default | Range | When exceeded |
| --- | --- | --- | --- |
| `max_steps` (model calls) | 10 | 1 – 100 | `AgentError::StepLimit` |
| `max_total_tokens` | 200 000 | ≥ 1 | `AgentError::TokenLimit` |
| `deadline` (whole run) | 5 min | 1 ms – 1 h | `AgentError::Deadline` |
| `max_parallel_tools` | 4 | 1 – 64 | calls wait for a slot |
| `max_tool_calls_per_step` | 16 | 1 – 128 | extra calls get error results |
| `tool_timeout` | 30 s | 1 ms – 10 min | error result `tool timed out` |
| `max_tool_output_bytes` | 64 KiB | 1 B – 1 MiB | error result |
| `max_tokens_per_step` | 4096 | 1 – 1 000 000 | sent as `max_tokens` |

Tool calls of one step run in parallel up to `max_parallel_tools`; their
results are returned in call order, in one message. The token limit counts
input and output tokens reported by the provider. When the deadline expires
during tool execution, unfinished handlers and approval hooks are cancelled,
and each of their calls gets a `deadline expired` error result, so the failure
transcript can be sent to a provider again. Dropping a run future cancels them
too.

## Results

`run` and `run_messages` return `AgentRun { transcript, output, usage, steps }`
with the final text as `output`. `run_typed::<T>(prompt, &schema)` adds the
schema to the system prompt, then parses the final answer as JSON, validates it
against the schema and deserializes it into `T`; otherwise it fails with
`AgentError::InvalidOutput`. Failures are `AgentFailure { error, transcript,
usage, steps }`, so the conversation so far can be inspected or logged.
Model errors (`AgentError::Model`), refusals (`Refused`) and truncated answers
(`Truncated`) stop the run. Retries of transient model errors happen inside
the provider.

## Telemetry

A run opens a `gen_ai.invoke_agent` span with `gen_ai.agent.name`,
`gen_ai.provider.name`, `gen_ai.request.model`, the step and tool call counts
and the token usage. Each tool call opens a `gen_ai.execute_tool` span with
`gen_ai.tool.name`, `gen_ai.tool.call.id` and an outcome (`ok`, `error`,
`denied`, `invalid_arguments`, `unknown_tool`, `timeout`, `panic`,
`output_too_large`). Each model call is a child `gen_ai.chat` span from the
provider. Prompts, arguments and results are never recorded.

## Tests

The agent tests use a scripted fake model and cover the step, token and
deadline limits, approval denial, tool errors, timeouts and panics, parallel
execution and typed output. They need no network.
