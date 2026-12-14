//! Bounded tool-using agents over any Fox [`ChatModel`] (H10-B, #111).
//!
//! An [`Agent`] runs the model in a loop: each step sends the transcript and
//! the tool definitions, executes the requested tool calls (in parallel, up to
//! a limit), and sends the results back, until the model answers without
//! tools. Every run is bounded by [`AgentLimits`]: maximum steps, maximum
//! total tokens, a wall-clock deadline, parallel tool calls, a per-tool
//! timeout and a tool output size.
//!
//! Safety properties:
//! - Tool arguments are validated against the tool's JSON Schema **before**
//!   the approval hook and the handler run.
//! - An optional [`Approval`] hook can deny any call; the denial is returned to
//!   the model as an error tool result.
//! - Tool failures, timeouts and panics become error tool results; they never
//!   abort the run or the process.
//! - The agent never executes model-generated code; it only calls the Rust
//!   handlers you register.
//! - Spans (`gen_ai.invoke_agent`, `gen_ai.execute_tool`) carry names, ids,
//!   counts and outcomes, never prompts, arguments or results.
//!
//! ```
//! use fox_agents::{Agent, Tool};
//! use fox_framework::models::{ChatModel, ChatRequest, ChatResponse, Message, ModelFuture, Part, Role, StopReason, ToolCall, Usage};
//! use serde_json::json;
//! use std::sync::Arc;
//!
//! // A scripted model: first asks for the tool, then answers.
//! struct Scripted;
//! impl ChatModel for Scripted {
//!     fn provider(&self) -> &'static str { "scripted" }
//!     fn model(&self) -> &str { "scripted" }
//!     fn chat(&self, request: ChatRequest) -> ModelFuture<'_, ChatResponse> {
//!         let first = request.messages.len() == 1;
//!         Box::pin(async move {
//!             let (parts, stop_reason) = if first {
//!                 (vec![Part::ToolCall(ToolCall { id: "1".into(), name: "add".into(), arguments: json!({"a": 2, "b": 3}) })], StopReason::ToolUse)
//!             } else {
//!                 (vec![Part::Text { text: "5".into() }], StopReason::EndTurn)
//!             };
//!             Ok(ChatResponse { message: Message { role: Role::Assistant, parts }, stop_reason, usage: Usage::default(), model: "scripted".into() })
//!         })
//!     }
//! }
//!
//! # #[tokio::main(flavor = "current_thread")] async fn main() {
//! let add = Tool::new(
//!     "add",
//!     "Add two integers",
//!     json!({"type": "object", "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}}, "required": ["a", "b"]}),
//!     |args| async move { Ok(json!(args["a"].as_i64().unwrap() + args["b"].as_i64().unwrap())) },
//! ).unwrap();
//! let agent = Agent::new(Arc::new(Scripted)).tool(add).unwrap();
//! let run = agent.run("What is 2 + 3?").await.unwrap();
//! assert_eq!(run.output, "5");
//! assert_eq!(run.steps, 2);
//! # }
//! ```

use fox_framework::models::{
    ChatModel, ChatRequest, Message, ModelError, StopReason, ToolCall, ToolDefinition, ToolResult,
    Usage,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{collections::HashMap, fmt, future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::{
    sync::Semaphore,
    task::JoinSet,
    time::{Instant, timeout_at},
};
use tracing::{Instrument, field::Empty};

/// Boxed future used by tool handlers and approval hooks.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

// ---------------------------------------------------------------------------
// Tools

/// A tool failure. The message is sent back to the model as an error tool
/// result, so do not put secrets in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolError(pub String);

impl ToolError {
    /// A tool failure with a message for the model.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ToolError {}

/// Why a tool definition was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolConfigError {
    /// The name is not 1–64 `[A-Za-z0-9_-]` or is already registered.
    Name,
    /// The schema is not a valid JSON Schema object schema up to 64 KiB.
    Schema,
    /// More tools than [`fox_framework::models::MAX_TOOLS`].
    TooMany,
}

impl fmt::Display for ToolConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Name => "invalid or duplicate tool name",
            Self::Schema => "invalid tool input schema",
            Self::TooMany => "too many tools",
        })
    }
}

impl std::error::Error for ToolConfigError {}

type Handler = Arc<dyn Fn(Value) -> BoxFuture<Result<Value, ToolError>> + Send + Sync>;

/// A typed Rust tool: name, description, JSON Schema and async handler.
#[derive(Clone)]
pub struct Tool {
    definition: ToolDefinition,
    validator: Arc<jsonschema::Validator>,
    handler: Handler,
}

impl fmt::Debug for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tool")
            .field("name", &self.definition.name)
            .finish_non_exhaustive()
    }
}

fn compile(schema: &Value) -> Result<jsonschema::Validator, ToolConfigError> {
    let size = serde_json::to_vec(schema)
        .map_err(|_| ToolConfigError::Schema)?
        .len();
    if size > fox_framework::models::MAX_TOOL_SCHEMA_BYTES
        || schema.get("type").and_then(Value::as_str) != Some("object")
    {
        return Err(ToolConfigError::Schema);
    }
    jsonschema::validator_for(schema).map_err(|_| ToolConfigError::Schema)
}

impl Tool {
    /// A tool whose handler receives the validated JSON arguments.
    pub fn new<F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        handler: F,
    ) -> Result<Self, ToolConfigError>
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, ToolError>> + Send + 'static,
    {
        let name = name.into();
        if !(1..=64).contains(&name.len())
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ToolConfigError::Name);
        }
        let description = description.into();
        if description.len() > 4096 {
            return Err(ToolConfigError::Schema);
        }
        let validator = compile(&input_schema)?;
        Ok(Self {
            definition: ToolDefinition::new(name, description, input_schema),
            validator: Arc::new(validator),
            handler: Arc::new(move |args| Box::pin(handler(args))),
        })
    }

    /// A tool whose handler receives the arguments deserialized into `A`
    /// after schema validation. `input_schema` must describe `A`.
    pub fn typed<A, F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        handler: F,
    ) -> Result<Self, ToolConfigError>
    where
        A: DeserializeOwned + Send + 'static,
        F: Fn(A) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, ToolError>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        Self::new(name, description, input_schema, move |args| {
            let handler = handler.clone();
            async move {
                let args: A = serde_json::from_value(args)
                    .map_err(|_| ToolError::new("arguments do not match the tool's type"))?;
                handler(args).await
            }
        })
    }

    /// A typed tool whose schema is derived from `A` with `schemars`.
    #[cfg(feature = "schemars")]
    pub fn derived<A, F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        handler: F,
    ) -> Result<Self, ToolConfigError>
    where
        A: DeserializeOwned + schemars::JsonSchema + Send + 'static,
        F: Fn(A) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, ToolError>> + Send + 'static,
    {
        let schema =
            serde_json::to_value(schemars::schema_for!(A)).map_err(|_| ToolConfigError::Schema)?;
        Self::typed(name, description, schema, handler)
    }

    /// The definition sent to the model.
    pub fn definition(&self) -> &ToolDefinition {
        &self.definition
    }
}

// ---------------------------------------------------------------------------
// Approval

/// A tool call awaiting approval. Arguments already passed schema validation.
#[derive(Clone, Debug)]
pub struct ApprovalRequest {
    /// Tool name.
    pub tool: String,
    /// Provider call id.
    pub call_id: String,
    /// Validated arguments (untrusted model output).
    pub arguments: Value,
    /// 1-based step number.
    pub step: u32,
}

/// The hook's decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Approval {
    /// Run the call.
    Allow,
    /// Skip it; the reason is sent to the model as an error tool result.
    Deny(String),
}

type ApprovalHook = Arc<dyn Fn(ApprovalRequest) -> BoxFuture<Approval> + Send + Sync>;

// ---------------------------------------------------------------------------
// Limits, results and errors

/// Bounds of one [`Agent::run`].
#[derive(Clone, Debug, PartialEq)]
pub struct AgentLimits {
    /// Model calls per run (1–100).
    pub max_steps: u32,
    /// Input plus output tokens across the run (≥ 1).
    pub max_total_tokens: u64,
    /// Wall-clock deadline of the whole run (1 ms – 1 h).
    pub deadline: Duration,
    /// Tool calls executed at once (1–64).
    pub max_parallel_tools: usize,
    /// Tool calls accepted in one step (1–128); extra calls get error results.
    pub max_tool_calls_per_step: usize,
    /// Deadline of one tool call (1 ms – 10 min), capped by the run deadline.
    pub tool_timeout: Duration,
    /// Largest serialized tool result sent to the model (1 B – 1 MiB).
    pub max_tool_output_bytes: usize,
    /// `max_tokens` of each model call.
    pub max_tokens_per_step: u32,
}

impl Default for AgentLimits {
    fn default() -> Self {
        Self {
            max_steps: 10,
            max_total_tokens: 200_000,
            deadline: Duration::from_secs(300),
            max_parallel_tools: 4,
            max_tool_calls_per_step: 16,
            tool_timeout: Duration::from_secs(30),
            max_tool_output_bytes: 64 * 1024,
            max_tokens_per_step: 4096,
        }
    }
}

impl AgentLimits {
    /// Check every limit is within its documented range.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(1..=100).contains(&self.max_steps) {
            return Err("max_steps must be 1-100");
        }
        if self.max_total_tokens == 0 {
            return Err("max_total_tokens must be positive");
        }
        if self.deadline.is_zero() || self.deadline > Duration::from_secs(3600) {
            return Err("deadline must be 1 ms - 1 h");
        }
        if !(1..=64).contains(&self.max_parallel_tools) {
            return Err("max_parallel_tools must be 1-64");
        }
        if !(1..=128).contains(&self.max_tool_calls_per_step) {
            return Err("max_tool_calls_per_step must be 1-128");
        }
        if self.tool_timeout.is_zero() || self.tool_timeout > Duration::from_secs(600) {
            return Err("tool_timeout must be 1 ms - 10 min");
        }
        if !(1..=1024 * 1024).contains(&self.max_tool_output_bytes) {
            return Err("max_tool_output_bytes must be 1 B - 1 MiB");
        }
        if self.max_tokens_per_step == 0
            || self.max_tokens_per_step > fox_framework::models::MAX_OUTPUT_TOKENS
        {
            return Err("max_tokens_per_step must be 1-1000000");
        }
        Ok(())
    }
}

/// A successful run.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRun<T = String> {
    /// The full conversation, including tool calls and results.
    pub transcript: Vec<Message>,
    /// The final output.
    pub output: T,
    /// Tokens used across all steps.
    pub usage: Usage,
    /// Model calls made.
    pub steps: u32,
}

/// Why a run stopped without a final answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentError {
    /// A model call failed.
    Model(ModelError),
    /// [`AgentLimits::max_steps`] model calls without a final answer.
    StepLimit,
    /// [`AgentLimits::max_total_tokens`] exceeded.
    TokenLimit,
    /// [`AgentLimits::deadline`] expired.
    Deadline,
    /// The model refused.
    Refused,
    /// The final answer was cut by `max_tokens`.
    Truncated,
    /// The final answer is not valid JSON for the requested output schema.
    InvalidOutput,
    /// The agent configuration is invalid.
    Config(&'static str),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Model(error) => write!(f, "agent model call failed: {error}"),
            Self::StepLimit => f.write_str("agent step limit reached"),
            Self::TokenLimit => f.write_str("agent token limit reached"),
            Self::Deadline => f.write_str("agent deadline expired"),
            Self::Refused => f.write_str("model refused"),
            Self::Truncated => f.write_str("final answer truncated by max_tokens"),
            Self::InvalidOutput => f.write_str("final answer does not match the output schema"),
            Self::Config(reason) => write!(f, "invalid agent configuration: {reason}"),
        }
    }
}

impl std::error::Error for AgentError {}

impl AgentError {
    /// Low-cardinality name for `error.type`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Model(error) => error.kind(),
            Self::StepLimit => "step_limit",
            Self::TokenLimit => "token_limit",
            Self::Deadline => "deadline",
            Self::Refused => "refused",
            Self::Truncated => "truncated",
            Self::InvalidOutput => "invalid_output",
            Self::Config(_) => "config",
        }
    }
}

/// A failed run, with the transcript so far for inspection.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentFailure {
    /// Why it stopped.
    pub error: AgentError,
    /// Conversation up to the failure.
    pub transcript: Vec<Message>,
    /// Tokens used.
    pub usage: Usage,
    /// Model calls made.
    pub steps: u32,
}

impl fmt::Display for AgentFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for AgentFailure {}

// ---------------------------------------------------------------------------
// Agent

/// A bounded agent: a model, a system prompt, tools, limits and an optional
/// approval hook. Cheap to clone; runs are independent.
#[derive(Clone)]
pub struct Agent {
    name: String,
    model: Arc<dyn ChatModel>,
    system: Option<String>,
    tools: Vec<Tool>,
    index: HashMap<String, usize>,
    limits: AgentLimits,
    approval: Option<ApprovalHook>,
}

impl fmt::Debug for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Agent")
            .field("name", &self.name)
            .field("model", &self.model.model())
            .field("tools", &self.tools)
            .field("limits", &self.limits)
            .field("approval", &self.approval.is_some())
            .finish_non_exhaustive()
    }
}

struct Outcome {
    result: ToolResult,
    kind: &'static str,
}

impl Agent {
    /// An agent named `agent` with default limits and no tools.
    pub fn new(model: Arc<dyn ChatModel>) -> Self {
        Self {
            name: "agent".into(),
            model,
            system: None,
            tools: Vec::new(),
            index: HashMap::new(),
            limits: AgentLimits::default(),
            approval: None,
        }
    }

    /// Name recorded as `gen_ai.agent.name` (low cardinality).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Set the system prompt.
    pub fn system(mut self, system: impl Into<String>) -> Self {
        self.system = Some(system.into());
        self
    }

    /// Register a tool.
    pub fn tool(mut self, tool: Tool) -> Result<Self, ToolConfigError> {
        if self.tools.len() >= fox_framework::models::MAX_TOOLS {
            return Err(ToolConfigError::TooMany);
        }
        if self.index.contains_key(&tool.definition.name) {
            return Err(ToolConfigError::Name);
        }
        self.index
            .insert(tool.definition.name.clone(), self.tools.len());
        self.tools.push(tool);
        Ok(self)
    }

    /// Set the limits (checked when a run starts).
    pub fn limits(mut self, limits: AgentLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Ask `hook` before every tool call.
    pub fn approval<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(ApprovalRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Approval> + Send + 'static,
    {
        self.approval = Some(Arc::new(move |request| Box::pin(hook(request))));
        self
    }

    /// Run with one user message and return the final text.
    pub async fn run(&self, prompt: &str) -> Result<AgentRun, AgentFailure> {
        self.run_messages(vec![Message::user(prompt)]).await
    }

    /// Run from an existing conversation and return the final text.
    pub async fn run_messages(&self, messages: Vec<Message>) -> Result<AgentRun, AgentFailure> {
        self.execute(messages, None).await
    }

    /// Run and parse the final answer as JSON matching `output_schema`, then
    /// deserialize it into `T`. The schema is added to the system prompt.
    pub async fn run_typed<T: DeserializeOwned>(
        &self,
        prompt: &str,
        output_schema: &Value,
    ) -> Result<AgentRun<T>, AgentFailure> {
        let fail = |error| AgentFailure {
            error,
            transcript: Vec::new(),
            usage: Usage::default(),
            steps: 0,
        };
        let validator = jsonschema::validator_for(output_schema)
            .map_err(|_| fail(AgentError::Config("invalid output schema")))?;
        let schema = serde_json::to_string(output_schema)
            .map_err(|_| fail(AgentError::Config("invalid output schema")))?;
        let instruction = format!(
            "When you have finished, answer with only one JSON value matching this JSON Schema, \
             without markdown or explanations. Schema: {schema}"
        );
        let run = self
            .execute(vec![Message::user(prompt)], Some(instruction))
            .await?;
        let parsed = serde_json::from_str::<Value>(run.output.trim())
            .ok()
            .filter(|value| validator.is_valid(value))
            .and_then(|value| serde_json::from_value::<T>(value).ok());
        match parsed {
            Some(output) => Ok(AgentRun {
                transcript: run.transcript,
                output,
                usage: run.usage,
                steps: run.steps,
            }),
            None => Err(AgentFailure {
                error: AgentError::InvalidOutput,
                transcript: run.transcript,
                usage: run.usage,
                steps: run.steps,
            }),
        }
    }

    async fn execute(
        &self,
        messages: Vec<Message>,
        extra_system: Option<String>,
    ) -> Result<AgentRun, AgentFailure> {
        let span = tracing::info_span!(
            target: "fox::gen_ai",
            "gen_ai.invoke_agent",
            otel.name = %format_args!("invoke_agent {}", self.name),
            gen_ai.operation.name = "invoke_agent",
            gen_ai.agent.name = %self.name,
            gen_ai.provider.name = self.model.provider(),
            gen_ai.request.model = %self.model.model(),
            fox.agent.steps = Empty,
            fox.agent.tool_calls = Empty,
            gen_ai.usage.input_tokens = Empty,
            gen_ai.usage.output_tokens = Empty,
            error.type = Empty,
            otel.status_code = Empty,
        );
        let mut state = State {
            transcript: messages,
            usage: Usage::default(),
            steps: 0,
            tool_calls: 0,
        };
        let result = self
            .drive(&mut state, extra_system)
            .instrument(span.clone())
            .await;
        span.record("fox.agent.steps", state.steps);
        span.record("fox.agent.tool_calls", state.tool_calls);
        span.record("gen_ai.usage.input_tokens", state.usage.input_tokens);
        span.record("gen_ai.usage.output_tokens", state.usage.output_tokens);
        match result {
            Ok(output) => Ok(AgentRun {
                transcript: state.transcript,
                output,
                usage: state.usage,
                steps: state.steps,
            }),
            Err(error) => {
                span.record("error.type", error.kind());
                span.record("otel.status_code", "ERROR");
                Err(AgentFailure {
                    error,
                    transcript: state.transcript,
                    usage: state.usage,
                    steps: state.steps,
                })
            }
        }
    }

    async fn drive(
        &self,
        state: &mut State,
        extra_system: Option<String>,
    ) -> Result<String, AgentError> {
        self.limits.validate().map_err(AgentError::Config)?;
        let deadline = Instant::now() + self.limits.deadline;
        let system = match (&self.system, extra_system) {
            (Some(system), Some(extra)) => Some(format!("{system}\n\n{extra}")),
            (system, extra) => extra.or_else(|| system.clone()),
        };
        let definitions: Vec<ToolDefinition> =
            self.tools.iter().map(|t| t.definition.clone()).collect();
        loop {
            if state.steps >= self.limits.max_steps {
                return Err(AgentError::StepLimit);
            }
            if state.usage.total() >= self.limits.max_total_tokens {
                return Err(AgentError::TokenLimit);
            }
            if Instant::now() >= deadline {
                return Err(AgentError::Deadline);
            }
            state.steps += 1;
            let mut request = ChatRequest::new(state.transcript.clone())
                .max_tokens(self.limits.max_tokens_per_step);
            request.system = system.clone();
            request.tools = definitions.clone();
            let response = timeout_at(deadline, self.model.chat(request))
                .await
                .map_err(|_| AgentError::Deadline)?
                .map_err(AgentError::Model)?;
            state.usage.add(response.usage);
            let calls: Vec<ToolCall> = response.tool_calls().cloned().collect();
            let text = response.text();
            let stop_reason = response.stop_reason;
            state.transcript.push(response.message);
            if state.usage.total() > self.limits.max_total_tokens {
                return Err(AgentError::TokenLimit);
            }
            if calls.is_empty() {
                return match stop_reason {
                    StopReason::Refusal => Err(AgentError::Refused),
                    StopReason::MaxTokens => Err(AgentError::Truncated),
                    _ => Ok(text),
                };
            }
            if stop_reason == StopReason::MaxTokens {
                // Tool arguments may be incomplete: do not run them.
                return Err(AgentError::Truncated);
            }
            state.tool_calls += calls.len() as u64;
            let (results, expired) = self.run_tools(calls, state.steps, deadline).await;
            // Every call gets a result, even on expiry, so the transcript can resume.
            state.transcript.push(Message::tool_results(results));
            if expired {
                return Err(AgentError::Deadline);
            }
        }
    }

    async fn run_tools(
        &self,
        calls: Vec<ToolCall>,
        step: u32,
        deadline: Instant,
    ) -> (Vec<ToolResult>, bool) {
        let slots = Arc::new(Semaphore::new(self.limits.max_parallel_tools));
        let mut set = JoinSet::new();
        let mut results: Vec<Option<ToolResult>> = vec![None; calls.len()];
        let mut positions = HashMap::new();
        for (position, call) in calls.iter().cloned().enumerate() {
            if position >= self.limits.max_tool_calls_per_step {
                results[position] = Some(error_result(&call, "too many tool calls in one step"));
                continue;
            }
            let span = tracing::info_span!(
                target: "fox::gen_ai",
                "gen_ai.execute_tool",
                otel.name = %format_args!("execute_tool {}", call.name),
                gen_ai.operation.name = "execute_tool",
                gen_ai.tool.name = %call.name,
                gen_ai.tool.call.id = %call.id,
                fox.tool.outcome = Empty,
            );
            let tool = self.index.get(&call.name).map(|&i| self.tools[i].clone());
            let approval = self.approval.clone();
            let slots = slots.clone();
            let limits = self.limits.clone();
            let task_span = span.clone();
            let handle = set.spawn(
                async move {
                    let _slot = slots.acquire_owned().await.ok();
                    let outcome = execute_one(tool, call, approval, step, &limits).await;
                    task_span.record("fox.tool.outcome", outcome.kind);
                    (position, outcome.result)
                }
                .instrument(span),
            );
            positions.insert(handle.id(), position);
        }
        let mut expired = false;
        loop {
            let joined = match timeout_at(deadline, set.join_next_with_id()).await {
                Ok(Some(joined)) => joined,
                Ok(None) => break,
                Err(_) => {
                    // Cancel unfinished calls; their inner tasks abort on drop.
                    set.abort_all();
                    expired = true;
                    break;
                }
            };
            match joined {
                Ok((_, (position, result))) => results[position] = Some(result),
                Err(error) => {
                    if let Some(&position) = positions.get(&error.id()) {
                        results[position] = Some(error_result(&calls[position], "tool failed"));
                    }
                }
            }
        }
        let missing = if expired {
            "deadline expired"
        } else {
            "tool failed"
        };
        let results = results
            .into_iter()
            .zip(&calls)
            .map(|(result, call)| result.unwrap_or_else(|| error_result(call, missing)))
            .collect();
        (results, expired)
    }
}

struct State {
    transcript: Vec<Message>,
    usage: Usage,
    steps: u32,
    tool_calls: u64,
}

/// Aborts a spawned task when dropped, so cancelling a run (deadline, a
/// dropped future) never leaves a handler or hook running detached.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn error_result(call: &ToolCall, message: &str) -> ToolResult {
    ToolResult {
        call_id: call.id.clone(),
        name: call.name.clone(),
        content: message.to_owned(),
        is_error: true,
    }
}

async fn execute_one(
    tool: Option<Tool>,
    call: ToolCall,
    approval: Option<ApprovalHook>,
    step: u32,
    limits: &AgentLimits,
) -> Outcome {
    let fail = |kind, message: &str| Outcome {
        result: error_result(&call, message),
        kind,
    };
    let Some(tool) = tool else {
        return fail("unknown_tool", "unknown tool");
    };
    if !tool.validator.is_valid(&call.arguments) {
        return fail(
            "invalid_arguments",
            "arguments do not match the tool's input schema",
        );
    }
    if let Some(hook) = approval {
        let request = ApprovalRequest {
            tool: call.name.clone(),
            call_id: call.id.clone(),
            arguments: call.arguments.clone(),
            step,
        };
        // A panicking hook denies the call.
        let handle = tokio::spawn(hook(request));
        let _guard = AbortOnDrop(handle.abort_handle());
        let decision = handle
            .await
            .unwrap_or(Approval::Deny("approval failed".into()));
        if let Approval::Deny(reason) = decision {
            return fail("denied", &format!("call denied: {reason}"));
        }
    }
    // The run deadline is enforced by the caller, which then records
    // "deadline expired" for this call.
    let tool_deadline = Instant::now() + limits.tool_timeout;
    // Run the handler in its own task so a panic is contained.
    // The guard aborts it if this future is dropped (run deadline, cancel).
    let handle = tokio::spawn((tool.handler)(call.arguments.clone()));
    let _guard = AbortOnDrop(handle.abort_handle());
    let joined = match timeout_at(tool_deadline, handle).await {
        Err(_) => return fail("timeout", "tool timed out"),
        Ok(joined) => joined,
    };
    match joined {
        Err(_) => fail("panic", "tool failed"),
        Ok(Err(error)) => {
            let mut message = error.0;
            truncate(&mut message, limits.max_tool_output_bytes);
            Outcome {
                result: ToolResult {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    content: message,
                    is_error: true,
                },
                kind: "error",
            }
        }
        Ok(Ok(value)) => {
            let content = match value {
                Value::String(text) => text,
                other => other.to_string(),
            };
            if content.len() > limits.max_tool_output_bytes {
                return fail("output_too_large", "tool output too large");
            }
            Outcome {
                result: ToolResult {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    content,
                    is_error: false,
                },
                kind: "ok",
            }
        }
    }
}

fn truncate(text: &mut String, limit: usize) {
    if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

/// Collect the tool definitions of `tools`, e.g. for a manual request.
pub fn definitions<'a>(tools: impl IntoIterator<Item = &'a Tool>) -> Vec<ToolDefinition> {
    tools
        .into_iter()
        .map(|tool| tool.definition.clone())
        .collect()
}
