//! The agent loop against a scripted fake model (no network).

use fox_agents::{Agent, AgentError, AgentLimits, Approval, Tool, ToolError};
use fox_framework::models::{
    ChatModel, ChatRequest, ChatResponse, Message, ModelError, ModelFuture, Part, Role, StopReason,
    ToolCall, Usage,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

/// Replays scripted turns and records every request it receives.
struct Scripted {
    turns: Mutex<VecDeque<Result<ChatResponse, ModelError>>>,
    requests: Mutex<Vec<ChatRequest>>,
    delay: Duration,
}

impl Scripted {
    fn new(turns: Vec<Result<ChatResponse, ModelError>>) -> Arc<Self> {
        Self::slow(turns, Duration::ZERO)
    }

    fn slow(turns: Vec<Result<ChatResponse, ModelError>>, delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(turns.into()),
            requests: Mutex::new(Vec::new()),
            delay,
        })
    }

    fn last_results(&self) -> Vec<(String, String, bool)> {
        let requests = self.requests.lock().unwrap();
        let last = requests.last().unwrap().messages.last().unwrap().clone();
        last.parts
            .into_iter()
            .filter_map(|part| match part {
                Part::ToolResult(r) => Some((r.call_id, r.content, r.is_error)),
                _ => None,
            })
            .collect()
    }
}

impl ChatModel for Scripted {
    fn provider(&self) -> &'static str {
        "scripted"
    }
    fn model(&self) -> &str {
        "scripted-1"
    }
    fn chat(&self, request: ChatRequest) -> ModelFuture<'_, ChatResponse> {
        self.requests.lock().unwrap().push(request);
        let turn = self
            .turns
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(ModelError::InvalidResponse));
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            turn
        })
    }
}

fn usage(tokens: u64) -> Usage {
    Usage {
        input_tokens: tokens,
        output_tokens: tokens,
    }
}

fn calls(calls: &[(&str, &str, Value)]) -> Result<ChatResponse, ModelError> {
    Ok(ChatResponse {
        message: Message {
            role: Role::Assistant,
            parts: calls
                .iter()
                .map(|(id, name, arguments)| {
                    Part::ToolCall(ToolCall {
                        id: (*id).into(),
                        name: (*name).into(),
                        arguments: arguments.clone(),
                    })
                })
                .collect(),
        },
        stop_reason: StopReason::ToolUse,
        usage: usage(10),
        model: "scripted-1".into(),
    })
}

fn answer(text: &str) -> Result<ChatResponse, ModelError> {
    Ok(ChatResponse {
        message: Message::assistant(text),
        stop_reason: StopReason::EndTurn,
        usage: usage(10),
        model: "scripted-1".into(),
    })
}

fn number_schema() -> Value {
    json!({"type": "object", "properties": {"n": {"type": "integer"}}, "required": ["n"], "additionalProperties": false})
}

#[derive(Deserialize)]
struct N {
    n: i64,
}

fn double() -> Tool {
    Tool::typed(
        "double",
        "Double a number",
        number_schema(),
        |args: N| async move { Ok(json!(args.n * 2)) },
    )
    .unwrap()
}

#[tokio::test]
async fn runs_tools_and_returns_the_transcript() {
    let model = Scripted::new(vec![
        calls(&[("a", "double", json!({"n": 21}))]),
        answer("42"),
    ]);
    let agent = Agent::new(model.clone())
        .system("math")
        .tool(double())
        .unwrap();
    let run = agent.run("double 21").await.unwrap();
    assert_eq!(run.output, "42");
    assert_eq!(run.steps, 2);
    assert_eq!(run.usage.total(), 40);
    assert_eq!(run.transcript.len(), 4);
    assert_eq!(model.last_results(), vec![("a".into(), "42".into(), false)]);
    let first = &model.requests.lock().unwrap()[0];
    assert_eq!(first.system.as_deref(), Some("math"));
    assert_eq!(first.tools[0].name, "double");
}

#[tokio::test]
async fn invalid_arguments_unknown_tools_errors_and_panics_become_results() {
    let fails = Tool::new(
        "fails",
        "always fails",
        json!({"type": "object"}),
        |_| async { Err(ToolError::new("database unavailable")) },
    )
    .unwrap();
    let panics = Tool::new("panics", "panics", json!({"type": "object"}), |_| async {
        if true {
            panic!("boom");
        }
        Ok(Value::Null)
    })
    .unwrap();
    let model = Scripted::new(vec![
        calls(&[
            ("1", "double", json!({"n": "not a number"})),
            ("2", "missing", json!({})),
            ("3", "fails", json!({})),
            ("4", "panics", json!({})),
            ("5", "double", json!({"n": 2})),
        ]),
        answer("done"),
    ]);
    let agent = Agent::new(model.clone())
        .tool(double())
        .unwrap()
        .tool(fails)
        .unwrap()
        .tool(panics)
        .unwrap();
    let run = agent.run("go").await.unwrap();
    assert_eq!(run.output, "done");
    let results = model.last_results();
    assert_eq!(results.len(), 5);
    assert!(results[0].2 && results[0].1.contains("input schema"));
    assert!(results[1].2 && results[1].1.contains("unknown tool"));
    assert_eq!(
        results[2],
        ("3".into(), "database unavailable".into(), true)
    );
    assert_eq!(results[3], ("4".into(), "tool failed".into(), true));
    assert_eq!(results[4], ("5".into(), "4".into(), false));
}

#[tokio::test]
async fn approval_can_deny_calls() {
    let ran = Arc::new(AtomicUsize::new(0));
    let counter = ran.clone();
    let guarded = Tool::new("delete", "delete a record", number_schema(), move |_| {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(json!("deleted"))
        }
    })
    .unwrap();
    let model = Scripted::new(vec![
        calls(&[
            ("1", "delete", json!({"n": 1})),
            ("2", "delete", json!({"n": 2})),
        ]),
        answer("ok"),
    ]);
    let agent = Agent::new(model.clone())
        .tool(guarded)
        .unwrap()
        .approval(|request| async move {
            assert_eq!(request.step, 1);
            if request.arguments["n"] == 1 {
                Approval::Allow
            } else {
                Approval::Deny("not allowed".into())
            }
        });
    agent.run("delete").await.unwrap();
    assert_eq!(ran.load(Ordering::SeqCst), 1);
    let results = model.last_results();
    assert_eq!(results[0], ("1".into(), "deleted".into(), false));
    assert_eq!(
        results[1],
        ("2".into(), "call denied: not allowed".into(), true)
    );
}

#[tokio::test]
async fn parallel_tools_respect_the_limit() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (a, p) = (active.clone(), peak.clone());
    let slow = Tool::new("slow", "slow", json!({"type": "object"}), move |_| {
        let (active, peak) = (a.clone(), p.clone());
        async move {
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(40)).await;
            active.fetch_sub(1, Ordering::SeqCst);
            Ok(json!("ok"))
        }
    })
    .unwrap();
    let batch: Vec<(String, &str, Value)> =
        (0..6).map(|i| (i.to_string(), "slow", json!({}))).collect();
    let refs: Vec<(&str, &str, Value)> = batch
        .iter()
        .map(|(i, n, v)| (i.as_str(), *n, v.clone()))
        .collect();
    let model = Scripted::new(vec![calls(&refs), answer("done")]);
    let limits = AgentLimits {
        max_parallel_tools: 2,
        ..AgentLimits::default()
    };
    let started = std::time::Instant::now();
    Agent::new(model.clone())
        .tool(slow)
        .unwrap()
        .limits(limits)
        .run("go")
        .await
        .unwrap();
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    assert!(started.elapsed() >= Duration::from_millis(110));
    // Results keep the order of the calls.
    let ids: Vec<String> = model.last_results().into_iter().map(|r| r.0).collect();
    assert_eq!(ids, ["0", "1", "2", "3", "4", "5"]);
}

#[tokio::test]
async fn step_token_and_deadline_limits() {
    let looping = || calls(&[("x", "double", json!({"n": 1}))]);
    let model = Scripted::new(vec![looping(), looping(), looping(), looping()]);
    let limits = AgentLimits {
        max_steps: 3,
        ..AgentLimits::default()
    };
    let failure = Agent::new(model)
        .tool(double())
        .unwrap()
        .limits(limits)
        .run("go")
        .await
        .unwrap_err();
    assert_eq!(failure.error, AgentError::StepLimit);
    assert_eq!(failure.steps, 3);
    assert_eq!(failure.transcript.len(), 7);

    let model = Scripted::new(vec![looping(), looping(), looping()]);
    let limits = AgentLimits {
        max_total_tokens: 30,
        ..AgentLimits::default()
    };
    let failure = Agent::new(model)
        .tool(double())
        .unwrap()
        .limits(limits)
        .run("go")
        .await
        .unwrap_err();
    assert_eq!(failure.error, AgentError::TokenLimit);
    assert_eq!(failure.usage.total(), 40);

    let model = Scripted::slow(vec![answer("late")], Duration::from_millis(200));
    let limits = AgentLimits {
        deadline: Duration::from_millis(50),
        ..AgentLimits::default()
    };
    let failure = Agent::new(model)
        .limits(limits)
        .run("go")
        .await
        .unwrap_err();
    assert_eq!(failure.error, AgentError::Deadline);

    let hang = Tool::new("hang", "never ends", json!({"type": "object"}), |_| async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Ok(Value::Null)
    })
    .unwrap();
    let model = Scripted::new(vec![
        calls(&[("h", "hang", json!({}))]),
        answer("recovered"),
    ]);
    let limits = AgentLimits {
        tool_timeout: Duration::from_millis(20),
        ..AgentLimits::default()
    };
    let model_ref = model.clone();
    let run = Agent::new(model)
        .tool(hang)
        .unwrap()
        .limits(limits)
        .run("go")
        .await
        .unwrap();
    assert_eq!(run.output, "recovered");
    assert_eq!(model_ref.last_results()[0].1, "tool timed out");
}

#[tokio::test]
async fn model_errors_refusals_and_truncation_stop_the_run() {
    let model = Scripted::new(vec![Err(ModelError::RateLimited { retry_after: None })]);
    let failure = Agent::new(model).run("go").await.unwrap_err();
    assert_eq!(
        failure.error,
        AgentError::Model(ModelError::RateLimited { retry_after: None })
    );

    let mut refused = answer("");
    refused.as_mut().unwrap().stop_reason = StopReason::Refusal;
    assert_eq!(
        Agent::new(Scripted::new(vec![refused]))
            .run("go")
            .await
            .unwrap_err()
            .error,
        AgentError::Refused
    );

    // Truncated tool calls are never executed.
    let mut truncated = calls(&[("t", "double", json!({"n": 1}))]);
    truncated.as_mut().unwrap().stop_reason = StopReason::MaxTokens;
    let model = Scripted::new(vec![truncated]);
    let failure = Agent::new(model)
        .tool(double())
        .unwrap()
        .run("go")
        .await
        .unwrap_err();
    assert_eq!(failure.error, AgentError::Truncated);
}

#[tokio::test]
async fn typed_output_is_validated() {
    #[derive(Deserialize, Debug, PartialEq)]
    struct Verdict {
        score: u8,
    }
    let schema = json!({"type": "object", "properties": {"score": {"type": "integer", "maximum": 10}}, "required": ["score"]});
    let model = Scripted::new(vec![answer("{\"score\": 7}")]);
    let run = Agent::new(model.clone())
        .system("judge")
        .run_typed::<Verdict>("rate", &schema)
        .await
        .unwrap();
    assert_eq!(run.output, Verdict { score: 7 });
    let system = model.requests.lock().unwrap()[0].system.clone().unwrap();
    assert!(system.starts_with("judge") && system.contains("\"maximum\":10"));

    let model = Scripted::new(vec![answer("{\"score\": 11}")]);
    let failure = Agent::new(model)
        .run_typed::<Verdict>("rate", &schema)
        .await
        .unwrap_err();
    assert_eq!(failure.error, AgentError::InvalidOutput);
}

fn slow_side_effect(counter: Arc<AtomicUsize>, delay: Duration) -> Tool {
    Tool::new(
        "write",
        "slow write",
        json!({"type": "object"}),
        move |_| {
            let counter = counter.clone();
            async move {
                tokio::time::sleep(delay).await;
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(json!("committed"))
            }
        },
    )
    .unwrap()
}

#[tokio::test]
async fn deadline_cancels_tools_and_leaves_a_resumable_transcript() {
    let writes = Arc::new(AtomicUsize::new(0));
    let model = Scripted::new(vec![calls(&[
        ("w1", "write", json!({})),
        ("w2", "double", json!({"n": 4})),
    ])]);
    let limits = AgentLimits {
        deadline: Duration::from_millis(60),
        ..AgentLimits::default()
    };
    let failure = Agent::new(model)
        .tool(slow_side_effect(writes.clone(), Duration::from_millis(200)))
        .unwrap()
        .tool(double())
        .unwrap()
        .limits(limits)
        .run("go")
        .await
        .unwrap_err();
    assert_eq!(failure.error, AgentError::Deadline);
    // Every tool call has a result, so the transcript can be sent again.
    let last = failure.transcript.last().unwrap();
    assert_eq!(last.role, Role::User);
    let results: Vec<_> = last
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::ToolResult(r) => Some((r.call_id.as_str(), r.content.as_str(), r.is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [("w1", "deadline expired", true), ("w2", "8", false)]
    );
    // The slow handler was cancelled: its side effect never happens.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn dropping_a_run_cancels_running_tools_and_hooks() {
    let writes = Arc::new(AtomicUsize::new(0));
    let approvals = Arc::new(AtomicUsize::new(0));
    let model = Scripted::new(vec![calls(&[("w", "write", json!({}))])]);
    let agent = Agent::new(model.clone())
        .tool(slow_side_effect(writes.clone(), Duration::from_millis(150)))
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(40), agent.run("go"))
            .await
            .is_err()
    );
    let seen = approvals.clone();
    let model = Scripted::new(vec![calls(&[("w", "write", json!({}))])]);
    let hooked = Agent::new(model)
        .tool(slow_side_effect(writes.clone(), Duration::ZERO))
        .unwrap()
        .approval(move |_| {
            let seen = seen.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                seen.fetch_add(1, Ordering::SeqCst);
                Approval::Allow
            }
        });
    assert!(
        tokio::time::timeout(Duration::from_millis(40), hooked.run("go"))
            .await
            .is_err()
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    assert_eq!(approvals.load(Ordering::SeqCst), 0);
}

#[cfg(feature = "schemars")]
#[tokio::test]
async fn schemas_can_be_derived_from_serde_types() {
    #[derive(Deserialize, schemars::JsonSchema)]
    struct Args {
        n: i64,
    }
    let tool = Tool::derived("triple", "Triple a number", |args: Args| async move {
        Ok(json!(args.n * 3))
    })
    .unwrap();
    assert_eq!(tool.definition().input_schema["required"][0], "n");
    let model = Scripted::new(vec![
        calls(&[("1", "triple", json!({"n": 2}))]),
        answer("6"),
    ]);
    Agent::new(model.clone())
        .tool(tool)
        .unwrap()
        .run("go")
        .await
        .unwrap();
    assert_eq!(model.last_results()[0].1, "6");
}

#[test]
fn invalid_tools_and_limits_are_rejected() {
    let noop = |_| async { Ok(Value::Null) };
    assert!(Tool::new("bad name", "", json!({"type": "object"}), noop).is_err());
    assert!(Tool::new("t", "", json!({"type": "string"}), noop).is_err());
    assert!(Tool::new("t", "", json!({"type": "object", "properties": 3}), noop).is_err());
    let model = Scripted::new(vec![]);
    let agent = Agent::new(model).tool(double()).unwrap();
    assert!(agent.clone().tool(double()).is_err());
    let limits = AgentLimits {
        max_steps: 0,
        ..AgentLimits::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let failure = runtime
        .block_on(agent.limits(limits).run("go"))
        .unwrap_err();
    assert!(matches!(failure.error, AgentError::Config(_)));
}
