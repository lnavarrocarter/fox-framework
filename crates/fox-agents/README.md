# fox-agents

Bounded tool-using agents over any
[Fox](https://github.com/lnavarrocarter/fox-framework) `ChatModel` (Anthropic,
Ollama, GitHub Models or any OpenAI-compatible endpoint):

- typed Rust tools with a JSON Schema (explicit, or derived from a serde type
  with the `schemars` feature) and async handlers returning JSON;
- arguments validated before an optional approval hook and the handler;
- tool errors, timeouts and panics returned to the model as error results;
- limits on steps, total tokens, wall-clock time, parallel tool calls, tool
  time and tool output size;
- `gen_ai.invoke_agent` and `gen_ai.execute_tool` spans without content;
- no execution of model-generated code.

```rust
use fox_agents::{Agent, Approval, Tool};

let agent = Agent::new(model)
    .system("You manage the inventory.")
    .tool(stock_tool)?
    .approval(|call| async move {
        if call.tool == "delete" { Approval::Deny("needs a human".into()) } else { Approval::Allow }
    });
let run = agent.run("How many units of FOX-1 are left?").await?;
println!("{}", run.output);
```

See the guide: [English](../../docs/en/agents.md) · [Español](../../docs/es/agents.md).
