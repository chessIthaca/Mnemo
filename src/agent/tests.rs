// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

use super::context;
use super::loop_impl::{AgentLoop, AgentLoopConfig};
use crate::config::SafetyMode;
use crate::memory::embedder::HashEmbedder;
use crate::memory::{MemoryStore, MemoryTier};
use crate::provider::{
    Capabilities, FinishReason, LlmClient, LlmEvent, Message, ProviderKind, Role,
    ToolSchema,
};
use crate::runtime::{AgentEvent, PhaseKind};

/// The concrete app workflow behind a loop's neutral handle (2b.3): the
/// tests read the rich surface through the same app→app downcast the IPC
/// uses.
fn concrete(
    handle: &std::sync::Arc<dyn crate::agent::workflow_handle::AgentWorkflowHandle>,
) -> std::sync::Arc<tokio::sync::Mutex<crate::app::workflow::Workflow>> {
    handle
        .as_any_arc()
        .downcast_ref::<std::sync::Arc<tokio::sync::Mutex<crate::app::workflow::Workflow>>>()
        .expect("the loop's workflow handle wraps the concrete app workflow")
        .clone()
}
use crate::tool::agent::sandbox::Sandbox;
use crate::tool::agent::{
    file_write::FileWriteTool, git::GitTool, read_files::ReadFilesTool,
    sandbox::link_fixture::plant_dir_link,
};
use crate::tool::memory::retrieval::MemorySearchTool;
use crate::tool::memory::MemoryWriteTool;
use crate::app::tool::workflow::plan::{CompleteStepTool, CreatePlanTool};
use crate::tool::Tool;
use crate::tool::ToolRegistry;
use crate::app::workflow::Workflow;
use async_trait::async_trait;
use futures::stream::BoxStream;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use tempfile::tempdir;
use tokio::sync::{mpsc, Mutex};

/// Build an [`AgentLoopConfig`] with the common test defaults: Autonomous
/// safety mode, a 128 K / 50% context manager, no memory, no vision. The
/// four varying args (provider, tools, workflow, sandbox) are passed in;
/// everything else is the same across nearly every test.
fn test_config(
    provider: Arc<dyn LlmClient>,
    tools: Arc<ToolRegistry>,
    workflow: Arc<Mutex<Workflow>>,
    sandbox: Arc<Sandbox>,
) -> AgentLoopConfig {
    AgentLoopConfig {
        provider,
        tools,
        workflow: crate::app::workflow::as_handle(workflow.clone()),
        sandbox,
        safety_mode: SafetyMode::Autonomous,
        context_manager: context::ContextManager::new(128_000, 0.5),
        memory: None,
        vision: None,
    }
}

/// A mock provider that emits canned events. Returns each response set in
/// order; after the last, returns an empty text + Stop (ending the turn).
struct MockProvider {
    /// A queue of response sets. Each call to `complete` pops the front.
    responses: Arc<Mutex<std::collections::VecDeque<Vec<LlmEvent>>>>,
    caps: Capabilities,
    /// Tools-phase durations reported via `record_tools_phase_ms` (test hook
    /// for the per-trace-entry phase timings).
    tools_phases: Arc<std::sync::Mutex<Vec<u32>>>,
    /// The name `provider_name()` reports ("" = unnamed → stats record
    /// endpoint None, matching the LlmClient default).
    name: String,
}

impl MockProvider {
    /// Create a mock that always returns the same single response.
    fn single(events: Vec<LlmEvent>) -> Self {
        let mut dq = std::collections::VecDeque::new();
        dq.push_back(events);
        Self {
            responses: Arc::new(Mutex::new(dq)),
            caps: Capabilities::openai(),
            tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
            name: String::new(),
        }
    }

    /// Create a mock that returns responses in sequence.
    fn sequence(responses: Vec<Vec<LlmEvent>>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(responses.into())),
            caps: Capabilities::openai(),
            tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
            name: String::new(),
        }
    }

    /// Set the name `provider_name()` reports — the stats endpoint
    /// dimension (see `run_turn_records_request_stats_on_usage`).
    fn named(mut self, name: &str) -> Self {
        self.name = name.to_string();
        self
    }

    /// The tools-phase durations the turn loop reported, in order.
    fn take_tools_phases(&self) -> Vec<u32> {
        std::mem::take(
            &mut *self
                .tools_phases
                .lock()
                .expect("tools_phases lock poisoned"),
        )
    }
}

/// A `MockProvider` that records every request it was handed: the
/// recall-delta tests read the volatile tail (the second-to-last message,
/// before the CONTEXT_FOOTER sentinel) back out of it.
///
/// A wrapper rather than a field on `MockProvider` — the struct is built with
/// struct-literal syntax in ~20 tests, and a new field would churn all of
/// them for one test's sake.
struct RecordingProvider {
    inner: MockProvider,
    requests: std::sync::Mutex<Vec<Vec<Message>>>,
}

impl RecordingProvider {
    /// Wrap a scripted provider, recording every request it serves.
    fn new(inner: MockProvider) -> Self {
        Self {
            inner,
            requests: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// The volatile tail of every request served, in order.
    fn request_tails(&self) -> Vec<String> {
        self.requests
            .lock()
            .expect("request capture lock poisoned")
            .iter()
            .map(|messages| {
                let index = messages.len().saturating_sub(2);
                messages
                    .get(index)
                    .map(|m| m.content.as_text())
                    .unwrap_or_default()
            })
            .collect()
    }
}

#[async_trait]
impl LlmClient for RecordingProvider {
    fn capabilities(&self) -> &Capabilities {
        self.inner.capabilities()
    }
    fn kind(&self) -> ProviderKind {
        self.inner.kind()
    }
    fn model(&self) -> &str {
        self.inner.model()
    }
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        self.requests
            .lock()
            .expect("request capture lock poisoned")
            .push(messages.to_vec());
        self.inner.complete(messages, tools, tool_choice).await
    }
}

#[async_trait]
impl LlmClient for MockProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock"
    }
    fn provider_name(&self) -> &str {
        &self.name
    }

    fn record_tools_phase_ms(&self, ms: u32) {
        self.tools_phases
            .lock()
            .expect("tools_phases lock poisoned")
            .push(ms);
    }

    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        let mut responses = self.responses.lock().await;
        let events = if let Some(front) = responses.pop_front() {
            front
        } else {
            // No more responses — return a stop to end the turn.
            vec![LlmEvent::Finish {
                reason: FinishReason::Stop,
            }]
        };
        drop(responses);
        let stream = futures::stream::iter(events);
        Ok(Box::pin(stream))
    }
}

/// A minimal `spawn_agent` stub so dispatch tests can reach the
/// failed-reviewer respawn gate (which sits after the unknown-tool check).
struct SpawnAgentStub;

#[async_trait]
impl crate::tool::Tool for SpawnAgentStub {
    fn name(&self) -> &str {
        "spawn_agent"
    }
    fn category(&self) -> crate::tool::ToolCategory {
        crate::tool::ToolCategory::Agent
    }
    fn schema(&self) -> crate::provider::ToolSchema {
        crate::provider::ToolSchema::new(
            "spawn_agent",
            "spawn a subagent",
            serde_json::json!({"type": "object", "properties": {}}),
        )
    }
    fn safety(&self) -> crate::tool::SafetyLevel {
        crate::tool::SafetyLevel::NeedsApproval
    }
    async fn execute(&self, _args: serde_json::Value) -> crate::tool::ToolResult {
        crate::tool::ToolResult::success("spawned")
    }
}

/// Build a tool registry with file + workflow + memory tools, backed by a
/// fresh in-memory memory store.
fn make_registry(
    sandbox: Sandbox,
    workflow: Arc<tokio::sync::Mutex<Workflow>>,
) -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadFilesTool::new(sandbox.clone())));
    registry.register(Box::new(FileWriteTool::new(sandbox.clone())));
    registry.register(Box::new(CreatePlanTool::new(workflow.clone())));
    registry.register(Box::new(CompleteStepTool::new(workflow.clone())));
    // abandon_plan — registered so the review-exit gate test exercises the
    // escape hatch through dispatch (otherwise the unknown-tool check
    // fires before the gate is reached).
    registry.register(Box::new(crate::app::tool::workflow::plan::AbandonPlanTool::new(
        workflow.clone(),
    )));
    // spawn_agent — registered so the failed-reviewer respawn gate (which
    // sits after the unknown-tool check in dispatch) is reachable in tests.
    registry.register(Box::new(SpawnAgentStub));
    // finish — registered so the dispatch main-agent-only gate (not the
    // unknown-tool check) is what subagent tests exercise. The reviews dir
    // mirrors the factory's derivation (plans_dir.parent().join("reviews")
    // with plans_dir = <root>/plans → <root>/reviews).
    registry.register(Box::new(crate::app::tool::workflow::plan::FinishTool::new(
        workflow.clone(),
        sandbox.root().join("reviews"),
    )));
    // Memory tools
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    registry.register(Box::new(MemoryWriteTool::new(store.clone())));
    registry.register(Box::new(MemorySearchTool::new(store)));
    Arc::new(registry)
}

#[tokio::test]
async fn full_turn_text_response() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider::single(vec![
        LlmEvent::TextDelta {
            text: "Hello!".into(),
        },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hi")];

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    assert_eq!(outcome.text, "Hello!");
    assert_eq!(outcome.tool_calls_made, 0);
    // The conversation should have: system, user, assistant.
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2].role, Role::Assistant);
}

#[tokio::test]
async fn null_turn_does_not_corrupt_history() {
    // Regression: when the model returns a "null turn" — a Finish with no
    // TextDelta and no tool calls (the "agent just stops" moment) — run_turn
    // must NOT push an empty assistant message into the persistent history.
    // An empty assistant message is rejected by validate_request_messages
    // ("messages[N] is an assistant message with no content and no tool
    // calls"), which wedges the session: every retry re-sends the same empty
    // message and re-fails identically, so the only escape is a restart. The
    // fix substitutes a minimal non-empty placeholder ("(no output)") so the
    // assistant turn is recorded while keeping the conversation valid.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // First response: a bare Finish (null turn — no text, no tool calls).
    // Second response: normal text + finish (the follow-up "continue").
    let provider = Arc::new(MockProvider::sequence(vec![
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
        vec![
            LlmEvent::TextDelta { text: "ok".into() },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hi")];

    // Turn 1: the null turn. Must succeed (not Err) and must NOT leave an
    // empty assistant message in history.
    let outcome1 = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("null turn should complete, not error");
    assert_eq!(outcome1.text, "");

    // No assistant message in history may have empty content (the bug would
    // leave exactly one: the null turn's empty assistant message).
    let empty_assistants: Vec<_> = messages
        .iter()
        .filter(|m| {
            m.role == Role::Assistant
                && m.tool_calls.is_empty()
                && m.content.as_text().trim().is_empty()
        })
        .collect();
    assert!(
        empty_assistants.is_empty(),
        "a null turn must not push an empty assistant message; found {}",
        empty_assistants.len()
    );

    // Turn 2: the follow-up "continue". Must succeed and return the text —
    // proving the session is not wedged by a poisoned history. (Without the
    // fix, the empty assistant message from turn 1 would be re-sent and
    // rejected by validate_request_messages on every retry.)
    messages.push(Message::user_text("continue"));
    let outcome2 = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("follow-up turn must succeed (history not corrupted)");
    assert_eq!(outcome2.text, "ok");
}

#[tokio::test]
async fn repair_recovers_pre_existing_empty_assistant_message() {
    // Defensive recovery: a session already corrupted by the empty-assistant-
    // message bug (e.g. from a prior crash mid-turn, or a version predating
    // the null-turn fix) must recover on the next run_turn WITHOUT a restart.
    // repair_empty_assistant_messages, called at the top of run_turn,
    // substitutes a non-empty placeholder for any empty assistant message
    // already in history. Without it, the empty message would be re-sent and
    // rejected by validate_request_messages on every retry, wedging the
    // session — exactly the "only restarting the app works" symptom.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider::single(vec![
        LlmEvent::TextDelta { text: "ok".into() },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    // Pre-seed a corrupted history: an empty assistant message (the exact
    // shape the bug produced) sits between two user messages.
    let mut messages = vec![
        Message::user_text("first"),
        Message::assistant_text(""),
        Message::user_text("second"),
    ];

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("turn must succeed despite pre-existing empty assistant message");
    assert_eq!(outcome.text, "ok");

    // No assistant message in history may have empty content — the pre-seeded
    // empty one must have been repaired to the non-empty placeholder.
    let empty_assistants: Vec<_> = messages
        .iter()
        .filter(|m| {
            m.role == Role::Assistant
                && m.tool_calls.is_empty()
                && m.content.as_text().trim().is_empty()
        })
        .collect();
    assert!(
        empty_assistants.is_empty(),
        "pre-existing empty assistant message must be repaired; found {} still empty",
        empty_assistants.len()
    );
}

#[tokio::test]
async fn whitespace_only_stop_signal_does_not_corrupt_history() {
    // Regression (review Finding 1): the stop-signal path (Interrupt/Cancel/
    // Steer during streaming) pushes the partial assistant text when it's
    // non-empty. The guard previously used `!text.is_empty()` (no trim), so
    // whitespace-only partial output (a leading space/newline is common) was
    // pushed as a whitespace-only assistant message — which
    // validate_request_messages rejects on `s.trim().is_empty()`, the same
    // class of bug as the null-turn case. The fix mirrors the root-cause fix:
    // use `!text.trim().is_empty()` so whitespace-only partial output is
    // skipped (nothing meaningful was produced). This test drives a steer
    // mid-stream after a whitespace-only TextDelta and asserts no empty/
    // whitespace-only assistant message is left in history.
    use crate::runtime::AgentCommand;
    use tokio::sync::Notify;

    /// A provider that yields a whitespace-only chunk, then blocks on a Notify
    /// until the test signals it (so a steer can arrive mid-stream), then
    /// yields a Finish.
    struct PausingProvider {
        gate: Arc<Notify>,
        second_call: StdMutex<bool>,
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for PausingProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            use futures::StreamExt;
            let is_second = {
                let mut g = self.second_call.lock().unwrap();
                let was = *g;
                *g = true;
                was
            };
            if is_second {
                // Follow-up turn — just stop.
                return Ok(Box::pin(futures::stream::iter(vec![LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }])));
            }
            // First turn: yield a whitespace-only chunk, then pause until the
            // test signals (the steer arrives mid-stream), then finish.
            let gate = self.gate.clone();
            let stream = futures::stream::iter(vec![LlmEvent::TextDelta { text: "   ".into() }])
                .chain(futures::stream::once(async move {
                    gate.notified().await;
                    LlmEvent::Finish {
                        reason: FinishReason::Stop,
                    }
                }));
            Ok(Box::pin(stream))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let gate = Arc::new(Notify::new());
    let provider: Arc<dyn LlmClient> = Arc::new(PausingProvider {
        gate: gate.clone(),
        second_call: StdMutex::new(false),
        caps: Capabilities::openai(),
    });
    let agent = Arc::new(AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello")];

    // Drive the turn in a task so we can send the steer mid-stream. The task
    // returns the messages vec so we can inspect history after the turn.
    let agent_clone = Arc::clone(&agent);
    let turn_handle = tokio::spawn(async move {
        let outcome = agent_clone
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap();
        (outcome, messages)
    });

    // Give the stream a moment to emit the whitespace chunk + reach the pause.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    // Send a steer mid-stream (while the stream is paused on the Notify).
    cmd_tx
        .send(AgentCommand::Suggestion("do this instead".into()))
        .await
        .unwrap();
    // Give the select! a moment to process the steer (set soft_stop).
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    // Release the pause so the stream can finish — the soft-stop fires.
    gate.notify_one();

    let (outcome, messages) = turn_handle.await.unwrap();
    // The steer is carried as stop_reason (soft-stop).
    assert_eq!(
        outcome.stop_reason,
        Some(crate::agent::StopReason::Steer(vec![
            "do this instead".into()
        ])),
        "mid-turn steer must be carried as stop_reason"
    );

    // No assistant message in history may have empty/whitespace-only content
    // (the bug would leave a whitespace-only assistant message). The
    // stop-signal path must skip pushing when text is whitespace-only.
    let empty_assistants: Vec<_> = messages
        .iter()
        .filter(|m| {
            m.role == Role::Assistant
                && m.tool_calls.is_empty()
                && m.content.as_text().trim().is_empty()
        })
        .collect();
    assert!(
        empty_assistants.is_empty(),
        "a whitespace-only stop-signal turn must not push an empty/whitespace-only \
         assistant message; found {}",
        empty_assistants.len()
    );
}

#[tokio::test]
async fn context_usage_event_carries_cached_token_count() {
    // The token count is now computed once per loop iteration and reused
    // for both the summarization threshold check and the ContextUsage
    // event (instead of counting twice). Verify the emitted ContextUsage
    // `used` matches the cached count -- messages as passed in PLUS the
    // tools-schema block the provider bills in usage.prompt_tokens -- not
    // a stale or double value.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider::single(vec![
        LlmEvent::TextDelta { text: "ok".into() },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry.clone(), workflow.clone(), sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello world this is a test")];

    // The ContextUsage event is emitted at the top of the loop iteration,
    // before the system prompt is prepended -- so `used` reflects the
    // messages as passed in plus the tools-schema overhead, computed from
    // the same schemas the loop sends (registry + workflow filter, with
    // the plan-mutation pruning the loop applies). Capture the expectation
    // before run_turn mutates `messages`.
    let expected_messages = context::ContextManager::count_tokens(&messages) as u32;
    let mut schemas =
        registry.schemas(&Capabilities::openai(), &workflow.lock().await.allowed_tools());
    if !agent.plan_mutations_allowed() {
        schemas.retain(|s| {
            !matches!(
                s.name.as_str(),
                "create_plan" | "update_plan" | "complete_step" | "abandon_plan" | "finish"
            )
        });
    }
    let expected_tools = crate::provider::estimate_tools_tokens(&schemas) as u32;
    let expected_used = expected_messages + expected_tools;

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Drain events and find the ContextUsage.
    let mut usage_used = None;
    let mut usage_max = None;
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(200), fanin_rx.recv()).await
    {
        if let AgentEvent::ContextUsage { used, max, .. } = event {
            usage_used = Some(used);
            usage_max = Some(max);
        }
    }
    let used = usage_used.expect("a ContextUsage event should be emitted");
    let max = usage_max.expect("ContextUsage event should carry max");
    // The count should match the cached count, computed once and reused --
    // messages at the start of the iteration + the tools-schema block
    // (instead of counting twice as before, or missing the schema block).
    assert_eq!(
        used, expected_used,
        "ContextUsage used ({used}) should match the cached count_tokens + \
         tools-schema block ({expected_used})"
    );
    assert!(expected_tools > 0, "the test registry must carry schemas");
    assert_eq!(max, 128_000);
}

#[tokio::test]
async fn context_usage_estimate_includes_tools_schema_overhead() {
    // Regression (2026-12-23, review finding on plan addf3727): the
    // tools-schema overhead was recorded AFTER the iteration's only
    // accounting reads and every loop-back's reset() zeroed it, so
    // `tools_tokens` was dead -- the top-of-loop ContextUsage estimate and
    // the summarize trigger both saw a message-only count. The FIRST
    // emission of the turn must already carry the schema block the request
    // will send: used == per-role buckets + estimate_tools_tokens(schemas).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider::single(vec![
        LlmEvent::TextDelta { text: "ok".into() },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry.clone(), workflow.clone(), sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello world this is a test")];

    // Mirror the loop's schema computation exactly: capabilities of the
    // default provider (MockProvider reports Capabilities::openai()), the
    // workflow's allowed-tools filter, and the plan-mutation pruning.
    let mut schemas =
        registry.schemas(&Capabilities::openai(), &workflow.lock().await.allowed_tools());
    if !agent.plan_mutations_allowed() {
        schemas.retain(|s| {
            !matches!(
                s.name.as_str(),
                "create_plan" | "update_plan" | "complete_step" | "abandon_plan" | "finish"
            )
        });
    }
    let expected_tools = crate::provider::estimate_tools_tokens(&schemas) as u32;
    assert!(expected_tools > 0, "the test registry must carry schemas");

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The FIRST ContextUsage event of the turn is the top-of-loop local
    // estimate; the mock response carries no Usage event, so it is the only
    // one. Its `used` must decompose exactly into the per-role buckets
    // (message-only, by design) plus the schema block.
    let mut first: Option<(u32, crate::runtime::ContextBreakdown)> = None;
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(200), fanin_rx.recv()).await
    {
        if let AgentEvent::ContextUsage {
            used,
            breakdown,
            ..
        } = event
        {
            if first.is_none() {
                first = Some((used, breakdown));
            }
        }
    }
    let (used, breakdown) = first.expect("a ContextUsage event should be emitted");
    let bucket_sum = breakdown.system + breakdown.user + breakdown.assistant + breakdown.tool;
    assert_eq!(
        used,
        bucket_sum + expected_tools,
        "top-of-loop estimate must include the tools-schema block \
         (used={used}, buckets={bucket_sum}, expected_tools={expected_tools})"
    );
}

#[tokio::test]
async fn context_usage_reanchors_to_provider_prompt_tokens() {
    // Regression (2026-12-23, backlog da4fc87d): the ctx bar held the local
    // estimate (which misses reasoning_content + the tools array) while the
    // provider counted far more — "ctx 54.5k" vs a 97.1k provider-visible
    // prompt. After each response the bar must re-anchor to the
    // provider-reported prompt_tokens (the exact wire basis); the local
    // estimate is only the pre-first-response fallback.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider::single(vec![
        LlmEvent::TextDelta { text: "ok".into() },
        LlmEvent::Usage {
            prompt_tokens: 4_200,
            completion_tokens: 20,
            reasoning_tokens: 0,
            cached_tokens: 0,
            ttft_ms: Some(100),
            generation_ms: Some(300),
        },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello world this is a test")];

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Collect every ContextUsage event; the LAST one is the post-response
    // provider anchor (the top-of-iteration local estimate comes first).
    let mut context_usages: Vec<(u32, u32)> = Vec::new();
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(200), fanin_rx.recv()).await
    {
        if let AgentEvent::ContextUsage { used, max, .. } = event {
            context_usages.push((used, max));
        }
    }
    let &(last_used, last_max) = context_usages
        .last()
        .expect("at least one ContextUsage event should be emitted");
    assert_eq!(
        last_used, 4_200,
        "the post-response ContextUsage must re-anchor `used` to the \
         provider-reported prompt_tokens (events: {context_usages:?})"
    );
    assert_eq!(last_max, 128_000);
}

#[tokio::test]
async fn full_turn_with_tool_call() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("test.txt"), "file contents").unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // First response: a tool call to read_files.
    // Second response: text finishing the turn.
    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"test.txt"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![
            LlmEvent::TextDelta {
                text: "Done reading.".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read test.txt")];

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The conversation should contain a tool result message with the file contents.
    let tool_msg = messages
        .iter()
        .find(|m| m.role == Role::Tool)
        .expect("should have a tool message");
    assert!(tool_msg.content.as_text().contains("file contents"));
    assert_eq!(outcome.text, "Done reading.");
}

#[tokio::test]
async fn phase_events_cycle_across_requests_and_tools() {
    // The inflight-bar contract: each request cycle emits Sending → Waiting →
    // Streaming, and a tool-call response adds RunningTools before the next
    // request's Sending. A turn with one tool call + one text response must
    // produce exactly this phase sequence.
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("test.txt"), "file contents").unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"test.txt"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![
            LlmEvent::TextDelta {
                text: "Done reading.".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: provider.clone(),
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read test.txt")];

    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Drain the fanned-in events and keep the phase transitions in order.
    let mut phases = Vec::new();
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::Phase { phase } = event {
            phases.push(phase);
        }
    }
    assert_eq!(
        phases,
        vec![
            PhaseKind::Sending,
            PhaseKind::Waiting,
            PhaseKind::Streaming,
            PhaseKind::RunningTools,
            PhaseKind::Sending,
            PhaseKind::Waiting,
            PhaseKind::Streaming,
        ],
        "the phase cycle must mirror sending → waiting → thinking → running tools"
    );

    // The tools phase was measured once (for the one tool batch) and
    // reported to the provider for trace attribution. The exact value is
    // environment-dependent (a fast tool call may measure 0ms) — assert it
    // exists and is a sane sub-5s bound.
    let tools_phases = provider.take_tools_phases();
    assert_eq!(tools_phases.len(), 1, "one tool batch → one tools phase");
    assert!(
        tools_phases[0] < 5_000,
        "unexpected duration: {}",
        tools_phases[0]
    );
}

#[tokio::test]
async fn phase_cycle_reasoning_then_answering() {
    // Regression (2026-08-22): reasoning deltas must flip the inflight bar to
    // the REASONING phase, distinct from the answer's STREAMING phase — the
    // split makes thinking visible instead of a silent "waiting…" stall
    // while the model thinks (Ollama `reasoning` / DeepSeek thinking mode).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(MockProvider::sequence(vec![vec![
        LlmEvent::ReasoningDelta {
            text: "thinking…".into(),
        },
        LlmEvent::TextDelta {
            text: "Answer.".into(),
        },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hi")];

    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let mut phases = Vec::new();
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::Phase { phase } = event {
            phases.push(phase);
        }
    }
    assert_eq!(
        phases,
        vec![
            PhaseKind::Sending,
            PhaseKind::Waiting,
            PhaseKind::Reasoning,
            PhaseKind::Streaming,
        ],
        "reasoning deltas must flip to Reasoning before the answer's Streaming"
    );
}

/// A stream that yields a text delta, goes silent for 11 s (virtual time
/// under a paused clock), then yields another delta and finishes — used to
/// verify that a mid-stream stall does NOT change the inflight phase (the
/// status bar matches the trace graphs: stall is part of generate).
struct StallingStream {
    step: u8,
    sleep: std::pin::Pin<Box<tokio::time::Sleep>>,
}

impl futures::Stream for StallingStream {
    type Item = LlmEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        match self.step {
            0 => {
                self.step = 1;
                std::task::Poll::Ready(Some(LlmEvent::TextDelta { text: "a".into() }))
            }
            1 => match std::future::Future::poll(self.sleep.as_mut(), cx) {
                std::task::Poll::Pending => std::task::Poll::Pending,
                std::task::Poll::Ready(()) => {
                    self.step = 2;
                    std::task::Poll::Ready(Some(LlmEvent::TextDelta { text: "b".into() }))
                }
            },
            2 => {
                self.step = 3;
                std::task::Poll::Ready(Some(LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }))
            }
            _ => std::task::Poll::Ready(None),
        }
    }
}

/// A mock provider whose `complete` returns a [`StallingStream`] — one
/// delta, an 11 s byte-silence stall, a second delta, then Finish.
struct StallingProvider {
    caps: Capabilities,
}

#[async_trait]
impl LlmClient for StallingProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "stall-mock"
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        Ok(Box::pin(StallingStream {
            step: 0,
            sleep: Box::pin(tokio::time::sleep(std::time::Duration::from_secs(11))),
        }))
    }
}

#[tokio::test(start_paused = true)]
async fn mid_stream_stall_keeps_streaming_phase() {
    // Regression (status bar matches the trace graph): a mid-stream stall
    // (the connection open but nothing arriving) is byte-silence INSIDE the
    // generate window — the trace graphs count stall_ms as part of
    // generation (decision f2b62d85), so the live status bar matches and
    // keeps showing "answering…"/"reasoning…" through the silence. The 11 s
    // silence must emit NO phase event: no Waiting flip, no re-emitted
    // Streaming. Paused clock: the 11 s silence auto-advances instantly.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider: Arc<dyn LlmClient> = Arc::new(StallingProvider {
        caps: Capabilities::openai(),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hi")];

    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let mut phases = Vec::new();
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::Phase { phase } = event {
            phases.push(phase);
        }
    }
    assert_eq!(
        phases,
        vec![
            PhaseKind::Sending,
            PhaseKind::Waiting,
            PhaseKind::Streaming,
        ],
        "the 11 s silence must not change the phase — stall is part of generate, not waiting"
    );
}

#[tokio::test]
async fn no_tool_calls_turn_skips_running_tools_phase() {
    // A text-only turn never emits RunningTools — the phase cycle ends at
    // Streaming and the turn finishes.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(MockProvider::single(vec![
        LlmEvent::TextDelta {
            text: "Hello!".into(),
        },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hi")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let mut phases = Vec::new();
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::Phase { phase } = event {
            phases.push(phase);
        }
    }
    assert_eq!(
        phases,
        vec![PhaseKind::Sending, PhaseKind::Waiting, PhaseKind::Streaming],
        "text-only turns must not emit RunningTools"
    );
}

#[tokio::test]
async fn error_recovery_malformed_json() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // Tool call with malformed JSON arguments, then a stop.
    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: "{bad json}".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read a file")];

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await;

    // Malformed JSON is now caught before tool execution and fed back
    // as a retry message. The tool message should contain the retry hint.
    let tool_msg = messages
        .iter()
        .find(|m| m.role == Role::Tool)
        .expect("should have a tool message");
    assert!(
        tool_msg.content.as_text().contains("not valid JSON"),
        "expected an invalid-JSON error, got: {}",
        tool_msg.content.as_text()
    );
    // Plan d3aedfee: the first-failure guidance is a per-call one-liner:
    // it NAMES the failing tool and the fields its schema requires
    // (`read_files` is registered here; its schema requires `files`).
    assert!(
        tool_msg.content.as_text().contains("`read_files`"),
        "feedback should name the failing tool, got: {}",
        tool_msg.content.as_text()
    );
    assert!(
        tool_msg.content.as_text().contains("required: files"),
        "feedback should list the schema's required fields, got: {}",
        tool_msg.content.as_text()
    );
    assert!(
        tool_msg
            .content
            .as_text()
            .contains("Re-emit the complete call once"),
        "malformed-JSON feedback should teach re-emit-complete, got: {}",
        tool_msg.content.as_text()
    );
    assert!(
        tool_msg
            .content
            .as_text()
            .contains("never resend it unchanged"),
        "malformed-JSON feedback should forbid resending the call unchanged, got: {}",
        tool_msg.content.as_text()
    );

    // The re-injected assistant message must carry VALID tool-call
    // arguments — otherwise the broken arguments get serialized into the
    // next request body and the gateway rejects it (400 "Unterminated
    // string") when it parses the `arguments` field. The malformed
    // arguments are sanitized to "{}".
    let assistant_with_calls = messages
        .iter()
        .find(|m| m.role == Role::Assistant && !m.tool_calls.is_empty())
        .expect("should have an assistant message with tool calls");
    for tc in &assistant_with_calls.tool_calls {
        assert!(
            serde_json::from_str::<serde_json::Value>(&tc.arguments).is_ok(),
            "re-injected tool-call arguments must be valid JSON, got: {:?}",
            tc.arguments
        );
    }
}

#[tokio::test]
async fn unknown_tool_error_redirects_retired_read_name() {
    // The retired read-tool name reaches the agent unknown-tool error too —
    // the same redirect must ride the structured [tool error] block so the
    // model recovers in one shot (backlog 6954f3e9). A minimal registry
    // (file_write only) keeps the probe honest: no registration carries
    // the name anywhere post-retirement, so it is genuinely unknown.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FileWriteTool::new((*sandbox).clone())));
    let registry = Arc::new(registry);

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "file_read".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: "{}".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read the file")];

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await;

    let tool_msg = messages
        .iter()
        .find(|m| m.role == Role::Tool)
        .expect("should have a tool message");
    let text = tool_msg.content.as_text();
    assert!(
        text.contains("unknown tool 'file_read'"),
        "the unknown-tool prefix stays: {text}"
    );
    assert!(
        text.contains("folded into read_files"),
        "the redirect names the live tool: {text}"
    );
    assert!(
        text.contains("files"),
        "the redirect carries the files-array shape: {text}"
    );
    assert!(text.starts_with("[tool error]"), "structured-error contract: {text}");
}

#[tokio::test]
async fn unknown_tool_error_recovery() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "nonexistent_tool".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: "{}".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("do something")];

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await;

    let tool_msg = messages
        .iter()
        .find(|m| m.role == Role::Tool)
        .expect("should have a tool message");
    assert!(tool_msg.content.as_text().contains("unknown tool"));
    // Structured-error regression: a FAILED tool result must be fed back as
    // a parseable `[tool error]` block (the LLM parses it and re-issues the
    // call with corrected arguments), never as an unprefixed bare output.
    assert!(
        tool_msg.content.as_text().starts_with("[tool error]"),
        "failed tool results must carry the [tool error] marker, got: {}",
        tool_msg.content.as_text()
    );
}

#[tokio::test]
async fn successful_tool_results_are_not_wrapped_in_tool_error_marker() {
    // The counterpart guard: SUCCESSFUL tool results must flow back verbatim
    // (no `[tool error]` prefix) so the model never misreads a success as a
    // failure.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "memory_search".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: "{\"query\": \"needle\"}".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("find something")];

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await;

    let tool_msg = messages
        .iter()
        .find(|m| m.role == Role::Tool)
        .expect("should have a tool message");
    assert!(
        !tool_msg.content.as_text().starts_with("[tool error]"),
        "successful results must not carry the [tool error] marker, got: {}",
        tool_msg.content.as_text()
    );
}

#[tokio::test]
async fn max_retries_aborts_after_consecutive_tool_errors() {
    // A tool that runs but FAILS (read_files with an EMPTY files array)
    // returns success:false. After MAX_RETRIES consecutive such failures
    // the agent must emit a final Error and stop — it must not loop forever.
    // (Bad-JSON errors use the separate MAX_BAD_JSON_RETRIES cap, tested
    // below.)
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // Each response emits a read_files call with VALID JSON args the tool
    // rejects — the tool executes and returns success:false.
    let fail_call = |n: usize| {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: format!("call_{n}"),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"files":[]}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let provider = Arc::new(MockProvider::sequence(
        (1..=super::MAX_RETRIES as usize + 1)
            .map(fail_call)
            .collect(),
    ));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read a file")];

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The turn should have ended (not looped forever).
    // Drain events: final Error is required; trailing Finished is forbidden
    // (Quality C1 — Run-All must not see Error then Finished as two resolutions).
    let mut saw_final_error = false;
    let mut saw_finished = false;
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(200), fanin_rx.recv()).await
    {
        match event {
            AgentEvent::Error {
                retrying: false, ..
            } => saw_final_error = true,
            AgentEvent::Finished { .. } => saw_finished = true,
            _ => {}
        }
    }
    assert!(
        saw_final_error,
        "the agent should emit a final Error after hitting MAX_RETRIES"
    );
    assert!(
        !saw_finished,
        "MAX_RETRIES abort must not also emit Finished (terminal exclusivity)"
    );
    // The tool-execution-error abort fires AFTER the per-call loop feeds each
    // result back (the cap check is after the batch). So all MAX_RETRIES
    // failing calls push a tool message, then the last one trips the cap.
    let tool_msgs: Vec<_> = messages.iter().filter(|m| m.role == Role::Tool).collect();
    assert_eq!(
        tool_msgs.len(),
        super::MAX_RETRIES as usize,
        "expected exactly {} tool-error messages before the cap fired, got {}",
        super::MAX_RETRIES,
        tool_msgs.len()
    );
    // The repeat-failure circuit breaker is ADDITIVE to the cap: it fires
    // on EVERY batch whose failure repeats a prior identical one (the
    // reminder is cheap and the model needs it each time), so every batch
    // from the 2nd to the last pushes one harness-attributed corrective
    // user message — the last one lands in history for the next turn even
    // though the cap aborts this one.
    let correction_positions: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            m.role == Role::User
                && m.content.as_text().contains("[harness tool-call correction")
        })
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        correction_positions.len(),
        super::MAX_RETRIES as usize - 1,
        "the breaker must fire once per repeat-failure batch (after every \
         identical failure from the 2nd on) even when the cap aborts on the \
         {}th",
        super::MAX_RETRIES
    );
    let tool_positions: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == Role::Tool)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(tool_positions.len(), super::MAX_RETRIES as usize);
    for (i, correction_pos) in correction_positions.iter().enumerate() {
        assert!(
            *correction_pos > tool_positions[i + 1],
            "correction {} must follow tool result {}",
            i + 1,
            i + 2
        );
        if i + 2 < tool_positions.len() {
            assert!(
                *correction_pos < tool_positions[i + 2],
                "correction {} must precede tool result {}",
                i + 1,
                i + 3
            );
        }
    }
    let _ = outcome;
}

// ---------------------------------------------------------------------------
// Tool-error nudge (plan 865249fd): the cap moved 3 → 5 and the harness
// pushes ONE corrective nudge when the streak first reaches
// TOOL_ERROR_NUDGE_AT (2), so a model that is still exploring gets a
// warning and a chance to change approach before the cap cuts the turn
// off. The nudge rides the provider-facing list as a harness-attributed
// user-role tail (like the repeat-failure correction) and emits NO event.
// ---------------------------------------------------------------------------

/// A call to a tool name that is NOT in the registry: the harness executes
/// it and returns success:false with an error text DISTINCT per name
/// ("unknown tool '{name}' …"), so consecutive batches of these never trip
/// the repeat-failure correction (unlike `failing_read_call`, whose
/// byte-identical error does). The fixture for the tool-error nudge tests.
fn unknown_tool_batch(id: &str, name: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::ToolCallStart {
            index: 0,
            id: id.into(),
            name: name.into(),
        },
        LlmEvent::ToolCallArgumentDelta {
            index: 0,
            fragment: "{}".into(),
        },
        LlmEvent::Finish {
            reason: FinishReason::ToolCalls,
        },
    ]
}

/// Positions of the user-role nudge messages and of all tool results in
/// `messages` (the nudge must sit after its batch's tool results).
fn nudge_and_tool_positions(messages: &[Message]) -> (Vec<usize>, Vec<usize>) {
    let nudges = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            m.role == Role::User
                && m.content
                    .as_text()
                    .starts_with(super::turn::HARNESS_ERROR_NUDGE_PREFIX)
        })
        .map(|(i, _)| i)
        .collect();
    let tools = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == Role::Tool)
        .map(|(i, _)| i)
        .collect();
    (nudges, tools)
}

#[tokio::test]
async fn four_failing_batches_then_success_is_not_aborted() {
    // Plan 865249fd acceptance: 4 consecutive failing batches is BELOW the
    // raised cap — the turn must run the successful 5th batch and finish
    // normally (the old 3-batch cap killed live workers that were still
    // exploring).
    let mut responses: Vec<Vec<LlmEvent>> = (1..=4)
        .map(|i| unknown_tool_batch(&format!("call_{i}"), &format!("missing_tool_{i}")))
        .collect();
    let mut success = read_files_call(0, "call_ok", "present.txt");
    success.push(LlmEvent::Finish {
        reason: FinishReason::ToolCalls,
    });
    responses.push(success);
    responses.push(text_stop("done"));
    let (outcome, messages, mut fanin_rx) =
        guard_test_harness(responses, "read then recover", &[("present.txt", "contents")]).await;
    assert_eq!(outcome.finish_reason, FinishReason::Stop);
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        if let AgentEvent::Error { error, retrying: false } = ev {
            panic!("4 failing batches must not abort the turn: {error}");
        }
    }
    let tool_results = messages.iter().filter(|m| m.role == Role::Tool).count();
    assert_eq!(tool_results, 5, "4 failures + 1 success all execute");
}

#[tokio::test]
async fn the_fifth_consecutive_failing_batch_aborts_the_turn() {
    // Plan 865249fd acceptance: the 5th consecutive failing batch ends the
    // turn with the final Error naming the (new) cap, and no trailing
    // Finished event.
    let responses: Vec<Vec<LlmEvent>> = (1..=super::MAX_RETRIES as usize + 1)
        .map(|i| unknown_tool_batch(&format!("call_{i}"), &format!("missing_tool_{i}")))
        .collect();
    let (_outcome, _messages, mut fanin_rx) =
        guard_test_harness(responses, "keep failing", &[]).await;
    let mut abort = None;
    let mut saw_finished = false;
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        match ev {
            AgentEvent::Error { error, retrying: false } => abort = Some(error),
            AgentEvent::Finished { .. } => saw_finished = true,
            _ => {}
        }
    }
    let abort = abort.expect("the 5th consecutive failing batch must abort");
    assert!(
        abort.contains(&format!(
            "Aborting turn: {} consecutive tool errors (the model may be stuck).",
            super::MAX_RETRIES
        )),
        "the abort text must name the raised cap; got: {abort}"
    );
    assert!(!saw_finished, "the abort must not also emit Finished");
}

#[tokio::test]
async fn the_second_failing_batch_adds_one_nudge_message_after_its_tool_results() {
    // Plan 865249fd acceptance: after exactly the 2nd consecutive failing
    // batch the provider-facing list gains ONE user-role message starting
    // with the nudge prefix, naming the failed tool(s) of THAT batch,
    // placed after the batch's tool results — and NO AgentEvent carries it
    // (no red box in the transcript, no doom-streak extension).
    let responses = vec![
        unknown_tool_batch("call_1", "missing_tool_1"),
        unknown_tool_batch("call_2", "missing_tool_2"),
        text_stop("done"),
    ];
    let (_outcome, messages, mut fanin_rx) =
        guard_test_harness(responses, "fail twice", &[]).await;
    let (nudge_positions, tool_positions) = nudge_and_tool_positions(&messages);
    assert_eq!(nudge_positions.len(), 1, "exactly one nudge: {messages:?}");
    let nudge = messages[nudge_positions[0]].content.as_text();
    assert!(
        nudge.contains("2 tool-call batches in a row have failed"),
        "the nudge names the streak: {nudge}"
    );
    assert!(
        nudge.contains("missing_tool_2"),
        "the nudge names the failed tool of the current batch: {nudge}"
    );
    assert!(
        !nudge.contains("missing_tool_1"),
        "only the current batch's failed tools are named: {nudge}"
    );
    assert_eq!(tool_positions.len(), 2);
    assert!(
        nudge_positions[0] > tool_positions[1],
        "the nudge must follow the 2nd batch's tool results"
    );
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        assert!(
            !format!("{ev:?}").contains(super::turn::HARNESS_ERROR_NUDGE_PREFIX),
            "no AgentEvent may carry the nudge: {ev:?}"
        );
    }
}

#[tokio::test]
async fn no_second_nudge_on_the_third_to_fifth_failing_batches() {
    // The exactly-equal streak check fires the nudge ONCE per streak: the
    // 3rd, 4th and 5th consecutive failing batches add no further nudge.
    let responses: Vec<Vec<LlmEvent>> = (1..=super::MAX_RETRIES as usize + 1)
        .map(|i| unknown_tool_batch(&format!("call_{i}"), &format!("missing_tool_{i}")))
        .collect();
    let (_outcome, messages, _fanin_rx) =
        guard_test_harness(responses, "keep failing", &[]).await;
    let (nudge_positions, tool_positions) = nudge_and_tool_positions(&messages);
    assert_eq!(tool_positions.len(), super::MAX_RETRIES as usize);
    assert_eq!(nudge_positions.len(), 1, "one nudge per streak: {messages:?}");
}

#[tokio::test]
async fn a_correction_batch_does_not_also_get_the_nudge() {
    // One corrective message per batch: when the 2nd consecutive failing
    // batch is an IDENTICAL repeat (the repeat-failure correction fires),
    // it gets only the correction — not the nudge.
    let mut first = failing_read_call(0, "call_1");
    first.push(LlmEvent::Finish {
        reason: FinishReason::ToolCalls,
    });
    let mut second = failing_read_call(0, "call_2");
    second.push(LlmEvent::Finish {
        reason: FinishReason::ToolCalls,
    });
    let responses = vec![first, second, text_stop("done")];
    let (_outcome, messages, _fanin_rx) = guard_test_harness(responses, "read a file", &[]).await;
    let corrections = messages
        .iter()
        .filter(|m| {
            m.role == Role::User
                && m.content
                    .as_text()
                    .starts_with(super::turn::HARNESS_CORRECTION_PREFIX)
        })
        .count();
    assert_eq!(corrections, 1, "the identical repeat fires the correction");
    let (nudge_positions, _) = nudge_and_tool_positions(&messages);
    assert!(
        nudge_positions.is_empty(),
        "a correction batch must not also get the nudge: {messages:?}"
    );
}

#[tokio::test]
async fn a_clean_batch_resets_the_streak_so_the_nudge_fires_again() {
    // The streak resets on a clean successful batch, so a LATER streak
    // nudges again at its own 2nd failure: fail, fail (nudge), succeed,
    // fail, fail (nudge again).
    let mut responses: Vec<Vec<LlmEvent>> = vec![
        unknown_tool_batch("call_1", "missing_tool_1"),
        unknown_tool_batch("call_2", "missing_tool_2"),
    ];
    let mut success = read_files_call(0, "call_ok", "present.txt");
    success.push(LlmEvent::Finish {
        reason: FinishReason::ToolCalls,
    });
    responses.push(success);
    responses.push(unknown_tool_batch("call_3", "missing_tool_3"));
    responses.push(unknown_tool_batch("call_4", "missing_tool_4"));
    responses.push(text_stop("done"));
    let (_outcome, messages, _fanin_rx) = guard_test_harness(
        responses,
        "fail, recover, fail again",
        &[("present.txt", "x")],
    )
    .await;
    let (nudge_positions, _) = nudge_and_tool_positions(&messages);
    assert_eq!(nudge_positions.len(), 2, "each streak nudges once: {messages:?}");
    assert!(
        messages[nudge_positions[1]]
            .content
            .as_text()
            .contains("2 tool-call batches"),
        "the second nudge also names a 2-batch streak"
    );
}

#[tokio::test]
async fn user_denials_do_not_count_toward_the_nudge() {
    // Plan 865249fd acceptance: a user denial is a deliberate safety
    // choice, not a stuck model — it counts neither toward the cap nor
    // toward the nudge. Two DENIED batches (ApproveEachAction) leave no
    // nudge in the message list and the turn finishes normally.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    // Executing is required so the workflow ToolFilter allows `file_write`
    // at dispatch; this test is about denials, not Planning denial.
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("write", "g", "c", vec!["write out.txt".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let denied_write = |n: usize| {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: format!("call_{n}"),
                name: "file_write".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"out.txt","content":"x"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let provider = Arc::new(MockProvider::sequence(vec![
        denied_write(1),
        denied_write(2),
        text_stop("done"),
    ]));
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::ApproveEachAction,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("write twice")];
    let fanin_tx2 = fanin_tx.clone();
    let turn = tokio::spawn(async move {
        let outcome = agent
            .run_turn(&mut messages, &fanin_tx2, 1, &mut cmd_rx, None)
            .await
            .unwrap();
        (outcome, messages)
    });
    // Deny every approval request (two denied batches) from a background
    // task so no polling race can drop an event.
    let denier = tokio::spawn(async move {
        let mut denials = 0;
        while let Some((_id, ev)) = fanin_rx.recv().await {
            if let AgentEvent::ApprovalRequest { responder, .. } = ev {
                let _ = responder.send(crate::runtime::Approval::Deny);
                denials += 1;
            }
        }
        denials
    });
    let (outcome, messages) = tokio::time::timeout(std::time::Duration::from_secs(5), turn)
        .await
        .expect("the turn completes")
        .unwrap();
    drop(fanin_tx);
    let denials = denier.await.unwrap();
    assert_eq!(denials, 2, "both file_write batches must surface approvals");
    assert_eq!(outcome.finish_reason, FinishReason::Stop);
    let (nudge_positions, _) = nudge_and_tool_positions(&messages);
    assert!(
        nudge_positions.is_empty(),
        "user denials must not count toward the nudge: {messages:?}"
    );
}

#[test]
fn last_user_query_skips_harness_nudges() {
    // Plan 865249fd acceptance: `last_user_query` skips BOTH harness
    // message kinds, so a nudge (or correction) never becomes the
    // auto-recall query.
    let nudge = format!(
        "{} — not the user]\n2 tool-call batches in a row have failed (latest: x).",
        super::turn::HARNESS_ERROR_NUDGE_PREFIX
    );
    let correction = format!(
        "{} — not the user]\nYour last two calls to `x` failed identically.",
        super::turn::HARNESS_CORRECTION_PREFIX
    );
    let messages = vec![
        Message::user_text("real question"),
        Message::user_text(correction),
        Message::user_text(nudge.clone()),
    ];
    assert_eq!(
        super::turn::last_user_query(&messages),
        Some("real question".to_string())
    );
    // A nudge BEFORE a real question must not shadow it either.
    let messages = vec![Message::user_text(nudge), Message::user_text("later question")];
    assert_eq!(
        super::turn::last_user_query(&messages),
        Some("later question".to_string())
    );
    // Only harness messages → no query at all.
    let messages = vec![Message::user_text(super::turn::HARNESS_ERROR_NUDGE_PREFIX)];
    assert_eq!(super::turn::last_user_query(&messages), None);
}

#[tokio::test]
async fn repeat_failure_injects_schema_correction_on_second_identical_error() {
    // Tool-call robustness (live incident: 15 consecutive `git` commit calls
    // missing `message`, re-emitted verbatim while the error text repeated
    // identically — only a fresh corrective user turn broke the loop): when
    // a failed tool result's (tool, error text) matches a PRIOR identical
    // failure, the harness must inject ONE harness-attributed user-role
    // corrective message carrying the tool's actual schema, pushed after
    // the batch (Anthropic requires tool results to immediately follow the
    // tool_use message). Two identical failures, then a clean text response
    // (below the MAX_RETRIES cap of 5, so the turn ends normally).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let fail_call = |n: usize| {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: format!("call_{n}"),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"files":[]}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let provider = Arc::new(MockProvider::sequence(vec![
        fail_call(1),
        fail_call(2),
        vec![
            LlmEvent::TextDelta {
                text: "done".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read a file")];

    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Exactly one corrective user-role message, harness-attributed, naming
    // the tool and carrying its schema.
    let corrections: Vec<&Message> = messages
        .iter()
        .filter(|m| {
            m.role == Role::User
                && m.content.as_text().contains("[harness tool-call correction")
        })
        .collect();
    assert_eq!(
        corrections.len(),
        1,
        "expected exactly one corrective message after the second identical failure"
    );
    let correction = corrections[0].content.as_text();
    assert!(
        correction.contains("read_files"),
        "the correction must name the failing tool"
    );
    assert!(
        correction.contains("[tool error]"),
        "the correction must quote the identical error verbatim"
    );
    assert!(
        correction.contains("parameters"),
        "the correction must carry the tool's parameter schema"
    );
    // It must sit AFTER the last tool result of the batch (never wedged
    // between one batch's tool results).
    let last_tool_idx = messages
        .iter()
        .rposition(|m| m.role == Role::Tool)
        .expect("two tool results");
    let correction_idx = messages
        .iter()
        .position(|m| m.content.as_text().contains("[harness tool-call correction"))
        .expect("correction present");
    assert!(
        correction_idx > last_tool_idx,
        "the correction must follow the batch's tool results"
    );
    // Context-only by design (user report 2027-01-24): the correction
    // rides the provider-facing messages — good in the LLM context, NOT in
    // the output. NO error event may surface it in the transcript or the
    // activity log (it used to render as a red "error: tool-call
    // correction: …" box and extend the UI doom streak).
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(200), fanin_rx.recv()).await
    {
        if let AgentEvent::Error { error, .. } = event {
            assert!(
                !error.contains("tool-call correction"),
                "the correction must NOT surface as an error event: {error}"
            );
        }
    }
}

struct DomainFailureTool;

#[async_trait]
impl crate::tool::Tool for DomainFailureTool {
    fn name(&self) -> &str {
        "team_domain"
    }

    fn category(&self) -> crate::tool::ToolCategory {
        crate::tool::ToolCategory::Agent
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.name().to_string(),
            description: "A valid TeamManager call that returns a domain failure".into(),
            parameters: serde_json::json!({"type": "object"}),
            strict: None,
        }
    }

    fn safety(&self) -> crate::tool::SafetyLevel {
        crate::tool::SafetyLevel::AutoRun
    }

    async fn execute(&self, _args: serde_json::Value) -> crate::tool::ToolResult {
        crate::tool::ToolResult::error("unknown worker 'missing'").with_data(
            serde_json::json!({"error_kind": "domain"}),
        )
    }
}

#[tokio::test]
async fn domain_errors_do_not_trigger_malformed_call_correction() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = make_registry((*sandbox).clone(), workflow.clone());
    Arc::get_mut(&mut registry)
        .expect("unique test registry")
        .register(Box::new(DomainFailureTool));
    let call = |index: usize| {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: format!("domain_{index}"),
                name: "team_domain".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: "{}".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let provider = Arc::new(MockProvider::sequence(vec![
        call(1),
        call(2),
        vec![
            LlmEvent::TextDelta { text: "done".into() },
            LlmEvent::Finish { reason: FinishReason::Stop },
        ],
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("check the worker")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    assert_eq!(messages.iter().filter(|message| message.role == Role::Tool).count(), 2);
    assert!(messages.iter().all(|message| {
        !message.content.as_text().contains("[harness tool-call correction")
            && !message.content.as_text().contains("malformed")
    }));
    assert_eq!(messages.last().map(|message| message.content.as_text()).as_deref(), Some("done"));
}

#[tokio::test]
async fn correction_schema_matches_the_advertised_strict_schema() {
    // Plan 21118961 consistency: on a strict-capable endpoint the
    // advertised tools array carries the NORMALIZED schema for the
    // mutation/plan tools (ToolRegistry::schemas applies
    // provider::strict). The circuit breaker's corrective message must
    // render the SAME normalized form — a correction quoting the raw
    // registry schema would disagree with what actually constrains
    // decoding (it would list optional parameters the strict decoder
    // requires as present-or-null).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // Two identical failing create_plan calls (missing required `goal` —
    // the sanitized error text is identical both times), then a clean
    // text response. create_plan is a bookkeeping tool (AutoRun), so no
    // approval wait.
    let fail_call = |n: usize| {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: format!("call_{n}"),
                name: "create_plan".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"title":"t"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let provider = Arc::new(MockProvider::sequence(vec![
        fail_call(1),
        fail_call(2),
        vec![
            LlmEvent::TextDelta {
                text: "done".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry.clone(), workflow.clone(), sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("make a plan")];

    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The correction fired after the two identical failures.
    let correction = messages
        .iter()
        .find(|m| {
            m.role == Role::User
                && m.content.as_text().contains("[harness tool-call correction")
        })
        .expect("correction present after two identical failures")
        .content
        .as_text();
    // The correction renders the NORMALIZED schema. create_plan's
    // parameters exceed CORRECTION_SCHEMA_CAP, so the render degrades
    // to the summary — whose `required` list is the discriminator: the
    // RAW schema requires only [title, goal, steps] (plan.rs), while
    // the normalized one requires EVERY property. Assert the correction
    // carries the advertised (normalized) required list verbatim, so
    // the corrective schema and the request's schema cannot disagree.
    let advertised = registry
        .schemas(
            &Capabilities::openai(),
            &workflow.lock().await.allowed_tools(),
        )
        .into_iter()
        .find(|s| s.name == "create_plan")
        .expect("create_plan advertised under the workflow filter");
    assert_eq!(advertised.strict, Some(true));
    assert_eq!(
        advertised.parameters["additionalProperties"],
        serde_json::json!(false)
    );
    let normalized_required: Vec<String> = advertised.parameters["required"]
        .as_array()
        .expect("normalized required list")
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    // Sanity: the advertised list really is the widened one — `kind` is
    // optional in the raw schema but required after normalization.
    assert!(
        normalized_required.iter().any(|r| r == "kind"),
        "the advertised schema must be the normalized one"
    );
    assert!(
        correction.contains(&format!(
            "required [{}]",
            normalized_required.join(", ")
        )),
        "the correction must carry the same (normalized) required list as \
         the advertised schema:\n{correction}"
    );
}

#[tokio::test]
async fn distinct_tool_errors_do_not_fire_the_correction() {
    // Two DIFFERENT failures of the same tool are not the repeat-loop
    // signature — the breaker must stay silent (the schema injection is
    // for IDENTICAL repeats only; distinct errors get the ordinary error
    // feedback and the model's own recovery).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let read_call = |n: usize, fragment: &str| {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: format!("call_{n}"),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: fragment.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let provider = Arc::new(MockProvider::sequence(vec![
        // Distinct real failures: an empty body (execute failure) vs a wrong-
        // typed files value (invalid-args failure) — different texts, neither
        // a name error, so the identical-errors gate sees real inputs.
        read_call(1, r#"{"files":[]}"#),
        read_call(2, r#"{"files":"nope"}"#),
        vec![
            LlmEvent::TextDelta {
                text: "done".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read a file")];

    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    assert!(
        messages
            .iter()
            .all(|m| !m.content.as_text().contains("[harness tool-call correction")),
        "distinct errors must not fire the schema correction"
    );
}

#[tokio::test]
async fn repeat_failure_across_an_intervening_success_still_fires() {
    // The history-scan design deliberately does NOT reset on a successful
    // call: the pattern-poison (the earlier identical failure) stays in
    // context, so the corrective schema injection is still the right
    // medicine — the live loop interleaved successful calls between the
    // identical malformed git calls and still re-emitted them 15 times.
    // (This is the deliberate difference from tool_error_count, which a
    // failure-free batch containing a success resets.)
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("exists.txt"), "contents").unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let read_call = |n: usize, fragment: &str| {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: format!("call_{n}"),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: fragment.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let provider = Arc::new(MockProvider::sequence(vec![
        // Fail: a valid body the tool rejects (the identical error fires again
        // in the third call, across the intervening success).
        read_call(1, r#"{"files":[]}"#),
        // The intervening success: an existing file reads clean.
        read_call(2, r#"{"files":[{"path":"exists.txt"}]}"#),
        read_call(3, r#"{"files":[]}"#),
        vec![
            LlmEvent::TextDelta {
                text: "done".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read a file")];

    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let corrections: Vec<&Message> = messages
        .iter()
        .filter(|m| {
            m.role == Role::User
                && m.content.as_text().contains("[harness tool-call correction")
        })
        .collect();
    assert_eq!(
        corrections.len(),
        1,
        "a failure repeating an older identical failure (across an \
         intervening success) must still fire the correction"
    );
    // Sanity: the interleaved success really ran (3 tool results total).
    let tool_count = messages.iter().filter(|m| m.role == Role::Tool).count();
    assert_eq!(tool_count, 3, "two failures + one interleaved success");
}

#[test]
fn last_user_query_skips_harness_corrections() {
    // Review finding LOW-1 (repeat-failure circuit breaker): the
    // corrective message is a User-role append; without the skip it
    // would hijack the auto-recall query for the remainder of the turn
    // (spurious fresh recall + irrelevant memory context).
    let messages = vec![
        Message::user_text("fix the login bug"),
        Message::assistant_text("on it"),
        Message::user_text(
            "[harness tool-call correction — not the user]\nYour last two calls to `git` failed...",
        ),
    ];
    assert_eq!(
        crate::agent::turn::last_user_query(&messages).as_deref(),
        Some("fix the login bug"),
        "the recall query must skip harness-attributed corrections"
    );
    // Without a correction present, the latest user message wins.
    let messages = vec![
        Message::user_text("first prompt"),
        Message::user_text("second prompt"),
    ];
    assert_eq!(
        crate::agent::turn::last_user_query(&messages).as_deref(),
        Some("second prompt")
    );
}

#[tokio::test]
async fn review_report_failures_abort_with_distinct_error() {
    // Backlog 5b46674d: write_review_report failures get DEDICATED retry
    // accounting — unlike tool_error_count (reset by an error-free batch
    // containing a success), the report-failure counter only resets on a
    // successful
    // write_review_report. A reviewer that keeps failing verdict validation
    // (interleaved with successful reads) must abort with a DISTINCT final
    // error naming the review report, not finish silently report-less
    // (live-observed 2026-12-30: reviewers exhausted their turns and died
    // report-less after repeated verdict rejections).
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("exists.txt"), "contents").unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    // The reviewer allow-list: write_review_report + read_files dispatchable
    // (write_review_report is only visible under the Reviewer filter).
    workflow
        .lock()
        .await
        .set_reviewer_allowlist(Some(vec![
            "write_review_report".into(),
            "read_files".into(),
        ]));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadFilesTool::new((*sandbox).clone())));
    registry.register(Box::new(
        crate::tool::agent::write_review_report::WriteReviewReportTool::new(
            dir.path().join("reviews"),
        ),
    ));
    let registry = Arc::new(registry);
    // A failing write_review_report call (verdict-less content → validation
    // rejection) and a SUCCESSFUL read_files (the file exists) — the
    // interleaved success must NOT reset the report-failure counter.
    let fail_report = |n: usize| {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: format!("call_{n}"),
                name: "write_review_report".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"r.md","content":"no verdict"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let ok_read = |n: usize| {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: format!("call_{n}"),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"exists.txt"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let provider = Arc::new(MockProvider::sequence(vec![
        fail_report(1),
        ok_read(2),
        fail_report(3),
        ok_read(4),
        fail_report(5),
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("review it")];

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The distinct abort: a final Error naming the review report, and no
    // Finished after it (terminal exclusivity).
    let mut final_error = None;
    let mut saw_finished = false;
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(200), fanin_rx.recv()).await
    {
        match event {
            AgentEvent::Error {
                error, retrying: false, ..
            } => final_error = Some(error),
            AgentEvent::Finished { .. } => saw_finished = true,
            _ => {}
        }
    }
    let err = final_error.expect("the reviewer must abort with a final Error");
    assert!(
        err.contains("review report"),
        "the abort must name the review report distinctly: {err}"
    );
    assert!(
        !saw_finished,
        "the report-failure abort must not also emit Finished (terminal exclusivity)"
    );
    // All five calls fed back — the interleaved reads must not reset the
    // report-failure counter (the 5th call trips the cap).
    let tool_msgs: Vec<_> = messages.iter().filter(|m| m.role == Role::Tool).collect();
    assert_eq!(
        tool_msgs.len(),
        5,
        "expected 5 tool messages before the cap fired, got {}",
        tool_msgs.len()
    );
}

#[tokio::test]
async fn bad_json_retries_continue_past_three() {
    // Bad-JSON errors (LLM-produced malformed tool-call arguments) must NOT
    // count toward MAX_RETRIES — the model can recover by emitting valid JSON.
    // Four bad-JSON calls (past the old 3-strike cap) then a normal stop: the
    // agent must continue and end normally, NOT abort.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let bad_call = || {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "file_read".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: "{bad json}".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let provider = Arc::new(MockProvider::sequence(vec![
        bad_call(),
        bad_call(),
        bad_call(),
        bad_call(),
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read a file")];

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // No final Error — the model continued past 3 bad-JSON errors and stopped
    // normally on the 5th response.
    let mut saw_final_error = false;
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(200), fanin_rx.recv()).await
    {
        if let AgentEvent::Error {
            retrying: false, ..
        } = event
        {
            saw_final_error = true;
        }
    }
    assert!(
        !saw_final_error,
        "bad-JSON errors must not trip MAX_RETRIES; the agent should have continued"
    );
    // Each bad-JSON call feeds back a tool message (4 total); the 5th response
    // is a plain stop (no tool message).
    let tool_msgs: Vec<_> = messages.iter().filter(|m| m.role == Role::Tool).collect();
    assert_eq!(
        tool_msgs.len(),
        4,
        "expected 4 bad-JSON tool messages (one per retry), got {}",
        tool_msgs.len()
    );
    let _ = outcome;
}

#[tokio::test]
async fn bad_json_aborts_at_higher_cap() {
    // After MAX_BAD_JSON_RETRIES (8) consecutive bad-JSON errors, the agent
    // must abort — a safeguard against a pathological model that loops forever
    // on broken arguments.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let bad_call = || {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "file_read".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: "{bad json}".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let sequences: Vec<Vec<LlmEvent>> = (0..8).map(|_| bad_call()).collect();
    let provider = Arc::new(MockProvider::sequence(sequences));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read a file")];

    // Drain the bounded fan-in channel CONCURRENTLY. The turn emits more
    // events than it used to — one synthetic ToolResult per bad-JSON retry
    // (backlog 63cbc20f, so the announced card ends) — and across 8 retry
    // iterations those extra sends overflow the 64-slot buffer mid-turn,
    // deadlocking run_turn's `.send().await` when nothing drains until it
    // returns. Collecting while running keeps the same assertions.
    let collector = tokio::spawn(async move {
        let mut events = Vec::new();
        while let Some((_id, event)) = fanin_rx.recv().await {
            events.push(event);
        }
        events
    });

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Drop our sender so the collector ends and hands back the events.
    drop(fanin_tx);
    let events = collector.await.unwrap();
    let saw_final_error = events.iter().any(|e| {
        matches!(
            e,
            AgentEvent::Error {
                retrying: false,
                ..
            }
        )
    });
    assert!(
        saw_final_error,
        "the agent should abort after MAX_BAD_JSON_RETRIES consecutive bad-JSON errors"
    );
    // Review F2 (2026-09-18, round 2): pin BOTH bad-JSON arms' per-call
    // synthetic ToolResults by their DISTINCT payloads — the retry arm's
    // ends in "; retrying", the cap arm's is the bare "not run". An any()
    // over call id alone is satisfied by the 7 retry-arm emissions (same
    // id, fired before the cap), so a regression deleting either arm's
    // send loop must be caught by count, not by presence.
    let retry_arm_results = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                AgentEvent::ToolResult { tool_call_id, result }
                    if tool_call_id == "call_1"
                        && result.output.contains("not run; retrying")
            )
        })
        .count();
    let cap_arm_results = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                AgentEvent::ToolResult { tool_call_id, result }
                    if tool_call_id == "call_1"
                        && result.output.contains("not run")
                        && !result.output.contains("; retrying")
            )
        })
        .count();
    assert_eq!(
        retry_arm_results, 7,
        "the retry arm must end the announced card once per retry iteration (backlog 63cbc20f)"
    );
    assert_eq!(
        cap_arm_results, 1,
        "the bad-JSON cap arm must end the announced card exactly once (backlog 63cbc20f)"
    );
    // Calls 1-7 feed back a tool message; the 8th trips the cap (no message).
    let tool_msgs: Vec<_> = messages.iter().filter(|m| m.role == Role::Tool).collect();
    assert_eq!(
        tool_msgs.len(),
        7,
        "expected 7 bad-JSON tool messages before the cap fired, got {}",
        tool_msgs.len()
    );
    let _ = outcome;
}

#[tokio::test]
async fn create_plan_never_needs_approval() {
    // create_plan is AutoRun — even in ApproveEachAction mode, it must run
    // without an approval prompt (otherwise the agent is stuck unable to act).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join(".coding").join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "create_plan".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"title":"T","goal":"G","context":"Dispatch fixture context: edit src/widget.rs and verify with cargo test.","steps":["edit src/widget.rs"]}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::ApproveEachAction,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("make a plan")];

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Drain events — none should be an ApprovalRequest.
    let mut saw_approval = false;
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(100), fanin_rx.recv()).await
    {
        if matches!(event, AgentEvent::ApprovalRequest { .. }) {
            saw_approval = true;
        }
    }
    assert!(!saw_approval, "create_plan must not request approval");

    // The plan was created and the workflow transitioned to Executing.
    let wf = workflow.lock().await;
    assert_eq!(wf.state(), crate::app::workflow::WorkflowState::Executing);
}

#[tokio::test]
async fn override_permissions_bypasses_core_op_with_audit_event() {
    // 2c.5 (§5.4 :365-369): under OverridePermissions even a CORE
    // operation (`git merge` — force_prompt) skips the approval branch —
    // NO ApprovalRequest is emitted; the call executes directly and an
    // ApprovalBypassed { reason: "core_op" } audit event fires instead.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("merge", "g", "c", vec!["merge feat".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(GitTool::new(dir.path())));
    let registry = Arc::new(registry);

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_merge".into(),
                name: "git".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"subcommand":"merge","branch":"feat"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_permission(crate::agent::policy::PermissionPolicy::OverridePermissions);

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("merge feat into main")];

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Drain: exactly one ApprovalBypassed (core_op), no ApprovalRequest,
    // and the tool RAN (its ToolResult fires even though the merge fails
    // in a bare tempdir — execution itself is the assertion).
    let mut bypassed = 0;
    let mut approval_requested = false;
    let mut saw_tool_result = false;
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(100), fanin_rx.recv()).await
    {
        match event {
            AgentEvent::ApprovalBypassed { tool, reason } => {
                assert_eq!(tool, "git");
                assert_eq!(reason, "core_op", "git merge is a core operation");
                bypassed += 1;
            }
            AgentEvent::ApprovalRequest { .. } => approval_requested = true,
            AgentEvent::ToolResult { .. } => saw_tool_result = true,
            _ => {}
        }
    }
    assert_eq!(bypassed, 1, "exactly one bypass audit event");
    assert!(!approval_requested, "OverridePermissions never prompts");
    assert!(saw_tool_result, "the gated call executed directly");
}

#[tokio::test]
async fn override_permissions_bypasses_safety_mode_gated_call() {
    // 2c.5 (§5.4 :365-369): a call gated ONLY by the safety mode (git
    // commit under ApproveEachAction — NOT a never_auto_for core op) also
    // bypasses under OverridePermissions, with reason "safety_mode".
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("commit", "g", "c", vec!["commit".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(GitTool::new(dir.path())));
    let registry = Arc::new(registry);

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_commit".into(),
                name: "git".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"subcommand":"commit","message":"x"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::ApproveEachAction,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_permission(crate::agent::policy::PermissionPolicy::OverridePermissions);

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("commit the work")];

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let mut bypassed = 0;
    let mut approval_requested = false;
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(100), fanin_rx.recv()).await
    {
        match event {
            AgentEvent::ApprovalBypassed { tool, reason } => {
                assert_eq!(tool, "git");
                assert_eq!(
                    reason, "safety_mode",
                    "git commit is gated by the mode, not never_auto_for"
                );
                bypassed += 1;
            }
            AgentEvent::ApprovalRequest { .. } => approval_requested = true,
            _ => {}
        }
    }
    assert_eq!(bypassed, 1);
    assert!(!approval_requested, "OverridePermissions never prompts");
}

#[tokio::test]
async fn git_merge_prompts_even_in_autonomous_mode() {
    // THE guarantee the agent-driven merge skill depends on: even under
    // SafetyMode::Autonomous (which skips approval for every other tool), a
    // core operation like `git merge` (via the git tool's never_auto_for)
    // must STILL surface an approval prompt and must NOT execute silently.
    // Drive a `git merge` call through run_turn in Autonomous mode and assert
    // an ApprovalRequest is emitted.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    // Executing is required so the workflow ToolFilter allows `git` at
    // dispatch; this test is about never_auto_for, not Planning denial.
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("merge", "g", "c", vec!["merge feat".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(GitTool::new(dir.path())));
    let registry = Arc::new(registry);

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_merge".into(),
                name: "git".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"subcommand":"merge","branch":"feat"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("merge feat into main")];

    // Run the turn in a task so we can answer the approval request from here.
    let fanin_tx2 = fanin_tx.clone();
    let turn = tokio::spawn(async move {
        agent
            .run_turn(&mut messages, &fanin_tx2, 1, &mut cmd_rx, None)
            .await
    });

    // Wait for the ApprovalRequest and deny it (the gate must have fired).
    let mut saw_approval = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_millis(300), fanin_rx.recv()).await {
            Ok(Some((
                _id,
                AgentEvent::ApprovalRequest {
                    tool_name,
                    core_operation,
                    responder,
                    ..
                },
            ))) => {
                assert_eq!(tool_name, "git");
                assert!(core_operation, "git merge must be flagged a core operation");
                saw_approval = true;
                let _ = responder.send(crate::runtime::Approval::Deny);
                break;
            }
            Ok(Some(_)) => continue,
            _ => break,
        }
    }
    assert!(
        saw_approval,
        "git merge must surface an approval prompt even in Autonomous mode"
    );

    // The turn completes (the denial feeds back as a tool error) without the
    // merge ever executing.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), turn).await;
}

#[tokio::test]
async fn run_turn_records_session_id_on_tool_events() {
    // Verify that passing a real session_id into run_turn causes the
    // working-memory tool event to be tagged with that session_id —
    // without it, consolidation is a no-op.
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("test.txt"), "file contents").unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));

    // Build a registry that shares the same memory store we'll inspect.
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadFilesTool::new((*sandbox).clone())));
    registry.register(Box::new(FileWriteTool::new((*sandbox).clone())));
    registry.register(Box::new(CreatePlanTool::new(workflow.clone())));
    registry.register(Box::new(CompleteStepTool::new(workflow.clone())));
    registry.register(Box::new(MemoryWriteTool::new(store.clone())));
    registry.register(Box::new(MemorySearchTool::new(store.clone())));
    let registry = Arc::new(registry);

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "file_write".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"test.txt","content":"new contents"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![
            LlmEvent::TextDelta {
                text: "Done.".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("write to test.txt")];

    let _outcome = agent
        .run_turn(
            &mut messages,
            &fanin_tx,
            1,
            &mut cmd_rx,
            Some("test-session"),
        )
        .await
        .unwrap();

    // A working-memory event should have been recorded with the session_id.
    // (file_write is a durable action; read-only tools like read_files are no
    // longer recorded to avoid flooding recall with raw snapshots.)
    let working = store.list_by_tier(MemoryTier::Working).await.unwrap();
    let tool_event = working
        .iter()
        .find(|m| m.title == "tool: file_write")
        .expect("a file_write tool event should have been recorded");
    assert_eq!(
        tool_event.source_session_ids,
        vec!["test-session".to_string()],
        "the session_id must be threaded into record_tool_event"
    );
}

#[tokio::test]
async fn run_turn_records_error_request_stats() {
    // R21: a failed request (the stream died before any usage report —
    // trace id 255's BadGateway path) writes a request_stats row with our
    // estimated prompt tokens, cached_tokens NULL (not 0 — a real reported
    // miss stays distinguishable), and outcome = 'error'. Previously the
    // row was only written in the Usage arm, so error→retry cycles (each
    // re-sending the full prompt) were invisible to the cache aggregates.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // The stream emits a single Error event and ends — the request died
    // before any SSE chunk (no usage, no timing).
    let provider = Arc::new(MockProvider::single(vec![LlmEvent::Error {
        error: "stream error (HTTP 200): connection reset (os error 10054)".into(),
    }]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    let session = store.start_session("test").await.unwrap();
    agent.set_session_id(session.id.clone());
    let sid = session.id.clone();
    let mut messages = vec![Message::user_text("hello")];
    // The turn fails (the outer retry layer owns retry messaging) — the
    // error row must still be recorded.
    let _ = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, Some(&sid))
        .await;

    // The stats recording is fire-and-forget (spawned). Give it a moment.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let rows = store.request_stats_rows(&sid).await.unwrap();
    assert_eq!(rows.len(), 1, "exactly one error row");
    let row = &rows[0];
    assert_eq!(row.outcome.as_deref(), Some("error"));
    assert_eq!(row.purpose, None);
    assert_eq!(row.cached_tokens, None, "cached_tokens is NULL, not 0");
    assert_eq!(row.completion_tokens, 0);
    assert!(row.prompt_tokens > 0, "our estimate is recorded");
    assert_eq!(row.ttft_ms, None);
    assert_eq!(row.model, "mock");
}

#[tokio::test]
async fn run_turn_records_summarize_request_stats() {
    // R21: compaction's own mega-prompt (up to ~300K tokens, guaranteed 0%
    // cache) is invisible to the main loop's Usage arm —
    // summarize_with_interrupt consumes its own stream. The forwarded Usage
    // event must land in request_stats tagged purpose = 'summarize'.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // First complete() call is the summarizer's (compaction runs before the
    // main request); second is the main request.
    let provider = Arc::new(MockProvider::sequence(vec![
        // Summarizer stream: the mega-prompt's usage.
        vec![
            LlmEvent::TextDelta {
                text: "summary of the conversation".into(),
            },
            LlmEvent::Usage {
                prompt_tokens: 250_000,
                completion_tokens: 500,
                reasoning_tokens: 0,
                cached_tokens: 0,
                ttft_ms: Some(900),
                generation_ms: Some(3000),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        // Main request after the summary replaced the history.
        vec![
            LlmEvent::TextDelta { text: "ok".into() },
            LlmEvent::Usage {
                prompt_tokens: 1200,
                completion_tokens: 50,
                reasoning_tokens: 0,
                cached_tokens: 0,
                ttft_ms: Some(100),
                generation_ms: Some(400),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    let session = store.start_session("test").await.unwrap();
    agent.set_session_id(session.id.clone());
    let sid = session.id.clone();
    // ~400KB of text ≈ 80K tiktoken tokens (" word" is one BPE token) —
    // past the 64K summarize threshold (128_000 * 0.5), triggering
    // compaction before the main request, and under the 96K hard ceiling
    // (128_000 - 32K headroom) so keep_recent stays at the normal 6. Nine
    // messages so summarize_with_interrupt has something to summarize (it
    // early-returns when len <= keep_recent + 1).
    let mut messages = vec![Message::user_text("start")];
    for i in 0..3 {
        messages.push(Message::assistant_text(format!("ack {i}")));
        messages.push(Message::user_text(format!("turn {i}")));
    }
    messages.push(Message::user_text("word ".repeat(80_000)));
    messages.push(Message::assistant_text("done"));
    let _ = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, Some(&sid))
        .await
        .unwrap();

    // The stats recording is fire-and-forget (spawned). Give it a moment.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let rows = store.request_stats_rows(&sid).await.unwrap();
    assert_eq!(rows.len(), 2, "summarize row + main row; got: {rows:?}");
    let summarize_row = rows
        .iter()
        .find(|r| r.purpose.as_deref() == Some("summarize"))
        .expect("a purpose='summarize' row");
    assert_eq!(summarize_row.prompt_tokens, 250_000);
    assert_eq!(summarize_row.completion_tokens, 500);
    assert_eq!(summarize_row.cached_tokens, Some(0));
    assert_eq!(summarize_row.ttft_ms, Some(900));
    assert_eq!(summarize_row.outcome, None);
    let main_row = rows
        .iter()
        .find(|r| r.purpose.is_none())
        .expect("the main row");
    assert_eq!(main_row.prompt_tokens, 1200);
    assert_eq!(main_row.completion_tokens, 50);
    assert_eq!(main_row.outcome, None);
}

#[tokio::test]
async fn run_turn_records_request_stats_on_usage() {
    // When a Usage event arrives, the agent loop records a request_stats
    // row to the memory store with the session_id + model + tokens +
    // timing. The cache heuristic kicks in when cached_tokens is 0.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(MockProvider::sequence(vec![
        // First request: 1000 prompt, 200 completion, 800 cached (API-reported).
        vec![
            LlmEvent::TextDelta { text: "hi".into() },
            LlmEvent::Usage {
                prompt_tokens: 1000,
                completion_tokens: 200,
                reasoning_tokens: 0,
                cached_tokens: 800,
                ttft_ms: Some(420),
                generation_ms: Some(2000),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        // Second request: 2500 prompt, 400 completion, cached_tokens=0
        // → provider reports 0 cached; recorded as 0 (no heuristic).
        vec![
            LlmEvent::TextDelta {
                text: "again".into(),
            },
            LlmEvent::Usage {
                prompt_tokens: 2500,
                completion_tokens: 400,
                reasoning_tokens: 0,
                cached_tokens: 0,
                ttft_ms: Some(500),
                generation_ms: Some(4000),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    // First turn — start a real session so session_stats has metadata
    // to look up. Normally AgentTask does this; here we do it directly.
    let session = store.start_session("test").await.unwrap();
    agent.set_session_id(session.id.clone());
    let sid = session.id.clone();
    let mut messages = vec![Message::user_text("hello")];
    let _ = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, Some(&sid))
        .await
        .unwrap();
    // Second turn (provider reports cached_tokens=0 on this request).
    messages.push(Message::user_text("again"));
    let _ = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, Some(&sid))
        .await
        .unwrap();

    // The stats recording is fire-and-forget (spawned). Give it a moment.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Two rows should be recorded for the "mock" model.
    let stats = store.session_stats(&sid).await.unwrap();
    assert_eq!(stats.request_count, 2);
    assert_eq!(stats.prompt_tokens, 3500);
    assert_eq!(stats.completion_tokens, 600);
    // First request reported 800 cached; second reported 0 (trusted as-is).
    assert_eq!(stats.cached_tokens, 800);
    assert_eq!(stats.per_model.len(), 1);
    assert_eq!(stats.per_model[0].model, "mock");
    // The default mock is unnamed (provider_name "" → endpoint None), so its
    // breakdown row groups with pre-endpoint rows.
    assert_eq!(stats.per_model[0].endpoint, None);
    assert_eq!(stats.per_model[0].timed_requests, 2);
    assert_eq!(stats.per_model[0].ttft_ms_total, 920);

    // Named-mock phase: a provider whose provider_name() reports "a100" must
    // record endpoint Some("a100") on its breakdown row — the per-endpoint
    // dimension (plan 07d2dc07). Fresh store/session/agent: this phase
    // asserts the recording path only, not cross-session aggregation.
    let embedder2: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store2: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder2).unwrap());
    let dir2 = tempdir().unwrap();
    let workflow2 = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir2.path().join("plans"),
    )));
    let sandbox2 = Arc::new(Sandbox::new(dir2.path()).unwrap());
    let registry2 = make_registry((*sandbox2).clone(), workflow2.clone());
    let agent2 = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(
                MockProvider::single(vec![
                    LlmEvent::TextDelta { text: "hi".into() },
                    LlmEvent::Usage {
                        prompt_tokens: 100,
                        completion_tokens: 10,
                        reasoning_tokens: 0,
                        cached_tokens: 0,
                        ttft_ms: Some(100),
                        generation_ms: Some(500),
                    },
                    LlmEvent::Finish {
                        reason: FinishReason::Stop,
                    },
                ])
                .named("a100"),
            ),
            tools: registry2,
            workflow: crate::app::workflow::as_handle(workflow2.clone()),
            sandbox: sandbox2,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store2.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    let session2 = store2.start_session("test").await.unwrap();
    agent2.set_session_id(session2.id.clone());
    let sid2 = session2.id.clone();
    let mut messages2 = vec![Message::user_text("hello")];
    let _ = agent2
        .run_turn(&mut messages2, &fanin_tx, 1, &mut cmd_rx, Some(&sid2))
        .await
        .unwrap();
    // The stats recording is fire-and-forget (spawned). Give it a moment.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let stats2 = store2.session_stats(&sid2).await.unwrap();
    assert_eq!(stats2.request_count, 1);
    assert_eq!(stats2.per_model.len(), 1);
    assert_eq!(
        stats2.per_model[0].endpoint,
        Some("a100".to_string()),
        "a named provider must record its endpoint on the breakdown row"
    );
}

#[tokio::test]
async fn savings_and_spend_emitted_where_persisted() {
    // Job 3b.4 (§5.7): the two persistence methods fan the live
    // `Savings`/`Spend` events at exactly the points their ledger rows
    // persist — same store, same numbers, attribution-gated like the
    // ledger. The live feed itself is NOT gated by the store: with none
    // attached the events still fan (the durable rows are the store's
    // half alone).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider::sequence(vec![vec![
        LlmEvent::TextDelta { text: "hi".into() },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]]));
    let expected_model = provider.model().to_string();

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: provider.clone(),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    // The route the agent task injects in production (`AgentTask::run`),
    // plus the id `build_with_id` assigns — the test mirrors both, then
    // drives the persistence methods directly (they ARE the §5.7 emission
    // contract).
    *agent.agent_id.lock().expect("agent_id lock poisoned") = Some(7);
    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    agent.set_event_fanin(fanin_tx);

    // — Spend: stamp the attribution the way run_turn does per
    // plan-scoped iteration, then the usage site's persistence call. The
    // row + the live event co-land.
    agent.set_spend_attribution(crate::agent::budget::SpendAttribution {
        plan_id: "plan-1".into(),
        turn_id: "turn-1".into(),
        step_index: Some(0),
        lane: Some("medium".into()),
        reason: crate::agent::budget::BudgetReason::Route,
    });
    agent.record_spend_row(None, provider.as_ref(), 1000, 200, Some(800));

    // — Savings: the lever's ledger row + the live event co-land.
    agent.record_savings_event(None, "archive", Some("detail-1".into()), 500, 200, false);

    // The live events, in launch order (current-thread runtime: the
    // first-spawned send completes first), carrying the loop's own id.
    let (spend_id, spend_event) = fanin_rx.recv().await.expect("the live Spend event");
    assert_eq!(spend_id, 7, "the live events carry the loop's own agent id");
    let AgentEvent::Spend {
        model,
        lane,
        tokens_in,
        tokens_out,
        cached_tokens,
    } = spend_event
    else {
        panic!("expected the live Spend first, got {spend_event:?}");
    };
    assert_eq!(model, expected_model);
    assert_eq!(lane, Some("medium".into()));
    assert_eq!(tokens_in, 1000);
    assert_eq!(tokens_out, 200);
    assert_eq!(cached_tokens, Some(800));

    let (savings_id, savings_event) = fanin_rx.recv().await.expect("the live Savings event");
    assert_eq!(savings_id, 7);
    let AgentEvent::Savings {
        kind,
        tokens_before,
        tokens_after,
        tokens_saved,
        measured,
    } = savings_event
    else {
        panic!("expected the live Savings second, got {savings_event:?}");
    };
    assert_eq!(kind, "archive");
    assert_eq!(tokens_before, 500);
    assert_eq!(tokens_after, 200);
    assert_eq!(tokens_saved, 300);
    assert!(!measured);

    // The durable rows co-landed at the same emission points (the writes
    // are spawned; the awaited receives yield them — the precedent tests
    // sleep 100ms for the same reason).
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let rows = store.spend_rows_for_plan("plan-1").await.unwrap();
    assert_eq!(rows.len(), 1, "the durable spend row co-lands");
    assert_eq!(rows[0].tokens_in, 1000);
    assert_eq!(rows[0].tokens_out, 200);
    assert_eq!(rows[0].cached_tokens, Some(800));
    assert_eq!(rows[0].lane.as_deref(), Some("medium"));
    assert_eq!(
        rows[0].reason,
        crate::agent::budget::BudgetReason::Route.wire_label(),
    );
    let savings_rows =
        wait_for_savings_row(&store, |r| r.kind == "archive", std::time::Duration::from_secs(5))
            .await;
    assert_eq!(savings_rows.len(), 1, "the durable savings row co-lands");
    assert_eq!(savings_rows[0].kind, "archive");
    assert_eq!(savings_rows[0].tokens_before, 500);
    assert_eq!(savings_rows[0].tokens_after, 200);
    assert_eq!(savings_rows[0].tokens_saved, 300);
    assert!(!savings_rows[0].measured);

    // — The no-store leg: the live feed is un-gated (the durable half
    // gates itself; the live events and the in-memory counters don't).
    let dir2 = tempdir().unwrap();
    let workflow2 = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir2.path().join("plans"),
    )));
    let sandbox2 = Arc::new(Sandbox::new(dir2.path()).unwrap());
    let registry2 = make_registry((*sandbox2).clone(), workflow2.clone());
    let agent2 = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(MockProvider::sequence(vec![vec![
                LlmEvent::TextDelta { text: "hi".into() },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ]])),
            tools: registry2,
            workflow: crate::app::workflow::as_handle(workflow2.clone()),
            sandbox: sandbox2,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    *agent2.agent_id.lock().expect("agent_id lock poisoned") = Some(7);
    let (fanin_tx2, mut fanin_rx2) = mpsc::channel(64);
    agent2.set_event_fanin(fanin_tx2);
    agent2.set_spend_attribution(crate::agent::budget::SpendAttribution {
        plan_id: "plan-2".into(),
        turn_id: "turn-2".into(),
        step_index: None,
        lane: None,
        reason: crate::agent::budget::BudgetReason::Default,
    });
    agent2.record_spend_row(None, provider.as_ref(), 10, 5, None);
    agent2.record_savings_event(None, "truncation", None, 300, 100, true);
    let (_, no_store_spend) = fanin_rx2.recv().await.expect("the no-store Spend");
    assert!(matches!(no_store_spend, AgentEvent::Spend { .. }));
    let (_, no_store_savings) = fanin_rx2.recv().await.expect("the no-store Savings");
    let AgentEvent::Savings {
        kind,
        tokens_before,
        tokens_after,
        tokens_saved,
        measured,
    } = no_store_savings
    else {
        panic!("expected the live Savings on the no-store leg, got {no_store_savings:?}");
    };
    assert_eq!(kind, "truncation");
    assert_eq!(tokens_before, 300);
    assert_eq!(tokens_after, 100);
    assert_eq!(tokens_saved, 200);
    assert!(measured);
}

/// An `AgentLoop` over a given memory store and a fresh temp project — for
/// tests that drive the ledger-recording methods or `ingest_tool_output`
/// directly.
fn agent_over_store(
    dir: &std::path::Path,
    store: &Arc<dyn crate::memory::MemoryStoreTrait>,
) -> AgentLoop {
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(dir.join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(MockProvider::sequence(vec![vec![
                LlmEvent::TextDelta { text: "hi".into() },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ]])),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    )
}

#[tokio::test]
async fn record_trim_savings_writes_a_row() {
    // An old-result trim records what it really removed: chars/4 as the
    // token estimate, the count in the detail, and no archive-flag gate.
    let dir = tempdir().unwrap();
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let agent = agent_over_store(dir.path(), &store);

    agent.record_trim_savings(None, 3, 40_000, 2_000);

    let rows = wait_for_savings_row(&store, |r| r.kind == "old_result_trim", std::time::Duration::from_secs(5)).await;
    let row = rows
        .iter()
        .find(|r| r.kind == "old_result_trim")
        .expect("the trim row");
    assert_eq!(row.tokens_before, 10_000);
    assert_eq!(row.tokens_after, 500);
    assert_eq!(row.tokens_saved, 9_500);
    assert_eq!(row.detail.as_deref(), Some("3 results"));
    assert!(!row.measured);
}

#[tokio::test]
async fn exempt_tools_are_capped_not_archived() {
    // `expand_result` was asked for exactly that content: archiving it again
    // only turns the expansion into another preview (250 of 580 expansions in
    // the 2026-11-09 ledger). `plan_read`/`web_fetch` are expanded most of the
    // time for the same reason.
    let dir = tempdir().unwrap();
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let agent = agent_over_store(dir.path(), &store);

    let big = "x".repeat(30_000);
    for tool in ["expand_result", "plan_read", "web_fetch"] {
        let out = agent.ingest_tool_output(None, tool, None, &big).await;
        assert_eq!(out, big, "{tool} must be served unchanged, not previewed");
    }
    // Rows are written from a spawned task; give any stray write time to land.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let rows = store.savings_events_rows(None).await.unwrap();
    assert!(
        rows.iter().all(|r| r.kind != "archive"),
        "no exempt tool may be archived: {rows:?}"
    );

    // The ingestion cap still applies to every result, exempt or not.
    let huge = "y".repeat(150_000);
    let capped = agent.ingest_tool_output(None, "expand_result", None, &huge).await;
    assert!(capped.chars().count() > context::TOOL_RESULT_MAX_CHARS);
    assert!(capped.starts_with("yyyy"));
    assert!(capped.contains("tool output truncated at 100000 chars:"));
    assert!(capped.contains("50000 of 150000 chars dropped"));
}

#[tokio::test]
async fn other_tools_are_still_archived() {
    let dir = tempdir().unwrap();
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let agent = agent_over_store(dir.path(), &store);

    let out = agent
        .ingest_tool_output(None, "shell", None, &"x".repeat(30_000))
        .await;
    assert!(out.contains("expand_result id="), "{out}");
    let rows = wait_for_savings_row(&store, |r| r.kind == "archive", std::time::Duration::from_secs(5)).await;
    assert_eq!(rows.iter().filter(|r| r.kind == "archive").count(), 1);
}

#[tokio::test]
async fn shell_stderr_stays_in_the_archive_preview_head() {
    // Plan 75b41222: a failing command with 30,000 chars of stdout and a
    // short stderr error — the shell tool leads the model text with
    // stderr, so the error rides the archive preview's 1,500-char head
    // instead of hiding behind the stdout the preview drops.
    let dir = tempdir().unwrap();
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let agent = agent_over_store(dir.path(), &store);

    let cmd = if cfg!(target_os = "windows") {
        "Write-Output ('x' * 30000); [Console]::Error.WriteLine('ERR-LINE'); exit 1"
    } else {
        "head -c 30000 /dev/zero | tr '\\0' 'x'; echo ERR-LINE 1>&2; exit 1"
    };
    let tool = crate::tool::agent::shell::ShellTool::new(Sandbox::new(dir.path()).unwrap());
    let result = tool
        .execute(serde_json::json!({"command": cmd, "purpose": "archive preview head"}))
        .await;
    assert!(result.success, "output: {}", result.output);
    assert!(
        result.output.chars().count() >= 20_000,
        "the result must be archive-sized, got {} chars",
        result.output.chars().count()
    );

    let preview = agent
        .ingest_tool_output(None, "shell", Some(cmd), &result.output)
        .await;
    let pos = preview
        .find("ERR-LINE")
        .expect("the stderr line must survive into the preview");
    assert!(
        pos < 1_500,
        "the error must lead the 1,500-char preview head, not trail the stdout: {}",
        preview.chars().take(200).collect::<String>()
    );
    assert!(
        preview.chars().count() < result.output.chars().count(),
        "the preview must be the bounded stand-in, not the full result"
    );
}

#[tokio::test]
async fn cache_heuristic_skipped_after_summarization() {
    // Regression for the over-reporting finding: after a context
    // summarization the conversation prefix is rewritten, so the
    // min(prev, curr) cache heuristic must NOT be applied — the next
    // request has no large shared-prefix cache to estimate and should
    // report cached_tokens = 0 (not min of the pre-summary sizes).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // A tiny context window forces summarization (max 100 tokens,
    // summarize at 50). 9 messages > keep_recent(6) + 1, so a summary runs.
    let provider = Arc::new(MockProvider::sequence(vec![
        // First request (pre-summary): 1000 prompt, 800 API-reported cached.
        vec![
            LlmEvent::TextDelta { text: "hi".into() },
            LlmEvent::Usage {
                prompt_tokens: 1000,
                completion_tokens: 100,
                reasoning_tokens: 0,
                cached_tokens: 800,
                ttft_ms: None,
                generation_ms: None,
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        // The summarization call itself (its text becomes the summary).
        vec![
            LlmEvent::TextDelta {
                text: "SUMMARY".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        // Second request (post-summary): 900 prompt, cached_tokens=0 from
        // the API. The provider's value is trusted as-is → recorded as 0
        // (the old heuristic would have reported min(1000, 900) = 900).
        vec![
            LlmEvent::TextDelta {
                text: "again".into(),
            },
            LlmEvent::Usage {
                prompt_tokens: 900,
                completion_tokens: 100,
                reasoning_tokens: 0,
                cached_tokens: 0,
                ttft_ms: None,
                generation_ms: None,
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    // max_context = 100, fill_rate 0.5 → summarize_at = 50 tokens. The 9
    // messages each carry >6 tokens, so the threshold trips on the 2nd turn.
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(100, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    let session = store.start_session("test").await.unwrap();
    agent.set_session_id(session.id.clone());
    let sid = session.id.clone();

    // Turn 1 uses a SHORT conversation (under the summarize threshold) so
    // no summary runs yet; the first response is the main request (1000
    // prompt / 800 API-reported cached).
    let mut messages = vec![Message::user_text("hi")];
    let _ = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, Some(&sid))
        .await
        .unwrap();

    // Grow the conversation past the threshold (and past keep_recent + 1)
    // so the SECOND turn triggers a real summarization before its main
    // request. Each message carries >6 tokens; 8+ messages ⇒ over 50.
    while messages.len() < 9 {
        messages.push(Message::user_text(
            "additional conversation content with enough tokens to pass the threshold",
        ));
    }

    // Second turn: the conversation is over the summarize threshold, so a
    // summary runs (rewriting the prefix), then the main request records
    // 900 prompt with cached_tokens = 0 (heuristic suppressed).
    let _ = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, Some(&sid))
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let stats = store.session_stats(&sid).await.unwrap();
    assert_eq!(stats.request_count, 2);
    // 800 (API-reported) + 0 (provider said 0, trusted as-is) = 800.
    assert_eq!(
        stats.cached_tokens, 800,
        "provider-reported cached_tokens=0 must be recorded as 0, not estimated"
    );
}

/// The per-`complete` string captures a [`CapturingProvider`] hands out:
/// one entry per call (system prompt, last message, serialized tools).
type StringCapture = Arc<Mutex<Vec<String>>>;

/// The `(role, content)` of the LAST TWO messages of each `complete`
/// call — the trailing-placement assertion capture.
type TrailingCapture = Arc<Mutex<Vec<Vec<(String, String)>>>>;

/// A mock provider that captures the system prompt from each `complete`
/// call, so tests can assert on the constitution injected into the prompt.
struct CapturingProvider {
    captured: Arc<Mutex<Vec<String>>>,
    /// The content of the LAST message of each `complete` call — lets tests
    /// assert the byte-stable CONTEXT_FOOTER is the final message sent.
    captured_tails: Arc<Mutex<Vec<String>>>,
    /// The (role, content) of the LAST TWO messages of each `complete` call —
    /// lets tests assert the trailing placement's roles (user on
    /// `tail_as_user_messages` vendors, which must never see a trailing system
    /// block) as well as the byte-stable footer position.
    captured_trailing: TrailingCapture,
    /// The serialized tools array of each `complete` call — lets tests assert
    /// the plan-frozen advertisement is byte-stable across state transitions.
    captured_tool_sets: Arc<Mutex<Vec<String>>>,
    caps: Capabilities,
    /// The provider kind reported by `kind()` — OpenAI by default, settable so
    /// tests can drive the Local (Ollama) message-placement branch.
    kind: ProviderKind,
    /// The model id reported by `model()` — "mock-capture" by default,
    /// settable so tests can drive vendor-policy packaging branches (e.g.
    /// the DeepSeek `tail_as_user_messages` path).
    model: &'static str,
}

impl CapturingProvider {
    fn new() -> (Self, Arc<Mutex<Vec<String>>>) {
        let (provider, captured, _tails) = Self::new_with_tails();
        (provider, captured)
    }

    /// Like [`new`](Self::new) but also returns the captured last-message
    /// contents (one entry per `complete` call).
    fn new_with_tails() -> (Self, StringCapture, StringCapture) {
        Self::build(ProviderKind::OpenAI)
    }

    /// Like [`new_with_tails`](Self::new_with_tails) but the provider reports
    /// `ProviderKind::Local` — drives the Ollama message-placement branch in
    /// `run_turn` (tail + footer as trailing USER messages, no trailing system
    /// block).
    fn new_local_with_tails() -> (Self, StringCapture, StringCapture) {
        Self::build(ProviderKind::Local)
    }

    /// Like [`new_with_tails`](Self::new_with_tails) but the provider reports
    /// the given model id — drives vendor-policy packaging branches (e.g.
    /// DeepSeek's `tail_as_user_messages`) while `kind()` stays OpenAI.
    fn new_with_model_with_tails(
        model: &'static str,
    ) -> (Self, StringCapture, StringCapture) {
        let (mut provider, captured, tails) = Self::build(ProviderKind::OpenAI);
        provider.model = model;
        (provider, captured, tails)
    }

    /// Shared constructor for the `new_with_tails` / `new_local_with_tails`
    /// variants; `kind` is what `LlmClient::kind()` reports.
    fn build(kind: ProviderKind) -> (Self, StringCapture, StringCapture) {
        let (provider, captured, tails, _tool_sets) = Self::build_with_tool_sets(kind);
        (provider, captured, tails)
    }

    /// Like [`build`](Self::build) but also returns the serialized tools-array
    /// capture (one entry per `complete` call).
    fn build_with_tool_sets(
        kind: ProviderKind,
    ) -> (Self, StringCapture, StringCapture, StringCapture) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_tails = Arc::new(Mutex::new(Vec::new()));
        let captured_tool_sets = Arc::new(Mutex::new(Vec::new()));
        let captured_trailing = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                captured: Arc::clone(&captured),
                captured_tails: Arc::clone(&captured_tails),
                captured_tool_sets: Arc::clone(&captured_tool_sets),
                captured_trailing: Arc::clone(&captured_trailing),
                caps: Capabilities::openai(),
                kind,
                model: "mock-capture",
            },
            captured,
            captured_tails,
            captured_tool_sets,
        )
    }

    /// Provider + all three captures: the system prompt (head), the last
    /// message (footer), and the serialized tools array per `complete` call.
    fn new_with_tool_sets() -> (Self, StringCapture, StringCapture, StringCapture) {
        Self::build_with_tool_sets(ProviderKind::OpenAI)
    }

    /// Handle to the trailing (role, content) pairs captured so far — grab it
    /// before the provider is moved into the agent loop. One entry per
    /// `complete` call: the last two messages of the request.
    fn trailing_handle(&self) -> TrailingCapture {
        Arc::clone(&self.captured_trailing)
    }
}

#[async_trait]
impl LlmClient for CapturingProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        self.kind
    }
    fn model(&self) -> &str {
        self.model
    }
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        // Capture the system prompt (first message).
        if let Some(sys) = messages.iter().find(|m| m.role == Role::System) {
            self.captured.lock().await.push(sys.content.as_text());
        }
        // Capture the LAST message (the byte-stable footer in production).
        if let Some(last) = messages.last() {
            self.captured_tails
                .lock()
                .await
                .push(last.content.as_text());
        }
        // Capture the last TWO messages with their roles — the trailing
        // placement (volatile tail + footer), whose roles differ per vendor.
        let trailing: Vec<(String, String)> = messages
            .iter()
            .rev()
            .take(2)
            .rev()
            .map(|m| {
                (
                    format!("{:?}", m.role).to_lowercase(),
                    m.content.as_text(),
                )
            })
            .collect();
        self.captured_trailing.lock().await.push(trailing);
        // Capture the serialized tools array (the plan-frozen advertisement).
        self.captured_tool_sets
            .lock()
            .await
            .push(serde_json::to_string(tools).unwrap_or_default());
        // End the turn immediately.
        let stream = futures::stream::iter(vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }]);
        Ok(Box::pin(stream))
    }
}

#[tokio::test]
async fn constitution_reread_after_agent_md_edit() {
    // The agent loop must re-read agent.md from disk when it changes, so
    // editing the constitution takes effect on the next turn without
    // restarting. We back the loop with a ConstitutionSource over temp
    // files, run a turn, edit the project agent.md, run another turn, and
    // assert the new rule appears in the captured system prompt.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let gpath = dir.path().join("global.md");
    let ppath = dir.path().join("project.md");
    std::fs::write(&gpath, "GLOBAL-RULE-V1").unwrap();
    std::fs::write(&ppath, "PROJECT-RULE-V1").unwrap();
    let source = crate::project::ConstitutionSource::new(&gpath, &ppath).unwrap();

    let (provider, captured) = CapturingProvider::new();
    let agent = AgentLoop::with_constitution_source(
        AgentLoopConfig {
            provider: Arc::new(provider),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        source,
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    // Turn 1 — the v1 rules should be in the system prompt.
    let mut messages = vec![Message::user_text("hi")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    let prompts = captured.lock().await;
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("GLOBAL-RULE-V1"));
    assert!(prompts[0].contains("PROJECT-RULE-V1"));
    drop(prompts);

    // Edit the project constitution and bump its mtime EXPLICITLY.
    // ConstitutionSource re-reads only when the mtime differs by exact
    // equality, and a second write in the same file-timestamp tick as the
    // first keeps the old mtime, so the edit was missed (flaked on Windows
    // CI, PR #125). Same fix as
    // project::agent_md::tests::source_rereads_after_mtime_change.
    std::fs::write(&ppath, "PROJECT-RULE-V2-NEW").unwrap();
    {
        // Write access is required for set_times on Windows.
        let f = std::fs::File::options().write(true).open(&ppath).unwrap();
        let times = std::fs::FileTimes::new()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60));
        f.set_times(times).unwrap();
    }

    // Turn 2 — the new rule must appear (re-read from disk).
    let mut messages2 = vec![Message::user_text("again")];
    agent
        .run_turn(&mut messages2, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    let prompts = captured.lock().await;
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[1].contains("PROJECT-RULE-V2-NEW"),
        "turn 2 system prompt should contain the edited rule; got: {}",
        prompts[1]
    );
    assert!(
        !prompts[1].contains("PROJECT-RULE-V1"),
        "the old rule should be gone after re-reading"
    );
}

#[tokio::test]
async fn volatile_tail_then_stable_footer_appended_and_popped() {
    // The request sent to the provider must end with the volatile tail
    // (workflow state) followed by the byte-stable CONTEXT_FOOTER as the LAST
    // message — per the empirical provider cache law, a constant final
    // message keeps the cached prefix reusable across tail changes. After the
    // turn, both transient messages must be popped from the caller's
    // persistent `messages` vec.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("P", "G", "C", vec!["step 1".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let (provider, captured, captured_tails) = CapturingProvider::new_with_tails();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(provider),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    let mut messages = vec![Message::user_text("hi")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // (a) The request's LAST message is exactly the byte-stable footer.
    let tails = captured_tails.lock().await;
    assert_eq!(tails.len(), 1);
    assert_eq!(tails[0], crate::agent::prompt::CONTEXT_FOOTER);
    drop(tails);

    // (b) The captured system prompt (the .find() capture = the HEAD) is the
    // stable head and does NOT contain the footer.
    let prompts = captured.lock().await;
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts[0].starts_with(crate::agent::prompt::KERNEL_CODING_DEFAULT_IDENTITY),
        "head has the free coding-default identity (2c.1/G1: the bare loop's \
         default is the explicit coding-default spec, not the workflow head)"
    );
    assert!(
        !prompts[0].contains(crate::agent::prompt::CONTEXT_FOOTER),
        "footer is a separate trailing message, not part of the head"
    );
    drop(prompts);

    // (c) Both transient messages were popped: the persistent vec has no
    // footer and no workflow tail — just the stable head (inserted at index
    // 0), the input user message, and the turn's (empty) assistant message.
    assert_eq!(
        messages.len(),
        3,
        "stable head + input user msg + the turn's assistant msg"
    );
    assert_eq!(messages[0].role, Role::System);
    assert_eq!(messages[1].role, Role::User);
    assert_eq!(messages[2].role, Role::Assistant);
    assert!(
        !messages
            .iter()
            .any(|m| m.content.as_text() == crate::agent::prompt::CONTEXT_FOOTER),
        "footer must be popped after the request"
    );
    assert!(
        !messages
            .iter()
            .any(|m| m.content.as_text().contains("# WORKFLOW STATE")),
        "volatile tail must be popped after the request"
    );
}

#[tokio::test]
async fn deepseek_vendor_tail_rides_as_user_messages_no_trailing_system_block() {
    // Regression (2027-01-11 deepseek exit-note loop + OPEN sentinel-mirror
    // 5cf5469c): DeepSeek-vendor models echo trailing SYSTEM blocks instead of
    // answering the user. The tail + footer therefore ride at the end as USER
    // messages — the request ends the way a normal client turn does — while
    // messages[0] stays the byte-stable head, i.e. the prefix a prompt cache
    // keys on. Folding the tail into the head (the previous strategy) cost
    // 5.1-9.0% cache hit and 115-120K re-read tokens per complete_step:
    // `deepseek_head_stays_byte_stable_across_plan_progress_bumps`.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("P", "G", "C", vec!["step 1".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let (provider, captured, captured_tails) =
        CapturingProvider::new_with_model_with_tails("deepseek-v4-flash");
    let trailing = provider.trailing_handle();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(provider),
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    // 2a.4: this test mirrors the production composition — the factory
    // attaches WorkflowPolicy to every workflow agent (2a.2); apply the
    // same policy here so the tail consult composes the workflow section
    // (NoPolicy's empty app-tail is the free-agent trajectory, not the
    // workflow agent's).
    agent.set_policy(Arc::new(
        crate::app::workflow_policy::WorkflowPolicy::new(workflow.clone()),
    ));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    let mut messages = vec![Message::user_text("hi")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // (a) The trailing pair is [volatile tail, footer], both USER-role: nothing
    // trailing for DeepSeek to mirror, and the footer stays the byte-stable
    // final message (empirical cache law).
    let trailing = trailing.lock().await;
    assert_eq!(trailing.len(), 1);
    assert_eq!(trailing[0].len(), 2, "tail + footer must both be sent");
    assert_eq!(
        trailing[0][0].0, "user",
        "the volatile tail must ride as a user message"
    );
    assert!(
        trailing[0][0].1.contains("# WORKFLOW STATE"),
        "the workflow state must still reach the request"
    );
    assert_eq!(trailing[0][1].0, "user", "the footer must be a user message");
    assert_eq!(
        trailing[0][1].1,
        crate::agent::prompt::CONTEXT_FOOTER,
        "the byte-stable footer must be the final message"
    );
    drop(trailing);

    // (b) The head is the stable prefix: no workflow state folded in, so a
    // complete_step progress bump cannot change messages[0].
    let prompts = captured.lock().await;
    assert_eq!(prompts.len(), 1);
    assert!(
        !prompts[0].contains("# WORKFLOW STATE"),
        "the volatile tail must not be folded into the leading system message"
    );
    assert!(
        prompts[0].contains("plan-first workflow"),
        "head has the preamble"
    );
    drop(prompts);

    // (c) The final message is the footer — no trailing system block exists.
    let tails = captured_tails.lock().await;
    assert_eq!(tails.len(), 1);
    assert_eq!(tails[0], crate::agent::prompt::CONTEXT_FOOTER);
    drop(tails);

    // (d) Nothing transient persisted: head + user + assistant only.
    assert_eq!(
        messages.len(),
        3,
        "stable head + input user msg + the turn's assistant msg"
    );
    assert!(
        !messages
            .iter()
            .any(|m| m.content.as_text() == crate::agent::prompt::CONTEXT_FOOTER),
        "no footer must remain in the persistent vec"
    );
}

/// Regression (cache resets on every plan-item check-off — measured in a live
/// DeepSeek session, trace window 2026-09-14 04:48:52-04:51:06 UTC): the
/// volatile tail was folded into the LEADING system message, so each
/// `complete_step` rewrote messages[0] and the provider's prefix cache died at
/// ~6.9K tokens — five check-off rows landed at 5.1-9.0% hit while re-billing
/// 115-120K tokens each (`.coding/analysis/cache-hit-6-aggregates.txt`: section
/// B classifies the breaks as HEAD, k=0; section F carries the true per-request
/// numbers). The prefix a provider caches is messages[0], so it must not move on
/// a progress bump: the volatility rides in trailing USER messages instead, with
/// the constant CONTEXT_FOOTER as the byte-stable final message.
#[tokio::test]
async fn deepseek_head_stays_byte_stable_across_plan_progress_bumps() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("P", "G", "C", vec!["step 1".into(), "step 2".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let (provider, captured, captured_tails) =
        CapturingProvider::new_with_model_with_tails("deepseek-v4-flash");
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(provider),
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    let mut messages = vec![Message::user_text("hi")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    // The check-off: step 1 of 2 done — PROGRESS moves from 0/2 to 1/2.
    {
        let mut wf = workflow.lock().await;
        wf.complete_step(1).unwrap();
    }
    agent
        .run_turn(&mut messages, &fanin_tx, 2, &mut cmd_rx, None)
        .await
        .unwrap();

    // (a) The cacheable prefix — the leading system message — is byte-identical
    // across the progress bump. This is the reproduction: with the tail folded
    // into the head the two differ by the PROGRESS line.
    let prompts = captured.lock().await;
    assert_eq!(prompts.len(), 2, "one captured system prompt per turn");
    assert_eq!(
        prompts[0], prompts[1],
        "the leading system message is the provider's cached prefix and must not \
         change on a plan-progress bump"
    );
    assert!(
        !prompts[1].contains("# WORKFLOW STATE"),
        "the volatile tail must not be folded into the leading system message"
    );
    drop(prompts);

    // (b) The volatility rides at the end instead, and the LAST message stays
    // the constant footer (the empirical cache law needs a byte-stable final
    // message).
    let tails = captured_tails.lock().await;
    assert_eq!(tails.len(), 2);
    assert_eq!(
        tails[0],
        crate::agent::prompt::CONTEXT_FOOTER,
        "the constant footer must be the final message on the DeepSeek path"
    );
    assert_eq!(
        tails[0], tails[1],
        "the final message must be byte-stable across progress bumps"
    );
}

#[tokio::test]
async fn plan_frozen_tools_head_and_footer_byte_stable_across_executing_reviewing() {
    // Perf review L4: the tools array rides at the head of the request body,
    // so the array changing at the Executing→Reviewing transition resets the
    // provider prefix cache and re-bills the whole conversation (~40-75s of
    // server-side prefill at late-plan context sizes). While a plan is active
    // the SCHEMA array must be byte-stable — the plan-frozen advertisement —
    // and the head and the CONTEXT_FOOTER must be byte-stable with it.
    // Dispatch still enforces the per-state rules; this asserts the
    // advertisement only.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("P", "G", "C", vec!["step 1".into(), "step 2".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let (provider, captured, captured_tails, captured_tool_sets) =
        CapturingProvider::new_with_tool_sets();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(provider),
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    // Iteration 1: Executing with the plan active.
    let mut messages = vec![Message::user_text("hi")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Complete every step → the workflow transitions to Reviewing (the state
    // the closing sequence runs in).
    {
        let mut wf = workflow.lock().await;
        wf.complete_step(0).unwrap();
        wf.complete_step(1).unwrap();
        assert_eq!(wf.state(), crate::app::workflow::WorkflowState::Reviewing);
    }

    // Iteration 2: Reviewing.
    let mut messages2 = vec![Message::user_text("again")];
    agent
        .run_turn(&mut messages2, &fanin_tx, 2, &mut cmd_rx, None)
        .await
        .unwrap();

    // (a) The tools array is byte-identical across the transition.
    let tool_sets = captured_tool_sets.lock().await;
    assert_eq!(tool_sets.len(), 2);
    assert_eq!(
        tool_sets[0], tool_sets[1],
        "the tools array must be byte-identical across the Executing→Reviewing \
         transition (any byte change resets the provider prefix cache)"
    );
    assert!(
        tool_sets[0].contains("\"name\":\"finish\""),
        "the frozen array must already advertise finish so Reviewing adds nothing"
    );
    drop(tool_sets);

    // (b) The stable head is byte-identical across the transition.
    let heads = captured.lock().await;
    assert_eq!(heads.len(), 2);
    assert_eq!(
        heads[0], heads[1],
        "the stable head must be byte-identical across the transition"
    );
    drop(heads);

    // (c) The last message is the byte-stable footer in both iterations.
    let tails = captured_tails.lock().await;
    assert_eq!(tails.len(), 2);
    assert_eq!(tails[0], crate::agent::prompt::CONTEXT_FOOTER);
    assert_eq!(tails[1], crate::agent::prompt::CONTEXT_FOOTER);
}

#[tokio::test]
async fn plan_frozen_tool_set_is_stable_within_and_across_plans() {
    // The advertised array must be byte-stable both WITHIN a plan and ACROSS a
    // plan-KIND change: it rides at the head of the request body, so any change
    // resets the provider's prefix cache. Research plans used to get a narrower
    // surface (no file_write), which rewrote the head on every plan-kind change
    // — measured 2027-01-11: the cached prefix collapsed to 6,016 tokens with
    // 15.7–17.9s TTFT (`.coding/analysis/cache-hit-6-report.md`, cause 2). The
    // research restriction is a DISPATCH-time gate, not an advertised one.
    // Same session, two plans of different kinds, three turns.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan_with_kind(
            "R",
            "G",
            "C",
            vec!["step 1".into()],
            crate::app::workflow::PlanKind::Research,
            None,
        )
        .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let (provider, _captured, _tails, captured_tool_sets) =
        CapturingProvider::new_with_tool_sets();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(provider),
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    // Turn 1: the research plan is active.
    let mut messages = vec![Message::user_text("hi")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Turn 2: SAME plan, no plan change — the array must be identical.
    let mut messages1b = vec![Message::user_text("again")];
    agent
        .run_turn(&mut messages1b, &fanin_tx, 2, &mut cmd_rx, None)
        .await
        .unwrap();

    // Swap the plan scope: abandon the research plan, create an
    // implementation plan — a KIND change, the case that used to rewrite the
    // head.
    {
        let mut wf = workflow.lock().await;
        wf.abandon_plan().unwrap();
        wf.create_plan("P", "G", "C", vec!["step 1".into()]).unwrap();
    }

    let mut messages2 = vec![Message::user_text("again")];
    agent
        .run_turn(&mut messages2, &fanin_tx, 3, &mut cmd_rx, None)
        .await
        .unwrap();

    let tool_sets = captured_tool_sets.lock().await;
    assert_eq!(tool_sets.len(), 3);
    // The source-mutating tool is advertised on BOTH plan kinds — enforcement
    // (which denies it on a research plan) happens at dispatch.
    for (i, set) in tool_sets.iter().enumerate() {
        assert!(
            set.contains("\"name\":\"file_write\""),
            "turn {i} must advertise the full frozen surface"
        );
        assert!(set.contains("\"name\":\"read_files\""));
    }
    assert_eq!(
        tool_sets[0], tool_sets[1],
        "the frozen surface must stay byte-identical within one plan"
    );
    assert_eq!(
        tool_sets[1], tool_sets[2],
        "a plan-kind change must not rewrite the advertised array (prefix cache)"
    );
}

#[tokio::test]
async fn local_provider_tail_rides_as_user_messages_no_trailing_system_block() {
    // A Local (Ollama/vLLM/LM Studio) provider rejects any system message that
    // is not the FIRST message ("system message must be at the beginning").
    // So for Local the volatile tail + footer ride at the end as USER messages
    // (permitted there) and messages[0] stays the byte-stable head — the same
    // placement DeepSeek-vendor needs for a different reason (echo). Mirrors
    // the DeepSeek test above with a Local-kind CapturingProvider.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("P", "G", "C", vec!["step 1".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let (provider, captured, captured_tails) = CapturingProvider::new_local_with_tails();
    let trailing = provider.trailing_handle();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(provider),
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    // 2a.4: this test mirrors the production composition — the factory
    // attaches WorkflowPolicy to every workflow agent (2a.2); apply the
    // same policy here so the tail consult composes the workflow section
    // (NoPolicy's empty app-tail is the free-agent trajectory, not the
    // workflow agent's).
    agent.set_policy(Arc::new(
        crate::app::workflow_policy::WorkflowPolicy::new(workflow.clone()),
    ));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    let mut messages = vec![Message::user_text("hi")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // (a) The trailing pair is [volatile tail, footer], both USER-role — the
    // only placement Ollama accepts (a system message may occupy first
    // position only), and it leaves messages[0] byte-stable.
    let trailing = trailing.lock().await;
    assert_eq!(trailing.len(), 1);
    assert_eq!(trailing[0].len(), 2, "tail + footer must both be sent");
    assert_eq!(
        trailing[0][0].0, "user",
        "the volatile tail rides as a user message"
    );
    assert!(trailing[0][0].1.contains("# WORKFLOW STATE"));
    assert_eq!(trailing[0][1].0, "user", "the footer rides as a user message");
    assert_eq!(trailing[0][1].1, crate::agent::prompt::CONTEXT_FOOTER);
    drop(trailing);

    // (a2) The LAST message is the footer, so the request ends with a user
    // message and carries no trailing system block at all.
    let tails = captured_tails.lock().await;
    assert_eq!(tails.len(), 1);
    assert_eq!(tails[0], crate::agent::prompt::CONTEXT_FOOTER);
    drop(tails);

    // (b) The single leading system message (messages[0]) is the STABLE HEAD
    // only — deliberately: it is the prefix a prompt cache keys on, so the
    // workflow state must never be folded into it (folding cost DeepSeek
    // 115-120K re-read tokens per complete_step, and Local shares the path).
    let prompts = captured.lock().await;
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts[0].contains("plan-first workflow"),
        "head has the preamble"
    );
    assert!(
        !prompts[0].contains("# WORKFLOW STATE"),
        "the volatile tail must not be folded into the leading system message"
    );
    drop(prompts);

    // (c) Nothing transient leaks into the persistent vec: exactly the stable
    // head (index 0), the input user message, and the turn's assistant
    // message — the tail + footer were pushed for the request and popped.
    assert_eq!(
        messages.len(),
        3,
        "stable head + input user msg + the turn's assistant msg"
    );
    assert_eq!(messages[0].role, Role::System);
    assert_eq!(messages[1].role, Role::User);
    assert_eq!(messages[2].role, Role::Assistant);
    assert!(
        !messages
            .iter()
            .any(|m| m.content.as_text() == crate::agent::prompt::CONTEXT_FOOTER),
        "no footer was ever pushed on Local"
    );
}

#[tokio::test]
async fn pinned_task_rides_the_system_head() {
    // Plan 40eef714 step 1: the pinned task rides the STABLE HEAD
    // (messages[0]) of every request for the session's whole life —
    // never a conversation message, never the volatile tail — so
    // compaction (which summarizes messages[1..]) and a model switch
    // (which rebuilds messages[0]) can never eat it.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let recorder = Arc::new(RecordingProvider::new(MockProvider::single(vec![
        LlmEvent::TextDelta {
            text: "done".into(),
        },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ])));
    let provider: Arc<dyn LlmClient> = recorder.clone();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    agent.set_pinned_task(Some("TASK-7f3 do the thing".into()));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("go")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let requests = recorder.requests.lock().expect("the request capture");
    assert_eq!(requests.len(), 1, "one request serves the turn");
    let request = &requests[0];
    assert_eq!(request[0].role, Role::System, "the head is messages[0]");
    let head = request[0].content.as_text();
    assert!(
        head.contains("## Your task (pinned)"),
        "the pinned block rides the stable head: {head}"
    );
    assert!(
        head.contains("TASK-7f3 do the thing"),
        "the task text is verbatim in the head: {head}"
    );
    for message in &request[1..] {
        assert!(
            !message.content.as_text().contains("TASK-7f3"),
            "the pinned task must not leak into any other message: {message:?}"
        );
    }
}

#[tokio::test]
async fn pinned_task_survives_compaction() {
    // Compaction summarizes conversation messages only and rebuilds
    // every request's messages[0] from the stable head — so the request
    // AFTER the summary still carries the pinned task byte-for-byte in
    // the head, and the summarizer never sees the task at all.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let recorder = Arc::new(RecordingProvider::new(MockProvider::sequence(vec![
        // First the summarizer's call...
        vec![
            LlmEvent::TextDelta {
                text: "summary of the conversation".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        // ...then the main request after the summary replaced the
        // history.
        vec![
            LlmEvent::TextDelta {
                text: "done".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ])));
    let provider: Arc<dyn LlmClient> = recorder.clone();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    let task = "TASK-7f3 do the thing — verbatim through compaction";
    agent.set_pinned_task(Some(task.into()));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    // ~400KB of text ≈ 80K tiktoken tokens ("word " is one BPE token) —
    // past the 64K summarize threshold (128_000 * 0.5), triggering
    // compaction before the main request. Nine messages so
    // summarize_with_interrupt has something to summarize (it
    // early-returns when len <= keep_recent + 1).
    let mut messages = vec![Message::user_text("start")];
    for i in 0..3 {
        messages.push(Message::assistant_text(format!("ack {i}")));
        messages.push(Message::user_text(format!("turn {i}")));
    }
    messages.push(Message::user_text("word ".repeat(80_000)));
    messages.push(Message::assistant_text("done"));
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let requests = recorder.requests.lock().expect("the request capture");
    assert_eq!(
        requests.len(),
        2,
        "the summarizer's request, then the main request"
    );
    // The summarizer summarizes the CONVERSATION — the pinned task lives
    // in the head, so it never enters its prompt.
    assert!(
        !requests[0]
            .iter()
            .any(|m| m.content.as_text().contains("TASK-7f3")),
        "the summary prompt must be built from the conversation, not the head"
    );
    // The MAIN request — the one after compaction replaced the history —
    // still carries the full pinned task byte-for-byte in messages[0].
    assert_eq!(
        requests[1][0].role, Role::System,
        "the compacted request still leads with the head"
    );
    let head = requests[1][0].content.as_text();
    assert!(
        head.contains(task),
        "the pinned task survives compaction verbatim in messages[0]"
    );
}

#[tokio::test]
async fn pinned_task_survives_compaction_after_the_head_is_installed() {
    // Review F2 (plan 40eef714 step 1): the sibling test above compacts
    // on the FIRST turn — before any request has installed the head into
    // the persistent history — so a production bug that fed messages[0]
    // to the summarizer would go uncaught there. Here the head is
    // already installed: turn 1 completes (its request build inserts
    // the pinned head as messages[0]), the history then grows past the
    // threshold, and turn 2 auto-compacts a history whose messages[0]
    // IS the head. Assertions: no request carries the pinned task
    // outside its own system head (the summary prompt is built from the
    // conversation, never from messages[0]), and the post-compaction
    // request's messages[0] carries the task byte-for-byte.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let recorder = Arc::new(RecordingProvider::new(MockProvider::sequence(vec![
        // Turn 1's response — its request build installs the head.
        vec![
            LlmEvent::TextDelta {
                text: "done".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        // The summarizer's call on turn 2...
        vec![
            LlmEvent::TextDelta {
                text: "summary of the conversation".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        // ...then turn 2's main request after the summary replaced the
        // history.
        vec![
            LlmEvent::TextDelta {
                text: "done".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ])));
    let provider: Arc<dyn LlmClient> = recorder.clone();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    let task = "TASK-7f3 do the thing — verbatim through a later compaction";
    agent.set_pinned_task(Some(task.into()));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    // Turn 1: a small exchange — its request build installs the pinned
    // head as messages[0] of the PERSISTENT history, so the compaction
    // below runs on a history that starts with the head.
    let mut messages = vec![Message::user_text("go")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    assert_eq!(
        messages[0].role, Role::System,
        "turn 1's request build installed the head in the history"
    );
    assert!(
        messages[0].content.as_text().contains(task),
        "the installed head carries the pinned task"
    );

    // The conversation grows: one ~400KB message (≈ 80K tokens — past
    // the 64K summarize threshold, under the 96K hard ceiling) followed
    // by a small recent tail. Eleven messages in total, so the
    // summarizer has something to summarize (it early-returns when
    // len <= keep_recent + 1) and the big message lands INSIDE the
    // summarized range, not in the keep-recent window.
    messages.push(Message::user_text(format!(
        "BIG-FILLER {}",
        "word ".repeat(80_000)
    )));
    messages.push(Message::assistant_text("done"));
    for i in 0..3 {
        messages.push(Message::user_text(format!("turn {i}")));
        messages.push(Message::assistant_text(format!("ack {i}")));
    }
    // Turn 2: auto-compaction runs BEFORE the main request — on the
    // head-installed history.
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let requests = recorder.requests.lock().expect("the request capture");
    assert_eq!(
        requests.len(),
        3,
        "turn 1's request, the summarizer's request, then turn 2's main request"
    );
    // Proof the middle request is the summarizer's, and that its
    // summarize region was real: the big conversation message was fed
    // to it.
    assert!(
        requests[1]
            .iter()
            .any(|m| m.content.as_text().contains("BIG-FILLER")),
        "the summarizer's request carries the summarized conversation"
    );
    // F2's core: the pinned task may ride a request's SYSTEM head, but
    // no non-system message may carry it — the summary prompt is a user
    // message built from the conversation (messages[1..cut]); if
    // production fed it messages[0] (the installed head), the task
    // would appear here and its survival would depend on the summary
    // echoing it back.
    for (i, request) in requests.iter().enumerate() {
        for message in request {
            if message.role == Role::System {
                continue;
            }
            assert!(
                !message.content.as_text().contains("TASK-7f3"),
                "request {i} carries the pinned task outside its system head: {message:?}"
            );
        }
    }
    // The post-compaction main request still leads with the head, and
    // the head carries the full pinned task byte-for-byte.
    assert_eq!(
        requests[2][0].role, Role::System,
        "the compacted request still leads with the head"
    );
    let head = requests[2][0].content.as_text();
    assert!(
        head.contains(task),
        "the pinned task survives the later compaction verbatim in messages[0]"
    );
}

#[tokio::test]
async fn blank_pinned_task_leaves_the_head_unchanged() {
    // A whitespace-only pinned task is None (stored as unset), and with
    // no pinned task the head bytes are exactly as before — the pinned
    // block must not appear (identical head bytes, prefix-cache stable).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let (provider, captured) = CapturingProvider::new();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(provider),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    agent.set_pinned_task(Some("   ".into()));
    assert_eq!(
        agent.pinned_task(),
        None,
        "a whitespace-only task is stored as None"
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hi")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let prompts = captured.lock().await;
    assert_eq!(prompts.len(), 1, "one request serves the turn");
    assert!(
        !prompts[0].contains("## Your task (pinned)"),
        "a blank pinned task must leave the head bytes unchanged"
    );
}

/// A mock provider whose `complete` fails the first `fail_times` calls,
/// then returns a minimal stop stream. Used to verify that
/// `complete_with_retry` surfaces every failed attempt as a transient
/// retrying error event (2026-08-22 retry-visibility report) and that each
/// backoff sleep is parked on the provider for the next attempt's record.
struct FlakyProvider {
    caps: Capabilities,
    /// How many times `complete` was called (to verify retry count).
    calls: Arc<std::sync::atomic::AtomicU32>,
    /// How many initial calls fail before the first success.
    fail_times: u32,
    /// Captures every `record_backoff_ms` call (the parked retry sleeps).
    backoffs: Arc<std::sync::Mutex<Vec<u32>>>,
    /// Optional Usage event emitted on the success stream (before Finish) —
    /// lets a test exercise the success stats row alongside the error rows.
    success_usage: Option<LlmEvent>,
}

#[async_trait]
impl LlmClient for FlakyProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock-flaky"
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n < self.fail_times {
            return Err(crate::error::Error::Provider("flaky failure".into()));
        }
        let mut events = Vec::new();
        if let Some(usage) = &self.success_usage {
            events.push(usage.clone());
        }
        events.push(LlmEvent::Finish {
            reason: FinishReason::Stop,
        });
        let stream = futures::stream::iter(events);
        Ok(Box::pin(stream))
    }

    fn record_backoff_ms(&self, ms: u32) {
        self.backoffs
            .lock()
            .expect("FlakyProvider backoffs lock poisoned")
            .push(ms);
    }
}

#[tokio::test(start_paused = true)]
async fn complete_with_retry_emits_one_retrying_error_per_failure() {
    // A provider that fails twice then succeeds: each failed attempt must
    // surface as a transient Error{retrying:true} event naming the attempt,
    // so the inflight bar's activity log explains a multi-second "sending"
    // window (2026-08-22 retry-visibility report).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let provider: Arc<dyn LlmClient> = Arc::new(FlakyProvider {
        caps: Capabilities::openai(),
        calls: Arc::clone(&calls),
        fail_times: 2,
        backoffs: Arc::new(std::sync::Mutex::new(Vec::new())),
        success_usage: None,
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );
    let provider = agent.provider();

    let (fanin_tx, mut fanin_rx) = mpsc::channel(8);
    let result = agent
        .complete_with_retry(
                    &provider,
                    &[],
                    &[],
                    crate::agent::dispatch::TurnRequest {
                        fanin_tx: &fanin_tx,
                        agent_id: 1,
                        session_id: None,
                        llm_context: &crate::provider::trace::LlmRequestContext::unattributed(),
                    },
                )
        .await;
    assert!(result.is_ok(), "the third attempt must succeed");

    let mut notes = Vec::new();
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::Error { error, retrying } = event {
            assert!(retrying, "retry notes must be transient: {error}");
            notes.push(error);
        }
    }
    assert_eq!(notes.len(), 2, "one retry note per failed attempt");
    assert!(
        notes[0].contains("attempt 1/3"),
        "unexpected first note: {}",
        notes[0]
    );
    assert!(
        notes[1].contains("attempt 2/3"),
        "unexpected second note: {}",
        notes[1]
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "fail twice, then succeed on the third call"
    );
}

/// A provider that records every `complete_with_context` call's trace
/// context (plan c3ba2b58 step A) and fails the first `fail_times` calls
/// before succeeding — the retry path must see the SAME attributed
/// context on every attempt, never a neighbouring agent's.
struct ContextRecordingFlakyProvider {
    caps: Capabilities,
    /// The trace contexts received, in call order.
    contexts: Arc<std::sync::Mutex<Vec<crate::provider::trace::LlmRequestContext>>>,
    fail_times: u32,
}

#[async_trait]
impl LlmClient for ContextRecordingFlakyProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock-context-recording"
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        // The attribution threading must go through complete_with_context;
        // a plain `complete` reaching this mock means the threading broke.
        panic!("complete_with_retry must call complete_with_context");
    }
    async fn complete_with_context(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
        context: &crate::provider::trace::LlmRequestContext,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        let mut seen = self
            .contexts
            .lock()
            .expect("ContextRecordingFlakyProvider lock poisoned");
        seen.push(context.clone());
        if seen.len() as u32 <= self.fail_times {
            return Err(crate::error::Error::Provider("flaky failure".into()));
        }
        Ok(Box::pin(futures::stream::iter(vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }])))
    }
}

#[tokio::test(start_paused = true)]
async fn complete_with_retry_keeps_attribution_across_attempts() {
    // Plan c3ba2b58 step A: attribution travels with the request, so every
    // attempt of a retried request — and every attempt of a request running
    // beside others on the SAME shared provider — carries the calling
    // agent's identity and the turn purpose. A mutable "current label" on
    // the provider (the forbidden design) would cross-label exactly here.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let recorded: Arc<
        std::sync::Mutex<Vec<crate::provider::trace::LlmRequestContext>>,
    > = Arc::default();
    let provider: Arc<dyn LlmClient> = Arc::new(ContextRecordingFlakyProvider {
        caps: Capabilities::openai(),
        contexts: Arc::clone(&recorded),
        fail_times: 2,
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );
    let provider = agent.provider();

    let identity = crate::provider::trace::TraceIdentity {
        actor_kind: crate::provider::trace::TraceActorKind::Worker,
        agent_id: "55".into(),
        session_id: "55".into(),
        agent_name: "wt-retry".into(),
        worker_id: Some("wt-retry".into()),
        plan_id: Some("plan-2".into()),
        plan_step: Some(3),
    };
    let ctx = crate::provider::trace::LlmRequestContext::attributed(
        identity.attribution(Some("turn-r"), crate::provider::trace::TracePurpose::Turn),
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let result = agent
        .complete_with_retry(
            &provider,
            &[],
            &[],
            crate::agent::dispatch::TurnRequest {
                fanin_tx: &fanin_tx,
                agent_id: 1,
                session_id: None,
                llm_context: &ctx,
            },
        )
        .await;
    assert!(result.is_ok(), "the third attempt must succeed");

    let recorded = recorded.lock().expect("recorded lock poisoned");
    assert_eq!(recorded.len(), 3, "one context per attempt (2 failures + 1 success)");
    for attempt_ctx in recorded.iter() {
        let a = attempt_ctx
            .attribution
            .as_ref()
            .expect("every attempt carries the attribution");
        assert_eq!(a.actor_kind, crate::provider::trace::TraceActorKind::Worker);
        assert_eq!(a.agent_id, "55");
        assert_eq!(a.worker_id.as_deref(), Some("wt-retry"));
        assert_eq!(a.plan_step, Some(3));
        assert_eq!(a.turn_id.as_deref(), Some("turn-r"));
        assert_eq!(a.purpose, crate::provider::trace::TracePurpose::Turn);
    }
}
/// A provider that behaves like the real OpenAI/Anthropic clients for the
/// attribution tests (plan c3ba2b58 step A review: twoLoopTest): every
/// `complete_with_context` call FIRST waits at a shared barrier (two
/// loops' requests are thereby guaranteed in flight together — the
/// interleaving under test), THEN opens a record in the SHARED
/// [`crate::provider::trace::LlmRequestLog`] stamped with the received
/// context — exactly what a real client does at request-preparation
/// time — and streams the reply. `complete` panics: the turn path must
/// reach this provider through `complete_with_context`; that wiring is
/// what this mock exists to pin.
struct BarrierTracedProvider {
    log: Arc<crate::provider::trace::LlmRequestLog>,
    barrier: Arc<tokio::sync::Barrier>,
    caps: Capabilities,
}

#[async_trait]
impl LlmClient for BarrierTracedProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock-barrier-traced"
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        panic!("the turn path must call complete_with_context");
    }
    async fn complete_with_context(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
        context: &crate::provider::trace::LlmRequestContext,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        // Interleaving guarantee: neither record opens until BOTH loops'
        // requests are in flight (the barrier count is 2).
        self.barrier.wait().await;
        let rec_id = self.log.start_with_context(
            self.model(),
            "http://mock/v1/",
            "mock",
            serde_json::json!({"shared": true}),
            context,
        );
        self.log.set_status(rec_id, 200);
        self.log.append_response(rec_id, "done");
        self.log.finish(rec_id, "stop");
        Ok(Box::pin(futures::stream::iter(vec![
            LlmEvent::TextDelta {
                text: "done".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ])))
    }
}

#[tokio::test]
async fn two_loops_over_one_shared_provider_keep_their_own_attribution() {
    // Review finding twoLoopTest (plan c3ba2b58 step A): TWO real loops,
    // each with its own identity on its own TraceIdentityHandle, driving
    // REAL run_turn turns concurrently over ONE shared provider and ONE
    // LlmRequestLog — the full wiring path (per-loop handle → run_turn →
    // llm_request_context → complete_with_retry → complete_with_context →
    // start_with_context). The provider's barrier forces both requests
    // in flight together before either record opens (interleaved). Every
    // record must carry its OWN loop's attribution — nothing
    // cross-labelled, nothing unattributed — so a wiring regression
    // anywhere on that path goes red HERE (driving the provider
    // directly, as the openai-level interleaving test does, stays green
    // through a turn.rs regression).
    let dir = tempdir().unwrap();
    let log = Arc::new(crate::provider::trace::LlmRequestLog::new());
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let provider: Arc<dyn LlmClient> = Arc::new(BarrierTracedProvider {
        log: Arc::clone(&log),
        barrier: Arc::clone(&barrier),
        caps: Capabilities::openai(),
    });

    let identity = |name: &'static str, id: &'static str| crate::provider::trace::TraceIdentity {
        actor_kind: crate::provider::trace::TraceActorKind::Worker,
        agent_id: id.into(),
        session_id: id.into(),
        agent_name: name.into(),
        worker_id: Some(name.into()),
        plan_id: Some("plan-shared".into()),
        plan_step: Some(1),
    };

    // Two loops: fresh per-loop state (workflow/registry/sandbox), ONE
    // shared provider — the sharing shape Mnemo2 runs (one engine, lead
    // + workers).
    let build_loop = |identity: crate::provider::trace::TraceIdentity| -> AgentLoop {
        let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
            dir.path().join("plans"),
        )));
        let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
        let registry = make_registry((*sandbox).clone(), workflow.clone());
        let agent = AgentLoop::new(
            test_config(Arc::clone(&provider), registry, workflow, sandbox),
            crate::project::Constitution::default(),
        );
        agent.set_trace_identity(identity);
        agent
    };
    let agent_a = build_loop(identity("wt-loop-a", "1"));
    let agent_b = build_loop(identity("wt-loop-b", "2"));

    let (fanin_tx_a, _fanin_rx_a) = mpsc::channel(64);
    let (fanin_tx_b, _fanin_rx_b) = mpsc::channel(64);
    let (_cmd_tx_a, mut cmd_rx_a) = mpsc::channel(8);
    let (_cmd_tx_b, mut cmd_rx_b) = mpsc::channel(8);
    let mut messages_a = vec![Message::user_text("from loop A")];
    let mut messages_b = vec![Message::user_text("from loop B")];

    let (out_a, out_b) = tokio::join!(
        agent_a.run_turn(&mut messages_a, &fanin_tx_a, 1, &mut cmd_rx_a, None),
        agent_b.run_turn(&mut messages_b, &fanin_tx_b, 2, &mut cmd_rx_b, None),
    );
    assert_eq!(out_a.unwrap().text, "done", "loop A's turn completed");
    assert_eq!(out_b.unwrap().text, "done", "loop B's turn completed");

    let rows = log.list();
    assert_eq!(rows.len(), 2, "one record per loop's request — nothing more");
    let mut names: Vec<&str> = rows
        .iter()
        .map(|r| {
            r.attribution
                .as_ref()
                .map(|a| a.agent_name.as_str())
                .unwrap_or("<unattributed>")
        })
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["wt-loop-a", "wt-loop-b"],
        "each record keeps its OWN loop's actor — nothing cross-labelled"
    );
    let mut turn_ids: Vec<&str> = rows
        .iter()
        .map(|r| {
            r.attribution
                .as_ref()
                .and_then(|a| a.turn_id.as_deref())
                .unwrap_or("<none>")
        })
        .collect();
    turn_ids.sort_unstable();
    assert_ne!(
        turn_ids[0], turn_ids[1],
        "each turn minted its own turn id under the shared provider"
    );
    for row in &rows {
        let a = row.attribution.as_ref().expect("attribution on every record");
        assert_eq!(a.purpose, crate::provider::trace::TracePurpose::Turn);
        assert_eq!(
            a.actor_kind,
            crate::provider::trace::TraceActorKind::Worker
        );
        assert_eq!(a.worker_id.as_deref(), Some(a.agent_name.as_str()));
        assert_eq!(a.plan_id.as_deref(), Some("plan-shared"));
        assert_eq!(a.session_id, a.agent_id);
        let expected_id = if a.agent_name == "wt-loop-a" { "1" } else { "2" };
        assert_eq!(a.agent_id, expected_id);
        assert!(row.is_complete, "the mock stamped every record complete");
        assert_eq!(row.http_status, Some(200));
    }
    assert_eq!(rows[0].run_id, rows[1].run_id, "one log, one run");
}

#[tokio::test(start_paused = true)]
async fn complete_with_retry_records_error_stats_per_attempt() {
    // R21 (round-1 review LOW 4): every failed complete_with_retry attempt
    // re-sends the full prompt — each must land a request_stats row with
    // outcome='error' and cached_tokens NULL (the provider never reported
    // usage), so error→retry cycles (and a LiteLLM fallback switch, which
    // guarantees a cold next request) are visible to the cache aggregates.
    // The motivating case is trace id 255: the request died at BadGateway
    // before any SSE chunk and left no row at all.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let provider: Arc<dyn LlmClient> = Arc::new(FlakyProvider {
        caps: Capabilities::openai(),
        calls: Arc::clone(&calls),
        fail_times: 2,
        backoffs: Arc::new(std::sync::Mutex::new(Vec::new())),
        success_usage: Some(LlmEvent::Usage {
            prompt_tokens: 900,
            completion_tokens: 40,
            reasoning_tokens: 0,
            cached_tokens: 0,
            ttft_ms: Some(120),
            generation_ms: Some(500),
        }),
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let session = store.start_session("test").await.unwrap();
    let sid = session.id.clone();
    let mut messages = vec![Message::user_text("hello")];
    // Driven through run_turn so the success stream is consumed by
    // consume_stream (the success row's recording site) while the two failed
    // attempts record inside complete_with_retry.
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, Some(&sid))
        .await
        .unwrap();

    // The stats recording is fire-and-forget (spawned). Give it a moment.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let rows = store.request_stats_rows(&sid).await.unwrap();
    assert_eq!(rows.len(), 3, "two error rows + one success row");
    let errors: Vec<_> = rows
        .iter()
        .filter(|r| r.outcome.as_deref() == Some("error"))
        .collect();
    assert_eq!(errors.len(), 2, "one error row per failed attempt");
    for row in &errors {
        assert_eq!(row.cached_tokens, None, "cached_tokens is NULL, not 0");
        assert_eq!(row.completion_tokens, 0);
        assert!(row.prompt_tokens > 0, "our estimate is recorded");
        assert_eq!(row.purpose, None);
        assert_eq!(row.model, "mock-flaky");
    }
    let success = rows
        .iter()
        .find(|r| r.outcome.is_none())
        .expect("the success row");
    assert_eq!(success.prompt_tokens, 900);
    assert_eq!(success.completion_tokens, 40);
    assert_eq!(success.cached_tokens, Some(0));
    assert_eq!(success.ttft_ms, Some(120));
}

#[tokio::test(start_paused = true)]
async fn complete_with_retry_attributes_backoff_sleeps_to_next_attempt() {
    // Regression (trace-graph honesty): the 1s/2s backoff sleeps between
    // failed attempts used to be attributed to NO trace record — an
    // invisible gap between per-attempt columns in the graph. Now each
    // sleep is parked on the provider via `record_backoff_ms` right after
    // it elapses, so the NEXT attempt's record carries it as `backoff_ms`
    // (the waiting family in the graph). Paused clock: the sleeps
    // auto-advance instantly.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let backoffs: Arc<std::sync::Mutex<Vec<u32>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider: Arc<dyn LlmClient> = Arc::new(FlakyProvider {
        caps: Capabilities::openai(),
        calls: Arc::clone(&calls),
        fail_times: 2,
        backoffs: Arc::clone(&backoffs),
        success_usage: None,
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );
    let provider = agent.provider();

    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let result = agent
        .complete_with_retry(
                    &provider,
                    &[],
                    &[],
                    crate::agent::dispatch::TurnRequest {
                        fanin_tx: &fanin_tx,
                        agent_id: 1,
                        session_id: None,
                        llm_context: &crate::provider::trace::LlmRequestContext::unattributed(),
                    },
                )
        .await;
    assert!(result.is_ok(), "the third attempt must succeed");

    // The two sleeps were each parked for the NEXT attempt's record, with
    // equal jitter: attempt 1 ∈ [500, 1000] ms, attempt 2 ∈ [1000, 2000] ms
    // (half fixed + half random — see `retry_backoff_ms`).
    let parked = backoffs
        .lock()
        .expect("FlakyProvider backoffs lock poisoned")
        .clone();
    assert_eq!(parked.len(), 2, "one park per sleep: {parked:?}");
    assert!(
        (500..=1000).contains(&parked[0]),
        "attempt-1 backoff out of the equal-jitter band: {}",
        parked[0]
    );
    assert!(
        (1000..=2000).contains(&parked[1]),
        "attempt-2 backoff out of the equal-jitter band: {}",
        parked[1]
    );
}

#[tokio::test]
async fn auto_compaction_emits_compacting_phase_inside_sending() {
    // Auto-compaction runs a whole extra LLM call inside the "sending"
    // window — it must surface as its own live phase (Sending → Compacting
    // → Sending) so the inflight bar doesn't look stuck (2026-08-22 report).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(MockProvider::single(vec![
        LlmEvent::TextDelta {
            text: "Hello!".into(),
        },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]));
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            // Tiny context window — summarize_at = 5 tokens; the user message
            // below is far over it, so the compaction branch runs this turn.
            context_manager: context::ContextManager::new(10, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text(
        "this message is long enough to exceed the five-token summarization threshold",
    )];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let mut phases = Vec::new();
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::Phase { phase } = event {
            phases.push(phase);
        }
    }
    assert_eq!(
        phases,
        vec![
            PhaseKind::Sending,
            PhaseKind::Compacting,
            PhaseKind::Sending,
            PhaseKind::Waiting,
            PhaseKind::Streaming,
        ],
        "auto-compaction must surface as its own phase inside the sending window"
    );
}

#[tokio::test]
async fn auto_compaction_announces_only_once_per_turn() {
    // Review finding (2026-08-22): while the conversation stays above the
    // threshold, auto-compaction re-fires on EVERY turn-loop iteration — the
    // transcript announcements (CompactStarted + Compacted) must be emitted
    // only ONCE per turn, or a wedged-over-threshold turn spams start/end
    // note pairs. The transient inflight-bar Phase::Compacting indicator
    // still fires per iteration.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // First response: a tool call (so the loop iterates). Second: final text.
    // The tiny context window keeps every iteration over the threshold, so
    // the compaction branch runs twice (both no-ops: too few messages to
    // summarize) — only the first may announce.
    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"test.txt"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![
            LlmEvent::TextDelta {
                text: "Done reading.".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            // Tiny context window — summarize_at = 5 tokens; every iteration is
            // over it, so the compaction branch runs twice this turn.
            context_manager: context::ContextManager::new(10, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text(
        "this message is long enough to exceed the five-token summarization threshold",
    )];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let mut started = 0u32;
    let mut compacted = 0u32;
    let mut compacting_phases = 0u32;
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        match event {
            AgentEvent::CompactStarted => started += 1,
            AgentEvent::Compacted { .. } => compacted += 1,
            AgentEvent::Phase { phase: PhaseKind::Compacting } => {
                compacting_phases += 1;
            }
            _ => {}
        }
    }
    assert_eq!(
        started, 1,
        "CompactStarted must announce only once per turn"
    );
    assert_eq!(compacted, 1, "Compacted must pair the single announcement");
    assert_eq!(
        compacting_phases, 2,
        "the transient inflight phase still fires per compaction"
    );
}

/// A mock provider whose `complete` always returns an error. Used to test
/// that `complete_with_retry` returns an error (not panics) after
/// exhausting retries.
struct FailingProvider {
    caps: Capabilities,
    /// How many times `complete` was called (to verify retry count).
    calls: Arc<std::sync::atomic::AtomicU32>,
}

#[async_trait]
impl LlmClient for FailingProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock-failing"
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(crate::error::Error::Provider("always fails".into()))
    }
}

#[tokio::test]
async fn complete_with_retry_returns_err_not_panic() {
    // After exhausting all retries, complete_with_retry must return an
    // Err (not panic via unreachable!()). The provider is called exactly
    // 3 times (the retry cap).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let provider: Arc<dyn LlmClient> = Arc::new(FailingProvider {
        caps: Capabilities::openai(),
        calls: Arc::clone(&calls),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    // The provider is passed explicitly (the per-turn snapshot), so use a
    // clone of the Arc that built the agent (the original moved into `new`).
    // Bind it to a local so it lives across the await.
    let provider = agent.provider();
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let result = agent
        .complete_with_retry(
                    &provider,
                    &[],
                    &[],
                    crate::agent::dispatch::TurnRequest {
                        fanin_tx: &fanin_tx,
                        agent_id: 1,
                        session_id: None,
                        llm_context: &crate::provider::trace::LlmRequestContext::unattributed(),
                    },
                )
        .await;

    // Must be an error, not a panic.
    match result {
        Err(err) => {
            assert!(
                err.to_string().contains("always fails"),
                "error should carry the provider's message; got: {err}"
            );
        }
        Ok(_) => panic!("expected Err after exhausting retries, got Ok"),
    }
    // The provider was called exactly 3 times (the retry cap).
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "complete_with_retry should try 3 times"
    );
}

#[tokio::test]
async fn phase_waiting_emitted_on_provider_error_path() {
    // Regression (2026-12-04): Phase::Waiting must fire BEFORE the provider
    // request — even when the request fails. Previously Waiting was emitted
    // AFTER `stream_result?`, which is skipped on Err, so a 30s connect
    // timeout or a retry backoff sleep showed as "sending" in the inflight
    // bar. Now Waiting is emitted before complete_with_retry, so it fires on
    // every request attempt, success or failure.
    //
    // Uses the non-retryable ContextOverflowProvider, so complete_with_retry
    // short-circuits after a single provider call (no backoff sleeps) — the
    // test is instant.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider: Arc<dyn LlmClient> = Arc::new(ContextOverflowProvider {
        caps: Capabilities::openai(),
        calls: Arc::new(std::sync::atomic::AtomicU32::new(0)),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello")];

    let result = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await;
    assert!(
        result.is_err(),
        "ContextOverflowProvider should produce Err"
    );

    // Drain the fanned-in events and collect phase transitions.
    let mut phases = Vec::new();
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::Phase { phase } = event {
            phases.push(phase);
        }
    }
    // Waiting MUST be present — before the fix it was never emitted on the
    // error path (it sat after `stream_result?` which is skipped on Err).
    assert!(
        phases.contains(&PhaseKind::Waiting),
        "Phase::Waiting must fire before the provider request, even on error; got phases: {phases:?}"
    );
    // Sending must precede Waiting (local prep → network handoff).
    let send_idx = phases.iter().position(|p| *p == PhaseKind::Sending);
    let wait_idx = phases.iter().position(|p| *p == PhaseKind::Waiting);
    assert!(
        send_idx.is_some() && wait_idx.is_some() && send_idx < wait_idx,
        "Sending must precede Waiting; got phases: {phases:?}"
    );
}

/// A provider that always returns a non-retryable context-overflow error.
struct ContextOverflowProvider {
    caps: Capabilities,
    /// How many times `complete` was called (to verify retry count).
    calls: Arc<std::sync::atomic::AtomicU32>,
}

#[async_trait]
impl LlmClient for ContextOverflowProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock-overflow"
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(crate::error::Error::Provider(
            "This model's maximum context length is 262144 tokens. However, you \
             requested 131072 output tokens and your prompt contains at least \
             131073 input tokens"
                .into(),
        ))
    }
}

#[tokio::test]
async fn complete_with_retry_does_not_retry_context_overflow() {
    // A context-overflow error is non-retryable: the prompt won't shrink
    // between attempts, so retrying just wastes 3×1s/2s backoff sleeps.
    // complete_with_retry must call the provider exactly ONCE and return
    // the error immediately (not 3 attempts with ~3s of sleeps).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let provider: Arc<dyn LlmClient> = Arc::new(ContextOverflowProvider {
        caps: Capabilities::openai(),
        calls: Arc::clone(&calls),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );
    let provider = agent.provider();
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let result = agent
        .complete_with_retry(
                    &provider,
                    &[],
                    &[],
                    crate::agent::dispatch::TurnRequest {
                        fanin_tx: &fanin_tx,
                        agent_id: 1,
                        session_id: None,
                        llm_context: &crate::provider::trace::LlmRequestContext::unattributed(),
                    },
                )
        .await;
    assert!(result.is_err(), "context overflow must produce Err");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "non-retryable error must not be retried (1 call, not 3)"
    );
}

/// A provider that always returns a rate-limit (HTTP 429) error.
struct RateLimitProvider {
    caps: Capabilities,
    calls: Arc<std::sync::atomic::AtomicU32>,
}

#[async_trait]
impl LlmClient for RateLimitProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock-429"
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(crate::error::Error::Provider(
            "stream request: HTTP 429 from https://api.example.com/v1/chat/completions — \
             {\"error\":{\"message\":\"Too Many Requests\"}}"
                .into(),
        ))
    }
}

#[tokio::test]
async fn complete_with_retry_does_not_retry_rate_limit() {
    // A 429 (rate limit) must NOT burn the 3× same-provider retry stack — the
    // provider is out of quota, so retrying it never helps ("stop after a
    // single 429"). complete_with_retry must call the provider exactly ONCE
    // and return the error immediately (not 3 attempts with ~3s of sleeps).
    // The turn-level retry layer (run_turn_attempt) handles the recovery
    // (switching to the same model on a different endpoint).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let provider: Arc<dyn LlmClient> = Arc::new(RateLimitProvider {
        caps: Capabilities::openai(),
        calls: Arc::clone(&calls),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );
    let provider = agent.provider();
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let result = agent
        .complete_with_retry(
                    &provider,
                    &[],
                    &[],
                    crate::agent::dispatch::TurnRequest {
                        fanin_tx: &fanin_tx,
                        agent_id: 1,
                        session_id: None,
                        llm_context: &crate::provider::trace::LlmRequestContext::unattributed(),
                    },
                )
        .await;
    assert!(result.is_err(), "429 must produce Err");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "rate-limited error must not be retried against the same provider (1 call, not 3)"
    );
}

/// A provider that always returns a deterministic HTTP 400 — the shape a
/// strict gateway rejects a malformed body with (live 2027-01: z.ai's
/// `code 1214 "messages[8].content[0].type type error"`, the body of the
/// status line below).
struct BadRequestProvider {
    caps: Capabilities,
    calls: Arc<std::sync::atomic::AtomicU32>,
}

#[async_trait]
impl LlmClient for BadRequestProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock-400"
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(crate::error::Error::Provider(
            "provider error: stream request: HTTP 400 Bad Request from \
             https://api.z.ai/api/coding/paas/v4/chat/completions"
                .into(),
        ))
    }
}

#[tokio::test]
async fn complete_with_retry_does_not_retry_deterministic_4xx() {
    // Live 2027-01: after the mid-session switch to z.ai/GLM, every attempt
    // of the 3-attempt ladder re-sent the identical body and got the
    // identical `HTTP 400 ... code 1214` back — ~5s of backoff sleeps for a
    // verdict already known. A deterministic client rejection (4xx other
    // than 408/429) must fail fast: exactly ONE provider call, then Err.
    // The turn-level ladder (run_turn_attempt) still owns endpoint
    // switching.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let provider: Arc<dyn LlmClient> = Arc::new(BadRequestProvider {
        caps: Capabilities::openai(),
        calls: Arc::clone(&calls),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );
    let provider = agent.provider();
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let result = agent
        .complete_with_retry(
                    &provider,
                    &[],
                    &[],
                    crate::agent::dispatch::TurnRequest {
                        fanin_tx: &fanin_tx,
                        agent_id: 1,
                        session_id: None,
                        llm_context: &crate::provider::trace::LlmRequestContext::unattributed(),
                    },
                )
        .await;
    assert!(result.is_err(), "a deterministic 400 must produce Err");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a deterministic 4xx must fail fast (1 call, not 3): the identical \
         payload cannot become acceptable on a retry"
    );
}

/// A mid-stream provider error (e.g. a connection reset / unexpected EOF)
/// that arrives *before* any text or tool-call deltas must surface as an
/// `Err` from `run_turn` — not an `Ok` with empty output — so the outer
/// `run_turn_with_retry` layer retries the whole turn with backoff. The
/// turn must NOT emit a final `AgentEvent::Error { retrying: false }` on
/// this path (the outer layer owns retry messaging).
#[tokio::test]
async fn midstream_error_with_no_output_returns_err() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    // The stream emits a single Error event (simulating a connection reset
    // before any data) and then ends.
    let provider = Arc::new(MockProvider::single(vec![LlmEvent::Error {
        error: "stream error (HTTP 200): connection reset (os error 10054)".into(),
    }]));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hi")];

    let result = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await;

    // Must be an Err so the outer retry layer kicks in.
    match &result {
        Err(e) => {
            assert!(
                e.to_string().contains("connection reset"),
                "error should carry the stream error message; got: {e}"
            );
        }
        Ok(_) => panic!("expected Err for a mid-stream error with no output, got Ok"),
    }

    // No final (non-retrying) error event should have been emitted — the
    // outer `run_turn_with_retry` layer owns retry messaging. Drain the
    // fan-in channel and assert no `Error { retrying: false }` arrived.
    let mut saw_final_error = false;
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::Error { retrying, .. } = event {
            if !retrying {
                saw_final_error = true;
            }
        }
    }
    assert!(
        !saw_final_error,
        "run_turn must not emit a final Error event for a retryable mid-stream failure"
    );
}

/// A mid-stream error that arrives AFTER partial text output must NOT be
/// retried (the partial content is usable) and must NOT kill the turn.
/// Instead it surfaces a non-fatal note (`retrying: true`) so the user sees
/// the stream was truncated, and the turn returns `Ok` with the partial text.
#[tokio::test]
async fn midstream_error_after_partial_output_surfaces_note_and_keeps_text() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    // The stream emits some text, then an error (truncation), then ends.
    let provider = Arc::new(MockProvider::single(vec![
        LlmEvent::TextDelta {
            text: "partial response".into(),
        },
        LlmEvent::Error {
            error: "stream error (HTTP 200): connection reset (os error 10054)".into(),
        },
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hi")];

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("turn should succeed with partial output, not return Err");

    // The partial text is preserved.
    assert_eq!(outcome.text, "partial response");

    // A non-fatal (retrying: true) error note was emitted so the truncation
    // is visible. No final (retrying: false) error.
    let mut saw_nonfatal_note = false;
    let mut saw_final_error = false;
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::Error { retrying, .. } = event {
            if retrying {
                saw_nonfatal_note = true;
            } else {
                saw_final_error = true;
            }
        }
    }
    assert!(
        saw_nonfatal_note,
        "a non-fatal truncation note should be emitted"
    );
    assert!(!saw_final_error, "no final error should stop the agent");
}

#[tokio::test]
async fn safety_rule_auto_approves_in_approve_each_mode() {
    // In ApproveEachAction mode, a file_write call normally requires an
    // approval prompt. But if a safety rule matches the call's signature,
    // the prompt must be skipped and the tool executed directly.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    // Write tools are only dispatch-allowed while Executing.
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("t", "g", "c", vec!["write ok.txt".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // Build a safety-rules store with a rule matching file_write to "ok.txt".
    let safety_path = dir.path().join("safety.toml");
    let safety_rules = Arc::new(crate::safety_rules::SafetyRules::new(&safety_path).unwrap());
    safety_rules
        .add_rule("file_write", &serde_json::json!({"path": "ok.txt"}))
        .unwrap();

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "file_write".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"ok.txt","content":"hi"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::ApproveEachAction,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_safety_rules(safety_rules);

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("write ok.txt")];

    let _outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Drain events — none should be an ApprovalRequest (the rule
    // auto-approved the call).
    let mut saw_approval = false;
    let mut saw_tool_result = false;
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(200), fanin_rx.recv()).await
    {
        if matches!(event, AgentEvent::ApprovalRequest { .. }) {
            saw_approval = true;
        }
        if matches!(event, AgentEvent::ToolResult { .. }) {
            saw_tool_result = true;
        }
    }
    assert!(
        !saw_approval,
        "a matching safety rule must skip the approval prompt"
    );
    assert!(
        saw_tool_result,
        "the tool should still have executed and emitted a ToolResult"
    );

    // The file was actually written (the tool ran without approval).
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ok.txt")).unwrap(),
        "hi"
    );
}

#[tokio::test]
async fn safety_rule_non_match_still_prompts_in_approve_each_mode() {
    // A safety rule that does NOT match must fall through to the normal
    // approval prompt. We verify by checking that an ApprovalRequest is
    // emitted (and the call is left pending, since no one answers it).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    // Write tools are only dispatch-allowed while Executing.
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("t", "g", "c", vec!["write other.txt".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // A rule for "ok.txt" — but the call writes "other.txt".
    let safety_path = dir.path().join("safety.toml");
    let safety_rules = Arc::new(crate::safety_rules::SafetyRules::new(&safety_path).unwrap());
    safety_rules
        .add_rule("file_write", &serde_json::json!({"path": "ok.txt"}))
        .unwrap();

    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_1".into(),
                name: "file_write".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"other.txt","content":"x"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::ApproveEachAction,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_safety_rules(safety_rules);

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    // A command channel that never answers — the approval will hang until
    // the channel closes (ChannelClosed), which is fine; we just need to
    // observe that an ApprovalRequest was emitted.
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("write other.txt")];

    // Run with a timeout so the test can't hang forever if the approval
    // never resolves.
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        agent.run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None),
    )
    .await;

    // An ApprovalRequest must have been emitted (the rule didn't match).
    let mut saw_approval = false;
    while let Ok(Some((_id, event))) =
        tokio::time::timeout(std::time::Duration::from_millis(200), fanin_rx.recv()).await
    {
        if matches!(event, AgentEvent::ApprovalRequest { .. }) {
            saw_approval = true;
            break;
        }
    }
    assert!(
        saw_approval,
        "a non-matching call must still emit an ApprovalRequest"
    );
}

#[tokio::test]
async fn describe_image_errors_when_no_vision_client() {
    // When no vision client is configured, describe_image must return an
    // error (not panic). The caller should check is_multimodal() first.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(MockProvider::single(vec![LlmEvent::Finish {
                reason: FinishReason::Stop,
            }])),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None, // no vision client
        },
        crate::project::Constitution::default(),
    );
    let result = agent
        .describe_image("https://example.com/img.png", "describe")
        .await;
    assert!(
        result.is_err(),
        "describe_image should error without a vision client"
    );
    assert!(
        result.unwrap_err().to_string().contains("no vision client"),
        "error should mention no vision client"
    );
}

#[test]
fn is_multimodal_reflects_provider_caps() {
    // is_multimodal() must reflect the provider's capability set. A mock
    // provider with multimodal=false → is_multimodal() == false; with
    // multimodal=true → true.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // Non-multimodal provider.
    let mut caps = Capabilities::openai();
    caps.multimodal = false;
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(MockProvider {
                responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
                caps,
                tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
                name: String::new(),
            }),
            tools: registry.clone(),
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    assert!(
        !agent.is_multimodal(),
        "is_multimodal should be false when caps.multimodal is false"
    );

    // Multimodal provider.
    let mut caps = Capabilities::openai();
    caps.multimodal = true;
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: Arc::new(MockProvider {
                responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
                caps,
                tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
                name: String::new(),
            }),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    assert!(
        agent.is_multimodal(),
        "is_multimodal should be true when caps.multimodal is true"
    );
}

/// Shared helper: AgentLoop + channels wired for direct `execute_tool_call`
/// tests (no full turn / provider round-trip).
fn make_dispatch_fixture(
    workflow: Arc<tokio::sync::Mutex<Workflow>>,
    sandbox: Arc<Sandbox>,
) -> (
    AgentLoop,
    mpsc::Sender<(crate::runtime::AgentId, AgentEvent)>,
    mpsc::Receiver<crate::runtime::AgentCommand>,
) {
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, cmd_rx) = mpsc::channel(8);
    (agent, fanin_tx, cmd_rx)
}

/// Integration pin for the live shell view (plan 0d2c1221, backlog 7e6385b3):
/// the sink built at the DISPATCH site must land `ToolOutputDelta` events on
/// the agent's fan-in channel WHILE the command runs — tagged with the call's
/// id — instead of leaving the card blind until exit.
///
/// Ordering is proven, not raced: the child prints `one`, then BLOCKS until
/// `marker.txt` appears, then prints `two`. The marker is created only AFTER
/// the observer has received the first delta, and `execute_tool_call` cannot
/// return before the child exits — so that delta provably arrived while the
/// call was still running, i.e. ahead of the result. The turn loop emits the
/// call's `ToolResult` after this funnel returns, on this same FIFO channel,
/// so on this SUCCESS path every delta necessarily precedes it (a timed-out or
/// dropped/interrupted call can leave a reader emitting after its result, which
/// is why every consumer also gates on the call having no result — the sink's
/// `ReaderGuard` narrows that window but cannot close it); the tail of the test
/// re-asserts the ordering by emulating that emission.
#[tokio::test]
async fn dispatch_streams_shell_output_deltas_before_the_result() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    // `shell` is an Executing-state tool (hidden in Planning), so the dispatch
    // filter needs a live plan before it lets the call through.
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("T", "G", "C", vec!["s".to_string()])
            .expect("create_plan starts the plan (Planning -> Executing)");
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    // The shared test registry carries no shell tool; register only what this
    // pin needs — the funnel is what is under test, not the tool surface.
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(crate::tool::agent::shell::ShellTool::new(
        (*sandbox).clone(),
    )));
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox),
        crate::project::Constitution::default(),
    );
    // Deep enough for the deltas plus the emulated result event below.
    let (fanin_tx, mut fanin_rx) = mpsc::channel::<(crate::runtime::AgentId, AgentEvent)>(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel::<crate::runtime::AgentCommand>(8);

    let command = if cfg!(target_os = "windows") {
        // `[Console]::Out` writes straight to the pipe: PowerShell's formatter
        // buffers `Write-Output` when stdout is redirected, which would defeat
        // the incremental check.
        "[Console]::Out.WriteLine('one'); while (-not (Test-Path marker.txt)) { \
         Start-Sleep -Milliseconds 25 }; [Console]::Out.WriteLine('two')"
    } else {
        "echo one; while [ ! -f marker.txt ]; do sleep 0.05; done; echo two"
    };
    let tc = crate::provider::ToolCall::new(
        "call-live",
        "shell",
        serde_json::json!({"command": command, "purpose": "dispatch streaming pin"})
            .to_string(),
    );

    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let call = agent.execute_tool_call(
        &tc,
        &fanin_tx,
        1,
        &mut cmd_rx,
        &mut deny_all_latched,
        &mut stop_signal,
    );
    // Watch the channel concurrently with the call: the child cannot finish
    // until this observer has seen the first delta and unblocked it.
    let mut unexpected: Option<String> = None;
    let watch = async {
        let observed = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                match fanin_rx.recv().await {
                    Some((
                        _,
                        AgentEvent::ToolOutputDelta {
                            tool_call_id,
                            stream,
                            text,
                        },
                    )) => break (tool_call_id, stream, text),
                    // Nothing else belongs this early (an ApprovalRequest here
                    // would mean the Autonomous fixture is wrong, not the
                    // sink); record it and keep waiting.
                    Some((_, other)) => {
                        if unexpected.is_none() {
                            unexpected = Some(format!("{other:?}"));
                        }
                        continue;
                    }
                    None => panic!("fan-in channel closed before any delta"),
                }
            }
        })
        .await;
        // Unblock the child either way, so a failure cannot hang the test.
        std::fs::write(dir.path().join("marker.txt"), "go").expect("write marker");
        observed
    };
    let ((result, _buffered), observed) = tokio::join!(call, watch);

    // Nothing but a live delta belongs before the first one on this channel: an
    // approval request would mean the call took a path this pin cannot drive (it
    // would wait forever on the unanswered oneshot), so fail loudly rather than
    // time out.
    assert!(
        unexpected.is_none(),
        "no other event may precede the first delta, got: {unexpected:?}"
    );
    let (tool_call_id, stream, first) = observed.unwrap_or_else(|_| {
        panic!(
            "no ToolOutputDelta reached the fan-in channel while the command ran \
             (first non-delta event: {unexpected:?})"
        )
    });
    assert_eq!(tool_call_id, "call-live", "the delta must carry the call's id");
    assert_eq!(stream, crate::tool::ToolOutputStream::Stdout);
    assert!(first.contains("one"), "first delta: {first:?}");
    assert!(result.success, "result: {}", result.output);
    assert!(
        result.output.contains("one") && result.output.contains("two"),
        "the final result stays complete: {}",
        result.output
    );

    // What the turn loop does next: emit the call's ToolResult on the same
    // channel. It can only come last — every delta was already queued when
    // `execute_tool_call` returned (the tool joins its readers first).
    fanin_tx
        .send((
            1,
            AgentEvent::ToolResult {
                tool_call_id: tc.id.clone(),
                result,
            },
        ))
        .await
        .expect("emulate the turn loop's ToolResult emission");
    let mut streamed = first;
    // The observer already consumed one delta — that IS `first` — so seed the
    // ordering record with it: the tally below then covers both lines.
    let mut order: Vec<&str> = vec!["delta"];
    while let Ok((_, event)) = fanin_rx.try_recv() {
        match event {
            AgentEvent::ToolOutputDelta { text, .. } => {
                streamed.push_str(&text);
                order.push("delta");
            }
            AgentEvent::ToolResult { .. } => order.push("result"),
            _ => {}
        }
    }
    assert!(streamed.contains("two"), "streamed tail: {streamed:?}");
    assert_eq!(
        order.last(),
        Some(&"result"),
        "the result must be the LAST event for the call, got: {order:?}"
    );
    assert_eq!(
        order.iter().filter(|kind| **kind == "delta").count(),
        2,
        "both lines must reach the live view, got: {order:?}"
    );
}

#[tokio::test]
async fn dispatch_denies_write_tool_in_planning() {
    // Quality H1: ToolFilter is re-checked at dispatch. In Planning, write
    // tools are omitted from the schema — but a hallucinated `file_write`
    // must still be rejected before approval or execution.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let tc = crate::provider::ToolCall::new("c1", "file_write", r#"{"path":"x.txt","content":"nope"}"#);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, buffered) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(!result.success, "Planning must deny file_write at dispatch");
    assert!(
        result.output.contains("not allowed") && result.output.contains("Planning"),
        "error should name the denial + workflow state, got: {}",
        result.output
    );
    assert!(buffered.is_empty());
    // Side-effect free: the file must not have been created.
    assert!(
        !dir.path().join("x.txt").exists(),
        "denied write must not create the file"
    );
}

#[tokio::test]
async fn dispatch_denies_finish_for_subagent_even_in_reviewing() {
    // `finish` is main-agent-only (like the plan-mutation tools): a subagent
    // spawned during the parent's Reviewing state must not be able to close
    // out the review — it shares the parent's plan, so the Reviewing
    // ToolFilter alone would otherwise admit finish.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    // Drive the workflow into Reviewing (the state where finish is visible).
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("T", "G", "C", vec!["a".into()]).unwrap();
        wf.complete_step(0).unwrap();
        assert_eq!(wf.state(), crate::app::workflow::WorkflowState::Reviewing);
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);
    // Mark the loop as a sub-agent (plan mutations denied).
    agent.set_plan_mutations_allowed(false);

    let tc = crate::provider::ToolCall::new("c1", "finish", r#"{"review_report":"/tmp/report.md"}"#);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(!result.success, "subagent must not be able to call finish");
    assert!(
        result.output.contains("restricted to the main agent"),
        "error should name the main-agent-only gate, got: {}",
        result.output
    );
    // The review is not closed out.
    let handle = concrete(&agent.workflow_handle());
    let wf = handle.lock().await;
    assert_eq!(
        wf.state(),
        crate::app::workflow::WorkflowState::Reviewing,
        "finish must not have transitioned the workflow"
    );
}

#[tokio::test]
async fn dispatch_denies_reviewer_respawn_while_failure_pending() {
    // Failed-reviewer protocol: while the reviewer_failure_pending latch is
    // set (a reviewer child failed with no report), a spawn_agent call with
    // role:"reviewer" must be denied at dispatch — the parent must ask the
    // user first instead of blindly respawning the same failing reviewer.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);
    agent.set_reviewer_failure_pending(true);

    let tc = crate::provider::ToolCall::new("c1", "spawn_agent", r#"{"name":"reviewer","task":"review the diff","role":"reviewer"}"#);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        !result.success,
        "reviewer respawn must be denied while failure is pending"
    );
    assert!(
        result.output.contains("ask_user") && result.output.contains("do NOT respawn"),
        "error should instruct asking the user, got: {}",
        result.output
    );
}

#[tokio::test]
async fn dispatch_clears_failure_pending_on_ask_user() {
    // The failed-reviewer latch clears when the agent asks the user — after
    // that, a reviewer spawn is allowed again (whatever the user decided).
    use crate::app::tool::workflow::ask_user::AskUserTool;

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    // Registry with ask_user registered (so dispatch's interception arm runs
    // the tool instead of erroring on an unknown tool).
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(AskUserTool::new()));
    let provider: Arc<dyn LlmClient> = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = Arc::new(AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: Arc::new(registry),
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    ));
    agent.set_reviewer_failure_pending(true);
    assert!(
        agent.reviewer_failure_pending(),
        "latch set before ask_user"
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let tc = crate::provider::ToolCall::new(
        "q1",
        "ask_user",
        serde_json::json!({
            "question": "The review failed — how should we proceed?",
            "options": [{"label": "Retry on another model"}, {"label": "Abandon"}]
        })
        .to_string(),
    );
    // Drive the ask_user call in a task (it blocks on the oneshot).
    let agent_clone = Arc::clone(&agent);
    let q_handle = tokio::spawn(async move {
        let mut deny_all_latched = false;
        let mut stop_signal: Option<super::StopReason> = None;
        agent_clone
            .execute_tool_call(
                &tc,
                &fanin_tx,
                1,
                &mut cmd_rx,
                &mut deny_all_latched,
                &mut stop_signal,
            )
            .await
    });
    // The interception arm clears the latch BEFORE emitting the question —
    // answer it and confirm both the answer and the cleared latch.
    let (_qid, _options, responder) = recv_question(&mut fanin_rx).await;
    responder
        .send(crate::runtime::UserAnswer::Choice { index: 0 })
        .unwrap();
    let (result, _) = q_handle.await.unwrap();
    assert!(result.success, "ask_user should succeed");
    assert!(
        !agent.reviewer_failure_pending(),
        "asking the user clears the failed-reviewer latch"
    );
    // Backlog c8e48f81: asking while a failure was pending is the protocol's
    // user consultation — it opens the one-spawn retry sanction (the respawn
    // may carry the user-picked model).
    assert!(
        agent.reviewer_retry_sanctioned(),
        "ask_user while a failure was pending opens the retry sanction"
    );
}

#[tokio::test]
async fn dispatch_denies_ad_hoc_reviewer_model_pick() {
    // Backlog c8e48f81, end-to-end wiring pin (review L4): the gate-2 denial
    // must fire through execute_tool_call — the JSON arg extraction
    // (role/model keys) and the sanction store-back, not just the gate
    // function. The 2026-12-30 session invented per-reviewer "model
    // diversity" (glm-5.2/glm-5.3-gcp/deepseek-v4-flash); the deepseek
    // reviewer failed with no report. The fixture runs Autonomous
    // (spawn_agent is not a core op), so a call that passes the gate
    // proceeds without an approval pause.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let call = |id: &str, model: &str| {
        crate::provider::ToolCall::new(
            id,
            "spawn_agent",
            format!(
                r#"{{"name":"reviewer","task":"review the diff","role":"reviewer","model":"{model}"}}"#
            ),
        )
    };
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    // Ad-hoc pick: denied at dispatch with the reviewer-model guidance.
    let (result, _) = agent
        .execute_tool_call(
            &call("c1", "deepseek-v4-flash"),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        !result.success && result.output.contains("must OMIT the model parameter"),
        "ad-hoc reviewer model must be dispatch-denied, got: {}",
        result.output
    );

    // The sanctioned retry (ask_user ran while a failure was pending — see
    // dispatch_clears_failure_pending_on_ask_user): the same call passes the
    // gate (whatever the tool itself does next in this fixture) and the
    // sanction is consumed.
    agent.set_reviewer_retry_sanctioned(true);
    let (result, _) = agent
        .execute_tool_call(
            &call("c2", "glm-5.3-gcp"),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        !result.output.contains("must OMIT the model parameter"),
        "the sanctioned retry must pass the model gate, got: {}",
        result.output
    );
    assert!(
        !agent.reviewer_retry_sanctioned(),
        "the retry window closes with the spawn (sanction consumed)"
    );

    // A third model-carrying spawn is ad-hoc again — denied.
    let (result, _) = agent
        .execute_tool_call(
            &call("c3", "glm-5.3-gcp"),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        !result.success && result.output.contains("must OMIT the model parameter"),
        "the sanction does not persist past one spawn, got: {}",
        result.output
    );
}

#[tokio::test]
async fn dispatch_treats_null_model_as_absent_for_reviewer_spawns() {
    // Backlog 3e6f7887 (live incident 2027-01-24): a transport that
    // stringifies JSON null for non-nullable string properties delivers
    // model:"null" — the reviewer gate must treat it as ABSENT, not as
    // an ad-hoc pick (eight identical refusals looped the main agent in
    // Reviewing). JSON null was already absent (as_str() → None); this
    // pins both shapes end-to-end through execute_tool_call.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let call = |id: &str, model: &str| {
        crate::provider::ToolCall::new(
            id,
            "spawn_agent",
            format!(
                r#"{{"name":"reviewer","task":"review the diff","role":"reviewer","model":{model}}}"#
            ),
        )
    };
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    // JSON null → absent (as_str() → None): passes the gate.
    let (result, _) = agent
        .execute_tool_call(
            &call("c1", "null"),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        !result.output.contains("must OMIT the model parameter"),
        "JSON null model must pass the reviewer gate, got: {}",
        result.output
    );

    // The stringified artifact "null" → absent too: passes the gate.
    let (result, _) = agent
        .execute_tool_call(
            &call("c2", "\"null\""),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        !result.output.contains("must OMIT the model parameter"),
        "the stringified 'null' artifact must pass the reviewer gate, got: {}",
        result.output
    );
}

/// Backlog 9118714a: the transport stringifies JSON null for string/enum
/// params into the literal string "null" (and auto-fills omitted optional
/// properties with it). The dispatch seam drops the artifact from OPTIONAL
/// properties before the tool sees the args — pinned end-to-end through
/// execute_tool_call with an echo tool whose result IS the args it received.
/// A REQUIRED property keeps the string (a genuine error the circuit
/// breaker corrects); real values pass through untouched.
#[tokio::test]
async fn dispatch_drops_stringified_nulls_from_optional_params() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    // A purpose-built echo tool: the assertion pins the SEAM (what crossed
    // execute_tool_call), not any one tool's internals. Memory category =
    // available in every workflow state, so the filter admits it in
    // Planning without a live plan.
    struct NullEchoTool;
    #[async_trait]
    impl crate::tool::Tool for NullEchoTool {
        fn name(&self) -> &str {
            "null_echo"
        }
        fn category(&self) -> crate::tool::ToolCategory {
            crate::tool::ToolCategory::Memory
        }
        fn schema(&self) -> crate::provider::ToolSchema {
            crate::provider::ToolSchema::new(
                "null_echo",
                "echo the args it received",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "required_field": {"type": "string"},
                        "optional_field": {"type": "string"}
                    },
                    "required": ["required_field"]
                }),
            )
        }
        fn safety(&self) -> crate::tool::SafetyLevel {
            crate::tool::SafetyLevel::AutoRun
        }
        async fn execute(&self, args: serde_json::Value) -> crate::tool::ToolResult {
            crate::tool::ToolResult::success(args.to_string())
        }
    }
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(NullEchoTool));
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox),
        crate::project::Constitution::default(),
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    let call = |id: &str, args: &str| {
        crate::provider::ToolCall::new(id, "null_echo", args.to_string())
    };

    // The stringified artifact on an OPTIONAL property → dropped: the tool
    // receives the call without it (absence = the canonical unset).
    let (result, _) = agent
        .execute_tool_call(
            &call(
                "c1",
                r#"{"required_field":"x","optional_field":"null"}"#,
            ),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(result.success, "echo call ran: {}", result.output);
    assert!(
        !result.output.contains("optional_field"),
        "optional \"null\" must be dropped at the seam, tool saw: {}",
        result.output
    );
    assert!(
        result.output.contains("required_field"),
        "required field survives, tool saw: {}",
        result.output
    );

    // A real value passes through untouched.
    let (result, _) = agent
        .execute_tool_call(
            &call(
                "c2",
                r#"{"required_field":"x","optional_field":"real value"}"#,
            ),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        result.output.contains("real value"),
        "real optional value passes through, tool saw: {}",
        result.output
    );

    // A REQUIRED property keeps the string — the model must supply a real
    // value there; masking it would break the circuit breaker's correction.
    let (result, _) = agent
        .execute_tool_call(
            &call("c3", r#"{"required_field":"null"}"#),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        result.output.contains("\"required_field\":\"null\""),
        "required \"null\" is kept for the tool to reject, tool saw: {}",
        result.output
    );
}

/// Backlog c19ec2ff (c): a sequence-typed argument delivered as one
/// stringified JSON array is repaired at the dispatch seam before the tool
/// sees the args — pinned end-to-end through execute_tool_call with an
/// echo tool whose result IS the args it received. A string that parses to
/// another kind stays a string through the repair — then the seam's
/// argument-shape error (plan f89fd63d step 4) refuses it before the tool
/// runs; `read_files` is exempt and keeps its own recovery layer.
#[tokio::test]
async fn dispatch_repairs_stringified_sequence_args() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    // A purpose-built echo tool: the assertion pins the SEAM (what crossed
    // execute_tool_call), not any one tool's internals. Memory category =
    // available in every workflow state, so the filter admits it in
    // Planning without a live plan.
    struct SequenceEchoTool;
    #[async_trait]
    impl crate::tool::Tool for SequenceEchoTool {
        fn name(&self) -> &str {
            "sequence_echo"
        }
        fn category(&self) -> crate::tool::ToolCategory {
            crate::tool::ToolCategory::Memory
        }
        fn schema(&self) -> crate::provider::ToolSchema {
            crate::provider::ToolSchema::new(
                "sequence_echo",
                "echo the args it received",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "items": {"type": "array"},
                        "note": {"type": "string"}
                    },
                    "required": ["items"]
                }),
            )
        }
        fn safety(&self) -> crate::tool::SafetyLevel {
            crate::tool::SafetyLevel::AutoRun
        }
        async fn execute(&self, args: serde_json::Value) -> crate::tool::ToolResult {
            crate::tool::ToolResult::success(args.to_string())
        }
    }
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SequenceEchoTool));
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox),
        crate::project::Constitution::default(),
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    let call = |id: &str, args: &str| {
        crate::provider::ToolCall::new(id, "sequence_echo", args.to_string())
    };

    // A clean stringified JSON array is spliced in: the tool sees the
    // parsed array, not the string (the 2027-01-25 read_files failures
    // were exactly this shape, rejected with the generic sequence error).
    let (result, _) = agent
        .execute_tool_call(
            &call("c1", r#"{"items":"[\"a\",\"b\"]"}"#),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(result.success, "echo call ran: {}", result.output);
    assert!(
        result.output.contains(r#""items":["a","b"]"#),
        "stringified array must be repaired at the seam, tool saw: {}",
        result.output
    );

    // A string that parses to another KIND stays a string through the
    // repair — then the seam's shape error (plan f89fd63d step 4) refuses
    // it, so the tool never sees it and its own decode error never fires.
    // read_files is the exemption: its lenient recovery keeps that path
    // (pinned by `read_files_string_recovery_unchanged`).
    let (result, _) = agent
        .execute_tool_call(
            &call("c2", r#"{"items":"{\"a\":1}"}"#),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(!result.success, "{}", result.output);
    assert!(
        result
            .output
            .contains("'items' must be a JSON array, but it arrived as a string"),
        "a non-array string is refused at the seam, got: {}",
        result.output
    );
    assert!(
        !result.output.contains(r#""items":"{\"a\":1}""#),
        "the tool must not receive the string, got: {}",
        result.output
    );
}

/// A dispatch-seam shape-error spy (plan f89fd63d step 4): registered under
/// `multi_edit`'s name with its `files`/`ops` schema — Agent + AutoRun, so
/// the Planning filter admits it — and records whether it ever ran.
struct MultiEditShapeSpy {
    ran: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl crate::tool::Tool for MultiEditShapeSpy {
    fn name(&self) -> &str {
        "multi_edit"
    }
    fn category(&self) -> crate::tool::ToolCategory {
        crate::tool::ToolCategory::Agent
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "multi_edit",
            "spy: record whether the call reached the tool",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "files": {"type": "array", "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "ops": {"type": "array", "items": {"anyOf": [
                                {"type": "string"},
                                {"type": "object"}
                            ]}}
                        }
                    }}
                },
                "required": ["files"]
            }),
        )
    }
    fn safety(&self) -> crate::tool::SafetyLevel {
        crate::tool::SafetyLevel::AutoRun
    }
    async fn execute(&self, _args: serde_json::Value) -> crate::tool::ToolResult {
        self.ran
            .store(true, std::sync::atomic::Ordering::SeqCst);
        crate::tool::ToolResult::success("ran")
    }
}

/// A loop whose only tool is [`MultiEditShapeSpy`], plus the spy's flag.
fn shape_spy_agent(
    dir: &std::path::Path,
) -> (AgentLoop, Arc<std::sync::atomic::AtomicBool>) {
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir).unwrap());
    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MultiEditShapeSpy { ran: ran.clone() }));
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox),
        crate::project::Constitution::default(),
    );
    (agent, ran)
}

/// Plan f89fd63d step 4 (d), simArms01[227]: a `files` string whose text is
/// not valid JSON is refused at the dispatch seam — naming the tool, the
/// property, the JSON error position and a correct call — and the tool never
/// runs. Guessing at broken JSON would only hide the model's own byte error.
#[tokio::test]
async fn broken_files_string_returns_example_error_without_running() {
    let dir = tempdir().unwrap();
    let (agent, ran) = shape_spy_agent(dir.path());
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    // The string carries an invalid escape (`\q`) — the 227 class.
    let (result, _) = agent
        .execute_tool_call(
            &crate::provider::ToolCall::new(
                "c1",
                "multi_edit",
                r#"{"files":"[{\"ops\": [{\"new_string\": \"let x = \\q;\"}]}]"}"#,
            ),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(!result.success, "{}", result.output);
    assert!(
        !ran.load(std::sync::atomic::Ordering::SeqCst),
        "the shape error must fire before the tool runs: {}",
        result.output
    );
    assert!(
        result
            .output
            .contains("'files' must be a JSON array, but it arrived as a string"),
        "{}",
        result.output
    );
    assert!(
        result.output.contains("line 1 column"),
        "the JSON error position must be named: {}",
        result.output
    );
    // Review f-19f73567: the near-break snippet is named too — ONE escaped
    // line around the error (the `\q` escape shows as `\\q`), never a raw
    // multi-line echo of the payload.
    let snippet = result
        .output
        .split("near `")
        .nth(1)
        .and_then(|rest| rest.split('`').next())
        .expect("the near-break snippet must be named");
    assert!(
        snippet.contains(r"\\q"),
        "the snippet escapes the offending bytes: {snippet:?}"
    );
    assert!(
        !snippet.contains('\n'),
        "the snippet stays on one line: {snippet:?}"
    );
    assert!(
        result.output.contains(
            r#""files":[{"path":"src/a.rs","ops":[{"old_string":"let x = 1;","new_string":"let x = 2;"}]}]"#
        ),
        "a correct call must be shown: {}",
        result.output
    );
}

/// Plan f89fd63d step 4 (e), simArms01[233]: the arguments were split
/// mid-string, so the array landed as an object key and `files` is empty.
/// The seam says so — it does not guess at the broken payload.
#[tokio::test]
async fn split_key_files_gets_split_hint() {
    let dir = tempdir().unwrap();
    let (agent, ran) = shape_spy_agent(dir.path());
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    // The array was sent as a top-level KEY; `files` is the empty string.
    let (result, _) = agent
        .execute_tool_call(
            &crate::provider::ToolCall::new(
                "c1",
                "multi_edit",
                r#"{"files":"","[{\"ops\": [{\"new_string\": \"x\"}]}": 1}"#,
            ),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(!result.success, "{}", result.output);
    assert!(
        !ran.load(std::sync::atomic::Ordering::SeqCst),
        "the shape error must fire before the tool runs: {}",
        result.output
    );
    assert!(
        result
            .output
            .contains("(the array was sent as an object key: your arguments were split mid-string)"),
        "{}",
        result.output
    );
    assert!(
        result
            .output
            .contains("'files' must be a JSON array, but it arrived as a string"),
        "{}",
        result.output
    );
}

/// Plan f89fd63d step 4 (d): `read_files` keeps its own positional string
/// recovery — the seam's shape error is exempt for it.
#[tokio::test]
async fn read_files_string_recovery_unchanged() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "fn main() {}\n").unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadFilesTool::new((*sandbox).clone())));
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox),
        crate::project::Constitution::default(),
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    // A string that is not a clean array, with one recoverable spec inside:
    // read_files' lenient layer reads it and reports the repair itself.
    let (result, _) = agent
        .execute_tool_call(
            &crate::provider::ToolCall::new(
                "c1",
                "read_files",
                r#"{"files":"[{\"path\": \"a.rs\"}, garbage"}"#,
            ),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(result.success, "{}", result.output);
    assert!(
        result.output.contains("NOTE (repaired files argument)"),
        "read_files' own recovery must keep running: {}",
        result.output
    );
    assert!(
        !result
            .output
            .contains("must be a JSON array, but it arrived as a string"),
        "the seam's shape error must be exempt for read_files: {}",
        result.output
    );
}

/// A loop with the REAL `multi_edit` and `file_edit` tools in a live plan
/// (Executing, so the workflow ToolFilter admits write tools): nothing is
/// stubbed — the seam, the schema repair, the stale-read gates and the tools
/// all run. Returns the sandbox so a test can mint receipts on the same
/// canonical path the tools resolve.
async fn real_edit_agent(dir: &std::path::Path) -> (AgentLoop, Arc<Sandbox>) {
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.join("plans"))));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("t", "g", "c", vec!["step one".into()])
            .expect("create_plan starts the plan (Planning -> Executing)");
    }
    let sandbox = Arc::new(Sandbox::new(dir).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(crate::tool::agent::multi_edit::MultiEditTool::new(
        (*sandbox).clone(),
    )));
    registry.register(Box::new(crate::tool::agent::file_edit::FileEditTool::new(
        (*sandbox).clone(),
    )));
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );
    (agent, sandbox)
}

/// Review f-81b42635 (1): a flattened `multi_edit` call names its file only
/// in the top-level `path`. The seam normalises it BEFORE the gates and the
/// freshness bookkeeping, so an armed gate still intercepts it, and a landed
/// edit still clears that gate. Before the fix both read `files[].path` on
/// the pre-normalisation args, missed it, wrote the file and left the gate
/// armed after a successful edit.
#[tokio::test]
async fn flattened_multi_edit_is_gated_and_records_success() {
    let dir = tempdir().unwrap();
    let (agent, sandbox) = real_edit_agent(dir.path()).await;
    std::fs::write(dir.path().join("a.txt"), "a\nb\n").unwrap();
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let flattened = r#"{"files":[{"old_string":"a","new_string":"b"}],"path":"a.txt"}"#;

    // Armed on a.txt: the flattened call is intercepted and writes nothing.
    agent.steering.note_edit_drift(1, "a.txt");
    let (result, _) = agent
        .execute_tool_call(
            &crate::provider::ToolCall::new("c1", "multi_edit", flattened.to_string()),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(!result.success, "{}", result.output);
    assert!(
        result.output.contains("EDIT INTERCEPTED"),
        "the gate must intercept the flattened call: {}",
        result.output
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "a\nb\n",
        "an intercepted call writes nothing"
    );

    // A cite-only entry cannot apply blindly, so the gate lets it through —
    // and because the seam put the path into `files[0].path`, the landed edit
    // reaches the bookkeeping and clears the armed gate.
    let validated = sandbox.validate(std::path::Path::new("a.txt")).unwrap();
    let receipt = crate::tool::agent::read_registry::mint(validated, 1, &["a", "b"]);
    let cited = format!(
        r#"{{"files":[{{"from_read":"{receipt}","lines":[2,2],"new_string":"B"}}],"path":"a.txt"}}"#
    );
    let (result, _) = agent
        .execute_tool_call(
            &crate::provider::ToolCall::new("c2", "multi_edit", cited),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(result.success, "{}", result.output);
    assert!(
        result.output.contains("NOTE: files was sent flattened"),
        "the seam's normalisation must still be reported: {}",
        result.output
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "a\nB\n"
    );
    assert!(
        agent.steering.should_gate_file_edit(1, "a.txt").is_none(),
        "a landed flattened edit must clear the armed gate"
    );
}

/// Review f-81b42635 (2): the flattened shape can carry the range as TEXT
/// (`"108, 130"`). Normalising the file entry at the seam lets the schema
/// repair coerce it inside `ops`, so the cite applies; before the fix the
/// string reached the tool and the call failed while the declared shape
/// would have been coerced.
#[tokio::test]
async fn flattened_multi_edit_lines_text_range_is_coerced() {
    let dir = tempdir().unwrap();
    let (agent, sandbox) = real_edit_agent(dir.path()).await;
    let lines: Vec<String> = (1..=140).map(|n| format!("line {n}")).collect();
    std::fs::write(dir.path().join("a.rs"), format!("{}\n", lines.join("\n"))).unwrap();
    let served: Vec<&str> = lines.iter().map(String::as_str).collect();
    let validated = sandbox.validate(std::path::Path::new("a.rs")).unwrap();
    let receipt = crate::tool::agent::read_registry::mint(validated, 1, &served);
    let args = format!(
        r#"{{"files":[{{"from_read":"{receipt}","lines":"108, 130","new_string":"x"}}],"path":"a.rs"}}"#
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &crate::provider::ToolCall::new("c1", "multi_edit", args),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(result.success, "{}", result.output);
    let content = std::fs::read_to_string(dir.path().join("a.rs")).unwrap();
    let now: Vec<&str> = content.lines().collect();
    assert_eq!(now.len(), 118, "the 23 cited lines became one");
    assert_eq!(now[107], "x", "the range's first line was replaced");
    assert_eq!(now[108], "line 131", "the line after the range follows it");
}

/// Review f-12be1d54 (1), simFactories01[439]: `files` arrives as a JSON
/// STRING of bare ops beside a top-level `path`, so only the post-repair
/// normalise can see the file. It runs before the gates and the freshness
/// bookkeeping: an armed gate intercepts the call, and a landed cite-only
/// entry clears that gate.
#[tokio::test]
async fn stringified_flattened_multi_edit_is_gated_and_records_success() {
    let dir = tempdir().unwrap();
    let (agent, sandbox) = real_edit_agent(dir.path()).await;
    std::fs::write(dir.path().join("a.txt"), "a\nb\n").unwrap();
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let flattened = r#"{"files":"[{\"old_string\":\"a\",\"new_string\":\"b\"}]","path":"a.txt"}"#;

    // Armed on a.txt: the stringified flattened call is intercepted.
    agent.steering.note_edit_drift(1, "a.txt");
    let (result, _) = agent
        .execute_tool_call(
            &crate::provider::ToolCall::new("c1", "multi_edit", flattened.to_string()),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(!result.success, "{}", result.output);
    assert!(
        result.output.contains("EDIT INTERCEPTED"),
        "the gate must intercept the stringified flattened call: {}",
        result.output
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "a\nb\n",
        "an intercepted call writes nothing"
    );

    // A cite-only entry cannot apply blindly, so the gate lets it through —
    // and the landed edit clears the armed gate (the bookkeeping saw the
    // path the post-repair normalise produced).
    let validated = sandbox.validate(std::path::Path::new("a.txt")).unwrap();
    let receipt = crate::tool::agent::read_registry::mint(validated, 1, &["a", "b"]);
    let cited = format!(
        r#"{{"files":"[{{\"from_read\":\"{receipt}\",\"lines\":[2,2],\"new_string\":\"B\"}}]","path":"a.txt"}}"#
    );
    let (result, _) = agent
        .execute_tool_call(
            &crate::provider::ToolCall::new("c2", "multi_edit", cited),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(result.success, "{}", result.output);
    assert!(
        result.output.contains("NOTE: files was sent flattened"),
        "the seam's normalisation must be reported: {}",
        result.output
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "a\nB\n"
    );
    assert!(
        agent.steering.should_gate_file_edit(1, "a.txt").is_none(),
        "a landed stringified flattened edit must clear the armed gate"
    );
}

/// Review f-12be1d54 (2): both halves of a stringified flattened cite are
/// individually repairable — the array splice and the text range inside the
/// entry. The repair that follows the post-repair normalise makes the pair
/// land on lines 108-130.
#[tokio::test]
async fn stringified_flattened_multi_edit_lines_text_range_is_coerced() {
    let dir = tempdir().unwrap();
    let (agent, sandbox) = real_edit_agent(dir.path()).await;
    let lines: Vec<String> = (1..=140).map(|n| format!("line {n}")).collect();
    std::fs::write(dir.path().join("a.rs"), format!("{}\n", lines.join("\n"))).unwrap();
    let served: Vec<&str> = lines.iter().map(String::as_str).collect();
    let validated = sandbox.validate(std::path::Path::new("a.rs")).unwrap();
    let receipt = crate::tool::agent::read_registry::mint(validated, 1, &served);
    let args = format!(
        r#"{{"files":"[{{\"from_read\":\"{receipt}\",\"lines\":\"108, 130\",\"new_string\":\"x\"}}]","path":"a.rs"}}"#
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &crate::provider::ToolCall::new("c1", "multi_edit", args),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(result.success, "{}", result.output);
    let content = std::fs::read_to_string(dir.path().join("a.rs")).unwrap();
    let now: Vec<&str> = content.lines().collect();
    assert_eq!(now.len(), 118, "the 23 cited lines became one");
    assert_eq!(now[107], "x", "the range's first line was replaced");
    assert_eq!(now[108], "line 131", "the line after the range follows it");
}

/// Review f-19f73567: the acceptance scenario `lines: "108, 130"` runs as
/// `[108,130]` end-to-end through the REAL `file_edit` — a from_read receipt
/// plus a TEXT range replaces exactly those lines and nothing else.
#[tokio::test]
async fn file_edit_lines_text_range_runs_end_to_end() {
    let dir = tempdir().unwrap();
    let (agent, sandbox) = real_edit_agent(dir.path()).await;
    std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    let validated = sandbox.validate(std::path::Path::new("a.txt")).unwrap();
    let receipt =
        crate::tool::agent::read_registry::mint(validated, 1, &["one", "two", "three", "four"]);
    let args = format!(
        r#"{{"path":"a.txt","from_read":"{receipt}","lines":"2-3","new_string":"TWO\nTHREE"}}"#
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &crate::provider::ToolCall::new("c1", "file_edit", args),
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(result.success, "{}", result.output);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "one\nTWO\nTHREE\nfour\n",
        "lines 2-3 replaced, lines 1 and 4 untouched"
    );
}

/// A mock descendant tracker whose "running descendants" answer is fixed at
/// construction. Used to exercise the dispatch state-transition gate.
struct FixedDescendantTracker {
    running: bool,
}

#[async_trait]
impl crate::runtime::DescendantTracker for FixedDescendantTracker {
    async fn has_running_descendants(&self, _agent_id: u64) -> bool {
        self.running
    }
}

#[tokio::test]
async fn dispatch_allows_parallel_work_tools_while_descendants_running() {
    // Review-exit gate (backlog 569b5922): only the transitions that END a
    // workflow phase are gated on running descendants. create_plan (a
    // Planning → Executing push) and abandon_plan (the designated
    // failed-review escape hatch) do not end a review phase — parallel work
    // (spawned reviewers/coders) must be able to push plans and escape a
    // wedged review while children run.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join(".coding").join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow.clone(), sandbox),
        crate::project::Constitution::default(),
    )
    .with_agent_id(1)
    .with_descendant_tracker(Arc::new(FixedDescendantTracker { running: true }));

    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    // create_plan must proceed even while descendants run: pushing a plan
    // (or sub-plan) is parallel work, not a phase exit.
    let tc = crate::provider::ToolCall::new(
        "c1",
        "create_plan",
        r#"{"title":"T","goal":"G","context":"Dispatch fixture context: edit src/widget.rs and verify with cargo test.","steps":["edit src/widget.rs"]}"#,
    );
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        result.success,
        "create_plan must proceed while descendants run, got: {}",
        result.output
    );
    {
        let wf = workflow.lock().await;
        assert_eq!(
            wf.state(),
            crate::app::workflow::WorkflowState::Executing,
            "create_plan must have transitioned Planning → Executing"
        );
    }

    // abandon_plan must proceed too: it is the escape hatch, and a hung
    // reviewer (a running descendant) must not block the escape.
    let tc = crate::provider::ToolCall::new("c2", "abandon_plan", "{}");
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        result.success,
        "abandon_plan must proceed while descendants run, got: {}",
        result.output
    );
    let wf = workflow.lock().await;
    assert_eq!(
        wf.state(),
        crate::app::workflow::WorkflowState::Planning,
        "abandon_plan must have popped the plan"
    );
}

#[tokio::test]
async fn dispatch_allows_nonfinal_complete_step_while_descendants_running() {
    // A non-final complete_step is a checklist tick, not a phase exit — a
    // 'spawn reviewer' step completes at spawn while the reviewer runs.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    // Seed a 2-step implementation plan directly (state: Executing).
    workflow
        .lock()
        .await
        .create_plan("T", "G", "", vec!["a".into(), "b".into()])
        .unwrap();
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow.clone(), sandbox),
        crate::project::Constitution::default(),
    )
    .with_agent_id(1)
    .with_descendant_tracker(Arc::new(FixedDescendantTracker { running: true }));

    // Step 1 of 2 — non-final: must succeed while descendants run.
    let tc = crate::provider::ToolCall::new("c1", "complete_step", r#"{"step_index":1}"#);
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        result.success,
        "non-final complete_step must proceed while descendants run, got: {}",
        result.output
    );
    let wf = workflow.lock().await;
    assert_eq!(
        wf.state(),
        crate::app::workflow::WorkflowState::Executing,
        "a non-final step must not exit Executing"
    );
    assert_eq!(
        wf.plan().map(|p| p.completed_count()),
        Some(1),
        "step 1 must be ticked"
    );
}

#[tokio::test]
async fn dispatch_blocks_final_complete_step_while_descendants_running() {
    // The FINAL complete_step exits Executing (root plan → Reviewing) —
    // parallel coders/reviewers must finish before the plan exits the
    // phase, so the call stays gated while descendants run.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("T", "G", "", vec!["a".into(), "b".into()])
            .unwrap();
        wf.complete_step(0).unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow.clone(), sandbox),
        crate::project::Constitution::default(),
    )
    .with_agent_id(1)
    .with_descendant_tracker(Arc::new(FixedDescendantTracker { running: true }));

    // Step 2 of 2 — the final step: must be refused while descendants run.
    let tc = crate::provider::ToolCall::new("c1", "complete_step", r#"{"step_index":2}"#);
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        !result.success,
        "final complete_step must be blocked while descendants run"
    );
    assert!(
        result.output.contains("still running"),
        "error should explain the gate, got: {}",
        result.output
    );

    // Whitespace-padded numeric strings are valid step_index args (the
    // tool's StepNumber::parse trims) — the gate's arg mirror must trim
    // too, or a padded FINAL step_index bypasses the gate (review L1).
    let tc = crate::provider::ToolCall::new("c2", "complete_step", r#"{"step_index":" 2 "}"#);
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        !result.success,
        "padded final complete_step must be blocked while descendants run"
    );
    assert!(
        result.output.contains("still running"),
        "error should explain the gate, got: {}",
        result.output
    );
    let wf = workflow.lock().await;
    assert_eq!(
        wf.state(),
        crate::app::workflow::WorkflowState::Executing,
        "the plan must not have exited Executing"
    );
    assert_eq!(
        wf.plan().map(|p| p.completed_count()),
        Some(1),
        "the final step must NOT be ticked by a gated call"
    );
}

#[tokio::test]
async fn dispatch_blocks_finish_while_descendants_running() {
    // finish (Reviewing → Complete) is always gated while descendants run:
    // the closing reviewer must land its report before the plan completes
    // (the non-empty-report finish gate is the second lock).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("T", "G", "", vec!["a".into(), "b".into()])
            .unwrap();
        wf.complete_step(0).unwrap();
        wf.complete_step(1).unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow.clone(), sandbox),
        crate::project::Constitution::default(),
    )
    .with_agent_id(1)
    .with_descendant_tracker(Arc::new(FixedDescendantTracker { running: true }));

    let tc = crate::provider::ToolCall::new("c1", "finish", r#"{"review_report":"x.md"}"#);
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        !result.success,
        "finish must be blocked while descendants run"
    );
    assert!(
        result.output.contains("still running"),
        "error should explain the descendant gate (not the report gate), got: {}",
        result.output
    );
    let wf = workflow.lock().await;
    assert_eq!(
        wf.state(),
        crate::app::workflow::WorkflowState::Reviewing,
        "the plan must not have completed"
    );
}

#[tokio::test]
async fn dispatch_allows_subplan_final_step_while_descendants_running() {
    // A sub-plan's FINAL step is not a phase exit: completing it pops to
    // the parent (still Executing), so it stays ungated while descendants
    // run — only the ROOT plan's completion exits Executing (review L2:
    // pin the stack.len() != 1 branch of the finality query).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let root_id = {
        let mut wf = workflow.lock().await;
        let id = wf
            .create_plan("Root", "G", "", vec!["root-a".into(), "root-b".into()])
            .unwrap();
        // Push a sub-plan on top of the root plan (create_plan while a
        // plan is active pushes onto the stack).
        wf.create_plan("Sub", "G", "", vec!["sub-a".into(), "sub-b".into()])
            .unwrap();
        wf.complete_step(0).unwrap();
        id
    };
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow.clone(), sandbox),
        crate::project::Constitution::default(),
    )
    .with_agent_id(1)
    .with_descendant_tracker(Arc::new(FixedDescendantTracker { running: true }));

    // Sub-plan step 2 of 2 — final for the SUB-plan, but completing it
    // pops to the root plan (still Executing): must succeed while
    // descendants run.
    let tc = crate::provider::ToolCall::new("c1", "complete_step", r#"{"step_index":2}"#);
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        result.success,
        "sub-plan final step must proceed while descendants run, got: {}",
        result.output
    );
    let wf = workflow.lock().await;
    assert_eq!(
        wf.state(),
        crate::app::workflow::WorkflowState::Executing,
        "popping to the parent plan stays Executing"
    );
    assert_eq!(
        wf.plan_id(),
        Some(root_id.as_str()),
        "the sub-plan must have popped; the root plan is active again"
    );
}

#[tokio::test]
async fn dispatch_allows_state_transition_when_no_descendants_running() {
    // The companion: when the tracker reports NO running descendants, the
    // state-transition gate does not fire and create_plan proceeds normally.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join(".coding").join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_agent_id(1)
    .with_descendant_tracker(Arc::new(FixedDescendantTracker { running: false }));

    let tc = crate::provider::ToolCall::new("c1", "create_plan", r#"{"title":"T","goal":"G","context":"Dispatch fixture context: edit src/widget.rs and verify with cargo test.","steps":["edit src/widget.rs"]}"#);
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        result.success,
        "create_plan must proceed when no descendants run, got: {}",
        result.output
    );
    let wf = workflow.lock().await;
    assert_eq!(wf.state(), crate::app::workflow::WorkflowState::Executing);
}

#[tokio::test]
async fn dispatch_no_tracker_allows_state_transition() {
    // When no descendant tracker is wired (tests / no IPC spawner), the gate
    // is not enforced — create_plan proceeds. This is the backward-compat
    // path for tests that build a loop directly.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join(".coding").join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow.clone(), sandbox);

    let tc = crate::provider::ToolCall::new("c1", "create_plan", r#"{"title":"T","goal":"G","context":"Dispatch fixture context: edit src/widget.rs and verify with cargo test.","steps":["edit src/widget.rs"]}"#);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(
        result.success,
        "no tracker → no gate, got: {}",
        result.output
    );
    let wf = workflow.lock().await;
    assert_eq!(wf.state(), crate::app::workflow::WorkflowState::Executing);
}

#[tokio::test]
async fn dispatch_denies_tool_outside_skill_allow_list() {
    // Skill allow-list is enforced at dispatch, not only schema visibility.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.start_skill(
            "narrow",
            "do the skill",
            crate::app::workflow::WorkflowState::Planning,
            vec!["read_files".into()],
        )
        .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let tc = crate::provider::ToolCall::new("c1", "file_write", r#"{"path":"x.txt","content":"nope"}"#);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(!result.success, "Skill allow-list must deny file_write");
    assert!(
        result.output.contains("not allowed") && result.output.contains("Skill"),
        "error should name the denial + Skill state, got: {}",
        result.output
    );
    assert!(!dir.path().join("x.txt").exists());
}

#[tokio::test]
async fn dispatch_allows_skill_end_even_when_the_allow_list_omits_it() {
    // Regression (user report 2027-01-24): the skill exits are ALWAYS
    // available mid-skill — a skill file that forgets to list skill_end must
    // never trap the agent. Pre-fix, the ToolFilter::Skill arm fell through
    // to the allow-list and dispatch denied the call ("not allowed ... Skill")
    // even though the injected skill prompt advertises skill_end as THE exit.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.start_skill(
            "narrow",
            "do the skill",
            crate::app::workflow::WorkflowState::Planning,
            // The allow-list deliberately OMITS skill_end — the defect shape.
            vec!["file_read".into()],
        )
        .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    // A minimal registry carrying ONLY the exit tool: the allow-list gate
    // (not an unknown-tool error) is what this test exercises. The shared
    // make_dispatch_fixture registry carries no skill tools.
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(
        crate::app::tool::workflow::skill::SkillEndTool::new(workflow.clone()),
    ));
    let registry = Arc::new(registry);
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow.clone(), sandbox),
        crate::project::Constitution::default(),
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    let tc = crate::provider::ToolCall::new("c1", "skill_end", "{}");
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        result.success,
        "skill_end must be allowed mid-skill even when the allow-list omits it, got: {}",
        result.output
    );
    assert!(
        result.output.contains("skill ended"),
        "the exit must actually have run, got: {}",
        result.output
    );
}

#[tokio::test]
async fn dispatch_allows_write_tool_in_executing() {
    // Executing still permits normal write tools (approval is separate; this
    // fixture uses Autonomous so the call runs without a prompt).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("t", "g", "c", vec!["step one".into()])
            .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let tc = crate::provider::ToolCall::new("c1", "file_write", r#"{"path":"ok.txt","content":"yes"}"#);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        result.success,
        "Executing must allow file_write, got: {}",
        result.output
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ok.txt")).unwrap(),
        "yes"
    );
}

/// A workflow with a single-step RESEARCH plan already active — the kind whose
/// file tools are denied by name, so only `.coding/**` artifacts pass dispatch.
async fn research_workflow(dir: &tempfile::TempDir) -> Arc<tokio::sync::Mutex<Workflow>> {
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan_with_kind(
            "Investigate",
            "G",
            "C",
            vec!["step one".into()],
            crate::app::workflow::PlanKind::Research,
            None,
        )
        .unwrap();
    }
    workflow
}

#[tokio::test]
async fn dispatch_allows_research_artifact_write() {
    // The 2027-01-11 carve-out: a research plan may write its own ARTIFACTS
    // under `.coding/**` with the file tools. Before it, the deliverable had to
    // go through `shell` (bypassing the file tools' diff preview and path
    // safety) or the plan got misfiled as `implementation`.
    let dir = tempdir().unwrap();
    let workflow = research_workflow(&dir).await;
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let tc = crate::provider::ToolCall::new(
        "c1",
        "file_write",
        r#"{"path":".coding/analysis/notes.md","content":"findings"}"#,
    );
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        result.success,
        "a research plan must be able to write its own .coding/ artifact, got: {}",
        result.output
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".coding/analysis/notes.md")).unwrap(),
        "findings"
    );
}

#[tokio::test]
async fn dispatch_denies_research_source_write() {
    // The other half of the carve-out: source is still refused, and the error
    // names the boundary so the model does not retry blindly.
    let dir = tempdir().unwrap();
    let workflow = research_workflow(&dir).await;
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let tc = crate::provider::ToolCall::new(
        "c1",
        "file_write",
        r#"{"path":"src/lib.rs","content":"// sneaky"}"#,
    );
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        !result.success,
        "a research plan must not write source: {}",
        result.output
    );
    assert!(
        result.output.contains("research plan") && result.output.contains(".coding/"),
        "the denial should name the artifact boundary, got: {}",
        result.output
    );
    assert!(!dir.path().join("src/lib.rs").exists(), "side-effect free");
}

#[tokio::test]
async fn dispatch_denies_research_traversal_write() {
    // `.coding/../src/lib.rs` FOLDS to `src/lib.rs` while the raw argument still
    // starts with `.coding/` — a naive prefix check would have granted it. The
    // lexical resolution runs before the artifact test, so it stays denied.
    let dir = tempdir().unwrap();
    let workflow = research_workflow(&dir).await;
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let tc = crate::provider::ToolCall::new(
        "c1",
        "file_write",
        r#"{"path":".coding/../src/lib.rs","content":"// sneaky"}"#,
    );
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        !result.success,
        ".coding/../src/lib.rs must not pass the artifact check: {}",
        result.output
    );
    assert!(!dir.path().join("src/lib.rs").exists(), "side-effect free");
}

#[tokio::test]
async fn dispatch_denies_research_protected_write() {
    // The protected side-car entries stay out of the allowance: the file tools
    // refuse them anyway, and the carve-out must not become a second door.
    let dir = tempdir().unwrap();
    let workflow = research_workflow(&dir).await;
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let tc = crate::provider::ToolCall::new(
        "c1",
        "file_write",
        r#"{"path":".coding/plans/stack.json","content":"{}"}"#,
    );
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        !result.success,
        "protected .coding/plans files stay read-only: {}",
        result.output
    );
    // The message must name PROTECTION as the reason: an implementation
    // sub-plan does not unlock `.coding/plans/**`, so the research-boundary
    // advice would send the model after a fix that cannot work (review LOW-4).
    assert!(
        result.output.contains("protected"),
        "the denial must name protection, not the research boundary, got: {}",
        result.output
    );
    assert!(!dir.path().join(".coding/plans/stack.json").exists());
}

#[tokio::test]
async fn dispatch_denies_research_write_through_an_escaping_link() {
    // A symlink/junction planted inside `.coding/` that points OUT of the root
    // must not be granted: the canonical resolution is refused and the lexical
    // fallback is only trusted when no link component exists (review LOW-1).
    // Asserted end-to-end — the bytes must never reach the filesystem.
    let dir = tempdir().unwrap();
    let outside = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".coding")).unwrap();
    let link = dir.path().join(".coding/link");
    if !plant_dir_link(outside.path(), &link) {
        eprintln!("SKIP: could not create a link for the escaping-link fixture");
        return;
    }
    let workflow = research_workflow(&dir).await;
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let tc = crate::provider::ToolCall::new(
        "c1",
        "file_write",
        r#"{"path":".coding/link/x.md","content":"escaped"}"#,
    );
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        !result.success,
        "a write through a link out of the root must be denied: {}",
        result.output
    );
    assert!(
        !outside.path().join("x.md").exists(),
        "the write must not follow the link out of the sandbox root"
    );
}

#[tokio::test]
async fn dispatch_allows_read_tool_on_skill_allow_list() {
    // Positive Skill case: a tool named on the allow-list still runs.
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hi").unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.start_skill(
            "narrow",
            "do the skill",
            crate::app::workflow::WorkflowState::Planning,
            vec!["file_read".into()],
        )
        .unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let (agent, fanin_tx, mut cmd_rx) = make_dispatch_fixture(workflow, sandbox);

    let tc =
        crate::provider::ToolCall::new("c1", "read_files", r#"{"path":"hello.txt"}"#);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        result.success,
        "Skill allow-list must allow read_files, got: {}",
        result.output
    );
    assert!(result.output.contains("hi"), "should return file contents");
}

#[tokio::test]
async fn dispatch_approval_request_includes_file_write_preview() {
    // Quality H5: live ApprovalRequest must carry ApprovalPreview for file
    // tools (not always preview: None). ApproveEachAction so we hit the gate.
    use crate::provider::ApprovalPreview;
    use crate::runtime::Approval;

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("t", "g", "c", vec!["step".into()]).unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::ApproveEachAction,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(8);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    // Approver task: wait for ApprovalRequest, assert preview, approve.
    let approver = tokio::spawn(async move {
        while let Some((_id, event)) = fanin_rx.recv().await {
            if let AgentEvent::ApprovalRequest {
                preview,
                responder,
                tool_name,
                ..
            } = event
            {
                assert_eq!(tool_name, "file_write");
                match preview {
                    Some(ApprovalPreview::NewFile { path, content }) => {
                        assert!(
                            path.to_string_lossy().ends_with("previewed.txt")
                                || path.file_name().and_then(|s| s.to_str())
                                    == Some("previewed.txt"),
                            "path={path:?}"
                        );
                        assert_eq!(content, "hello preview");
                    }
                    other => panic!("expected Some(NewFile), got {other:?}"),
                }
                let _ = responder.send(Approval::Approve);
                return;
            }
        }
        panic!("fan-in closed without ApprovalRequest");
    });

    let tc = crate::provider::ToolCall::new("call_preview", "file_write", r#"{"path":"previewed.txt","content":"hello preview"}"#);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let (result, _) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    approver.await.expect("approver");
    assert!(
        result.success,
        "approved write should succeed: {}",
        result.output
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("previewed.txt")).unwrap(),
        "hello preview"
    );
}

#[tokio::test]
async fn deny_all_latches_and_skips_remaining_tool_calls() {
    // Quality M1: DenyAll must stop remaining tool calls in the same turn
    // without re-prompting (and without executing them).
    use crate::runtime::Approval;

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("t", "g", "c", vec!["step".into()]).unwrap();
    }
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::ApproveEachAction,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(16);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);

    // First approval → DenyAll; second must never reach the UI.
    let approver = tokio::spawn(async move {
        let mut saw = 0u32;
        while let Some((_id, event)) = fanin_rx.recv().await {
            if let AgentEvent::ApprovalRequest { responder, .. } = event {
                saw += 1;
                assert_eq!(saw, 1, "DenyAll must suppress later approval prompts");
                let _ = responder.send(Approval::DenyAll);
            }
        }
        saw
    });

    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;
    let tc1 = crate::provider::ToolCall::new("c1", "file_write", r#"{"path":"a.txt","content":"one"}"#);
    let (r1, _) = agent
        .execute_tool_call(
            &tc1,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(!r1.success, "first call denied by DenyAll");
    assert!(deny_all_latched, "latch must be set after DenyAll");
    assert!(
        r1.output.contains("denied all"),
        "error should mention deny-all, got: {}",
        r1.output
    );

    let tc2 = crate::provider::ToolCall::new("c2", "file_write", r#"{"path":"b.txt","content":"two"}"#);
    let (r2, _) = agent
        .execute_tool_call(
            &tc2,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;
    assert!(!r2.success, "latched call must be skipped");
    assert!(
        r2.output.contains("skipped") || r2.output.contains("denied all"),
        "skipped error text, got: {}",
        r2.output
    );
    assert!(!dir.path().join("a.txt").exists());
    assert!(!dir.path().join("b.txt").exists());

    drop(fanin_tx);
    let saw = approver.await.expect("approver");
    assert_eq!(saw, 1, "only one ApprovalRequest should have been emitted");
}

#[test]
fn user_denial_output_helper_matches_dispatch_messages() {
    // Keep in sync with dispatch Denied / DeniedAll / skip / interrupt strings
    // so MAX_RETRIES does not count deliberate denials (review H1).
    assert!(crate::agent::turn_denial_for_test(
        "user denied the file_write call"
    ));
    assert!(crate::agent::turn_denial_for_test(
        "user denied all remaining actions (file_write call denied)"
    ));
    assert!(crate::agent::turn_denial_for_test(
        "user denied all remaining actions (file_write call skipped)"
    ));
    assert!(crate::agent::turn_denial_for_test(
        "interrupted while awaiting approval"
    ));
    assert!(!crate::agent::turn_denial_for_test(
        "path validation failed"
    ));
    assert!(!crate::agent::turn_denial_for_test("unknown tool 'x'"));
}

#[tokio::test]
async fn mid_turn_steer_soft_stops_and_carries_pending_steer() {
    // Steer fix: a steer arriving mid-stream must soft-stop the turn at the
    // next break point (keeping partial output) and carry the steer text as
    // `TurnOutcome.pending_steer` — NOT inject it as a System message. The
    // follow-up turn (driven by AgentTask) then runs the steer as a user
    // message. This test verifies the turn-driver half: the outcome carries
    // the steer + the partial text is kept.
    use crate::runtime::AgentCommand;
    use tokio::sync::Notify;

    /// A provider that yields one text chunk, then blocks on a Notify until the
    /// test signals it (so a steer can arrive mid-stream), then yields a Finish.
    /// On the SECOND call (the follow-up turn) it returns a plain stop.
    struct PausingProvider {
        gate: Arc<Notify>,
        second_call: StdMutex<bool>,
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for PausingProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            use futures::StreamExt;
            let is_second = {
                let mut g = self.second_call.lock().unwrap();
                let was = *g;
                *g = true;
                was
            };
            if is_second {
                // Follow-up turn — just stop.
                return Ok(Box::pin(futures::stream::iter(vec![LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }])));
            }
            // First turn: yield a chunk, then pause until the test signals.
            let gate = self.gate.clone();
            let stream = futures::stream::iter(vec![LlmEvent::TextDelta {
                text: "partial".into(),
            }])
            .chain(futures::stream::once(async move {
                gate.notified().await;
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }
            }));
            Ok(Box::pin(stream))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let gate = Arc::new(Notify::new());
    let provider: Arc<dyn LlmClient> = Arc::new(PausingProvider {
        gate: gate.clone(),
        second_call: StdMutex::new(false),
        caps: Capabilities::openai(),
    });
    let agent = Arc::new(AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello")];

    // Drive the turn in a task so we can send the steer mid-stream.
    let agent_clone = Arc::clone(&agent);
    let turn_handle = tokio::spawn(async move {
        agent_clone
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap()
    });

    // Give the stream a moment to emit the "partial" chunk + reach the pause.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    // Send a steer mid-stream (while the stream is paused on the Notify).
    cmd_tx
        .send(AgentCommand::Suggestion("do this instead".into()))
        .await
        .unwrap();
    // Give the select! a moment to process the steer (set soft_stop).
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    // Release the pause so the stream can finish — the soft-stop fires at the
    // next break point (the stream completing).
    gate.notify_one();

    let outcome = turn_handle.await.unwrap();
    // The steer is carried as stop_reason (not injected as a System message).
    assert_eq!(
        outcome.stop_reason,
        Some(crate::agent::StopReason::Steer(vec![
            "do this instead".into()
        ])),
        "mid-turn steer must be carried as stop_reason"
    );
    // Partial output is kept (unlike a hard Interrupt).
    assert_eq!(outcome.text, "partial");
}

#[tokio::test]
async fn mid_stream_steer_drains_the_announced_tool_call() {
    // 2026-12-30 bug (interrupted turns silently drop in-flight tool calls):
    // a steer arriving mid-stream used to end the turn at the post-stream
    // stop block BEFORE the tool loop — the call the model just announced
    // never executed and got only a UI-only synthetic "interrupted: not run"
    // result, while the same steer arriving a moment later (after stream-end)
    // let the batch run. Sub-second timing decided whether calls executed at
    // all. Now a bare Steer falls through to the tool loop: the announced
    // call DRAINS (executes with a real result recorded in history) and the
    // steer drives the follow-up turn afterwards.
    use crate::runtime::AgentCommand;
    use tokio::sync::Notify;

    /// A provider that yields a tool-call start (args delta), then blocks on a
    /// Notify until the test signals it (so a steer can arrive mid-stream),
    /// then yields a Finish.
    struct SteerPausingProvider {
        gate: Arc<Notify>,
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for SteerPausingProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            use futures::StreamExt;
            let gate = self.gate.clone();
            let stream = futures::stream::iter(vec![
                LlmEvent::ToolCallStart {
                    index: 0,
                    id: "call_rf".into(),
                    name: "read_files".into(),
                },
                LlmEvent::ToolCallArgumentDelta {
                    index: 0,
                    fragment: "{\"files\": []}".into(),
                },
            ])
            .chain(futures::stream::once(async move {
                gate.notified().await;
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }
            }));
            Ok(Box::pin(stream))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let gate = Arc::new(Notify::new());
    let provider: Arc<dyn LlmClient> = Arc::new(SteerPausingProvider {
        gate: gate.clone(),
        caps: Capabilities::openai(),
    });
    let agent = Arc::new(AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let turn_tx = fanin_tx.clone();
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello")];

    // Collect every fan-in event in the background (until all senders drop).
    let collect_handle = tokio::spawn(async move {
        let mut events: Vec<AgentEvent> = Vec::new();
        while let Some((_id, event)) = fanin_rx.recv().await {
            events.push(event);
        }
        events
    });

    // Drive the turn in a task so we can send the steer mid-stream. The task
    // hands the messages back too so the assertions below can check history.
    let agent_clone = Arc::clone(&agent);
    let turn_handle = tokio::spawn(async move {
        let outcome = agent_clone
            .run_turn(&mut messages, &turn_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap();
        (outcome, messages)
    });

    // Give the stream a moment to emit the tool-call start + reach the pause.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    // Send a steer mid-stream (while the stream is paused on the Notify).
    cmd_tx
        .send(AgentCommand::Suggestion("do this instead".into()))
        .await
        .unwrap();
    // Give the select! a moment to fold the steer into stop_reason.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    // Release the pause — the soft-stop fires at the stream break point.
    gate.notify_one();

    let (outcome, messages) = turn_handle.await.unwrap();
    // The steer is still carried as stop_reason (existing soft-stop contract).
    assert_eq!(
        outcome.stop_reason,
        Some(crate::agent::StopReason::Steer(vec![
            "do this instead".into()
        ])),
        "mid-stream steer must still be carried as stop_reason"
    );

    // Drop our sender so the collector task ends and hands back the events.
    drop(fanin_tx);
    let events = collect_handle.await.unwrap();

    // The announced call reached the UI…
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolCallStart { id, .. } if id == "call_rf")),
        "ToolCallStart for call_rf must reach the fan-in"
    );
    // …and DRAINED: the tool loop executed it, so its ToolResult is the real
    // execution outcome — never the synthetic "interrupted: not run" marker
    // (that marker now only appears on HARD stops, which end the turn before
    // the batch runs).
    let result_pos = events.iter().position(|e| {
        matches!(
            e,
            AgentEvent::ToolResult { tool_call_id, result }
                if tool_call_id == "call_rf"
                    && !result.output.contains("interrupted: not run")
        )
    });
    let finished_pos = events
        .iter()
        .position(|e| matches!(e, AgentEvent::Finished { .. }));
    assert!(
        result_pos.is_some(),
        "the announced call must drain (execute) and get its real ToolResult"
    );
    if let (Some(rp), Some(fp)) = (result_pos, finished_pos) {
        assert!(
            rp < fp,
            "the real ToolResult must be emitted before Finished"
        );
    }

    // The context reflects what actually ran: a real tool_result message for
    // the drained call follows the assistant turn in history.
    assert!(
        messages
            .iter()
            .any(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_rf")),
        "the drained call must be recorded as a tool_result message in history"
    );
}

#[tokio::test]
async fn mid_stream_steer_drains_a_multi_call_batch() {
    // The instance-2/5 shape of the 2026-12-30 bug: a steer arriving
    // mid-stream over a MULTI-call batch used to silently cancel the whole
    // batch — no results, nothing in history. A steer must drain EVERY call
    // in the batch: each executes with a real result in both the UI and
    // history, and the steer still drives the follow-up turn.
    use crate::runtime::AgentCommand;
    use tokio::sync::Notify;

    /// Streams a two-call batch, then blocks on a Notify until the test
    /// signals it (so a steer can arrive mid-stream), then yields a Finish.
    struct TwoCallPausingProvider {
        gate: Arc<Notify>,
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for TwoCallPausingProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            use futures::StreamExt;
            let gate = self.gate.clone();
            let stream = futures::stream::iter(vec![
                LlmEvent::ToolCallStart {
                    index: 0,
                    id: "call_a".into(),
                    name: "read_files".into(),
                },
                LlmEvent::ToolCallArgumentDelta {
                    index: 0,
                    fragment: "{\"files\": []}".into(),
                },
                LlmEvent::ToolCallStart {
                    index: 1,
                    id: "call_b".into(),
                    name: "read_files".into(),
                },
                LlmEvent::ToolCallArgumentDelta {
                    index: 1,
                    fragment: "{\"files\": []}".into(),
                },
            ])
            .chain(futures::stream::once(async move {
                gate.notified().await;
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }
            }));
            Ok(Box::pin(stream))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let gate = Arc::new(Notify::new());
    let provider: Arc<dyn LlmClient> = Arc::new(TwoCallPausingProvider {
        gate: gate.clone(),
        caps: Capabilities::openai(),
    });
    let agent = Arc::new(AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let turn_tx = fanin_tx.clone();
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello")];

    let collect_handle = tokio::spawn(async move {
        let mut events: Vec<AgentEvent> = Vec::new();
        while let Some((_id, event)) = fanin_rx.recv().await {
            events.push(event);
        }
        events
    });

    let agent_clone = Arc::clone(&agent);
    let turn_handle = tokio::spawn(async move {
        let outcome = agent_clone
            .run_turn(&mut messages, &turn_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap();
        (outcome, messages)
    });

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    cmd_tx
        .send(AgentCommand::Suggestion("do this instead".into()))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    gate.notify_one();

    let (outcome, messages) = turn_handle.await.unwrap();
    assert_eq!(
        outcome.stop_reason,
        Some(crate::agent::StopReason::Steer(vec![
            "do this instead".into()
        ])),
        "mid-stream steer must still be carried as stop_reason"
    );

    drop(fanin_tx);
    let events = collect_handle.await.unwrap();

    // BOTH calls drained: each got a real (non-synthetic) ToolResult and a
    // tool_result message in history.
    for call_id in ["call_a", "call_b"] {
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ToolResult { tool_call_id, result }
                    if tool_call_id == call_id
                        && !result.output.contains("interrupted: not run")
            )),
            "{call_id} must drain (execute) with a real ToolResult"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some(call_id)),
            "{call_id} must be recorded as a tool_result message in history"
        );
    }
}

#[tokio::test]
async fn mid_stream_interrupt_still_stops_before_the_batch() {
    // The hard-stop counterpart: an Interrupt (Stop button) arriving
    // mid-stream over an announced tool call must still end the turn BEFORE
    // the batch runs — the call does NOT execute and gets the synthetic
    // "interrupted: not run" result. (Plan edfff8d9 step 4 additionally
    // records the cancelled calls in history; this test pins the
    // no-execution contract.)
    use crate::runtime::AgentCommand;
    use tokio::sync::Notify;

    /// Same shape as the steer provider: one announced call, a mid-stream
    /// pause, then Finish.
    struct InterruptPausingProvider {
        gate: Arc<Notify>,
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for InterruptPausingProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            use futures::StreamExt;
            let gate = self.gate.clone();
            let stream = futures::stream::iter(vec![
                LlmEvent::ToolCallStart {
                    index: 0,
                    id: "call_rf".into(),
                    name: "read_files".into(),
                },
                LlmEvent::ToolCallArgumentDelta {
                    index: 0,
                    fragment: "{\"files\": []}".into(),
                },
            ])
            .chain(futures::stream::once(async move {
                gate.notified().await;
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }
            }));
            Ok(Box::pin(stream))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let gate = Arc::new(Notify::new());
    let provider: Arc<dyn LlmClient> = Arc::new(InterruptPausingProvider {
        gate: gate.clone(),
        caps: Capabilities::openai(),
    });
    let agent = Arc::new(AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let turn_tx = fanin_tx.clone();
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello")];

    let collect_handle = tokio::spawn(async move {
        let mut events: Vec<AgentEvent> = Vec::new();
        while let Some((_id, event)) = fanin_rx.recv().await {
            events.push(event);
        }
        events
    });

    let agent_clone = Arc::clone(&agent);
    let turn_handle = tokio::spawn(async move {
        let outcome = agent_clone
            .run_turn(&mut messages, &turn_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap();
        (outcome, messages)
    });

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    cmd_tx.send(AgentCommand::Interrupt).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    gate.notify_one();

    let (outcome, messages) = turn_handle.await.unwrap();
    assert_eq!(
        outcome.stop_reason,
        Some(crate::agent::StopReason::Interrupt),
        "mid-stream Interrupt must be carried as stop_reason"
    );

    drop(fanin_tx);
    let events = collect_handle.await.unwrap();

    // The call did NOT execute: its only ToolResult is the synthetic
    // "interrupted: not run" marker, emitted before Finished.
    let result_pos = events.iter().position(|e| {
        matches!(
            e,
            AgentEvent::ToolResult { tool_call_id, result }
                if tool_call_id == "call_rf"
                    && result.output.contains("interrupted: not run")
        )
    });
    let finished_pos = events
        .iter()
        .position(|e| matches!(e, AgentEvent::Finished { .. }));
    assert!(
        result_pos.is_some(),
        "the interrupted call must get the synthetic not-run ToolResult"
    );
    if let (Some(rp), Some(fp)) = (result_pos, finished_pos) {
        assert!(rp < fp, "the synthetic ToolResult must precede Finished");
    }

    // (step 4) The cancelled call is recorded in HISTORY: the assistant turn
    // carries the tool_call and exactly one "interrupted: not run" tool_result
    // message follows it — the model's next turn sees what it announced and
    // that it did not run (the every-call-has-a-result invariant).
    assert!(
        messages.iter().any(|m| {
            m.role == Role::Assistant && m.tool_calls.iter().any(|tc| tc.id == "call_rf")
        }),
        "the cancelled call must be recorded on the assistant turn in history"
    );
    let results: Vec<_> = messages
        .iter()
        .filter(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_rf"))
        .collect();
    assert_eq!(
        results.len(),
        1,
        "exactly one tool_result message per tool_call id (every-call-has-a-result invariant)"
    );
}

#[tokio::test]
async fn mid_stream_interrupt_sanitizes_truncated_args_in_history() {
    // The raw-echo hazard (audit finding D): a stream cut MID-ARGUMENTS
    // leaves the accumulated call with invalid JSON args. Recording those
    // verbatim in history would resend the malformed arguments on the next
    // request (gateway 400 "Unterminated string"). The hard-stop record must
    // sanitize them to an empty JSON object (same rule as the bad-JSON path)
    // and drop the raw echo, while the every-call-has-a-result invariant
    // still holds.
    use crate::runtime::AgentCommand;
    use tokio::sync::Notify;

    /// Streams a call whose argument JSON is cut mid-object, then blocks on
    /// a Notify until the test signals it, then yields a Finish.
    struct TruncatedArgsPausingProvider {
        gate: Arc<Notify>,
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for TruncatedArgsPausingProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            use futures::StreamExt;
            let gate = self.gate.clone();
            let stream = futures::stream::iter(vec![
                LlmEvent::ToolCallStart {
                    index: 0,
                    id: "call_cut".into(),
                    name: "read_files".into(),
                },
                LlmEvent::ToolCallArgumentDelta {
                    index: 0,
                    fragment: "{\"files\": ".into(),
                },
            ])
            .chain(futures::stream::once(async move {
                gate.notified().await;
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }
            }));
            Ok(Box::pin(stream))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let gate = Arc::new(Notify::new());
    let provider: Arc<dyn LlmClient> = Arc::new(TruncatedArgsPausingProvider {
        gate: gate.clone(),
        caps: Capabilities::openai(),
    });
    let agent = Arc::new(AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let turn_tx = fanin_tx.clone();
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello")];

    let collect_handle = tokio::spawn(async move {
        let mut events: Vec<AgentEvent> = Vec::new();
        while let Some((_id, event)) = fanin_rx.recv().await {
            events.push(event);
        }
        events
    });

    let agent_clone = Arc::clone(&agent);
    let turn_handle = tokio::spawn(async move {
        let outcome = agent_clone
            .run_turn(&mut messages, &turn_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap();
        (outcome, messages)
    });

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    cmd_tx.send(AgentCommand::Interrupt).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    gate.notify_one();

    let (outcome, messages) = turn_handle.await.unwrap();
    assert_eq!(
        outcome.stop_reason,
        Some(crate::agent::StopReason::Interrupt),
        "mid-stream Interrupt must be carried as stop_reason"
    );

    drop(fanin_tx);
    let _ = collect_handle.await.unwrap();

    // The truncated call is recorded with SANITIZED arguments.
    let assistant = messages
        .iter()
        .find(|m| m.role == Role::Assistant && m.tool_calls.iter().any(|tc| tc.id == "call_cut"))
        .expect("the cut call must be recorded on the assistant turn");
    let recorded = assistant
        .tool_calls
        .iter()
        .find(|tc| tc.id == "call_cut")
        .unwrap();
    assert_eq!(
        recorded.arguments, "{}",
        "truncated arguments must be sanitized to an empty JSON object in history"
    );
    // …and the every-call-has-a-result invariant holds for it too.
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_cut"))
            .count(),
        1,
        "exactly one tool_result message for the cut call"
    );
}

#[tokio::test]
async fn run_turn_records_cancelled_request_stats() {
    // D1: a user interrupt that drops a live stream mid-flight must record
    // a request_stats row with outcome='cancelled' (the provider billed the
    // tokens generated so far — aborted requests stay countable in the
    // latency/token aggregates; cached_tokens is NULL — no usage was
    // reported).
    use crate::runtime::AgentCommand;
    use tokio::sync::Notify;

    /// Streams one TextDelta, then blocks on a Notify until the test
    /// signals it, then yields a Finish.
    struct PausingAfterTextProvider {
        gate: Arc<Notify>,
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for PausingAfterTextProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            use futures::StreamExt;
            let gate = self.gate.clone();
            let stream = futures::stream::iter(vec![LlmEvent::TextDelta {
                text: "partial".into(),
            }])
            .chain(futures::stream::once(async move {
                gate.notified().await;
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }
            }));
            Ok(Box::pin(stream))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());

    let gate = Arc::new(Notify::new());
    let provider: Arc<dyn LlmClient> = Arc::new(PausingAfterTextProvider {
        gate: gate.clone(),
        caps: Capabilities::openai(),
    });
    let agent = Arc::new(AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let turn_tx = fanin_tx.clone();
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let session = store.start_session("test").await.unwrap();
    let sid = session.id.clone();
    let sid_for_turn = sid.clone();
    let mut messages = vec![Message::user_text("hello")];

    let agent_clone = Arc::clone(&agent);
    let turn_handle = tokio::spawn(async move {
        agent_clone
            .run_turn(&mut messages, &turn_tx, 1, &mut cmd_rx, Some(&sid_for_turn))
            .await
            .unwrap()
    });

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    cmd_tx.send(AgentCommand::Interrupt).await.unwrap();
    let outcome = turn_handle.await.unwrap();
    assert_eq!(
        outcome.stop_reason,
        Some(crate::agent::StopReason::Interrupt),
        "mid-stream Interrupt must be carried as stop_reason"
    );
    gate.notify_one();

    // The stats recording is fire-and-forget (spawned). Give it a moment.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let rows = store.request_stats_rows(&sid).await.unwrap();
    assert_eq!(rows.len(), 1, "exactly one cancelled row");
    let row = &rows[0];
    assert_eq!(row.outcome.as_deref(), Some("cancelled"));
    assert_eq!(row.cached_tokens, None, "cached_tokens is NULL — no usage");
    assert_eq!(row.completion_tokens, 0);
    assert!(row.prompt_tokens > 0, "our estimate is recorded");
    assert_eq!(row.purpose, None);
}

#[tokio::test]
async fn run_turn_usage_then_interrupt_records_no_cancelled_row() {
    // D1: a stream that reported Usage before the user interrupted already
    // recorded its success row — the usage_recorded guard must not
    // double-record a cancelled row for the same request.
    use crate::runtime::AgentCommand;
    use tokio::sync::Notify;

    struct UsageThenPauseProvider {
        gate: Arc<Notify>,
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for UsageThenPauseProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            use futures::StreamExt;
            let gate = self.gate.clone();
            let stream = futures::stream::iter(vec![LlmEvent::Usage {
                prompt_tokens: 700,
                completion_tokens: 30,
                reasoning_tokens: 0,
                cached_tokens: 0,
                ttft_ms: Some(80),
                generation_ms: Some(300),
            }])
            .chain(futures::stream::once(async move {
                gate.notified().await;
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }
            }));
            Ok(Box::pin(stream))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());

    let gate = Arc::new(Notify::new());
    let provider: Arc<dyn LlmClient> = Arc::new(UsageThenPauseProvider {
        gate: gate.clone(),
        caps: Capabilities::openai(),
    });
    let agent = Arc::new(AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let turn_tx = fanin_tx.clone();
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let session = store.start_session("test").await.unwrap();
    let sid = session.id.clone();
    let sid_for_turn = sid.clone();
    let mut messages = vec![Message::user_text("hello")];

    let agent_clone = Arc::clone(&agent);
    let turn_handle = tokio::spawn(async move {
        agent_clone
            .run_turn(&mut messages, &turn_tx, 1, &mut cmd_rx, Some(&sid_for_turn))
            .await
            .unwrap()
    });

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    cmd_tx.send(AgentCommand::Interrupt).await.unwrap();
    let _outcome = turn_handle.await.unwrap();
    gate.notify_one();

    // The stats recording is fire-and-forget (spawned). Give it a moment.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let rows = store.request_stats_rows(&sid).await.unwrap();
    assert_eq!(
        rows.len(),
        1,
        "the success row only — no cancelled double-record"
    );
    assert_eq!(rows[0].outcome, None);
    assert_eq!(rows[0].prompt_tokens, 700);
    assert_eq!(rows[0].completion_tokens, 30);
}

/// A tool that sleeps for a configurable duration then succeeds — drives the
/// grace-window drain tests (a fast bookkeeping-style call completes within
/// the window; a slow call is cancelled after it). Agent category + AutoRun
/// safety passes the workflow ToolFilter in every state (the Workflow arm is
/// name-allow-listed per state, which a generic test tool cannot satisfy).
struct SleepTool {
    ms: u64,
}

#[async_trait]
impl crate::tool::Tool for SleepTool {
    fn name(&self) -> &str {
        "sleep_ms"
    }
    fn category(&self) -> crate::tool::ToolCategory {
        crate::tool::ToolCategory::Agent
    }
    fn schema(&self) -> crate::provider::ToolSchema {
        crate::provider::ToolSchema::new(
            "sleep_ms",
            "sleep then succeed",
            serde_json::json!({"type": "object", "properties": {}}),
        )
    }
    fn safety(&self) -> crate::tool::SafetyLevel {
        crate::tool::SafetyLevel::AutoRun
    }
    async fn execute(&self, _args: serde_json::Value) -> crate::tool::ToolResult {
        tokio::time::sleep(std::time::Duration::from_millis(self.ms)).await;
        crate::tool::ToolResult::success("slept")
    }
}

#[tokio::test]
async fn interrupt_mid_execution_drains_a_fast_tool_with_its_real_result() {
    // 2026-12-30 bug (root cause C): an Interrupt arriving mid-execution used
    // to DROP the tool future immediately — a fast bookkeeping mutation
    // (backlog_add, complete_step, memory_write) could end half-applied or
    // unapplied with only a synthetic "interrupted during execution" error.
    // Now the in-flight call is granted a bounded grace window
    // (DRAIN_GRACE_MS): a fast call completes with its REAL result (the turn
    // still stops — the stop signal is set).
    use crate::runtime::AgentCommand;

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SleepTool { ms: 100 }));
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(StdMutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox),
        crate::project::Constitution::default(),
    );

    let tc = crate::provider::ToolCall::new("call_sleep", "sleep_ms", "{}");
    let (fanin_tx, _fanin_rx) = mpsc::channel(16);
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    // The Interrupt is queued BEFORE dispatch polls the channel — the tool is
    // still sleeping when the grace window opens.
    cmd_tx.send(AgentCommand::Interrupt).await.unwrap();
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    let (result, buffered) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        result.success && result.output.contains("slept"),
        "a fast tool must drain to completion with its real result, got: {}",
        result.output
    );
    assert_eq!(
        stop_signal,
        Some(crate::agent::StopReason::Interrupt),
        "the stop signal must still be set — the turn stops after the drained call"
    );
    assert!(buffered.is_empty(), "no commands were buffered");
}

#[tokio::test]
async fn interrupt_mid_execution_cancels_a_slow_tool_after_the_grace_window() {
    // The other half of the grace-window drain: a call that blows the window
    // (here 10s >> DRAIN_GRACE_MS) is dropped and gets the explicit
    // "interrupted during execution" result — Stop still stops promptly
    // (this test takes ~DRAIN_GRACE_MS, the window itself).
    use crate::runtime::AgentCommand;

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SleepTool { ms: 10_000 }));
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(StdMutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox),
        crate::project::Constitution::default(),
    );

    let tc = crate::provider::ToolCall::new("call_slow", "sleep_ms", "{}");
    let (fanin_tx, _fanin_rx) = mpsc::channel(16);
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    cmd_tx.send(AgentCommand::Interrupt).await.unwrap();
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    let (result, _buffered) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        !result.success && result.output.contains("interrupted during execution"),
        "a slow tool must be cancelled with the explicit interrupted result, got: {}",
        result.output
    );
    assert_eq!(
        stop_signal,
        Some(crate::agent::StopReason::Interrupt),
        "the stop signal must be set — the turn stops after the cancelled call"
    );
}

#[tokio::test]
async fn commands_arriving_during_the_grace_window_are_not_lost() {
    // While the grace window drains a fast call, a steer arriving on the
    // command channel must NOT be dropped: it stays queued in cmd_rx for the
    // next fold point — the batch loop's between-call drain, or (after the
    // turn ends) the run loop's pre-inject drain, whose fold now PROMOTES a
    // steer into Some(Interrupt) to InterruptWithSteers (2026-12-30 review
    // finding 1) so it drives the follow-up turn. This test pins the
    // dispatch-level half of that contract (the steer is still queued when
    // dispatch returns); the fold promotion and the end-to-end merge are
    // pinned by fold_suggestion_into_interrupt_promotes_to_interrupt_with_steers
    // and interrupt_with_buffered_steer_carries_the_steer.
    use crate::runtime::AgentCommand;

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SleepTool { ms: 100 }));
    let provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(StdMutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox),
        crate::project::Constitution::default(),
    );

    let tc = crate::provider::ToolCall::new("call_sleep", "sleep_ms", "{}");
    let (fanin_tx, _fanin_rx) = mpsc::channel(16);
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    cmd_tx.send(AgentCommand::Interrupt).await.unwrap();
    cmd_tx
        .send(AgentCommand::Suggestion("steer text".into()))
        .await
        .unwrap();
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    let (result, buffered) = agent
        .execute_tool_call(
            &tc,
            &fanin_tx,
            1,
            &mut cmd_rx,
            &mut deny_all_latched,
            &mut stop_signal,
        )
        .await;

    assert!(
        result.success && result.output.contains("slept"),
        "the fast tool drained with its real result, got: {}",
        result.output
    );
    assert!(
        buffered.is_empty(),
        "the drain path does not buffer — the steer stays queued in the channel"
    );
    // The steer is still in the channel for the next safe point.
    let queued = cmd_rx
        .try_recv()
        .expect("the steer sent during the grace window must still be queued");
    assert!(
        matches!(queued, AgentCommand::Suggestion(text) if text.text == "steer text"),
        "the steer arriving during the grace window must not be lost"
    );
}

#[tokio::test]
async fn interrupt_with_buffered_steer_carries_the_steer() {
    // The end-to-end grace-window seam (2026-12-30 review finding 1, plan
    // edfff8d9): the user presses Stop while a tool call executes, then
    // types a follow-up BEFORE the turn ends. The steer is buffered during
    // execution, the Interrupt opens the grace window, the fast tool
    // completes with its real result — and the merge must carry BOTH: the
    // stop (Interrupt) and the steer (InterruptWithSteers), so the user's
    // message drives the follow-up turn instead of vanishing. (Before the
    // fix the buffered re-injection was skipped under hard_stop and the
    // fold's `_ => {}` arm discarded the steer.)
    use crate::runtime::AgentCommand;

    /// Streams one sleep_ms call, then Finish (no pause — the timing comes
    /// from the tool's own sleep).
    struct SleepCallProvider {
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for SleepCallProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            let stream = futures::stream::iter(vec![
                LlmEvent::ToolCallStart {
                    index: 0,
                    id: "call_sleep".into(),
                    name: "sleep_ms".into(),
                },
                LlmEvent::ToolCallArgumentDelta {
                    index: 0,
                    fragment: "{}".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ]);
            Ok(Box::pin(stream))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SleepTool { ms: 300 }));
    let provider: Arc<dyn LlmClient> = Arc::new(SleepCallProvider {
        caps: Capabilities::openai(),
    });
    let agent = Arc::new(AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox),
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let turn_tx = fanin_tx.clone();
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello")];

    let collect_handle = tokio::spawn(async move {
        let mut events: Vec<AgentEvent> = Vec::new();
        while let Some((_id, event)) = fanin_rx.recv().await {
            events.push(event);
        }
        events
    });

    let agent_clone = Arc::clone(&agent);
    let turn_handle = tokio::spawn(async move {
        let outcome = agent_clone
            .run_turn(&mut messages, &turn_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap();
        (outcome, messages)
    });

    // Both commands land WHILE the tool is executing (300ms sleep): the
    // steer is buffered by dispatch's steer arm; the Interrupt opens the
    // grace window.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    cmd_tx
        .send(AgentCommand::Suggestion("actually do X instead".into()))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    cmd_tx.send(AgentCommand::Interrupt).await.unwrap();

    let (outcome, messages) = turn_handle.await.unwrap();
    assert_eq!(
        outcome.stop_reason,
        Some(crate::agent::StopReason::InterruptWithSteers(vec![
            "actually do X instead".into()
        ])),
        "the stop AND the steer must both survive the merge"
    );

    drop(fanin_tx);
    let events = collect_handle.await.unwrap();

    // The fast tool drained with its real result (not the synthetic
    // interrupted marker).
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolResult { tool_call_id, result }
                if tool_call_id == "call_sleep"
                    && result.success
                    && result.output.contains("slept")
        )),
        "the fast tool must drain with its real result"
    );
    // …and the context records it.
    assert!(
        messages
            .iter()
            .any(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_sleep")),
        "the drained call must be recorded as a tool_result message in history"
    );
}

#[tokio::test]
async fn bad_json_tool_call_emits_tool_result_event() {
    // Backlog 63cbc20f (second orphaning path): the bad-JSON retry branch
    // pushes Role::Tool error messages into history but emitted NO ToolResult
    // events — the card the model already announced stays "running" while the
    // turn continues (it only ends later, so even a Finished-sweep can't
    // rescue it). The branch must emit a per-call ToolResult so the card ends.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // First response: a tool call whose arguments are truncated JSON (hit the
    // token limit mid-argument) with finish_reason Length. The MockProvider's
    // empty queue then serves a bare Finish (ending the retried turn).
    let provider: Arc<dyn LlmClient> = Arc::new(MockProvider::single(vec![
        LlmEvent::ToolCallStart {
            index: 0,
            id: "call_bj".into(),
            name: "file_write".into(),
        },
        LlmEvent::ToolCallArgumentDelta {
            index: 0,
            fragment: "{\"path\": \"a".into(),
        },
        LlmEvent::Finish {
            reason: FinishReason::Length,
        },
    ]));
    let agent = Arc::new(AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("write a file")];

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    // The turn retried once (bad JSON), then ended on the clean second pass.
    assert_eq!(outcome.finish_reason, FinishReason::Stop);

    // Drain every emitted event and find the call's terminal result.
    let mut saw_tool_result = false;
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::ToolResult {
            tool_call_id,
            result,
        } = event
        {
            if tool_call_id == "call_bj" {
                saw_tool_result = true;
                assert!(!result.success, "the bad-JSON result must be a failure");
                assert!(
                    result.output.contains("malformed") || result.output.contains("truncated"),
                    "the result must say the args were malformed/truncated, got: {}",
                    result.output
                );
            }
        }
    }
    assert!(
        saw_tool_result,
        "a bad-JSON tool call must still emit a ToolResult event (stuck-card bug)"
    );
}

#[tokio::test]
async fn ask_user_two_questions_round_trip() {
    // The two-questions example: an agent asks Q1 (3 options), the user
    // answers by clicking an option, then asks Q2, the user answers freeform.
    // Asserts both answers reach the agent (as the ToolResult) — one question
    // at a time (the turn blocks on each oneshot).
    use crate::app::tool::workflow::ask_user::AskUserTool;
    use crate::tool::ToolRegistry;

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    // Registry with ask_user registered (so dispatch finds it).
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(AskUserTool::new()));
    let provider: Arc<dyn LlmClient> = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = Arc::new(AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: Arc::new(registry),
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (cmd_tx1, mut cmd_rx1) = mpsc::channel(8);

    // ── Q1: "Pick a skill to master" with 3 options ──────────────────────
    let tc1 = crate::provider::ToolCall::new(
        "call_q1",
        "ask_user",
        serde_json::json!({
            "question": "Pick a skill to master",
            "options": [
                {"label": "Music"},
                {"label": "Languages"},
                {"label": "Cooking"}
            ]
        })
        .to_string(),
    );
    // Drive the ask_user call in a task (it blocks on the oneshot).
    let agent_clone: Arc<AgentLoop> = Arc::clone(&agent);
    let fanin_tx_clone = fanin_tx.clone();
    let q1_handle = tokio::spawn(async move {
        let mut deny_all_latched = false;
        let mut stop_signal: Option<super::StopReason> = None;
        agent_clone
            .execute_tool_call(
                &tc1,
                &fanin_tx_clone,
                1,
                &mut cmd_rx1,
                &mut deny_all_latched,
                &mut stop_signal,
            )
            .await
    });
    // Receive the UserQuestion event + answer it (click option 1 = "Languages").
    let (q1_id, q1_options, q1_responder) = recv_question(&mut fanin_rx).await;
    assert_eq!(q1_options.len(), 3);
    assert_eq!(q1_options[0].label, "Music");
    // Resolve Q1 with Choice(1).
    q1_responder
        .send(crate::runtime::UserAnswer::Choice { index: 1 })
        .unwrap();
    let (result1, _) = q1_handle.await.unwrap();
    assert!(result1.success, "Q1 should succeed");
    assert_eq!(result1.output, "Languages", "Q1 answer is the chosen label");
    let _ = q1_id;
    let _ = cmd_tx1; // keep the sender alive so the channel isn't closed early

    // ── Q2: "Favorite color?" — answered freeform ────────────────────────
    let (cmd_tx2, mut cmd_rx2) = mpsc::channel(8);
    let tc2 = crate::provider::ToolCall::new(
        "call_q2",
        "ask_user",
        serde_json::json!({
            "question": "Favorite color?",
            "options": [{"label": "Blue"}, {"label": "Green"}, {"label": "Red"}]
        })
        .to_string(),
    );
    let agent_clone: Arc<AgentLoop> = Arc::clone(&agent);
    let fanin_tx_clone = fanin_tx.clone();
    let q2_handle = tokio::spawn(async move {
        let mut deny_all_latched = false;
        let mut stop_signal: Option<super::StopReason> = None;
        agent_clone
            .execute_tool_call(
                &tc2,
                &fanin_tx_clone,
                1,
                &mut cmd_rx2,
                &mut deny_all_latched,
                &mut stop_signal,
            )
            .await
    });
    let (q2_id, q2_options, q2_responder) = recv_question(&mut fanin_rx).await;
    assert_eq!(q2_options.len(), 3);
    // Resolve Q2 with Freeform.
    q2_responder
        .send(crate::runtime::UserAnswer::Freeform {
            text: "it's purple".into(),
        })
        .unwrap();
    let (result2, _) = q2_handle.await.unwrap();
    assert!(result2.success, "Q2 should succeed");
    assert_eq!(
        result2.output, "it's purple",
        "Q2 answer is the freeform text"
    );
    let _ = q2_id;
    let _ = cmd_tx2;
}

#[tokio::test]
async fn ask_user_interrupt_returns_error() {
    // T2: an Interrupt arriving while ask_user is awaiting the answer must
    // return an error result (not hang). Mirrors the approval interrupt path.
    use crate::app::tool::workflow::ask_user::AskUserTool;
    use crate::tool::ToolRegistry;

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(AskUserTool::new()));
    let provider: Arc<dyn LlmClient> = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        caps: Capabilities::openai(),
        tools_phases: Arc::new(std::sync::Mutex::new(Vec::new())),
        name: String::new(),
    });
    let agent = Arc::new(AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: Arc::new(registry),
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut deny_all_latched = false;
    let mut stop_signal: Option<super::StopReason> = None;

    let tc = crate::provider::ToolCall::new(
        "call_q",
        "ask_user",
        serde_json::json!({
            "question": "Pick one",
            "options": [{"label": "A"}, {"label": "B"}]
        })
        .to_string(),
    );
    let agent_clone: Arc<AgentLoop> = Arc::clone(&agent);
    let fanin_tx_clone = fanin_tx.clone();
    let handle = tokio::spawn(async move {
        agent_clone
            .execute_tool_call(
                &tc,
                &fanin_tx_clone,
                1,
                &mut cmd_rx,
                &mut deny_all_latched,
                &mut stop_signal,
            )
            .await
    });

    // Wait for the UserQuestion event to be emitted (the agent is now blocked
    // on the oneshot). Keep the responder alive so the oneshot isn't closed
    // (a dropped responder would make answer_rx return Err before the
    // Interrupt arrives).
    let q_responder = recv_question(&mut fanin_rx).await.2;
    // Give the ask_user select! a moment to start listening on cmd_rx.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    // Send an Interrupt — the ask_user select! should catch it + return error.
    cmd_tx
        .send(crate::runtime::AgentCommand::Interrupt)
        .await
        .unwrap();
    let (result, _) = handle.await.unwrap();
    assert!(
        !result.success,
        "Interrupt must abort ask_user with an error"
    );
    assert!(
        result.output.contains("interrupted"),
        "error should mention interrupted, got: {}",
        result.output
    );
    let _ = q_responder;
}

/// Receive a UserQuestion event from the fan-in channel, returning
/// (question_id, options, responder). Panics if the next event isn't a
/// UserQuestion. The responder is returned so the test can send the answer
/// directly (this direct-dispatch path does NOT go through the IPC
/// PendingQuestions map — execute_tool_call holds the receiver + awaits it).
async fn recv_question(
    rx: &mut mpsc::Receiver<(crate::runtime::AgentId, AgentEvent)>,
) -> (
    String,
    Vec<crate::runtime::QuestionOption>,
    tokio::sync::oneshot::Sender<crate::runtime::UserAnswer>,
) {
    loop {
        match rx.recv().await {
            Some((
                _,
                AgentEvent::UserQuestion {
                    question_id,
                    options,
                    responder,
                    ..
                },
            )) => return (question_id, options, responder),
            Some(_) => continue, // skip non-question events
            None => panic!("fan-in channel closed before UserQuestion"),
        }
    }
}

#[tokio::test]
async fn resolve_turn_provider_uses_override_when_configured() {
    // T1: when a [models] override is configured for the current workflow
    // state, resolve_turn_provider must return a provider for THAT model (not
    // the default). And when no override matches, it returns None so the turn
    // uses the default snapshot.
    use crate::config::{Endpoint, GeneralConfig, ModelRef, ModelsConfig};
    use crate::model_resolver::{ConfigModelResolver, ModelContext, ModelResolver};
    use crate::app::workflow::WorkflowState;
    let config = crate::config::Config {
        general: GeneralConfig {
            models: ModelsConfig {
                planning: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "o3".into(),
                    reasoning_effort: None,
                }),
                ..ModelsConfig::default()
            },
            ..GeneralConfig::default()
        },
        endpoints: vec![Endpoint {
            name: "openai".into(),
            base_url: "https://api.openai.com/v1/".into(),
            models: vec!["gpt-4o".into(), "o3".into()],
            ..Endpoint::test_default()
        }],
        pricing: vec![],
        tiers: Default::default(),
        keys: Default::default(),
        mcp: Vec::new(),
        projects: Default::default(),
    };
    let resolver = ConfigModelResolver::new(
        Arc::new(std::sync::RwLock::new(config)),
        Arc::new(crate::provider::trace::LlmRequestLog::new()),
    );

    // Planning override → resolves to "o3".
    let ctx = ModelContext::new(WorkflowState::Planning, None, false, None);
    let model_ref = resolver.resolve(ctx).expect("planning override resolves");
    assert_eq!(model_ref.model, "o3");
    let (provider, _cm) = resolver
        .build_turn_provider(&model_ref, 0.5)
        .expect("provider builds");
    assert_eq!(
        provider.model(),
        "o3",
        "resolved provider must be the override model, not the default"
    );

    // Executing has no override → None (fall back to default).
    let ctx = ModelContext::new(WorkflowState::Executing, None, false, None);
    assert!(
        resolver.resolve(ctx).is_none(),
        "no override for Executing → None (use default)"
    );
}

#[tokio::test]
async fn resolve_turn_provider_forced_model_beats_state_override() {
    // The forced-model short-circuit: when a loop has BOTH a [models] state
    // override (planning → "o3") AND a forced model set (via spawn_agent's
    // `model` arg), resolve_turn_provider must return the FORCED provider,
    // not the state override. This is the feature's core behavior — a
    // regression that reorders the forced_model check below resolver.resolve
    // (or drops it) would pass every other test while silently breaking it.
    use crate::config::{Endpoint, GeneralConfig, ModelRef, ModelsConfig};
    use crate::model_resolver::ConfigModelResolver;
    use crate::provider::Capabilities;

    /// A provider whose `model()` returns a fixed id, so the test can tell
    /// which model a built provider is for.
    struct FixedModelProvider {
        model: &'static str,
    }
    #[async_trait::async_trait]
    impl crate::provider::LlmClient for FixedModelProvider {
        fn capabilities(&self) -> &Capabilities {
            // max_context is read by build_turn_provider to size the CM; a
            // sane value keeps the test independent of provider-kind defaults.
            const C: Capabilities = Capabilities {
                supports_tool_choice: true,
                supports_strict_schema: true,
                supports_parallel_tools: true,
                reliable_finish_reason: true,
                max_context: 128_000,
                max_output_tokens: 4096,
                multimodal: false,
            };
            &C
        }
        fn kind(&self) -> crate::provider::ProviderKind {
            crate::provider::ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            self.model
        }
        async fn complete(
            &self,
            _messages: &[crate::provider::Message],
            _tools: &[crate::provider::ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<futures::stream::BoxStream<'_, crate::provider::LlmEvent>>
        {
            unreachable!("resolve_turn_provider must not call complete")
        }
    }

    let config = crate::config::Config {
        general: GeneralConfig {
            models: ModelsConfig {
                planning: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "o3".into(),
                    reasoning_effort: None,
                }),
                ..ModelsConfig::default()
            },
            ..GeneralConfig::default()
        },
        endpoints: vec![Endpoint {
            name: "openai".into(),
            base_url: "https://api.openai.com/v1/".into(),
            models: vec!["gpt-4o".into(), "o3".into(), "forced-model".into()],
            ..Endpoint::test_default()
        }],
        pricing: vec![],
        tiers: Default::default(),
        keys: Default::default(),
        mcp: Vec::new(),
        projects: Default::default(),
    };
    let resolver = Arc::new(ConfigModelResolver::new(
        Arc::new(std::sync::RwLock::new(config)),
        Arc::new(crate::provider::trace::LlmRequestLog::new()),
    ));

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // The loop's default provider is "default-model"; the resolver would
    // resolve planning → "o3"; the forced model is "forced-model".
    let default_provider: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "default-model",
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: default_provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver);

    // 2b.3: the state-aware routing rides the policy's route consult —
    // attach the WorkflowPolicy so the route derives from the live state.
    agent.set_policy(Arc::new(crate::app::workflow_policy::WorkflowPolicy::new(
        concrete(&agent.workflow_handle()),
    )));

    // Sanity: WITHOUT a forced model, planning resolves to the state override.
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("state override should resolve without a forced model");
    assert_eq!(
        provider.model(),
        "o3",
        "without a forced model, the state override wins"
    );

    // Now force a different model and assert it wins over the state override.
    agent.set_forced_model(ModelRef {
        endpoint: "openai".into(),
        model: "forced-model".into(),
        reasoning_effort: None,
    });
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("forced model should resolve");
    assert_eq!(
        provider.model(),
        "forced-model",
        "forced model must beat the state override"
    );
}

/// Build an [`AgentLoop`] over `resolver` with `default-model` as the turn
/// provider — the shared harness of the summarize-slot tests.
fn summarize_loop(
    resolver: Arc<dyn crate::model_resolver::ModelResolver>,
) -> (AgentLoop, Arc<dyn LlmClient>) {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let turn_provider: Arc<dyn LlmClient> = Arc::new(FixedModelProvider {
        model: "default-model",
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: turn_provider.clone(),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver);
    (agent, turn_provider)
}

/// Build a [`summarize_loop`] whose `[models.summarize]` slot is `summarize`,
/// over a config whose one endpoint lists `gpt-4o`, `cheap-summary` and
/// `default-model`.
fn summarize_slot_loop(
    summarize: Option<crate::config::ModelRef>,
) -> (AgentLoop, Arc<dyn LlmClient>) {
    use crate::config::{GeneralConfig, ModelsConfig};

    let config = crate::config::Config {
        general: GeneralConfig {
            models: ModelsConfig {
                summarize,
                ..ModelsConfig::default()
            },
            ..GeneralConfig::default()
        },
        endpoints: vec![pin_test_endpoint(vec![
            "gpt-4o",
            "cheap-summary",
            "default-model",
        ])],
        pricing: vec![],
        tiers: Default::default(),
        keys: Default::default(),
        mcp: Vec::new(),
        projects: Default::default(),
    };
    let resolver = Arc::new(crate::model_resolver::ConfigModelResolver::new(
        Arc::new(std::sync::RwLock::new(config)),
        Arc::new(crate::provider::trace::LlmRequestLog::new()),
    ));
    summarize_loop(resolver)
}

#[tokio::test]
async fn summarize_provider_routes_through_the_summarize_slot() {
    // [models.summarize] routes compaction summaries to a dedicated (often
    // cheaper) model: with the slot set, summarize_provider returns a
    // provider for THAT model; unset, it returns the turn's provider
    // unchanged (today's behavior). The routing must not disturb the turn's
    // display state (set_resolved_model et al.). Only a summarizer whose
    // model differs from the last turn's model is "dedicated".
    use crate::config::ModelRef;

    // Slot set → the summary provider is the slot's model.
    let (agent, turn) = summarize_slot_loop(Some(ModelRef {
        endpoint: "openai".into(),
        model: "cheap-summary".into(),
        reasoning_effort: None,
    }));
    let summary = agent.summarize_provider(&turn);
    assert_eq!(
        summary.model(),
        "cheap-summary",
        "with [models.summarize] set, summaries ride the slot's model"
    );
    assert_eq!(
        agent.dedicated_summarizer_model().as_deref(),
        Some("cheap-summary"),
        "a slot naming another model is a dedicated summarizer"
    );

    // Slot unset → the turn's provider, unchanged (today's behavior).
    let (agent, turn) = summarize_slot_loop(None);
    let summary = agent.summarize_provider(&turn);
    assert_eq!(
        summary.model(),
        "default-model",
        "unset slot → the turn's provider (no config, no change)"
    );
    assert_eq!(
        agent.dedicated_summarizer_model(),
        None,
        "no slot → no dedicated summarizer (the summary rides the turn model)"
    );

    // Slot naming the turn's own model → resolved, but not "dedicated":
    // re-reading the cold context on that model costs what the next message
    // would have paid anyway.
    let (agent, turn) = summarize_slot_loop(Some(ModelRef {
        endpoint: "openai".into(),
        model: "default-model".into(),
        reasoning_effort: None,
    }));
    assert_eq!(agent.summarize_provider(&turn).model(), "default-model");
    assert_eq!(
        agent.dedicated_summarizer_model(),
        None,
        "a slot naming the last turn's model is not a dedicated summarizer"
    );
}

#[tokio::test]
async fn a_pinned_summarize_provider_wins() {
    // `with_summarize_provider` pins the summary provider, bypassing
    // [models.summarize] — the seam the idle-compaction tests use to stream a
    // summary without a network.
    use crate::config::ModelRef;

    let (agent, turn) = summarize_slot_loop(Some(ModelRef {
        endpoint: "openai".into(),
        model: "cheap-summary".into(),
        reasoning_effort: None,
    }));
    let agent = agent.with_summarize_provider(Arc::new(FixedModelProvider { model: "pinned" }));
    assert_eq!(
        agent.summarize_provider(&turn).model(),
        "pinned",
        "a pinned summarizer wins over the slot"
    );
    assert_eq!(
        agent.dedicated_summarizer_model().as_deref(),
        Some("pinned"),
        "the pinned model differs from the turn's model → dedicated"
    );
}

#[tokio::test]
async fn a_slot_whose_provider_cannot_build_is_not_a_dedicated_summarizer() {
    // A slot the resolver accepts can still fail to build (its endpoint or
    // key vanishes between resolve and build): summarize_provider then falls
    // back to the turn's provider, so a summary would ride the agent's own
    // model — not a dedicated summarizer, and idle compaction must not run.
    use crate::agent::context::ContextManager;
    use crate::config::ModelRef;
    use crate::model_resolver::ModelResolver;

    struct UnbuildableResolver;

    impl ModelResolver for UnbuildableResolver {
        fn resolve(&self, _context: crate::model_resolver::ModelContext) -> Option<ModelRef> {
            None
        }
        fn resolve_summarize_model(&self) -> Option<ModelRef> {
            Some(ModelRef {
                endpoint: "openai".into(),
                model: "cheap-summary".into(),
                reasoning_effort: None,
            })
        }
        fn build_turn_provider(
            &self,
            _model: &ModelRef,
            _fill_rate: f64,
        ) -> Option<(Arc<dyn LlmClient>, ContextManager)> {
            None
        }
    }

    let (agent, turn) = summarize_loop(Arc::new(UnbuildableResolver));
    assert_eq!(
        agent.summarize_provider(&turn).model(),
        "default-model",
        "an unbuildable slot falls back to the turn's provider"
    );
    assert_eq!(
        agent.dedicated_summarizer_model(),
        None,
        "a slot that cannot build must not count as a dedicated summarizer"
    );
}

#[tokio::test]
async fn explicit_picker_provider_beats_the_config_override_chain() {
    // Regression (2026-08-22 user report): "I stopped you and set it to
    // deepseek but it you continue in kimi." The per-agent model picker
    // (`set_model` with an `agent_id`) only swapped the loop's DEFAULT
    // provider slot, while `resolve_turn_provider` consults the config-backed
    // override chain FIRST — so a configured `[models.planning]`/executing
    // override silently discarded the picker's choice on the next turn and
    // the agent kept running on the old model. The fix pins the picker's
    // provider via `set_explicit_provider`, which resolution returns BEFORE
    // the chain. This test fails on the pre-fix code (the resolver's "o3"
    // override wins) and passes after.
    use crate::agent::context::ContextManager;
    use crate::config::{Endpoint, GeneralConfig, ModelRef, ModelsConfig};
    use crate::model_resolver::ConfigModelResolver;

    /// A provider whose `model()` returns a fixed id — tells the test which
    /// model resolved (and never completes; resolution only inspects the id).
    struct FixedModelProvider {
        model: &'static str,
    }
    #[async_trait::async_trait]
    impl crate::provider::LlmClient for FixedModelProvider {
        fn capabilities(&self) -> &Capabilities {
            const C: Capabilities = Capabilities {
                supports_tool_choice: true,
                supports_strict_schema: true,
                supports_parallel_tools: true,
                reliable_finish_reason: true,
                max_context: 128_000,
                max_output_tokens: 4096,
                multimodal: false,
            };
            &C
        }
        fn kind(&self) -> crate::provider::ProviderKind {
            crate::provider::ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            self.model
        }
        async fn complete(
            &self,
            _messages: &[crate::provider::Message],
            _tools: &[crate::provider::ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<futures::stream::BoxStream<'_, crate::provider::LlmEvent>>
        {
            unreachable!("resolve_turn_provider must not call complete")
        }
    }

    let config = crate::config::Config {
        general: GeneralConfig {
            models: ModelsConfig {
                planning: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "o3".into(),
                    reasoning_effort: None,
                }),
                ..ModelsConfig::default()
            },
            ..GeneralConfig::default()
        },
        endpoints: vec![Endpoint {
            name: "openai".into(),
            base_url: "https://api.openai.com/v1/".into(),
            models: vec!["o3".into(), "deepseek-v4-flash".into()],
            ..Endpoint::test_default()
        }],
        pricing: vec![],
        tiers: Default::default(),
        keys: Default::default(),
        mcp: Vec::new(),
        projects: Default::default(),
    };
    let resolver = Arc::new(ConfigModelResolver::new(
        Arc::new(std::sync::RwLock::new(config)),
        Arc::new(crate::provider::trace::LlmRequestLog::new()),
    ));

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // The loop's default provider + the resolver's planning override both
    // resolve to "o3"-shaped models; the picker then pins deepseek.
    let default_provider: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "default-model",
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: default_provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver);

    // 2b.3: the state-aware routing rides the policy's route consult —
    // attach the WorkflowPolicy so the route derives from the live state.
    agent.set_policy(Arc::new(crate::app::workflow_policy::WorkflowPolicy::new(
        concrete(&agent.workflow_handle()),
    )));

    // Sanity: WITHOUT a picker pin, planning resolves to the state override.
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("state override should resolve without a pin");
    assert_eq!(
        provider.model(),
        "o3",
        "without a picker pin, the state override wins"
    );

    // The picker's per-agent switch: build the deepseek provider + pin it.
    let picked: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "deepseek-v4-flash",
    });
    agent.set_explicit_provider(picked, ContextManager::new(128_000, 0.5));

    // The pin wins over the state override. A skill context WITHOUT a
    // configured skill entry also keeps the pin (skill short-circuit only
    // fires when `[models.skill.<name>]` is set — see
    // `skill_override_beats_explicit_picker_pin` for the configured case).
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("explicit provider should resolve");
    assert_eq!(
        provider.model(),
        "deepseek-v4-flash",
        "the picker's explicit provider must beat the config override chain"
    );
    let (provider, _cm) = agent
        .resolve_turn_provider(Some("merge_to_main"))
        .await
        .expect("explicit provider should resolve");
    assert_eq!(
        provider.model(),
        "deepseek-v4-flash",
        "without a configured skill override the pin still applies on skill turns"
    );

    // The default slot is also updated (non-resolving paths + list_agents
    // report the picked model), like the pre-fix swap behavior.
    assert_eq!(agent.provider().model(), "deepseek-v4-flash");
}

/// A provider whose `model()` returns a fixed id — tells the test which
/// model resolved (and never completes; resolution only inspects the id).
/// Shared by the state-scoped pin tests below (each earlier test keeps its
/// own inner mock to stay self-contained).
struct FixedModelProvider {
    model: &'static str,
}
#[async_trait::async_trait]
impl crate::provider::LlmClient for FixedModelProvider {
    fn capabilities(&self) -> &Capabilities {
        const C: Capabilities = Capabilities {
            supports_tool_choice: true,
            supports_strict_schema: true,
            supports_parallel_tools: true,
            reliable_finish_reason: true,
            max_context: 128_000,
            max_output_tokens: 4096,
            multimodal: false,
        };
        &C
    }
    fn kind(&self) -> crate::provider::ProviderKind {
        crate::provider::ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        self.model
    }
    async fn complete(
        &self,
        _messages: &[crate::provider::Message],
        _tools: &[crate::provider::ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<futures::stream::BoxStream<'_, crate::provider::LlmEvent>> {
        unreachable!("resolve_turn_provider must not call complete")
    }
}

/// The endpoints + models lists every state-scoped pin test resolves
/// against — one OpenAI-shaped endpoint serving every model the tests name.
fn pin_test_endpoint(models: Vec<&'static str>) -> crate::config::Endpoint {
    crate::config::Endpoint {
        name: "openai".into(),
        base_url: "https://api.openai.com/v1/".into(),
        models: models.into_iter().map(Into::into).collect(),
        ..crate::config::Endpoint::test_default()
    }
}

#[tokio::test]
async fn picker_pin_yields_to_configured_model_on_state_change() {
    // Regression (2026-12-20 user report): "on state change the configured
    // agent should take over." A picker pin (picked mid-Planning) used to
    // outrank the `[models.*]` chain in EVERY state forever, so a chat that
    // had once used the model picker never switched to
    // `[models.executing]` after create_plan. The pin is now STATE-SCOPED:
    // it holds in the workflow state it was first served in (still beating
    // that state's own slot — the 2026-08-22 guarantee), and a configured
    // slot for a DIFFERENT state takes over. The pin is dormant, not
    // deleted: returning to its state resumes it. This test fails on the
    // pre-fix code (the second resolve returns deepseek instead of the
    // executing override) and passes after.
    use crate::agent::context::ContextManager;
    use crate::config::{GeneralConfig, ModelRef, ModelsConfig};
    use crate::model_resolver::ConfigModelResolver;

    let config = crate::config::Config {
        general: GeneralConfig {
            models: ModelsConfig {
                planning: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "o3".into(),
                    reasoning_effort: None,
                }),
                executing: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "gpt-5-codex".into(),
                    reasoning_effort: None,
                }),
                ..ModelsConfig::default()
            },
            ..GeneralConfig::default()
        },
        endpoints: vec![pin_test_endpoint(vec![
            "o3",
            "gpt-5-codex",
            "deepseek-v4-flash",
        ])],
        ..crate::config::Config::default()
    };
    let resolver = Arc::new(ConfigModelResolver::new(
        Arc::new(std::sync::RwLock::new(config)),
        Arc::new(crate::provider::trace::LlmRequestLog::new()),
    ));

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let default_provider: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "default-model",
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: default_provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver);

    // 2b.3: the state-aware routing rides the policy's route consult —
    // attach the WorkflowPolicy so the route derives from the live state.
    agent.set_policy(Arc::new(crate::app::workflow_policy::WorkflowPolicy::new(
        concrete(&agent.workflow_handle()),
    )));

    // The picker pins deepseek while the agent is in Planning.
    let picked: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "deepseek-v4-flash",
    });
    agent.set_explicit_provider(picked, ContextManager::new(128_000, 0.5));

    // In the pin's own state it still beats the planning slot (2026-08-22).
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("pin should resolve in its own state");
    assert_eq!(
        provider.model(),
        "deepseek-v4-flash",
        "in the state it was picked in, the pin still beats the state override"
    );

    // create_plan flips Planning → Executing: the CONFIGURED executing
    // model takes over (the user-reported fix). 2b.3: the synthetic state
    // arg retired — drive the LIVE workflow.
    let handle = concrete(&agent.workflow_handle());
    let mut wf = handle.lock().await;
    wf.create_plan("Pin yield plan", "goal", "ctx", vec!["step1".into()])
        .unwrap();
    drop(wf);
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("executing override should resolve");
    assert_eq!(
        provider.model(),
        "gpt-5-codex",
        "on a state change, the configured [models.executing] model takes over"
    );

    // The pin is dormant, not deleted: abandon_plan back to Planning
    // resumes it. 2b.3: drive the LIVE workflow.
    let handle = concrete(&agent.workflow_handle());
    let mut wf = handle.lock().await;
    wf.abandon_plan().unwrap();
    drop(wf);
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("pin should resolve again back in its state");
    assert_eq!(
        provider.model(),
        "deepseek-v4-flash",
        "the dormant pin resumes when the workflow returns to its state"
    );
}

#[tokio::test]
async fn picker_pin_yields_to_bug_fixing_slot_in_a_bug_plan() {
    // Review LOW-2 (2027-01-07, bug-fixing model slot): the pin_holds probe
    // now receives the active plan's kind, so a picker pin (picked mid-
    // Planning) goes dormant when a bug_fixing plan's Executing resolves a
    // configured [models.bug_fixing] slot — identical to the executing-slot
    // takeover on a plain state change. Without the plan_kind threading, a
    // regression reverting the probe to None would let the pin survive into
    // the bug plan's Executing despite the configured slot, silently
    // serving the wrong model. This test fails on such a revert (the
    // second resolve returns the pin's deepseek instead of the bug-fixing
    // slot) and passes after.
    use crate::agent::context::ContextManager;
    use crate::config::{GeneralConfig, ModelRef, ModelsConfig};
    use crate::model_resolver::ConfigModelResolver;

    let config = crate::config::Config {
        general: GeneralConfig {
            models: ModelsConfig {
                planning: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "o3".into(),
                    reasoning_effort: None,
                }),
                bug_fixing: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "gpt-5-codex".into(),
                    reasoning_effort: None,
                }),
                ..ModelsConfig::default()
            },
            ..GeneralConfig::default()
        },
        endpoints: vec![pin_test_endpoint(vec![
            "o3",
            "gpt-5-codex",
            "deepseek-v4-flash",
        ])],
        ..crate::config::Config::default()
    };
    let resolver = Arc::new(ConfigModelResolver::new(
        Arc::new(std::sync::RwLock::new(config)),
        Arc::new(crate::provider::trace::LlmRequestLog::new()),
    ));
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let default_provider: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "default-model",
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: default_provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver);

    // 2b.3: the state-aware routing rides the policy's route consult —
    // attach the WorkflowPolicy so the route derives from the live state.
    agent.set_policy(Arc::new(crate::app::workflow_policy::WorkflowPolicy::new(
        concrete(&agent.workflow_handle()),
    )));

    // The picker pins deepseek while the agent is in Planning.
    let picked: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "deepseek-v4-flash",
    });
    agent.set_explicit_provider(picked, ContextManager::new(128_000, 0.5));
    // In the pin's own state it still beats the planning slot (2026-08-22).
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("pin should resolve in its own state");
    assert_eq!(
        provider.model(),
        "deepseek-v4-flash",
        "in the state it was picked in, the pin still beats the state override"
    );

    // create_plan(kind=bug_fixing) flips Planning → Executing with an
    // active bug plan: the CONFIGURED bug-fixing slot takes over (the pin
    // goes dormant — the pin_holds probe sees the plan kind). 2b.3: drive
    // the LIVE workflow.
    let handle = concrete(&agent.workflow_handle());
    let mut wf = handle.lock().await;
    wf.create_plan_with_kind(
        "Bug plan",
        "goal",
        "ctx",
        vec!["step1".into()],
        crate::app::workflow::PlanKind::BugFixing,
        None,
    )
    .unwrap();
    drop(wf);
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("bug-fixing slot should resolve");
    assert_eq!(
        provider.model(),
        "gpt-5-codex",
        "in a bug plan's Executing, the configured [models.bug_fixing] model takes over"
    );

    // The same Executing state under an IMPLEMENTATION plan resolves no
    // slot here (no [models.executing] configured) → the pin resumes.
    // 2b.3: drive the LIVE workflow (abandon → a fresh implementation plan).
    let handle = concrete(&agent.workflow_handle());
    let mut wf = handle.lock().await;
    wf.abandon_plan().unwrap();
    wf.create_plan_with_kind(
        "Impl plan",
        "goal",
        "ctx",
        vec!["step1".into()],
        crate::app::workflow::PlanKind::Implementation,
        None,
    )
    .unwrap();
    drop(wf);
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("pin should resume for an implementation plan");
    assert_eq!(
        provider.model(),
        "deepseek-v4-flash",
        "without a configured slot for the context, the dormant pin resumes"
    );

    // The pin is dormant, not deleted: back in Planning it serves again.
    // 2b.3: drive the LIVE workflow (abandon returns to Planning).
    let handle = concrete(&agent.workflow_handle());
    let mut wf = handle.lock().await;
    wf.abandon_plan().unwrap();
    drop(wf);
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("pin should resolve again back in its state");
    assert_eq!(
        provider.model(),
        "deepseek-v4-flash",
        "the dormant pin resumes when the workflow returns to its state"
    );
}

#[tokio::test]
async fn picker_pin_survives_state_change_when_no_model_configured() {
    // The user's clarifying rule: the configured model takes over ONLY when
    // one is configured for the new state. With no [models.executing] /
    // [models.complete] slots, a pin picked in Planning keeps serving
    // through the state changes — falling to the default model would
    // discard the user's live choice for no configured gain.
    use crate::agent::context::ContextManager;
    use crate::config::{GeneralConfig, ModelRef, ModelsConfig};
    use crate::model_resolver::ConfigModelResolver;

    let config = crate::config::Config {
        general: GeneralConfig {
            models: ModelsConfig {
                planning: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "o3".into(),
                    reasoning_effort: None,
                }),
                ..ModelsConfig::default()
            },
            ..GeneralConfig::default()
        },
        endpoints: vec![pin_test_endpoint(vec!["o3", "deepseek-v4-flash"])],
        ..crate::config::Config::default()
    };
    let resolver = Arc::new(ConfigModelResolver::new(
        Arc::new(std::sync::RwLock::new(config)),
        Arc::new(crate::provider::trace::LlmRequestLog::new()),
    ));

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let default_provider: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "default-model",
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: default_provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver);

    let picked: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "deepseek-v4-flash",
    });
    agent.set_explicit_provider(picked, ContextManager::new(128_000, 0.5));

    for label in ["the pin's own state", "an unconfigured state", "another unconfigured state"] {
        let (provider, _cm) = agent
            .resolve_turn_provider(None)
            .await
            .expect("pin should keep serving");
        assert_eq!(
            provider.model(),
            "deepseek-v4-flash",
            "with nothing configured for {label}, the pin keeps serving"
        );
    }
}

#[tokio::test]
async fn fresh_picker_pick_restamps_in_the_current_state() {
    // A NEW picker pick after the old pin went dormant is re-stamped with
    // the state it first serves in (set_explicit_provider resets the
    // stamp): picking while in Executing makes the pin an Executing pin —
    // it beats the executing slot there, and the next configured state
    // (Complete) still takes over from it.
    use crate::agent::context::ContextManager;
    use crate::config::{GeneralConfig, ModelRef, ModelsConfig};
    use crate::model_resolver::ConfigModelResolver;

    let config = crate::config::Config {
        general: GeneralConfig {
            models: ModelsConfig {
                planning: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "o3".into(),
                    reasoning_effort: None,
                }),
                executing: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "gpt-5-codex".into(),
                    reasoning_effort: None,
                }),
                complete: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "o4-mini".into(),
                    reasoning_effort: None,
                }),
                ..ModelsConfig::default()
            },
            ..GeneralConfig::default()
        },
        endpoints: vec![pin_test_endpoint(vec![
            "o3",
            "gpt-5-codex",
            "o4-mini",
            "deepseek-v4-flash",
            "kimi-k3",
        ])],
        ..crate::config::Config::default()
    };
    let resolver = Arc::new(ConfigModelResolver::new(
        Arc::new(std::sync::RwLock::new(config)),
        Arc::new(crate::provider::trace::LlmRequestLog::new()),
    ));

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let default_provider: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "default-model",
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: default_provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver);

    // 2b.3: the state-aware routing rides the policy's route consult —
    // attach the WorkflowPolicy so the route derives from the live state.
    agent.set_policy(Arc::new(crate::app::workflow_policy::WorkflowPolicy::new(
        concrete(&agent.workflow_handle()),
    )));

    // First pin, picked in Planning: serves Planning, yields to executing.
    let first: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "deepseek-v4-flash",
    });
    agent.set_explicit_provider(first, ContextManager::new(128_000, 0.5));
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("first pin should serve in Planning");
    assert_eq!(provider.model(), "deepseek-v4-flash");
    // 2b.3: the synthetic state arg retired — drive the LIVE workflow
    // (create_plan flips Planning → Executing).
    let handle = concrete(&agent.workflow_handle());
    let mut wf = handle.lock().await;
    wf.create_plan("Fresh pick plan", "goal", "ctx", vec!["step1".into()])
        .unwrap();
    drop(wf);
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("executing override should resolve");
    assert_eq!(
        provider.model(),
        "gpt-5-codex",
        "the executing slot takes over from the Planning pin"
    );

    // The user picks again WHILE in Executing: the new pin is an Executing
    // pin — it beats the executing slot there.
    let second: Arc<dyn crate::provider::LlmClient> =
        Arc::new(FixedModelProvider { model: "kimi-k3" });
    agent.set_explicit_provider(second, ContextManager::new(128_000, 0.5));
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("fresh pick should serve in the state it was made in");
    assert_eq!(
        provider.model(),
        "kimi-k3",
        "a fresh pick is an Executing pin: it beats the executing slot there"
    );

    // finish flips Executing → Complete: the configured complete slot still
    // takes over from the re-stamped pin. 2b.3: drive the LIVE workflow
    // (complete the step → Reviewing, finish → Complete).
    let handle = concrete(&agent.workflow_handle());
    let mut wf = handle.lock().await;
    wf.complete_step(0).unwrap();
    wf.finish().unwrap();
    drop(wf);
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("complete override should resolve");
    assert_eq!(
        provider.model(),
        "o4-mini",
        "the configured [models.complete] model takes over from the restamped pin"
    );
}

#[tokio::test]
async fn set_explicit_provider_immediate_when_context_same_or_larger() {
    // When the new provider's max_context >= the current one, the swap is
    // immediate (no deferral). has_pending_swap() is false.
    struct CtxProvider {
        model: &'static str,
        max_ctx: usize,
    }
    #[async_trait::async_trait]
    impl crate::provider::LlmClient for CtxProvider {
        fn capabilities(&self) -> &crate::provider::Capabilities {
            // Box::leak is fine for tests — the provider lives for the test's
            // duration and the Capabilities are tiny.
            Box::leak(Box::new(crate::provider::Capabilities {
                supports_tool_choice: true,
                supports_strict_schema: true,
                supports_parallel_tools: true,
                reliable_finish_reason: true,
                max_context: self.max_ctx,
                max_output_tokens: 4096,
                multimodal: false,
            }))
        }
        fn kind(&self) -> crate::provider::ProviderKind {
            crate::provider::ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            self.model
        }
        async fn complete(
            &self,
            _messages: &[crate::provider::Message],
            _tools: &[crate::provider::ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<futures::stream::BoxStream<'_, crate::provider::LlmEvent>>
        {
            unimplemented!("not needed for swap tests")
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider: Arc<dyn crate::provider::LlmClient> = Arc::new(CtxProvider {
        model: "original",
        max_ctx: 128_000,
    });
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    );
    let new_provider: Arc<dyn crate::provider::LlmClient> = Arc::new(CtxProvider {
        model: "new-model",
        max_ctx: 128_000,
    });
    agent.set_explicit_provider(new_provider, context::ContextManager::new(128_000, 0.5));
    assert!(
        !agent.has_pending_swap(),
        "same context → immediate swap, no pending"
    );
    assert_eq!(agent.provider().model(), "new-model");
}

#[tokio::test]
async fn set_explicit_provider_smaller_window_swaps_at_once_when_it_fits() {
    // A merely SMALLER window is NOT a reason to summarize (bug 2027-11-02,
    // plan 1238e0de). With no live count recorded the conversation is empty
    // (it trivially fits), so the swap lands at once: no pending swap, no
    // summarization, the new provider active immediately.
    struct CtxProvider {
        model: &'static str,
        max_ctx: usize,
    }
    #[async_trait::async_trait]
    impl crate::provider::LlmClient for CtxProvider {
        fn capabilities(&self) -> &crate::provider::Capabilities {
            Box::leak(Box::new(crate::provider::Capabilities {
                supports_tool_choice: true,
                supports_strict_schema: true,
                supports_parallel_tools: true,
                reliable_finish_reason: true,
                max_context: self.max_ctx,
                max_output_tokens: 4096,
                multimodal: false,
            }))
        }
        fn kind(&self) -> crate::provider::ProviderKind {
            crate::provider::ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            self.model
        }
        async fn complete(
            &self,
            _messages: &[crate::provider::Message],
            _tools: &[crate::provider::ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<futures::stream::BoxStream<'_, crate::provider::LlmEvent>>
        {
            unimplemented!("not needed for swap tests")
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider: Arc<dyn crate::provider::LlmClient> = Arc::new(CtxProvider {
        model: "big-model",
        max_ctx: 200_000,
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(200_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    let small_provider: Arc<dyn crate::provider::LlmClient> = Arc::new(CtxProvider {
        model: "small-model",
        max_ctx: 64_000,
    });
    agent.set_explicit_provider(small_provider, context::ContextManager::new(64_000, 0.5));
    assert!(
        !agent.has_pending_swap(),
        "a conversation that fits the new window swaps at once — no deferral"
    );
    assert_eq!(
        agent.provider().model(),
        "small-model",
        "the new provider is active immediately"
    );
    assert!(
        agent.take_pending_swap().is_none(),
        "nothing was deferred, so there is nothing to take"
    );
}

#[tokio::test]
async fn set_explicit_provider_defers_when_the_conversation_exceeds_the_new_window() {
    // The compact-then-switch path is still there for a conversation that does
    // NOT fit: the live count (100K) exceeds the new model's own compaction
    // trigger (64_000 × 0.5 = 32K), so the pin defers for the OLD model to
    // summarize first. Provider unchanged; take returns the pending swap.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let big: Arc<dyn LlmClient> = Arc::new(MockProvider {
        caps: Capabilities {
            max_context: 200_000,
            ..Capabilities::openai()
        },
        ..MockProvider::single(vec![])
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: big,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(200_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    // The real conversation the owning task publishes: over the new window's
    // trigger (32K), under the old one's (100K).
    let history: Vec<Message> = (0..40)
        .map(|_| Message::text(Role::User, "y".repeat(4_000)))
        .collect();
    agent.publish_message_tokens(&history);
    let small: Arc<dyn LlmClient> = Arc::new(MockProvider {
        caps: Capabilities {
            max_context: 64_000,
            ..Capabilities::openai()
        },
        ..MockProvider::single(vec![])
    });
    agent.set_explicit_provider(small, context::ContextManager::new(64_000, 0.5));
    assert!(
        agent.has_pending_swap(),
        "a conversation over the new window's trigger defers the swap"
    );
    assert_eq!(
        agent.provider().capabilities().max_context,
        200_000,
        "the OLD provider stays active until the turn loop summarizes"
    );
    let pending = agent.take_pending_swap().expect("the pending swap");
    assert_eq!(
        pending.context_manager.max_tokens(),
        64_000,
        "the pending swap carries the new window"
    );
    assert!(!agent.has_pending_swap(), "take clears the pending swap");
}

#[tokio::test]
async fn a_resumed_transcript_too_big_for_the_new_window_compacts_first() {
    // A session spawned with a RESUMED transcript has issued no request, so
    // there is no live token count at all — the old decision read 0 and skipped
    // compact-first. The rule now measures the published conversation itself
    // plus the tool-schema overhead.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let old: Arc<dyn LlmClient> = Arc::new(MockProvider {
        caps: Capabilities {
            max_context: 200_000,
            ..Capabilities::openai()
        },
        ..MockProvider::single(vec![])
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: old,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(200_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    // The resumed history — `seed_messages` publishes exactly this before the
    // first request exists.
    let history: Vec<Message> = (0..20)
        .map(|i| {
            let role = if i % 2 == 0 {
                Role::User
            } else {
                Role::Assistant
            };
            Message::text(role, "z".repeat(800))
        })
        .collect();
    agent.publish_message_tokens(&history);
    let new: Arc<dyn LlmClient> = Arc::new(MockProvider {
        caps: Capabilities {
            max_context: 4_000,
            ..Capabilities::openai()
        },
        ..MockProvider::single(vec![])
    });
    // 4_000 × 0.5 = a 2K trigger; the 16K-char transcript is far over it.
    agent.set_explicit_provider(new, context::ContextManager::new(4_000, 0.5));
    assert!(
        agent.has_pending_swap(),
        "a resumed history too big for the new window must compact first"
    );
    assert_eq!(
        agent.provider().capabilities().max_context,
        200_000,
        "the old provider keeps serving until the turn loop summarizes"
    );
}

#[tokio::test]
async fn a_switch_that_fits_swaps_at_once_with_the_full_history() {
    // NONZERO usage below the target's own trigger: the swap lands at once — no
    // summarization and no informational event — and the next request serves on
    // the new model with the full history intact.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let old: Arc<dyn LlmClient> = Arc::new(MockProvider {
        caps: Capabilities {
            max_context: 200_000,
            ..Capabilities::openai()
        },
        ..MockProvider::single(vec![])
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: old,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(200_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    let mut messages = vec![
        Message::text(Role::User, "first question with real content to count"),
        Message::text(Role::Assistant, "first answer with real content to count"),
    ];
    agent.publish_message_tokens(&messages);
    let new: Arc<dyn LlmClient> = Arc::new(MockProvider {
        caps: Capabilities {
            max_context: 64_000,
            ..Capabilities::openai()
        },
        ..MockProvider::single(vec![
            LlmEvent::TextDelta {
                text: "served by the new model".to_string(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ])
    });
    agent.set_explicit_provider(new, context::ContextManager::new(64_000, 0.5));
    assert!(
        !agent.has_pending_swap(),
        "a conversation below the new window's trigger swaps at once"
    );
    assert_eq!(
        agent.provider().capabilities().max_context,
        64_000,
        "the new provider is active immediately"
    );

    // The next request serves on the new model — full history included.
    messages.push(Message::text(Role::User, "second question"));
    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("the turn runs on the new model");
    assert!(
        messages
            .iter()
            .any(|m| m.content.as_text().contains("first question")),
        "the full history is still in the conversation"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.content.as_text().contains("served by the new model")),
        "the new provider served the request"
    );
    let mut events = Vec::new();
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        events.push(ev);
    }
    assert!(
        !events
            .iter()
            .any(|ev| matches!(ev, AgentEvent::ModelSwapSummarized { .. })),
        "a fitting switch summarizes nothing — no informational event"
    );
    assert!(
        !events.iter().any(|ev| matches!(ev, AgentEvent::Error { .. })),
        "a fitting switch is not an error either"
    );
}

#[tokio::test]
async fn set_explicit_provider_clears_stale_deferred_swap_on_immediate() {
    // LOW 1 regression test: a deferred swap (smaller context B) must be
    // cleared when a later immediate swap (larger/equal context C) supersedes
    // it. Without the `pending_swap = None` clear in the immediate path,
    // take_pending_swap would later return B, overriding C.
    struct CtxProvider {
        model: &'static str,
        max_ctx: usize,
    }
    #[async_trait::async_trait]
    impl crate::provider::LlmClient for CtxProvider {
        fn capabilities(&self) -> &crate::provider::Capabilities {
            Box::leak(Box::new(crate::provider::Capabilities {
                supports_tool_choice: true,
                supports_strict_schema: true,
                supports_parallel_tools: true,
                reliable_finish_reason: true,
                max_context: self.max_ctx,
                max_output_tokens: 4096,
                multimodal: false,
            }))
        }
        fn kind(&self) -> crate::provider::ProviderKind {
            crate::provider::ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            self.model
        }
        async fn complete(
            &self,
            _messages: &[crate::provider::Message],
            _tools: &[crate::provider::ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<futures::stream::BoxStream<'_, crate::provider::LlmEvent>>
        {
            unimplemented!("not needed for swap tests")
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider: Arc<dyn crate::provider::LlmClient> = Arc::new(CtxProvider {
        model: "original",
        max_ctx: 200_000,
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(200_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    // A live conversation over the SMALLER model's trigger (64_000 × 0.5 =
    // 32K) but under the larger model's (400_000 × 0.5 = 200K): B defers, C
    // lands at once — so the stale-deferral clear is genuinely exercised.
    let history: Vec<Message> = (0..40)
        .map(|_| Message::text(Role::User, "y".repeat(4_000)))
        .collect();
    agent.publish_message_tokens(&history);

    // Step 1: defer a swap to a smaller-context model B.
    let small_b: Arc<dyn crate::provider::LlmClient> = Arc::new(CtxProvider {
        model: "small-B",
        max_ctx: 64_000,
    });
    agent.set_explicit_provider(small_b, context::ContextManager::new(64_000, 0.5));
    assert!(agent.has_pending_swap(), "swap to B should be deferred");

    // Step 2: supersede with an immediate swap to a larger-context model C.
    let large_c: Arc<dyn crate::provider::LlmClient> = Arc::new(CtxProvider {
        model: "large-C",
        max_ctx: 400_000,
    });
    agent.set_explicit_provider(large_c, context::ContextManager::new(400_000, 0.5));

    // The stale deferred swap must be cleared — C is the active provider.
    assert!(
        !agent.has_pending_swap(),
        "immediate swap must clear stale deferred swap"
    );
    assert_eq!(
        agent.provider().model(),
        "large-C",
        "C is the active provider, not the stale deferred B"
    );
    assert!(
        agent.take_pending_swap().is_none(),
        "take returns None — stale B was cleared"
    );
}

#[tokio::test]
async fn run_turn_completes_deferred_swap_after_summarization() {
    // MEDIUM 3: the riskiest path — run_turn's pending-swap consumption.
    // Set up a deferred swap (smaller context), then run a turn. The turn
    // should: (1) take the pending swap, (2) summarize using the OLD provider,
    // (3) complete the swap, (4) run the turn with the NEW provider.
    //
    // Sizing: new context = 2_000 (summarize_at = 1_000). The conversation
    // must exceed the new manager's own trigger (2_000 × 0.5 = 1_000 tokens)
    // to trigger model-switch summarization, but after summarization (keep 6)
    // it must be < 1_000 to
    // avoid the regular summarization triggering again on the new provider.
    // Using diverse English text (~4 chars/token for tiktoken): 20 messages
    // × ~400 chars = ~8_000 chars = ~2_000 tokens > 1_600. After keep-6:
    // ~2_400 chars = ~600 tokens < 1_000. ✓
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    // A tool-free registry: the tools-schema block is part of the accounting
    // (and thus the summarize trigger) now, and an 8-tool schema block would
    // swamp this deliberately tiny 2_000-token sizing — after summarization
    // the trigger would re-fire and consume the new provider's queued
    // response. The deferred-swap flow under test needs no tools.
    let registry = Arc::new(ToolRegistry::new());

    // OLD provider: large context (200K). Its queue has the summary response.
    let old_provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new({
            let mut dq = std::collections::VecDeque::new();
            dq.push_back(vec![
                LlmEvent::TextDelta {
                    text: "Summary of the conversation so far.".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ]);
            dq
        })),
        caps: Capabilities {
            supports_tool_choice: true,
            supports_strict_schema: true,
            supports_parallel_tools: true,
            reliable_finish_reason: true,
            max_context: 200_000,
            max_output_tokens: 4096,
            multimodal: false,
        },
        tools_phases: Arc::new(StdMutex::new(Vec::new())),
        name: String::new(),
    });

    // NEW provider: smaller context (2K). Its queue has the turn response.
    let new_provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new({
            let mut dq = std::collections::VecDeque::new();
            dq.push_back(vec![
                LlmEvent::TextDelta {
                    text: "Hello from new model!".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ]);
            dq
        })),
        caps: Capabilities {
            supports_tool_choice: true,
            supports_strict_schema: true,
            supports_parallel_tools: true,
            reliable_finish_reason: true,
            max_context: 2_000,
            max_output_tokens: 4096,
            multimodal: false,
        },
        tools_phases: Arc::new(StdMutex::new(Vec::new())),
        name: String::new(),
    });

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: old_provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(200_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    // Build messages: 1 system + 19 user/assistant, each ~400 chars of
    // diverse English text (tiktoken ~4 chars/token, not the efficient
    // single-char runs that "x".repeat() produces).
    let phrase = "The quick brown fox jumps over the lazy dog. ";
    let msg_text = phrase.repeat(10); // ~450 chars
    let mut messages = vec![Message::system("system prompt")];
    for i in 0..19 {
        let role = if i % 2 == 0 {
            Role::User
        } else {
            Role::Assistant
        };
        messages.push(Message::text(role, msg_text.clone()));
    }

    // Defer the swap: the inclusive count (the published conversation plus the
    // tool-schema overhead) exceeds the new model's own compaction trigger
    // (2_000 × 0.5 = 1_000), so the pin defers for the OLD provider to
    // summarize first. Publishing is what the owning task does at turn
    // boundaries — the decision never reads a cached count.
    agent.publish_message_tokens(&messages);
    agent.set_explicit_provider(
        new_provider.clone(),
        context::ContextManager::new(2_000, 0.5),
    );
    assert!(agent.has_pending_swap(), "swap should be deferred");
    assert_eq!(
        agent.provider().model(),
        "mock",
        "old provider still active"
    );

    // Run the turn — should summarize with old provider, then complete swap.
    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The turn ran on the NEW provider → its response text.
    assert_eq!(outcome.text, "Hello from new model!");
    // The swap completed — the new provider's caps (2_000) are active.
    assert_eq!(
        agent.provider().capabilities().max_context,
        2_000,
        "swap completed — new provider's caps are active"
    );
    // Summarization rewrote the messages — the summary should be present.
    assert!(
        messages
            .iter()
            .any(|m| { m.content.as_text().contains("## Conversation summary") }),
        "messages should contain the conversation summary after model-switch summarization"
    );
    // The completion is INFORMATIONAL (bug 2027-11-02, plan 1238e0de): the
    // summarized swap reports a model_swap_summarized note and never an Error
    // — a final error made consumers that treat it as terminal (Mnemo2's
    // worker pump) mark a healthy worker failed.
    let mut events = Vec::new();
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        events.push(ev);
    }
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, AgentEvent::ModelSwapSummarized { model } if model == "mock")),
        "the completed deferred swap must report a model_swap_summarized event"
    );
    assert!(
        !events.iter().any(|ev| matches!(ev, AgentEvent::Error { .. })),
        "a completed deferred swap must not emit an Error"
    );
    // No pending swap after the turn.
    assert!(
        !agent.has_pending_swap(),
        "pending swap consumed after run_turn"
    );
}

#[tokio::test]
async fn run_turn_model_switch_interrupt_emits_paired_compact_event() {
    // LOW 2 regression test: when an interrupt arrives during model-switch
    // summarization, the turn must emit a paired end event for the
    // CompactStarted (an Error note), complete the swap, and return early.
    // Without the fix, CompactStarted would be dangling (no paired end).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // OLD provider: large context. Uses a HANGING stream (yields one delta,
    // then pends forever) so the buffered Interrupt deterministically wins
    // the unbiased `select!` in summarize_with_interrupt. A synchronous
    // MockProvider stream would race the interrupt (~12% flake rate).
    struct HangingProvider {
        caps: Capabilities,
    }
    #[async_trait]
    impl crate::provider::LlmClient for HangingProvider {
        fn capabilities(&self) -> &crate::provider::Capabilities {
            &self.caps
        }
        fn kind(&self) -> crate::provider::ProviderKind {
            crate::provider::ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock-hanging"
        }
        async fn complete(
            &self,
            _messages: &[crate::provider::Message],
            _tools: &[crate::provider::ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<futures::stream::BoxStream<'_, crate::provider::LlmEvent>>
        {
            use futures::StreamExt;
            let stream = futures::stream::once(async {
                crate::provider::LlmEvent::TextDelta {
                    text: "partial".into(),
                }
            })
            .chain(futures::stream::pending::<crate::provider::LlmEvent>());
            Ok(Box::pin(stream))
        }
    }
    let old_provider: Arc<dyn crate::provider::LlmClient> = Arc::new(HangingProvider {
        caps: Capabilities {
            supports_tool_choice: true,
            supports_strict_schema: true,
            supports_parallel_tools: true,
            reliable_finish_reason: true,
            max_context: 200_000,
            max_output_tokens: 4096,
            multimodal: false,
        },
    });

    // NEW provider: smaller context (2K). Its queue has the turn response
    // (should NOT be consumed — the interrupt returns early before the turn).
    let new_provider = Arc::new(MockProvider {
        responses: Arc::new(Mutex::new({
            let mut dq = std::collections::VecDeque::new();
            dq.push_back(vec![
                LlmEvent::TextDelta {
                    text: "Should not reach here".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ]);
            dq
        })),
        caps: Capabilities {
            supports_tool_choice: true,
            supports_strict_schema: true,
            supports_parallel_tools: true,
            reliable_finish_reason: true,
            max_context: 2_000,
            max_output_tokens: 4096,
            multimodal: false,
        },
        tools_phases: Arc::new(StdMutex::new(Vec::new())),
        name: String::new(),
    });

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: old_provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(200_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    // Build messages large enough to trigger model-switch summarization
    // (>80% of 2K = 1.6K tokens). 20 messages × ~450 chars ≈ ~2.1K tokens.
    let phrase = "The quick brown fox jumps over the lazy dog. ";
    let msg_text = phrase.repeat(10);
    let mut messages = vec![Message::system("system prompt")];
    for i in 0..19 {
        let role = if i % 2 == 0 {
            Role::User
        } else {
            Role::Assistant
        };
        messages.push(Message::text(role, msg_text.clone()));
    }

    // Defer the swap: the inclusive count (published conversation + tool-schema
    // overhead) exceeds the new model's trigger (2_000 × 0.5 = 1_000).
    agent.publish_message_tokens(&messages);
    agent.set_explicit_provider(
        new_provider.clone(),
        context::ContextManager::new(2_000, 0.5),
    );

    // Push an interrupt command BEFORE run_turn — it will be received by
    // summarize_with_interrupt's select! loop, aborting the summary.
    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    cmd_tx
        .send(crate::runtime::AgentCommand::Interrupt)
        .await
        .unwrap();

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The turn returned early due to the interrupt.
    assert!(
        outcome.stop_reason.is_some(),
        "turn should return early with a stop reason on interrupt"
    );

    // Collect all events — there must be a CompactStarted AND a paired
    // Error event mentioning the interruption (no dangling CompactStarted).
    let mut events = Vec::new();
    while let Ok(ev) = fanin_rx.try_recv() {
        events.push(ev);
    }
    let has_compact_started = events
        .iter()
        .any(|(_, ev)| matches!(ev, AgentEvent::CompactStarted));
    let has_interrupt_note = events.iter().any(
        |(_, ev)| matches!(ev, AgentEvent::Error { error, .. } if error.contains("interrupt")),
    );
    assert!(
        has_compact_started,
        "CompactStarted should be emitted before summarization"
    );
    assert!(
        has_interrupt_note,
        "a paired Error event mentioning 'interrupt' should be emitted \
         (no dangling CompactStarted)"
    );

    // The swap completed despite the interrupt (the user chose this model).
    assert_eq!(
        agent.provider().capabilities().max_context,
        2_000,
        "swap completed even on interrupt"
    );
    assert!(
        !agent.has_pending_swap(),
        "pending swap consumed even on interrupt"
    );
}

/// A provider for the over-threshold re-compaction regression test: branches
/// on the request shape. The summarizer's one-message prompt (it contains
/// "summar") gets a short summary; every model request gets the same
/// `read_files` call whose result is the big file the test writes — so the
/// context stays over the threshold even when the kept-verbatim tail
/// shrinks to a single message. Counts both call kinds; after 12 model
/// responses it returns Stop so an unguarded (pre-fix) turn still
/// terminates instead of hanging the test.
struct BranchMock {
    caps: Capabilities,
    summarizer_calls: StdMutex<usize>,
    model_calls: StdMutex<usize>,
}

#[async_trait]
impl LlmClient for BranchMock {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock"
    }
    fn provider_name(&self) -> &str {
        ""
    }
    fn record_tools_phase_ms(&self, _ms: u32) {}

    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        let is_summarizer = messages
            .last()
            .map(|m| m.content.as_text().to_lowercase().contains("summar"))
            .unwrap_or(false);
        let events = if is_summarizer {
            *self.summarizer_calls.lock().unwrap() += 1;
            vec![
                LlmEvent::TextDelta {
                    text: "## Conversation summary\n\ncompacted.".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ]
        } else {
            let n = {
                let mut calls = self.model_calls.lock().unwrap();
                *calls += 1;
                *calls
            };
            if n > 12 {
                // Pre-fix the turn would loop forever (every iteration
                // re-compacts and re-requests); stop it so the test fails
                // on assertions instead of hanging.
                vec![LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }]
            } else {
                vec![
                    // Vary the text per round — the former cross-turn
                    // repetition guard (Fix B) was removed 2027-01-24, so
                    // nothing trips on identical text anymore; this test
                    // isolates the compaction ladder (Fix A).
                    LlmEvent::TextDelta {
                        text: format!("attempt {n}"),
                    },
                    LlmEvent::ToolCallStart {
                        index: 0,
                        id: format!("call_{n}"),
                        name: "read_files".into(),
                    },
                    LlmEvent::ToolCallArgumentDelta {
                        index: 0,
                        fragment: r#"{"path":"test.txt"}"#.into(),
                    },
                    LlmEvent::Finish {
                        reason: FinishReason::ToolCalls,
                    },
                ]
            }
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

/// A provider for the compaction-raise regression test. The summarizer's prompt
/// (it contains "summar") gets a short summary; the first `tool_rounds` model
/// requests ask for a `read_files` of the TINY test file (so each round keeps the
/// conversation size roughly constant — the raised limit can therefore catch up
/// with it), and every later request gets a plain text answer that ends the
/// turn. What the test watches is that a session whose compaction cannot bring
/// the count under the fill-rate dial RAISES the effective limit and keeps
/// going, instead of re-compacting until the bounded abort fires.
struct BoundaryMock {
    caps: Capabilities,
    tool_rounds: usize,
    summarizer_calls: StdMutex<usize>,
    model_calls: StdMutex<usize>,
}

#[async_trait]
impl LlmClient for BoundaryMock {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock"
    }
    fn provider_name(&self) -> &str {
        ""
    }
    fn record_tools_phase_ms(&self, _ms: u32) {}

    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        let is_summarizer = messages
            .last()
            .map(|m| m.content.as_text().to_lowercase().contains("summar"))
            .unwrap_or(false);
        let events = if is_summarizer {
            *self.summarizer_calls.lock().unwrap() += 1;
            vec![
                LlmEvent::TextDelta {
                    text: "## Conversation summary\n\ncompacted.".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ]
        } else {
            let n = {
                let mut calls = self.model_calls.lock().unwrap();
                *calls += 1;
                *calls
            };
            if n > self.tool_rounds {
                vec![
                    LlmEvent::TextDelta {
                        text: "done.".into(),
                    },
                    LlmEvent::Finish {
                        reason: FinishReason::Stop,
                    },
                ]
            } else {
                vec![
                    LlmEvent::ToolCallStart {
                        index: 0,
                        id: format!("call_{n}"),
                        name: "read_files".into(),
                    },
                    LlmEvent::ToolCallArgumentDelta {
                        index: 0,
                        fragment: r#"{"path":"test.txt"}"#.into(),
                    },
                    LlmEvent::Finish {
                        reason: FinishReason::ToolCalls,
                    },
                ]
            }
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

#[tokio::test]
async fn over_threshold_turn_bounds_compaction_attempts() {
    // Regression (2027-01-07 live incident): a turn whose context stays
    // over the summarize threshold re-compacts EVERY iteration — each cycle
    // burns a summarizer LLM call plus a model request on a nearly
    // identical context ([system, summary, same kept-verbatim tail]),
    // which also drives byte-identical re-emission of the same tool call.
    // Observed live: ~114 LLM requests over 95 minutes with no new work,
    // and a 5,526,459-token request rejected 400 (limit 1,048,576).
    //
    // Sizing: window 20_000 (summarize_at = 10_000). The read_files result
    // is ~50K chars of diverse English (~11K tokens) — over the threshold
    // on its own, so even the escalated keep_recent=1 tail stays over and
    // the ladder must abort the turn instead of looping forever.
    let dir = tempdir().unwrap();
    let phrase = "The quick brown fox jumps over the lazy dog. ";
    std::fs::write(dir.path().join("test.txt"), phrase.repeat(1_150)).unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(BranchMock {
        caps: Capabilities {
            supports_tool_choice: true,
            supports_strict_schema: true,
            supports_parallel_tools: true,
            reliable_finish_reason: true,
            max_context: 20_000,
            max_output_tokens: 4096,
            multimodal: false,
        },
        summarizer_calls: StdMutex::new(0),
        model_calls: StdMutex::new(0),
    });

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: provider.clone(),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(20_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    // Seed a few text exchanges BEFORE the tool loop: Rule 4 (never trim
    // inside an open tool loop) otherwise blocks compaction entirely for a
    // pure tool-loop conversation, and the test would exercise the wrong
    // defect (the count ballooning with compaction unable to run). With the
    // seed, the cut lands in the text region and the re-compaction loop
    // engages: every iteration summarizes, the kept-verbatim tool-loop tail
    // keeps the count over the threshold, and the next iteration re-compacts.
    let mut messages = vec![Message::user_text("read test.txt")];
    for i in 0..3 {
        messages.push(Message::text(
            Role::Assistant,
            format!("note {i}: {}", phrase.repeat(20)),
        ));
        messages.push(Message::user_text(format!("ack {i}")));
    }

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The bound: a runaway tool loop that compaction CAN fix (the ingestion
    // caps shrink every result, so each cycle lands under the threshold and
    // re-arms the attempt budget) must still terminate — the per-turn TOTAL
    // ceiling stops it with a clear error instead of re-compacting forever.
    // Before the sendable post-condition existed this fixture exhausted the
    // stuck ladder instead; compaction now genuinely fixes the size each cycle,
    // so the ladder never fills and the total ceiling is what bounds the burn.
    let summarizer_calls = *provider.summarizer_calls.lock().unwrap();
    assert!(
        summarizer_calls <= super::turn::MAX_COMPACTIONS_PER_TURN as usize,
        "the re-compaction loop must be bounded (≤{} summarizer calls per \
         turn), got {summarizer_calls}",
        super::turn::MAX_COMPACTIONS_PER_TURN
    );
    let mut saw_churn_error = false;
    let mut compacted_events = 0usize;
    let mut finished_events = 0usize;
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        match ev {
            AgentEvent::Error { error, .. }
                if error.contains("unbounded re-compaction loop") =>
            {
                saw_churn_error = true;
            }
            AgentEvent::Compacted { .. } => compacted_events += 1,
            AgentEvent::Finished { .. } => finished_events += 1,
            _ => {}
        }
    }
    assert!(
        saw_churn_error,
        "hitting the per-turn compaction ceiling must abort the turn with a \
         clear error event"
    );
    assert!(
        compacted_events <= super::turn::MAX_COMPACTIONS_PER_TURN as usize,
        "Compacted events must be bounded too, got {compacted_events}"
    );
    assert_eq!(
        finished_events, 0,
        "the abort path must be Error-only — no trailing Finished (the \
         MAX_RETRIES terminal-exclusivity contract)"
    );
    assert_eq!(outcome.finish_reason, FinishReason::Stop);
}

#[tokio::test]
async fn boundary_session_raises_the_limit_instead_of_aborting() {
    // Backlog 11513ee5 (the fallback lever): when compaction cannot bring the
    // conversation under the fill-rate dial — the kept-verbatim tail dominates —
    // the turn must RAISE the effective limit by +10% and carry on, instead of
    // re-compacting every iteration until the bounded abort fires (the
    // 2027-01-07 shape: ~114 requests, no new work).
    //
    // Sizing: window 40_000 at fill 0.25 -> base trigger 10_000, with an
    // 8_000-token output headroom -> the raise may climb to 32_000. The seed
    // ends with a ~52K-char log message (~11K tokens), so the kept tail alone is
    // over the trigger; the mock's tool rounds read a TINY file, so a round does
    // not grow the conversation and the +10% steps can cover the tail.
    let dir = tempdir().unwrap();
    let phrase = "The quick brown fox jumps over the lazy dog. ";
    std::fs::write(dir.path().join("test.txt"), "ok").unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(BoundaryMock {
        caps: Capabilities {
            supports_tool_choice: true,
            supports_strict_schema: true,
            supports_parallel_tools: true,
            reliable_finish_reason: true,
            max_context: 40_000,
            max_output_tokens: 4_096,
            multimodal: false,
        },
        tool_rounds: 6,
        summarizer_calls: StdMutex::new(0),
        model_calls: StdMutex::new(0),
    });

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: provider.clone(),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(40_000, 0.25)
                .with_preflight(true, 8_000),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    // Small exchanges first so the compaction cut lands in the text region
    // (Rule 4 refuses to trim inside an open tool loop), then the big log message
    // that keeps the compacted result at/over the trigger.
    let big = format!("BIGLOG {}", phrase.repeat(1_150));
    let mut messages = vec![Message::user_text("summarize the log below")];
    for i in 0..3 {
        messages.push(Message::text(
            Role::Assistant,
            format!("note {i}: {}", phrase.repeat(20)),
        ));
        messages.push(Message::user_text(format!("ack {i}")));
    }
    messages.push(Message::user_text(big));

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let mut raise_notes = Vec::new();
    let mut abort_notes = 0usize;
    let mut finished_events = 0usize;
    let mut compacted_events = 0usize;
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        match ev {
            AgentEvent::Error { error, .. } => {
                let is_raise = error.contains("temporarily raising the effective limit");
                let is_abort = error.contains("context stuck over threshold")
                    || error.contains("unbounded re-compaction loop");
                if is_raise {
                    raise_notes.push(error);
                }
                if is_abort {
                    abort_notes += 1;
                }
            }
            AgentEvent::Compacted { .. } => compacted_events += 1,
            AgentEvent::Finished { .. } => finished_events += 1,
            _ => {}
        }
    }
    assert!(
        !raise_notes.is_empty(),
        "a compaction that still does not fit must raise the effective limit and \
         say so; got no raise note (abort notes: {abort_notes})"
    );
    assert_eq!(
        abort_notes, 0,
        "the boundary session must continue — no stuck/ceiling abort; raises: {raise_notes:?}"
    );
    assert!(
        finished_events >= 1,
        "the turn must finish normally after the raise(s)"
    );
    assert!(
        compacted_events <= super::turn::MAX_COMPACTIONS_PER_TURN as usize,
        "compaction count stays bounded, got {compacted_events}"
    );
    assert!(
        *provider.summarizer_calls.lock().unwrap()
            <= super::turn::MAX_COMPACTIONS_PER_TURN as usize,
        "summarizer calls stay bounded"
    );
    // The ladder's whole point: the recent content survives. A stuck
    // keep_recent=1 escalation would have dropped the over-threshold tail into
    // the summary; the raised limit keeps it verbatim.
    assert!(
        messages
            .iter()
            .any(|m| m.content.as_text().contains("BIGLOG")),
        "the recent over-threshold tail must survive the compaction cycles"
    );
    assert_eq!(outcome.finish_reason, FinishReason::Stop);
}

#[tokio::test]
async fn identical_responses_after_successful_batches_do_not_abort() {
    // Regression (2027-01-24 live incident): the model re-emitted the same
    // two-call read batch three times — every call SUCCEEDED (the model was
    // re-reading files it had already read). The former turn-level repetition
    // guard aborted the turn before the third batch executed. Post-removal,
    // identical responses after successful batches must never abort: the
    // batches all execute, no guard error is emitted, and the turn ends
    // normally when the model stops. (Error loops are owned by MAX_RETRIES;
    // within-response loops by the in-stream R10 guard.)
    let responses: Vec<Vec<LlmEvent>> = (0..3)
        .map(|i| {
            let mut r = read_files_call(0, &format!("call_a{i}"), "a.txt");
            r.extend(read_files_call(1, &format!("call_b{i}"), "b.txt"));
            r.push(LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            });
            r
        })
        .collect();
    let (outcome, messages, mut fanin_rx) = guard_test_harness(
        responses,
        "read both files",
        &[("a.txt", "contents A"), ("b.txt", "contents B")],
    )
    .await;

    // All three identical batches executed — nothing was withheld.
    let tool_results = messages.iter().filter(|m| m.role == Role::Tool).count();
    assert_eq!(
        tool_results, 6,
        "all three identical successful batches must execute"
    );
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        if let AgentEvent::Error { error, .. } = ev {
            panic!(
                "identical responses after successful batches must never abort: {error}"
            );
        }
    }
    assert_eq!(outcome.finish_reason, FinishReason::Stop);
}

#[tokio::test]
async fn legitimate_long_turn_compactions_reset_budget() {
    // L3 coverage (review round 1): the attempt-budget RESET — a turn that
    // legitimately crosses the fill rate repeatedly, each compaction
    // eventually landing under the threshold, must never hit the attempt-5
    // abort. Drives maybe_compact directly with pure TEXT messages (a
    // run_turn-shaped test cannot oscillate: the tool loop grows
    // monotonically and Rule 4's retreat keeps it verbatim, so it goes
    // stuck by design). Phase 1 pins the keep_recent=1 escalation's
    // shrinking effect: attempts 1-2 (keep_recent 6/3) keep the big text
    // tail over the threshold, attempt 3 (keep_recent=1) keeps one small
    // message and lands under, resetting the budget. Phase 2 crosses the
    // fill rate again with smaller pushes — each crossing must compact and
    // reset at attempt 1. If the reset regressed, the counter would climb
    // across crossings and the 5th would abort; if the escalation
    // regressed, phase 1 would abort at attempt 5.
    let dir = tempdir().unwrap();
    let phrase = "The quick brown fox jumps over the lazy dog. ";
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let provider = Arc::new(BranchMock {
        caps: Capabilities {
            supports_tool_choice: true,
            supports_strict_schema: true,
            supports_parallel_tools: true,
            reliable_finish_reason: true,
            max_context: 40_000,
            max_output_tokens: 4096,
            multimodal: false,
        },
        summarizer_calls: StdMutex::new(0),
        model_calls: StdMutex::new(0),
    });

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: provider.clone(),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(40_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    let dyn_provider: Arc<dyn LlmClient> = provider.clone();
    let context_manager = context::ContextManager::new(40_000, 0.5);

    let (fanin_tx, _fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut state = super::turn::TurnState::fresh();
    let mut messages = vec![Message::user_text("hello")];

    // One gated maybe_compact call — mirrors run_turn's trigger (only
    // when the count is at/over the fill-rate threshold).
    macro_rules! compact_if_over {
        () => {{
            let count = context::ContextManager::count_tokens(&messages);
            if count >= context_manager.effective_summarize_at() {
                let mut breakdown =
                    context::ContextManager::count_tokens_by_role(&messages);
                agent
                    .maybe_compact(
                        super::turn::TurnCtx {
                            agent_id: 1,
                            session_id: None,
                            provider: &dyn_provider,
                            fanin_tx: &fanin_tx,
                            cmd_rx: &mut cmd_rx,
                            state: &mut state,
                            messages: &mut messages,
                        },
                        &context_manager,
                        count,
                        &mut breakdown,
                    )
                    .await
            } else {
                None
            }
        }};
    }

    // Phase 1 — the escalation: six ~26K-token text messages (~156K over
    // the 20K threshold). Attempts 1-2 (keep_recent 6 or 3) keep the big
    // tail over; attempt 3 (keep_recent=1) keeps one small message and
    // lands under, resetting the budget.
    for i in 0..6 {
        messages.push(Message::text(
            Role::Assistant,
            format!("note {i}: {}", phrase.repeat(2500)),
        ));
        messages.push(Message::user_text(format!("ack {i}")));
    }
    for _ in 0..6 {
        let outcome = compact_if_over!();
        assert!(
            outcome.is_none(),
            "the escalation cycle must land under and reset, not abort"
        );
    }

    // Phase 2 — repeated fill-rate crossings with ~3K-token pushes: each
    // crossing compacts at attempt 1 (the small tail lands under) and
    // resets. Two crossings happen within the rounds below.
    for round in 0..16 {
        messages.push(Message::text(
            Role::Assistant,
            format!("round {round}: {}", phrase.repeat(275)),
        ));
        messages.push(Message::user_text(format!("ack {round}")));
        let outcome = compact_if_over!();
        assert!(
            outcome.is_none(),
            "a legitimate long turn (each compaction landing under the \
             threshold) must never hit the attempt-5 abort"
        );
    }

    // The escalation cycle (3 calls) plus two phase-2 crossings — the
    // budget reset each time (otherwise the 5th attempt would have
    // aborted above).
    let summarizer_calls = *provider.summarizer_calls.lock().unwrap();
    assert!(
        summarizer_calls >= 5,
        "expected the escalation cycle plus repeated fill-rate crossings, \
         got {summarizer_calls}"
    );
}

#[tokio::test]
async fn compaction_invalidates_the_recall_delta_cache() {
    // Recall-delta lever (backlog 30bacfa2): a compaction rewrites the
    // conversation, so whatever the volatile tail injected earlier is gone —
    // the same (id, content hash) must render in FULL again afterwards.
    // Without the epoch bump the model would get a reference to text that is
    // nowhere in the request.
    use crate::agent::recall_delta::{content_hash, DeltaDecision};

    let dir = tempdir().unwrap();
    let phrase = "The quick brown fox jumps over the lazy dog. ";
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(BranchMock {
        caps: Capabilities {
            supports_tool_choice: true,
            supports_strict_schema: true,
            supports_parallel_tools: true,
            reliable_finish_reason: true,
            max_context: 40_000,
            max_output_tokens: 4096,
            multimodal: false,
        },
        summarizer_calls: StdMutex::new(0),
        model_calls: StdMutex::new(0),
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: provider.clone(),
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(40_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    );
    let dyn_provider: Arc<dyn LlmClient> = provider.clone();
    let context_manager = context::ContextManager::new(40_000, 0.5);
    let (fanin_tx, _fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut state = super::turn::TurnState::fresh();
    let mut messages = vec![Message::user_text("hello")];

    let hash = content_hash("semantic", "Title", "body");
    {
        let mut cache = agent.session.recall_delta.lock().unwrap();
        assert_eq!(cache.decide("id-1", hash), DeltaDecision::Full);
        assert_eq!(
            cache.decide("id-1", hash),
            DeltaDecision::Elide { injected_turn: 0 },
            "the same (id, hash) is elidable before any compaction"
        );
    }

    for i in 0..6 {
        messages.push(Message::text(
            Role::Assistant,
            format!("note {i}: {}", phrase.repeat(2500)),
        ));
        messages.push(Message::user_text(format!("ack {i}")));
    }
    let mut rewrote = false;
    for _ in 0..6 {
        let count = context::ContextManager::count_tokens(&messages);
        if count < context_manager.effective_summarize_at() {
            break;
        }
        let before_calls = *provider.summarizer_calls.lock().unwrap();
        let mut breakdown = context::ContextManager::count_tokens_by_role(&messages);
        let outcome = agent
            .maybe_compact(
                super::turn::TurnCtx {
                    agent_id: 1,
                    session_id: None,
                    provider: &dyn_provider,
                    fanin_tx: &fanin_tx,
                    cmd_rx: &mut cmd_rx,
                    state: &mut state,
                    messages: &mut messages,
                },
                &context_manager,
                count,
                &mut breakdown,
            )
            .await;
        assert!(outcome.is_none(), "the compaction must not abort");
        if *provider.summarizer_calls.lock().unwrap() > before_calls {
            rewrote = true;
            break;
        }
    }
    assert!(
        rewrote,
        "the scenario must actually summarize (no summary ran), otherwise this \
         test proves nothing"
    );

    let mut cache = agent.session.recall_delta.lock().unwrap();
    assert_eq!(
        cache.decide("id-1", hash),
        DeltaDecision::Full,
        "a compaction must retire the epoch so the next recall renders in full"
    );
}

#[tokio::test]
async fn skill_override_beats_explicit_picker_pin() {
    // Regression (2026-09-04 user report): after the 2026-08-22 picker-pin fix,
    // `resolve_turn_provider` returned the explicit picker pin BEFORE any
    // resolver lookup — so a configured `[models.skill.merge_to_main]` never
    // applied once the user had ever used the per-agent model picker. The
    // intended precedence is:
    //   skill override > picker pin > forced/subagent/state overrides
    // so a skill turn still runs on the skill's configured model even when a
    // pin is set, while the pin still beats state overrides (2026-08-22 stays
    // fixed). This test fails on the overcorrected pin-first code (returns the
    // pin model) and passes after the skill-before-pin reorder.
    use crate::agent::context::ContextManager;
    use crate::config::{Endpoint, GeneralConfig, ModelRef, ModelsConfig};
    use crate::model_resolver::ConfigModelResolver;
    use std::collections::HashMap;

    /// A provider whose `model()` returns a fixed id — resolution only inspects
    /// the id, so `complete` is never reached.
    struct FixedModelProvider {
        model: &'static str,
    }
    #[async_trait::async_trait]
    impl crate::provider::LlmClient for FixedModelProvider {
        fn capabilities(&self) -> &Capabilities {
            const C: Capabilities = Capabilities {
                supports_tool_choice: true,
                supports_strict_schema: true,
                supports_parallel_tools: true,
                reliable_finish_reason: true,
                max_context: 128_000,
                max_output_tokens: 4096,
                multimodal: false,
            };
            &C
        }
        fn kind(&self) -> crate::provider::ProviderKind {
            crate::provider::ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            self.model
        }
        async fn complete(
            &self,
            _messages: &[crate::provider::Message],
            _tools: &[crate::provider::ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<futures::stream::BoxStream<'_, crate::provider::LlmEvent>>
        {
            unreachable!("resolve_turn_provider must not call complete")
        }
    }

    let mut skill_map = HashMap::new();
    skill_map.insert(
        "merge_to_main".into(),
        ModelRef {
            endpoint: "openai".into(),
            model: "skill-deepseek".into(),
            reasoning_effort: None,
        },
    );
    let config = crate::config::Config {
        general: GeneralConfig {
            models: ModelsConfig {
                // State override differs from both the pin and the skill model,
                // so we can assert pin still beats state while skill beats pin.
                planning: Some(ModelRef {
                    endpoint: "openai".into(),
                    model: "planning-o3".into(),
                    reasoning_effort: None,
                }),
                skill: skill_map,
                ..ModelsConfig::default()
            },
            ..GeneralConfig::default()
        },
        endpoints: vec![Endpoint {
            name: "openai".into(),
            base_url: "https://api.openai.com/v1/".into(),
            models: vec![
                "planning-o3".into(),
                "picker-kimi".into(),
                "skill-deepseek".into(),
            ],
            ..Endpoint::test_default()
        }],
        pricing: vec![],
        tiers: Default::default(),
        keys: Default::default(),
        mcp: Vec::new(),
        projects: Default::default(),
    };
    let resolver = Arc::new(ConfigModelResolver::new(
        Arc::new(std::sync::RwLock::new(config)),
        Arc::new(crate::provider::trace::LlmRequestLog::new()),
    ));

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    let default_provider: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "default-model",
    });
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: default_provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver);

    // Pin the picker to a model distinct from both the skill and state overrides.
    let picked: Arc<dyn crate::provider::LlmClient> = Arc::new(FixedModelProvider {
        model: "picker-kimi",
    });
    agent.set_explicit_provider(picked, ContextManager::new(128_000, 0.5));

    // 2026-08-22 must stay fixed: pin still beats a plain state override.
    let (provider, _cm) = agent
        .resolve_turn_provider(None)
        .await
        .expect("pinned provider should resolve for state turns");
    assert_eq!(
        provider.model(),
        "picker-kimi",
        "picker pin must still beat state overrides (2026-08-22)"
    );

    // The regression: with an active skill that has a configured override,
    // the skill model must win over the pin.
    let (provider, _cm) = agent
        .resolve_turn_provider(Some("merge_to_main"))
        .await
        .expect("skill override should resolve even with a picker pin");
    assert_eq!(
        provider.model(),
        "skill-deepseek",
        "configured [models.skill.merge_to_main] must beat the picker pin"
    );
}

#[tokio::test]
async fn run_turn_uses_resolved_override_provider() {
    // T1 (turn wiring): a turn whose resolver returns an override must talk to
    // the override provider, not the loop's default. We inject a canned
    // resolver that always returns a provider whose model() is "override-model",
    // and assert the turn's completion came from that provider (via the model
    // id recorded on the captured request).
    use crate::config::ModelRef;
    use crate::model_resolver::{ModelContext, ModelResolver};
    use std::sync::Mutex as StdMutex;

    /// A resolver that always returns a fixed provider (built once), ignoring
    /// the context. Records that `resolve` was called.
    struct CannedResolver {
        provider: Arc<dyn LlmClient>,
        called: StdMutex<bool>,
    }

    #[async_trait::async_trait]
    impl ModelResolver for CannedResolver {
        fn resolve(&self, _ctx: ModelContext) -> Option<ModelRef> {
            *self.called.lock().unwrap() = true;
            Some(ModelRef {
                endpoint: "canned".into(),
                model: "override-model".into(),
                reasoning_effort: None,
            })
        }
        fn build_turn_provider(
            &self,
            _model: &ModelRef,
            _fill_rate: f64,
        ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
            Some((
                self.provider.clone(),
                context::ContextManager::new(128_000, 0.5),
            ))
        }
    }

    /// A provider that records the model id it was asked for and returns a
    /// canned stop. Its `model()` returns "override-model" so we can tell it
    /// apart from the default.
    struct RecordingProvider {
        model: &'static str,
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for RecordingProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            self.model
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            Ok(Box::pin(futures::stream::iter(vec![
                LlmEvent::TextDelta {
                    text: "from-override".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ])))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // The loop's DEFAULT provider is "default-model"; the resolver overrides
    // with "override-model".
    let default_provider: Arc<dyn LlmClient> = Arc::new(RecordingProvider {
        model: "default-model",
        caps: Capabilities::openai(),
    });
    let override_provider: Arc<dyn LlmClient> = Arc::new(RecordingProvider {
        model: "override-model",
        caps: Capabilities::openai(),
    });
    let resolver = Arc::new(CannedResolver {
        provider: override_provider,
        called: StdMutex::new(false),
    });

    let agent = AgentLoop::new(
        test_config(default_provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver.clone());

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hi")];

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The resolver was consulted and the override provider's text came back.
    assert!(*resolver.called.lock().unwrap(), "resolver was consulted");
    assert_eq!(outcome.text, "from-override");
}

#[tokio::test]
async fn run_turn_switches_to_skill_model_after_midturn_skill_start() {
    // Regression (2026-08-18): the agent can call `skill_start` MID-TURN
    // (e.g. finish → Complete → skill_start("merge_to_main") all inside one
    // turn, as the merge_to_main skill run did). The per-context model
    // resolution used to snapshot the provider once at turn start, so every
    // request after the mid-turn skill_start kept the pre-skill model — the
    // `[models.skill.merge_to_main]` override was never applied. The fix
    // re-resolves the provider at the top of every loop iteration, so the
    // request AFTER the skill_start tool call must be served by the skill's
    // override provider. This test fails on the pre-fix code (round 2 hits
    // the default provider, whose text is "from-default") and passes after.
    use crate::config::ModelRef;
    use crate::model_resolver::{ModelContext, ModelResolver};
    use crate::app::skill::{SkillRegistry, SkillSpec};
    use crate::app::tool::workflow::skill::SkillStartTool;
    use crate::app::workflow::WorkflowState;
    use std::sync::Mutex as StdMutex2;

    /// A resolver that returns an override ONLY while the named skill is
    // active — mirrors ConfigModelResolver's `[models.skill.<name>]` lookup.
    struct SkillScopedResolver {
        provider: Arc<dyn LlmClient>,
        skill: &'static str,
        called: StdMutex2<bool>,
    }
    #[async_trait::async_trait]
    impl ModelResolver for SkillScopedResolver {
        fn resolve(&self, ctx: ModelContext) -> Option<ModelRef> {
            if ctx
                .route
                .slots
                .iter()
                .any(|s| s == &format!("skill:{}", self.skill))
            {
                *self.called.lock().unwrap() = true;
                Some(ModelRef {
                    endpoint: "skill-ep".into(),
                    model: "skill-model".into(),
                    reasoning_effort: None,
                })
            } else {
                None
            }
        }
        fn build_turn_provider(
            &self,
            _model: &ModelRef,
            _fill_rate: f64,
        ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
            if self.skill_model_active() {
                Some((
                    self.provider.clone(),
                    context::ContextManager::new(128_000, 0.5),
                ))
            } else {
                None
            }
        }
        // The resolver trait has no extra method; keep the gate inside
        // build via the same condition (a real resolver builds for whatever
        // resolve returned, and resolve only fires while the skill is
        // active, so the condition below is only reached in that case).
        // This helper exists purely to document the invariant.
    }
    impl SkillScopedResolver {
        fn skill_model_active(&self) -> bool {
            *self.called.lock().unwrap()
        }
    }

    /// Provider that emits a fixed text + Stop; distinguishes the skill
    /// override provider from the default by the text it returns.
    struct FixedTextProvider {
        text: &'static str,
        caps: Capabilities,
    }
    #[async_trait::async_trait]
    impl LlmClient for FixedTextProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "skill-model"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            Ok(Box::pin(futures::stream::iter(vec![
                LlmEvent::TextDelta {
                    text: self.text.into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ])))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    // The skill library with a skill available from Planning.
    let mut skills = SkillRegistry::new();
    skills.insert(SkillSpec {
        name: "merge_to_main".into(),
        available_in: vec![WorkflowState::Planning, WorkflowState::Complete],
        target_state: WorkflowState::Planning,
        tools: vec!["skill_end".into(), "file_read".into()],
        prompt: "Merge the branch into main.".into(),
    });
    let skills = Arc::new(crate::app::skill::SkillLibrary::from_registry(
        dir.path().join("skills"),
        skills,
    ));
    registry.register(Box::new(SkillStartTool::new(workflow.clone(), skills)));
    let registry = Arc::new(registry);

    // Default provider round 1: call skill_start mid-turn. Round 2 (only
    // reached on the broken pre-fix code): distinguishable text so the
    // final assertion fails loudly instead of vacuously passing.
    let default_provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_skill".into(),
                name: "skill_start".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"skill":"merge_to_main"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![
            LlmEvent::TextDelta {
                text: "from-default".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let resolver = Arc::new(SkillScopedResolver {
        provider: Arc::new(FixedTextProvider {
            text: "from-skill-model",
            caps: Capabilities::openai(),
        }),
        skill: "merge_to_main",
        called: StdMutex2::new(false),
    });

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: default_provider,
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver.clone());

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("merge it")];

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The skill is active and the skill override fired.
    assert_eq!(
        workflow.lock().await.state(),
        WorkflowState::Skill,
        "skill_start must have transitioned the workflow"
    );
    assert!(
        *resolver.called.lock().unwrap(),
        "the skill-scoped resolver must have been consulted"
    );
    // THE regression assertion: the request after mid-turn skill_start must
    // come from the skill override provider, not the default snapshot.
    assert_eq!(
        outcome.text, "from-skill-model",
        "the request after a mid-turn skill_start must be served by the skill's override model"
    );
}

#[tokio::test]
async fn mid_turn_skill_model_switch_emits_model_changed_events() {
    // Regression (2026-04-20, user report): when a mid-turn skill_start
    // switches the effective model via `[models.skill.<name>]`, the UI must
    // be told — the per-turn override path updated `resolved_model` but
    // never emitted ModelChanged, so the toolbar/tab kept showing the
    // pre-skill model ("the skill moved us to grok but the toolbar never
    // updated"). This test fails on pre-fix code (zero ModelChanged events)
    // and passes after: one event for the override, one for the revert when
    // the skill ends mid-turn.
    use crate::config::ModelRef;
    use crate::model_resolver::{ModelContext, ModelResolver};
    use crate::app::skill::{SkillRegistry, SkillSpec};
    use crate::app::tool::workflow::skill::{SkillEndTool, SkillStartTool};
    use crate::app::workflow::WorkflowState;

    /// Resolver returning an override only while `merge_to_main` is active —
    /// mirrors ConfigModelResolver's `[models.skill.merge_to_main]` lookup.
    /// The override carries a per-context reasoning_effort ("low") and
    /// implements `display_effort_for` like ConfigModelResolver does, so the
    /// flip test can assert the effort rides the ModelChanged events
    /// (backlog 51dab4da).
    struct SkillScopedResolver {
        provider: Arc<dyn LlmClient>,
        skill: &'static str,
    }
    #[async_trait::async_trait]
    impl ModelResolver for SkillScopedResolver {
        fn resolve(&self, ctx: ModelContext) -> Option<ModelRef> {
            if ctx
                .route
                .slots
                .iter()
                .any(|s| s == &format!("skill:{}", self.skill))
            {
                Some(ModelRef {
                    endpoint: "skill-ep".into(),
                    model: "skill-model".into(),
                    reasoning_effort: Some("low".into()),
                })
            } else {
                None
            }
        }
        fn build_turn_provider(
            &self,
            _model: &ModelRef,
            _fill_rate: f64,
        ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
            Some((
                self.provider.clone(),
                context::ContextManager::new(128_000, 0.5),
            ))
        }
        fn display_effort_for(&self, model: &ModelRef) -> Option<String> {
            // Mirrors ConfigModelResolver: the ref's override, display-space.
            model.reasoning_effort.clone()
        }
    }

    /// The skill override provider (model id "skill-model"): its single
    /// scripted request calls `skill_end`, so the override also REVERTS
    /// mid-turn and the default provider serves the next request.
    struct SkillModelProvider {
        caps: Capabilities,
    }
    #[async_trait::async_trait]
    impl LlmClient for SkillModelProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "skill-model"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            Ok(Box::pin(futures::stream::iter(vec![
                LlmEvent::ToolCallStart {
                    index: 0,
                    id: "call_end".into(),
                    name: "skill_end".into(),
                },
                LlmEvent::ToolCallArgumentDelta {
                    index: 0,
                    fragment: "{}".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::ToolCalls,
                },
            ])))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let mut registry = ToolRegistry::new();
    let mut skills = SkillRegistry::new();
    skills.insert(SkillSpec {
        name: "merge_to_main".into(),
        available_in: vec![WorkflowState::Planning, WorkflowState::Complete],
        target_state: WorkflowState::Planning,
        tools: vec!["skill_end".into(), "file_read".into()],
        prompt: "Merge the branch into main.".into(),
    });
    let skills = Arc::new(crate::app::skill::SkillLibrary::from_registry(
        dir.path().join("skills"),
        skills,
    ));
    registry.register(Box::new(SkillStartTool::new(workflow.clone(), skills)));
    registry.register(Box::new(SkillEndTool::new(workflow.clone())));
    let registry = Arc::new(registry);

    // Default provider: round 1 calls skill_start mid-turn; round 2 (served
    // after the skill ends and the override reverts) returns distinguishable
    // text + Stop.
    let default_provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_skill".into(),
                name: "skill_start".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"skill":"merge_to_main"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![
            LlmEvent::TextDelta {
                text: "back-to-default".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));

    let resolver = Arc::new(SkillScopedResolver {
        provider: Arc::new(SkillModelProvider {
            caps: Capabilities::openai(),
        }),
        skill: "merge_to_main",
    });

    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider: default_provider,
            tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver);

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("merge it")];

    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);

    let mut events = Vec::new();
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        events.push(event);
    }
    let model_events: Vec<(String, Option<String>)> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ModelChanged {
                model,
                reasoning_effort,
                ..
            } => Some((model.clone(), reasoning_effort.clone())),
            _ => None,
        })
        .collect();
    // THE regression assertions: the override emits ModelChanged("skill-model")
    // when the skill starts, and ModelChanged("mock") (the default provider's
    // model) when the skill ends and the resolution falls back. The override's
    // per-context effort ("low") rides the first event; the fallback carries
    // None (this test loop has no factory-stamped default effort — the UI
    // falls back) — backlog 51dab4da: the status bar must show the effort of
    // the model actually serving, never a stale value.
    assert_eq!(
        model_events,
        vec![
            ("skill-model".to_string(), Some("low".to_string())),
            ("mock".to_string(), None),
        ],
        "a mid-turn skill model switch must emit ModelChanged(override, its effort) then ModelChanged(default)"
    );
    assert_eq!(
        outcome.text, "back-to-default",
        "after skill_end the default provider must serve the next request"
    );
}

#[tokio::test]
async fn no_model_override_no_model_changed_events() {
    // Companion guard: with no per-context override in play, a turn must NOT
    // emit ModelChanged (no event spam — the label stays as-is when nothing
    // changed).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider::single(vec![
        LlmEvent::TextDelta { text: "hi".into() },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("hello")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);

    let mut model_changed_count = 0usize;
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if matches!(event, AgentEvent::ModelChanged { .. }) {
            model_changed_count += 1;
        }
    }
    assert_eq!(
        model_changed_count, 0,
        "no override in play → no ModelChanged events"
    );
}

/// Poll the savings ledger until `matches` accepts a row, or `timeout`
/// elapses. `AgentLoop::record_savings_event` spawns its durable write
/// (fire-and-forget), so a row a turn emitted can land AFTER the turn
/// returned — a single read right after the turn races a slow runner.
/// Returns the matching read, or the last read on timeout, so the caller
/// keeps asserting against what is actually in the ledger.
async fn wait_for_savings_row(
    store: &Arc<dyn crate::memory::MemoryStoreTrait>,
    matches: impl Fn(&crate::memory::SavingsEvent) -> bool,
    timeout: std::time::Duration,
) -> Vec<crate::memory::SavingsEvent> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let rows = store.savings_events_rows(None).await.unwrap();
        if rows.iter().any(&matches) {
            return rows;
        }
        if std::time::Instant::now() >= deadline {
            return rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn recall_delta_elides_a_repeat_recall_but_not_a_new_one() {
    // Recall-delta lever, end-to-end (backlog 30bacfa2): turn 1 injects the
    // recalled memory in FULL; turn 2 recalls the same (id, content hash) and
    // renders the compact reference instead of the snippet — while a memory
    // written between the turns arrives in full, and the elision is recorded
    // in the savings ledger. With the lever OFF, turn 2 re-sends the snippet
    // exactly as before.
    // M1 is deliberately LONGER than the 160-char render cap: swapping a
    // full-length snippet for the reference only pays off when the snippet is
    // near the cap — for a short memory the reference is no smaller, and the
    // lever's `after >= before` guard correctly keeps the full form.
    const M1: &str = "how to merge feature branches into main safely: rebase the working branch onto main, run the whole test suite, then land through the approved merge path so the history stays linear and the protected branch is never pushed directly";
    const M1_HEAD: &str = "how to merge feature branches into main safely";
    const M2: &str = "steps to merge a release branch into main";

    async fn two_turns(
        enable_lever: bool,
        add_second_memory: bool,
    ) -> (Arc<dyn crate::memory::MemoryStoreTrait>, Vec<String>) {
        let dir = tempdir().unwrap();
        let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
        let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
        let registry = make_registry((*sandbox).clone(), workflow.clone());
        let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
        let store: Arc<dyn crate::memory::MemoryStoreTrait> =
            Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
        store
            .write(crate::memory::Memory::new(
                MemoryTier::Semantic,
                "merge instructions",
                M1,
                1_700_000_000,
            ))
            .await
            .unwrap();

        let scripted = MockProvider::sequence(vec![
            vec![
                LlmEvent::TextDelta {
                    text: "one".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ],
            vec![
                LlmEvent::TextDelta {
                    text: "two".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ],
        ]);
        let provider = Arc::new(RecordingProvider::new(scripted));
        let probe = provider.clone();
        let agent = AgentLoop::new(
            AgentLoopConfig {
                provider,
                tools: registry,
                workflow: crate::app::workflow::as_handle(workflow.clone()),
                sandbox,
                safety_mode: SafetyMode::Autonomous,
                context_manager: context::ContextManager::new(128_000, 0.5),
                memory: Some(store.clone()),
                vision: None,
            },
            crate::project::Constitution::default(),
        );
        let agent = if enable_lever {
            agent.with_optimizer(Arc::new(std::sync::RwLock::new(
                crate::config::OptimizerConfig::default(),
            )))
        } else {
            agent
        };

        let (fanin_tx, _fanin_rx) = mpsc::channel(64);
        let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
        let mut messages = vec![Message::user_text("merge it")];
        agent
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap();

        // A second, equally-matching memory can land between the turns: the
        // lever-ON run uses it to prove a newly recalled memory arrives in
        // full. The lever-OFF run leaves it out so both of its turns see the
        // same corpus, which is what makes its byte-equality check exact.
        if add_second_memory {
            store
                .write(crate::memory::Memory::new(
                    MemoryTier::Procedural,
                    "merge checklist",
                    M2,
                    1_700_000_100,
                ))
                .await
                .unwrap();
        }

        // Turn 2 — a fresh turn, so the per-turn recall cache does not carry.
        messages.push(Message::user_text("merge it"));
        agent
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap();

        (store, probe.request_tails())
    }

    let (store_on, tails_on) = two_turns(true, true).await;
    assert_eq!(tails_on.len(), 2, "one provider request per turn");
    let turn1 = &tails_on[0];
    let turn2 = &tails_on[1];
    assert!(
        turn1.contains(M1_HEAD),
        "turn 1 injects the full snippet: {turn1}"
    );
    assert!(
        !turn1.contains("unchanged since injection"),
        "nothing is elidable on the first sighting: {turn1}"
    );
    assert!(
        turn2.contains("unchanged since injection (turn 1)"),
        "turn 2 renders the compact reference: {turn2}"
    );
    assert!(
        !turn2.contains(M1_HEAD),
        "the repeat recall must not re-send the snippet: {turn2}"
    );
    assert!(
        turn2.contains("merge instructions"),
        "the reference still names the memory: {turn2}"
    );
    assert!(
        turn2.contains(M2),
        "a newly recalled memory arrives in full: {turn2}"
    );
    assert!(
        turn2.contains("memory_search"),
        "the reference points at the re-read tool: {turn2}"
    );

    // The elision reaches the savings ledger (the write is spawned, so poll).
    let row = wait_for_savings_row(
        &store_on,
        |r| r.kind == "recall_delta",
        std::time::Duration::from_secs(5),
    )
    .await
    .into_iter()
    .find(|r| r.kind == "recall_delta")
    .expect("a recall_delta savings row must reach the ledger");
    assert!(
        row.tokens_before > row.tokens_after,
        "the reference block must be the smaller form: {row:?}"
    );

    // Lever OFF: turn 2 re-sends the snippet byte-for-byte as it did before,
    // and nothing reaches the ledger.
    let (store_off, tails_off) = two_turns(false, false).await;
    let turn1_off = &tails_off[0];
    let turn2_off = &tails_off[1];
    assert!(
        turn1_off.contains(M1_HEAD),
        "the first sighting serves the snippet: {turn1_off}"
    );
    assert!(
        turn2_off.contains(M1_HEAD),
        "the lever OFF path keeps re-sending the snippet: {turn2_off}"
    );
    assert!(
        !turn2_off.contains("unchanged since injection"),
        "no reference is rendered when the lever is off: {turn2_off}"
    );
    // Byte equality, not containment: the repeat serves the exact entry the
    // first sighting served, so the OFF path is today's rendering untouched.
    fn m1_entry(tail: &str) -> &str {
        let start = tail
            .find("[semantic] merge instructions")
            .expect("the recalled entry is present");
        let rest = &tail[start..];
        let end = rest.find("\n\n").expect("the entry ends with a blank line") + 2;
        &rest[..end]
    }
    assert_eq!(
        m1_entry(turn1_off),
        m1_entry(turn2_off),
        "with the lever off the repeat is byte-identical to the first serve"
    );
    assert!(
        store_off
            .savings_events_rows(None)
            .await
            .unwrap()
            .iter()
            .all(|r| r.kind != "recall_delta"),
        "the lever OFF path records no savings row"
    );
}

#[tokio::test]
async fn recall_feedback_dismissed_row_never_reinjects_this_session() {
    // Session dismissal (backlog c68a8c3b), end-to-end: turn 1 recalls both
    // merge-topic rows; turn 2 calls recall_feedback dismissing M1's id;
    // turn 3 re-runs the same query — M1 must NOT re-inject while M2 still
    // does, and the store row must survive untouched (dismissal is
    // injection-scoped, never a delete).
    const M1: &str = "how to merge feature branches into main safely: rebase the working branch onto main, run the whole test suite, then land through the approved merge path so the history stays linear";
    const M1_HEAD: &str = "how to merge feature branches into main safely";
    const M2: &str = "steps to merge a release branch into main";

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    // Registry with ONLY recall_feedback — the dismissal tool and the
    // loop's injector share one per-loop Arc.
    let dismissed: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(crate::tool::memory::RecallFeedbackTool::new(
        dismissed.clone(),
    )));
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    let m1_id = store
        .write(crate::memory::Memory::new(
            MemoryTier::Semantic,
            "merge instructions",
            M1,
            1_700_000_000,
        ))
        .await
        .unwrap();
    store
        .write(crate::memory::Memory::new(
            MemoryTier::Procedural,
            "merge checklist",
            M2,
            1_700_000_100,
        ))
        .await
        .unwrap();

    let scripted = MockProvider::sequence(vec![
        // Turn 1: text only — recalls M1 + M2 in full.
        vec![
            LlmEvent::TextDelta { text: "one".into() },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        // Turn 2: the model dismisses M1 via recall_feedback ...
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_dismiss".into(),
                name: "recall_feedback".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: format!(r#"{{"dismissed":["{}"]}}"#, m1_id),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        // ... then finishes the turn with text.
        vec![
            LlmEvent::TextDelta { text: "two".into() },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        // Turn 3: same query — the dismissal must hold.
        vec![
            LlmEvent::TextDelta {
                text: "three".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]);
    let provider = Arc::new(RecordingProvider::new(scripted));
    let probe = provider.clone();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: Arc::new(registry),
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_dismissed_recall(dismissed.clone());

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("merge it")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    messages.push(Message::user_text("merge it"));
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    messages.push(Message::user_text("merge it"));
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let tails = probe.request_tails();
    let turn1 = &tails[0];
    let turn3 = tails.last().unwrap();
    assert!(
        turn1.contains(M1_HEAD) && turn1.contains("merge checklist"),
        "turn 1 recalls both rows: {turn1}"
    );
    assert!(
        !turn3.contains(M1_HEAD),
        "the dismissed row never re-injects: {turn3}"
    );
    assert!(
        turn3.contains("merge checklist"),
        "the undismissed row still injects: {turn3}"
    );
    // Dismissal never deletes: the row still ranks in the store's own
    // recall path (the injector filter is render-scoped only).
    let hits = store
        .recall_peek("merge it", &crate::memory::MemoryFilter::new().limit(5))
        .await
        .unwrap();
    assert!(
        hits.iter().any(|sm| sm.memory.id == m1_id),
        "the dismissed row still ranks in the store — dismissal is injection-scoped: {hits:?}"
    );
}

#[tokio::test]
async fn plan_active_recall_ranks_the_plans_own_records_above_generic_rows() {
    // Task-scoped ranking (backlog c68a8c3b), end-to-end: with a plan
    // active whose goal+context is all quokka-gallery vocabulary and a
    // user message ("merge it") that generically matches the merge-topic
    // record, the recall block must rank the PLAN's own record above the
    // generic one. Pre-fix (the query = the last message ALONE) the
    // generic row outranks the plan's row (or the plan's row never
    // makes the cut) — red.
    const PLAN_GOAL: &str = "Ship the quokka gallery: rotate the quokka image viewer so the quokka photos render upright in the gallery grid";
    const PLAN_CONTEXT: &str = "The quokka viewer currently renders rotated quokka photos; the gallery grid needs upright quokka image thumbnails. The quokka photo test fails on the rotated fixture.";
    const P: &str = "quokka gallery fix: rotate the quokka image viewer so quokka photos render upright in the gallery grid, per the quokka photo test";
    const G: &str = "how to merge feature branches into main safely: rebase the working branch onto main, run the whole test suite, then land through the approved merge path";

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    workflow
        .lock()
        .await
        .create_plan(
            "Quokka gallery upright photos",
            PLAN_GOAL,
            PLAN_CONTEXT,
            vec!["Fix the quokka viewer".into()],
        )
        .unwrap();
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    store
        .write(crate::memory::Memory::new(
            MemoryTier::Semantic,
            "rotate quokka thumbnails", // P — the plan's own record
            P,
            1_700_000_000,
        ))
        .await
        .unwrap();
    store
        .write(crate::memory::Memory::new(
            MemoryTier::Semantic,
            "merge instructions", // G — generic, matches the message alone
            G,
            1_700_000_100,
        ))
        .await
        .unwrap();

    let scripted = MockProvider::sequence(vec![vec![
        LlmEvent::TextDelta { text: "ok".into() },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]]);
    let provider = Arc::new(RecordingProvider::new(scripted));
    let probe = provider.clone();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("merge it")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let tail = &probe.request_tails()[0];
    let p_pos = tail
        .find("rotate quokka thumbnails")
        .expect("the plan's own record injects");
    let g_pos = tail
        .find("merge instructions")
        .expect("the generic row injects");
    assert!(
        p_pos < g_pos,
        "with a plan active, the plan's own record outranks the generic match: {tail}"
    );
}

#[test]
fn recall_query_text_caps_plan_text_and_falls_back_to_the_message() {
    use crate::agent::turn::recall_query_text;
    // No plan — exactly today's single-message query.
    assert_eq!(recall_query_text("merge it", None), "merge it");
    // Blank plan text is treated as absent.
    assert_eq!(recall_query_text("merge it", Some("   ")), "merge it");
    // A plan rides along under its marked header.
    assert_eq!(
        recall_query_text("merge it", Some("quokka gallery")),
        "merge it\n\n[ACTIVE PLAN — goal+context]\nquokka gallery"
    );
    const HEADER: &str = "\n\n[ACTIVE PLAN — goal+context]\n";
    // Oversized plan text is cut at a whitespace boundary (never
    // mid-word): 2 002 bytes of "quokka " repetitions.
    let long = "quokka ".repeat(286);
    let capped = recall_query_text("merge it", Some(&long));
    let plan = &capped["merge it".len() + HEADER.len()..];
    assert!(plan.len() <= 1_000, "the cap holds: {}", plan.len());
    assert!(
        plan.ends_with("quokka"),
        "the cut lands at a whitespace boundary (never mid-word): {plan:?}"
    );
    // Multibyte safety: a CJK-only plan (no whitespace) is hard-cut at
    // the cap, always on a char boundary — never mid-UTF-8-sequence.
    let cjk = "照片旋转".repeat(400); // 4 800 bytes, 3 bytes per char
    let capped_cjk = recall_query_text("merge it", Some(&cjk));
    let plan_cjk = &capped_cjk["merge it".len() + HEADER.len()..];
    assert!(plan_cjk.len() <= 1_000);
    assert_eq!(
        plan_cjk.len() % 3,
        0,
        "the hard cut lands on a char boundary"
    );
}

#[tokio::test]
async fn auto_recall_emits_memory_recalled_event() {
    // Regression (2026-04-20, user request + review finding 1): the per-turn
    // AUTO-recall injected memories into the prompt invisibly — there must be
    // a notification when memory is accessed — but it must fire ONCE per
    // FRESH recall, not on every cache-reuse iteration. This is a
    // TWO-iteration turn: round 1 is a small read_files, kept small so this
    // test isolates the cache-reuse path (under the OLD code a > 4096-byte
    // result would have separately invalidated the cache — that invalidation
    // was removed 2026-08-20 and is covered by
    // large_tool_result_does_not_reemit_memory_recalled), round 2 reuses the
    // cached recall. Pre-fix code emits the event twice (once per iteration);
    // the fix emits exactly one.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    // A tiny file for the round-1 tool call (small result keeps the cache).
    std::fs::write(dir.path().join("note.txt"), "hi").unwrap();

    // Seed the agent's own memory store (the auto-recall source) with a
    // memory the query "merge it" will hit via the FTS/keyword prefilter.
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    store
        .write(crate::memory::Memory::new(
            MemoryTier::Semantic,
            "merge instructions",
            "how to merge feature branches into main safely",
            1_700_000_000,
        ))
        .await
        .unwrap();

    let provider = Arc::new(MockProvider::sequence(vec![
        // Round 1: a small-output tool call.
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_read".into(),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"note.txt"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        // Round 2: plain text + Stop (served with the cached recall).
        vec![
            LlmEvent::TextDelta { text: "ok".into() },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("merge it")];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);

    let mut recalled: Vec<Vec<crate::runtime::channels::RecallHit>> = Vec::new();
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::MemoryRecalled { hits } = event {
            recalled.push(hits);
        }
    }
    assert_eq!(
        outcome.text, "ok",
        "round 2 must have run (two-iteration turn)"
    );
    assert_eq!(
        recalled.len(),
        1,
        "exactly one MemoryRecalled event — the second iteration reused the recall cache"
    );
    assert!(
        !recalled[0].is_empty(),
        "the event reports at least one hit (the seeded memory)"
    );
    assert_eq!(
        recalled[0][0].title, "merge instructions",
        "the top hit is the seeded memory"
    );
    assert_eq!(recalled[0][0].tier, "semantic", "tier rides along");
}

#[tokio::test]
async fn same_turn_memory_write_invalidates_auto_recall_cache() {
    // Regression (2026-09-08 memory review, suggestion 4): the per-turn
    // auto-recall cache was keyed ONLY on the user-query text — a memory
    // written MID-TURN (the agent recording a decision via memory_write)
    // was invisible to the next recall of the same query: the stale cache
    // served until summarize. The store's version counter (bumped on every
    // mutating op) now invalidates the cache. This is a TWO-iteration turn:
    // round 1 recalls query "merge it" (0 hits — the store starts empty),
    // then its tool call WRITES a memory matching that query (bumping the
    // store version); round 2 re-runs the same query — the version mismatch
    // forces a FRESH recall, so the mid-turn write appears (a
    // MemoryRecalled event; the old code emitted none — cache hit).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());

    // The agent's memory store — EMPTY (the write happens mid-turn).
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());

    // A registry whose memory_write tool writes to the SAME store the
    // auto-recall reads (make_registry gives the memory tools their own
    // store — this test needs them shared).
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MemoryWriteTool::new(store.clone())));
    let registry = Arc::new(registry);

    let provider = Arc::new(MockProvider::sequence(vec![
        // Round 1: the agent records a decision mid-turn (memory_write).
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_write".into(),
                name: "memory_write".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"tier":"semantic","title":"merge instructions","content":"how to merge feature branches into main safely"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        // Round 2: plain text + Stop (same user query — the version check
        // must force a fresh recall that sees the round-1 write).
        vec![
            LlmEvent::TextDelta { text: "ok".into() },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("merge it")];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);

    let mut recalled: Vec<Vec<crate::runtime::channels::RecallHit>> = Vec::new();
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::MemoryRecalled { hits } = event {
            recalled.push(hits);
        }
    }
    assert_eq!(
        outcome.text, "ok",
        "round 2 must have run (two-iteration turn)"
    );
    assert_eq!(
        recalled.len(),
        1,
        "the mid-turn write must invalidate the cache: round 2 re-recalls \
         and emits the event (old code: cache hit, no event)"
    );
    assert_eq!(
        recalled[0][0].title, "merge instructions",
        "the top hit is the memory written mid-turn"
    );
}

#[tokio::test]
async fn large_tool_result_does_not_reemit_memory_recalled() {
    // Regression (2026-08-20, "auto-recall after file read" user report): a
    // tool result > 4096 bytes used to invalidate the per-turn recall cache,
    // but the recall query is ONLY the latest User-role message text — tool
    // outputs are Tool-role messages and can never change it. The old
    // invalidation re-ran an identical recall on the next iteration and
    // re-emitted a duplicate MemoryRecalled transcript entry. The fix removes
    // the invalidation, so this TWO-iteration turn with a LARGE round-1 tool
    // result emits exactly one MemoryRecalled event (old code: two).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    // A file whose read_files output exceeds the old 4 KiB invalidation
    // threshold (8 KiB of content → line-numbered output well above it).
    std::fs::write(dir.path().join("big.txt"), "x".repeat(8192)).unwrap();

    // Seed the agent's own memory store so the auto-recall has a hit.
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    store
        .write(crate::memory::Memory::new(
            MemoryTier::Semantic,
            "merge instructions",
            "how to merge feature branches into main safely",
            1_700_000_000,
        ))
        .await
        .unwrap();

    let provider = Arc::new(MockProvider::sequence(vec![
        // Round 1: a LARGE-output tool call (file read of big.txt).
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_read".into(),
                name: "read_files".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: r#"{"path":"big.txt"}"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        // Round 2: plain text + Stop — under the OLD code this iteration ran
        // a FRESH recall (cache had been invalidated) and re-emitted the event.
        vec![
            LlmEvent::TextDelta { text: "ok".into() },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]));
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("merge it")];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);

    let mut recalled = 0usize;
    let mut large_result_seen = false;
    while let Ok((_id, event)) = fanin_rx.try_recv() {
        match event {
            AgentEvent::MemoryRecalled { .. } => recalled += 1,
            AgentEvent::ToolResult { result, .. } if result.output.len() > 4096 => {
                large_result_seen = true;
            }
            _ => {}
        }
    }
    assert_eq!(
        outcome.text, "ok",
        "round 2 must have run (two-iteration turn)"
    );
    assert!(
        large_result_seen,
        "precondition: the round-1 tool result exceeded the old 4 KiB threshold"
    );
    assert_eq!(
        recalled, 1,
        "exactly one MemoryRecalled event — a large tool result must NOT \
         invalidate the recall cache (the query, the user message, is unchanged)"
    );
}
#[tokio::test]
async fn repeated_bad_json_for_same_tool_changes_strategy() {
    // Regression (backlog 38040f12; live incident plan 263a9e31): a tool
    // call whose arguments need backslash escaping (a `search` pattern
    // matching the literal `(?<`) failed to emit as valid JSON FIVE times
    // in a row. handle_bad_json pushed the SAME retry message every time
    // ("re-read the tool's schema, rewrite the COMPLETE call") — guidance
    // about the SCHEMA, which the model already knows. For a
    // content-EMISSION failure the missing information is a different
    // FORMULATION, so every retry was identical and the loop could not
    // self-break.
    //
    // The fix: on a REPEAT of the same (tool, error) signature the retry
    // guidance must change strategy — naming a different formulation for
    // the failing tool (for `search`: literal:true, or a
    // metacharacter-free pattern) instead of re-issuing schema advice.
    // The FIRST failure keeps the original schema-oriented message (it is
    // correct for the dropped-required-field class from plan 4fa222cc).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // The exact live shape: a `search` call whose pattern is a
    // backslash-dense regex, so the accumulated arguments are NOT valid
    // JSON and handle_bad_json runs. `search` need not be registered —
    // the bad-JSON path never dispatches the call, it only names it.
    let bad_call = |n: usize| {
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: format!("call_{n}"),
                name: "search".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                // Unterminated JSON string — the malformed-arguments
                // signature (a backslash-dense pattern that did not
                // survive emission).
                fragment: r#"{"pattern":"\\(\\?<"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]
    };
    let provider = Arc::new(MockProvider::sequence(vec![
        bad_call(1),
        bad_call(2),
        bad_call(3),
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("find the lookbehind")];

    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Collect the per-call bad-JSON retry guidance pushed into history (the
    // Tool-role error messages), in order.
    let retry_guidance: Vec<String> = messages
        .iter()
        .filter(|m| m.role == Role::Tool && m.name.as_deref() == Some("search"))
        .map(|m| m.content.as_text())
        .collect();
    assert_eq!(
        retry_guidance.len(),
        3,
        "expected one bad-JSON retry message per failed call, got {}",
        retry_guidance.len()
    );

    // The defect: attempts 2 and 3 repeat attempt 1 verbatim, so no retry
    // carries new information and the model has no reason to reformulate.
    assert_ne!(
        retry_guidance[0], retry_guidance[1],
        "a REPEATED bad-JSON failure must carry DIFFERENT guidance than the \
         first (the loop cannot self-break while every retry is identical)"
    );
    // From the second repeat on, the guidance is idempotent BY DESIGN: the
    // stuck state is the same, so the same different-formulation remedy is
    // correct. What must NOT happen is a reversion to the first-failure
    // schema advice — that is the guidance that carried no new information.
    assert_ne!(
        retry_guidance[0], retry_guidance[2],
        "a further repeat must not revert to the first-failure schema advice"
    );
    assert!(
        retry_guidance[2].contains("literal"),
        "a further repeat must keep steering toward the new formulation"
    );

    // The strategy-changing guidance must name a concrete alternative
    // formulation for `search` — not merely repeat "re-read the schema".
    let repeat_guidance = format!("{}{}", retry_guidance[1], retry_guidance[2]);
    assert!(
        repeat_guidance.contains("literal"),
        "the repeated-failure guidance must name `literal` as the escape \
         hatch for a pattern that is hard to JSON-encode; got: {repeat_guidance}"
    );
    // Review round-1 hardening: pin harness attribution on the bad-JSON
    // path, the documented idempotence from the second repeat on, and the
    // CORRECT metacharacter-free encoding of the literal `(?<` —
    // [(][?][<] (the two-class [(][?] / [(][<] form matches `(?(<`).
    assert!(
        retry_guidance[1].starts_with("[harness tool-call correction"),
        "the repeat correction must be harness-attributed; got: {}",
        retry_guidance[1]
    );
    assert_eq!(
        retry_guidance[1], retry_guidance[2],
        "the repeat guidance is idempotent by design — the stuck state is \
         the same, so the same remedy is correct"
    );
    assert!(
        repeat_guidance.contains("[(][?][<]"),
        "the remedy must show the correct character class for the literal \
         `(?<`; got: {repeat_guidance}"
    );
}
/// Regression (plan d3aedfee, batch isolation): a malformed tool call must
/// not fail its well-formed siblings. Before the fix, `has_bad_json` routed
/// the WHOLE batch through `handle_bad_json`, which errored EVERY call with
/// "arguments malformed or truncated — not run": the valid sibling never
/// ran, its work was wasted for a round-trip, and the visible failure count
/// doubled (live 2027-01 shape).
#[tokio::test]
async fn bad_json_batch_isolation_runs_valid_siblings() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // One batch, two calls: `memory_search` with valid no-arg arguments
    // ("{}" — a genuine no-arg tool, registered in make_registry), and
    // `search` whose arguments are malformed (the live shape from the
    // strategy test above). `search` need not be registered: the bad-JSON
    // path never dispatches a malformed call.
    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_a".into(),
                name: "memory_search".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 0,
                fragment: "{}".into(),
            },
            LlmEvent::ToolCallStart {
                index: 1,
                id: "call_b".into(),
                name: "search".into(),
            },
            LlmEvent::ToolCallArgumentDelta {
                index: 1,
                fragment: r#"{"pattern":"\\(\\?<"#.into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("look for the lookbehind")];

    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // The recorded batch: exactly ONE assistant message carrying both calls
    // (N calls -> N results), the malformed call's arguments sanitized to
    // "{}" in history (the H2 sanitize contract).
    let batches: Vec<&Message> = messages
        .iter()
        .filter(|m| m.role == Role::Assistant && m.tool_calls.len() == 2)
        .collect();
    assert_eq!(
        batches.len(),
        1,
        "the batch must be recorded exactly once"
    );
    assert_eq!(batches[0].tool_calls[0].name, "memory_search");
    assert_eq!(batches[0].tool_calls[1].name, "search");
    assert_eq!(
        batches[0].tool_calls[1].arguments, "{}",
        "the malformed call's arguments must be sanitized in history"
    );

    // The VALID sibling RAN: its tool result is a real result, not the
    // malformed-arguments error.
    let result_a = messages
        .iter()
        .find(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_a"))
        .expect("the valid sibling must have a tool result");
    assert!(
        !result_a.tool_is_error,
        "the well-formed sibling must have run — got: {}",
        result_a.content.as_text()
    );

    // The malformed call did NOT run: it carries the malformed-arguments
    // error so the model can repair it.
    let result_b = messages
        .iter()
        .find(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_b"))
        .expect("the malformed call must have a tool result");
    assert!(
        result_b.tool_is_error,
        "the malformed call must surface an error result"
    );
    assert!(
        result_b.content.as_text().contains("`search`"),
        "the malformed call's guidance must name the failing tool — \
         got: {}",
        result_b.content.as_text()
    );
    assert!(
        result_b.content.as_text().contains("JSON"),
        "the malformed call's guidance must describe the JSON failure — \
         got: {}",
        result_b.content.as_text()
    );
}
/// Regression (plan d3aedfee, correction one-liner): the FIRST bad-JSON
/// failure names the failing tool and the fields its schema requires —
/// replacing the ~85-word generic preamble ("re-read the tool's schema"),
/// which was empirically ineffective in the 2027-01 live session. A call
/// that lands with NO arguments at all is the live shape.
#[tokio::test]
async fn bad_json_first_failure_names_the_tool_and_its_required_fields() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());

    // One call, no ArgumentDelta at all: `memory_write` (registered, with a
    // required-field schema) lands with empty arguments.
    let provider = Arc::new(MockProvider::sequence(vec![
        vec![
            LlmEvent::ToolCallStart {
                index: 0,
                id: "call_w".into(),
                name: "memory_write".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]));

    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("remember this decision")];

    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let guidance = messages
        .iter()
        .find(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_w"))
        .expect("the malformed call must have a tool result")
        .content
        .as_text();
    assert!(
        guidance.contains("`memory_write`"),
        "the guidance must name the failing tool — got: {guidance}"
    );
    assert!(
        guidance.contains("no arguments"),
        "the empty-arguments variant must be named — got: {guidance}"
    );
    assert!(
        guidance.contains("tier")
            && guidance.contains("title")
            && guidance.contains("content"),
        "the guidance must list the schema's required fields — got: {guidance}"
    );
    assert!(
        guidance.len() < 240,
        "the correction must stay a one-liner (the old preamble was ~470 chars) — \
         got {} chars: {guidance}",
        guidance.len()
    );
}
/// A `read_files` tool-call event pair (Start + ArgumentDelta) reading a
/// file via the unadvertised top-level `{path}` shorthand — the building
/// block of the tool-loop regression tests (backlog 7f72d3d7).
fn read_files_call(index: u32, id: &str, path: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::ToolCallStart {
            index,
            id: id.into(),
            name: "read_files".into(),
        },
        LlmEvent::ToolCallArgumentDelta {
            index,
            fragment: format!(r#"{{"path":"{path}"}}"#),
        },
    ]
}

/// A `read_files` call that DETERMINISTICALLY fails: a valid JSON body with
/// an empty files array — the tool executes and errors (the byte-identical
/// error fixture for the repeat-failure/MAX_RETRIES/breaker tests).
fn failing_read_call(index: u32, id: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::ToolCallStart {
            index,
            id: id.into(),
            name: "read_files".into(),
        },
        LlmEvent::ToolCallArgumentDelta {
            index,
            fragment: r#"{"files":[]}"#.into(),
        },
    ]
}

/// Harness for the tool-loop regression tests (backlog 7f72d3d7):
/// builds a temp sandbox + registry + AgentLoop over `responses`, seeds
/// `seed_files` (name → contents) into the sandbox, runs one turn, and
/// returns the outcome, the message list, and the event receiver.
async fn guard_test_harness(
    responses: Vec<Vec<LlmEvent>>,
    user_text: &str,
    seed_files: &[(&str, &str)],
) -> (crate::agent::TurnOutcome, Vec<Message>, mpsc::Receiver<(u64, AgentEvent)>) {
    let dir = tempdir().unwrap();
    for (name, contents) in seed_files {
        std::fs::write(dir.path().join(name), contents).unwrap();
    }
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let provider = Arc::new(MockProvider::sequence(responses));
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );
    let (fanin_tx, fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text(user_text)];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    (outcome, messages, fanin_rx)
}

#[tokio::test]
async fn single_batch_of_identical_failing_calls_does_not_abort() {
    // Regression (backlog 7f72d3d7, user report 2027-01-24): three identical
    // tool calls issued AT THE SAME TIME (one parallel batch) are ONE error
    // interaction — the model sees all three error results and gets a chance
    // to repair. Pre-fix, tool_error_count was per-call: the batch
    // incremented it 0→3 and the post-batch MAX_RETRIES check aborted the
    // turn after a single interaction.
    let mut batch = failing_read_call(0, "call_a");
    batch.extend(failing_read_call(1, "call_b"));
    batch.extend(failing_read_call(2, "call_c"));
    batch.push(LlmEvent::Finish {
        reason: FinishReason::ToolCalls,
    });
    let responses = vec![
        batch,
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ];
    let (outcome, messages, mut fanin_rx) =
        guard_test_harness(responses, "read missing.txt", &[]).await;
    let tool_results = messages.iter().filter(|m| m.role == Role::Tool).count();
    assert_eq!(
        tool_results, 3,
        "all three same-time calls must execute and feed results back"
    );
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        if let AgentEvent::Error { error, .. } = ev {
            panic!("a single same-time batch must not abort the turn: {error}");
        }
    }
    assert_eq!(outcome.finish_reason, FinishReason::Stop);
}

#[tokio::test]
async fn mixed_error_success_batch_is_one_interaction_and_resets_ring() {
    // Regression (backlog 7f72d3d7): tool_error_count was per-call and reset
    // by ANY success — a mixed [fail, success] batch erased the error, so the
    // next identical response was not treated as a repair attempt and the
    // repetition ring accumulated it; the third identical response tripped
    // the guard even though the model saw an error after every interaction.
    // Post-fix the mixed batch is ONE error interaction, so the break (if
    // any) comes from MAX_RETRIES at the same error across MAX_RETRIES
    // interactions — never from a repetition guard (removed 2027-01-24).
    let mixed_batch = |i: usize| {
        let mut r = failing_read_call(0, &format!("call_f{i}"));
        r.extend(read_files_call(1, &format!("call_s{i}"), "present.txt"));
        r.push(LlmEvent::Finish {
            reason: FinishReason::ToolCalls,
        });
        r
    };
    let responses: Vec<Vec<LlmEvent>> = (0..super::MAX_RETRIES as usize)
        .map(|i| mixed_batch(i + 1))
        .collect();
    let (_outcome, messages, mut fanin_rx) = guard_test_harness(
        responses,
        "read both files",
        &[("present.txt", "contents")],
    )
    .await;
    let tool_results = messages.iter().filter(|m| m.role == Role::Tool).count();
    assert_eq!(
        tool_results,
        2 * super::MAX_RETRIES as usize,
        "all {} mixed batches must execute — an error-following response \
         is a repair attempt, not repetition",
        super::MAX_RETRIES
    );
    let mut terminal_error = None;
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        if let AgentEvent::Error { error, retrying: false } = ev {
            terminal_error = Some(error);
        }
    }
    let err = terminal_error.expect("MAX_RETRIES consecutive error interactions must abort");
    assert!(
        err.contains("consecutive tool errors"),
        "the break must come from MAX_RETRIES (the same error across {} \
         interactions), not the repetition guard; got: {err}",
        super::MAX_RETRIES
    );
    assert!(
        !err.contains("repetition guard"),
        "the repetition guard must not own error-repair loops; got: {err}"
    );
}

#[tokio::test]
async fn error_retries_owned_by_max_retries_not_repetition_guard() {
    // Pin (backlog 7f72d3d7): the same failing call re-emitted across
    // consecutive DIFFERENT LLM interactions is an error-repair loop —
    // owned by
    // MAX_RETRIES ("consecutive tool errors"), never by the (since-removed)
    // repetition guard — error-following responses are repair attempts, and
    // the model gets a repair chance between interactions.
    let responses: Vec<Vec<LlmEvent>> = (0..super::MAX_RETRIES as usize + 1)
        .map(|i| {
            let mut r = failing_read_call(0, &format!("call_{i}"));
            r.push(LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            });
            r
        })
        .collect();
    let (_outcome, _messages, mut fanin_rx) =
        guard_test_harness(responses, "read missing.txt", &[]).await;
    let mut terminal_error = None;
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        if let AgentEvent::Error { error, retrying: false } = ev {
            terminal_error = Some(error);
        }
    }
    let err = terminal_error.expect("MAX_RETRIES must abort the error-repair loop");
    assert!(
        err.contains("consecutive tool errors"),
        "the error-repair loop must be owned by MAX_RETRIES; got: {err}"
    );
    assert!(
        !err.contains("repetition guard"),
        "the repetition guard must not own error-repair loops; got: {err}"
    );
}

// ---------------------------------------------------------------------------
// Failure-triage wiring tests (Laya chain item 4, plan 02deea7c).
//
// The tool-execution site's classified behavior: tier-1 harness auto-retry
// (no model roundtrip) for a confident `transient` READ-ONLY failure, the
// tier-2 guidance route for everything else, the class named in the
// MAX_RETRIES abort, and the byte-identical pre-classifier path while the
// `[general.laya] failure_triage` flag is off.
// ---------------------------------------------------------------------------

use crate::memory::classifier::{Answer, Classifier, Question};
use super::failure_triage::FailureTriageHandle;

/// What a [`FlakyTool`] does per call — the call counter drives it, so a
/// harness auto-retry can be made to succeed where the first attempt failed.
#[derive(Clone, Copy)]
enum FlakyMode {
    /// 0-based even calls fail, odd succeed — a retry heals the failure.
    FailOnOddCalls,
    /// Every call fails (a hard failure retries cannot heal).
    AlwaysFail,
}

/// A minimal AutoRun stub tool under a chosen name. Auto-retry eligibility is
/// decided BY NAME (the read-only allowlist), so the name is the knob:
/// `file_read` is on the allowlist, `shell` is not.
struct FlakyTool {
    name: &'static str,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    mode: FlakyMode,
}

#[async_trait]
impl crate::tool::Tool for FlakyTool {
    fn name(&self) -> &str {
        self.name
    }
    fn category(&self) -> crate::tool::ToolCategory {
        crate::tool::ToolCategory::Agent
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            self.name,
            "flaky test tool",
            serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        )
    }
    fn safety(&self) -> crate::tool::SafetyLevel {
        crate::tool::SafetyLevel::AutoRun
    }
    async fn execute(&self, _args: serde_json::Value) -> crate::tool::ToolResult {
        let n = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let fail = match self.mode {
            FlakyMode::FailOnOddCalls => n.is_multiple_of(2),
            FlakyMode::AlwaysFail => true,
        };
        if fail {
            crate::tool::ToolResult::error("connection reset by peer")
        } else {
            crate::tool::ToolResult::success("recovered output")
        }
    }
}

/// A classifier with one canned answer — `None` models a no-answer backend.
struct FixedTriageClassifier {
    answer: Option<Answer>,
}

#[async_trait]
impl Classifier for FixedTriageClassifier {
    async fn classify(&self, _state: &str, _question: &Question) -> Option<Answer> {
        self.answer.clone()
    }
}

/// Build a triage gate (enabled or not) answering `class` with `confidence`,
/// logging to `log_path` — always a tempdir file, never the real `~/.mnemo`
/// training log.
fn triage_gate(
    class: &str,
    confidence: f64,
    enabled: bool,
    log_path: std::path::PathBuf,
) -> FailureTriageHandle {
    let classifier: Arc<dyn Classifier> = Arc::new(FixedTriageClassifier {
        answer: Some(Answer::Choice {
            label: class.to_string(),
            confidence,
            probabilities: std::collections::BTreeMap::new(),
        }),
    });
    FailureTriageHandle::new(
        Arc::new(std::sync::RwLock::new(Some(classifier))),
        Arc::new(std::sync::atomic::AtomicBool::new(enabled)),
    )
    .with_log_path(log_path)
}

/// One tool-call response batch carrying a single call, ending in `ToolCalls`.
fn one_call_batch(call_id: &str, name: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::ToolCallStart {
            index: 0,
            id: call_id.to_string(),
            name: name.to_string(),
        },
        LlmEvent::ToolCallArgumentDelta {
            index: 0,
            fragment: r#"{"path":"x.txt"}"#.to_string(),
        },
        LlmEvent::Finish {
            reason: FinishReason::ToolCalls,
        },
    ]
}

/// A tool-call response batch carrying TWO calls — the shape a model produces
/// when it announces several calls in one assistant message (both streamed
/// back to back, one `ToolCalls` finish). The engine then executes them
/// sequentially, which is exactly what the execution-marker tests need: the
/// second call is queued behind the first.
fn two_call_batch(id_a: &str, id_b: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::ToolCallStart {
            index: 0,
            id: id_a.to_string(),
            name: "memory_search".to_string(),
        },
        LlmEvent::ToolCallArgumentDelta {
            index: 0,
            fragment: r#"{"query":"first"}"#.to_string(),
        },
        LlmEvent::ToolCallStart {
            index: 1,
            id: id_b.to_string(),
            name: "memory_search".to_string(),
        },
        LlmEvent::ToolCallArgumentDelta {
            index: 1,
            fragment: r#"{"query":"second"}"#.to_string(),
        },
        LlmEvent::Finish {
            reason: FinishReason::ToolCalls,
        },
    ]
}

/// A plain text response that ends the turn.
fn text_stop(text: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::TextDelta {
            text: text.to_string(),
        },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]
}

/// Drain the fan-in channel, returning every terminal Error message.
fn terminal_errors(rx: &mut mpsc::Receiver<(u64, AgentEvent)>) -> Vec<String> {
    let mut errors = Vec::new();
    while let Ok((_, ev)) = rx.try_recv() {
        if let AgentEvent::Error {
            error,
            retrying: false,
        } = ev
        {
            errors.push(error);
        }
    }
    errors
}

/// The text of every Tool-role message, in order.
fn tool_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.role == Role::Tool)
        .map(|m| m.content.as_text().to_string())
        .collect()
}

#[tokio::test]
async fn transient_read_only_failure_is_auto_retried_without_a_model_roundtrip() {
    // Acceptance (plan 02deea7c): a confident `transient` classification of a
    // READ-ONLY tool call makes the HARNESS re-run the identical call — the
    // model never sees the failure and never spends a repair roundtrip on it.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FlakyTool {
        name: "file_read",
        calls: calls.clone(),
        mode: FlakyMode::FailOnOddCalls,
    }));
    let provider = Arc::new(CountingProvider::sequence(vec![
        one_call_batch("call_1", "file_read"),
        text_stop("done"),
    ]));
    let log = dir.path().join("triage.jsonl");
    let agent = AgentLoop::new(
        test_config(
            provider.clone(),
            Arc::new(registry),
            workflow,
            sandbox.clone(),
        ),
        crate::project::Constitution::default(),
    )
    .with_failure_triage(triage_gate("transient", 0.95, true, log.clone()));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read x.txt")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // One logical call, two execution attempts (the harness auto-retry): the
    // execution-start marker fires exactly ONCE — a re-run is part of the
    // same logical call, so the card's timer must not reset mid-call (plan
    // b2052a9c).
    let mut markers = 0;
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        if matches!(
            ev,
            AgentEvent::ToolExecutionStart { tool_call_id, .. } if tool_call_id == "call_1"
        ) {
            markers += 1;
        }
    }
    assert_eq!(
        markers, 1,
        "the failure-triage auto-retry must not re-emit the execution marker"
    );

    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        2,
        "the harness must re-run the failing call exactly once"
    );
    assert_eq!(
        provider.call_count(),
        2,
        "one tool batch + one final response — the auto-retry must cost ZERO \
         additional model roundtrips"
    );
    let texts = tool_texts(&messages);
    assert_eq!(texts.len(), 1, "one tool result, the retried success");
    assert!(
        texts[0].contains("recovered output"),
        "the model sees the retried SUCCESS; got: {}",
        texts[0]
    );
    assert!(
        !texts[0].contains("[tool error]"),
        "the swallowed failure must never reach the model; got: {}",
        texts[0]
    );
    assert!(
        texts[0].contains("[harness note]"),
        "the swallowed retry is disclosed; got: {}",
        texts[0]
    );
    let rows = super::failure_triage::read_rows(&log);
    assert_eq!(rows.len(), 1, "the auto-retry logs one resolved row");
    assert_eq!(rows[0].class, "transient");
    assert_eq!(rows[0].action, "auto_retry");
    assert_eq!(rows[0].disposition.as_deref(), Some("retry_succeeded"));
}

#[tokio::test]
async fn sequential_tool_calls_time_from_execution_not_announcement() {
    // Regression (plan b2052a9c): a model batch ANNOUNCES all of its calls
    // together (ToolCallStart, mid-stream), but the engine executes them one
    // at a time. A tool card whose timer anchors on the announcement bills
    // the earlier siblings' running time to the later ones — suffixes look
    // cumulative. Each call therefore emits its own ToolExecutionStart,
    // immediately before its first execution attempt. The proof that the
    // second card's anchor is the execution, not the announcement: the
    // second marker must arrive only AFTER the first call's result.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let provider = Arc::new(MockProvider::sequence(vec![
        two_call_batch("call_a", "call_b"),
        text_stop("done"),
    ]));
    let agent = AgentLoop::new(
        test_config(
            provider,
            make_registry((*sandbox).clone(), workflow.clone()),
            workflow,
            sandbox,
        ),
        crate::project::Constitution::default(),
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("run both searches")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let mut events = Vec::new();
    while let Ok((_, ev)) = fanin_rx.try_recv() {
        events.push(ev);
    }

    let announce_a = events
        .iter()
        .position(|e| matches!(e, AgentEvent::ToolCallStart { id, .. } if id == "call_a"))
        .expect("the first call is announced mid-stream");
    let announce_b = events
        .iter()
        .position(|e| matches!(e, AgentEvent::ToolCallStart { id, .. } if id == "call_b"))
        .expect("the second call is announced mid-stream");
    let exec = |id: &str| {
        events.iter().position(|e| {
            matches!(e, AgentEvent::ToolExecutionStart { tool_call_id } if tool_call_id == id)
        })
    };
    let result = |id: &str| {
        events.iter().position(|e| {
            matches!(e, AgentEvent::ToolResult { tool_call_id, .. } if tool_call_id == id)
        })
    };

    let exec_a = exec("call_a").expect(
        "RED pre-fix: the first call has no execution-start marker — its card \
         could only anchor the timer on the shared batch announcement",
    );
    let exec_b = exec("call_b").expect(
        "RED pre-fix: the second call has no execution-start marker — its card \
         could only anchor the timer on the shared batch announcement",
    );
    let result_a = result("call_a").expect("the first call finished with a result");
    let result_b = result("call_b").expect("the second call finished with a result");

    // Exactly ONE marker per logical call.
    let markers = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::ToolExecutionStart { .. }))
        .count();
    assert_eq!(markers, 2, "exactly one execution-start marker per call");

    // Markers are execution-anchored, not announcement-anchored: both calls
    // were announced (in the same stream) before any execution began.
    assert!(announce_a < announce_b, "announcements arrive in stream order");
    assert!(
        exec_a > announce_b && exec_b > announce_b,
        "both markers come after the WHOLE batch was announced"
    );

    // The core property (plan b2052a9c): the first call's result precedes
    // the second call's marker — the second card's clock starts only when
    // the second call actually starts running, so it never bills the time
    // its sibling spent running.
    assert!(
        result_a < exec_b,
        "the first call's result ({result_a}) must precede the second call's \
         execution-start ({exec_b}) — sequential execution, independent timers"
    );
    assert!(exec_a < result_a, "the first marker precedes its own result");
    assert!(exec_b < result_b, "the second marker precedes its own result");
}

#[tokio::test]
async fn not_run_synthesized_calls_never_get_execution_markers() {
    // Companion (plan b2052a9c): calls that never executed must NOT get an
    // execution-start marker. An Interrupt arriving mid-stream (after the
    // whole batch was announced but before any call ran) makes the stop path
    // synthesize "interrupted: not run" results for both calls; their cards
    // keep the ToolCallStart timestamp as the compatibility-fallback anchor —
    // a marker would claim execution that never happened.
    use crate::runtime::AgentCommand;
    use tokio::sync::Notify;

    struct BatchPausingProvider {
        gate: Arc<Notify>,
        caps: Capabilities,
    }

    #[async_trait::async_trait]
    impl LlmClient for BatchPausingProvider {
        fn capabilities(&self) -> &Capabilities {
            &self.caps
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAI
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _tool_choice: Option<crate::provider::ToolChoice>,
        ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
            use futures::StreamExt;
            let gate = self.gate.clone();
            // Both calls announce together, then the stream PENDS — the
            // interrupt lands while the batch is announced but idle.
            let stream = futures::stream::iter(vec![
                LlmEvent::ToolCallStart {
                    index: 0,
                    id: "call_a".into(),
                    name: "memory_search".into(),
                },
                LlmEvent::ToolCallArgumentDelta {
                    index: 0,
                    fragment: r#"{"query":"first"}"#.into(),
                },
                LlmEvent::ToolCallStart {
                    index: 1,
                    id: "call_b".into(),
                    name: "memory_search".into(),
                },
                LlmEvent::ToolCallArgumentDelta {
                    index: 1,
                    fragment: r#"{"query":"second"}"#.into(),
                },
            ])
            .chain(futures::stream::once(async move {
                gate.notified().await;
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                }
            }));
            Ok(Box::pin(stream))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let gate = Arc::new(Notify::new());
    let provider: Arc<dyn LlmClient> = Arc::new(BatchPausingProvider {
        gate: gate.clone(),
        caps: Capabilities::openai(),
    });
    let agent = Arc::new(AgentLoop::new(
        test_config(
            provider,
            make_registry((*sandbox).clone(), workflow.clone()),
            workflow,
            sandbox,
        ),
        crate::project::Constitution::default(),
    ));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(256);
    let turn_tx = fanin_tx.clone();
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("run both searches")];

    let collect_handle = tokio::spawn(async move {
        let mut events: Vec<AgentEvent> = Vec::new();
        while let Some((_id, event)) = fanin_rx.recv().await {
            events.push(event);
        }
        events
    });

    let agent_clone = Arc::clone(&agent);
    let turn_handle = tokio::spawn(async move {
        let outcome = agent_clone
            .run_turn(&mut messages, &turn_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap();
        (outcome, messages)
    });

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    cmd_tx.send(AgentCommand::Interrupt).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    gate.notify_one();

    let (outcome, _messages) = turn_handle.await.unwrap();
    assert_eq!(
        outcome.stop_reason,
        Some(crate::agent::StopReason::Interrupt),
        "the mid-stream interrupt must stop the batch"
    );

    drop(fanin_tx);
    let events = collect_handle.await.unwrap();

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolExecutionStart { .. })),
        "calls the stop gate skipped must never emit an execution marker"
    );
    // Both calls DID get their terminal (synthetic) results, so their cards
    // resolve instead of spinning "running" forever — with only the
    // announcement anchor for their duration.
    for id in ["call_a", "call_b"] {
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::ToolResult { tool_call_id, result }
                    if tool_call_id == id && result.output.contains("not run")
            )),
            "{id} must carry the synthetic not-run result"
        );
    }
}

#[tokio::test]
async fn mutating_tool_failure_is_never_auto_retried() {
    // Safety pin: `shell` is NOT on the read-only allowlist — a side-effecting
    // call must never be re-run by the harness (a partial effect followed by a
    // blind re-run is exactly what the allowlist exists to prevent). The
    // classified failure takes the guidance route instead.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FlakyTool {
        name: "shell",
        calls: calls.clone(),
        mode: FlakyMode::AlwaysFail,
    }));
    let provider = Arc::new(CountingProvider::sequence(vec![
        one_call_batch("call_1", "shell"),
        text_stop("done"),
    ]));
    let log = dir.path().join("triage.jsonl");
    let agent = AgentLoop::new(
        test_config(
            provider.clone(),
            Arc::new(registry),
            workflow,
            sandbox.clone(),
        ),
        crate::project::Constitution::default(),
    )
    .with_failure_triage(triage_gate("transient", 0.95, true, log.clone()));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("run it")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "a mutating tool must never be harness-retried"
    );
    let texts = tool_texts(&messages);
    assert_eq!(texts.len(), 1);
    assert!(
        texts[0].contains("[tool error]"),
        "the failure is fed back; got: {}",
        texts[0]
    );
    assert!(
        texts[0].contains("[harness triage]") && texts[0].contains("TRANSIENT"),
        "the guidance route must name the classification; got: {}",
        texts[0]
    );
    assert!(
        super::failure_triage::read_rows(&log).is_empty(),
        "an unresolved guidance row is dropped, never guessed into the log"
    );
}

#[tokio::test]
async fn auto_retry_budget_exhausts_then_falls_back_to_guidance() {
    // The per-turn budget (MAX_AUTO_RETRIES_PER_TURN = 4) bounds harness
    // retries: the first four heals are swallowed, the fifth failure falls
    // back to the pre-classifier path with the classification named. The
    // turn stays alive across the first four (each batch is failure-free
    // once the retry is swallowed — tool_error_count stays 0).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FlakyTool {
        name: "file_read",
        calls: calls.clone(),
        mode: FlakyMode::FailOnOddCalls,
    }));
    let mut responses = Vec::new();
    for i in 1..=5 {
        responses.push(one_call_batch(&format!("call_{i}"), "file_read"));
    }
    responses.push(text_stop("done"));
    let provider = Arc::new(CountingProvider::sequence(responses));
    let log = dir.path().join("triage.jsonl");
    let agent = AgentLoop::new(
        test_config(
            provider.clone(),
            Arc::new(registry),
            workflow,
            sandbox.clone(),
        ),
        crate::project::Constitution::default(),
    )
    .with_failure_triage(triage_gate("transient", 0.95, true, log.clone()));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read x.txt")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        9,
        "four healed retries (2 calls each) then one un-retried call"
    );
    assert_eq!(
        provider.call_count(),
        6,
        "five tool batches + the final response — the retries never cost a \
         roundtrip"
    );
    let texts = tool_texts(&messages);
    assert_eq!(texts.len(), 5);
    let swallowed = texts
        .iter()
        .filter(|t| t.contains("[harness note]"))
        .count();
    assert_eq!(swallowed, 4, "the budget must swallow exactly four retries");
    let guided = texts
        .iter()
        .filter(|t| t.contains("[harness triage]"))
        .count();
    assert_eq!(guided, 1, "the budget-exhausted failure takes the guidance route");
    let rows = super::failure_triage::read_rows(&log);
    assert_eq!(rows.len(), 4, "the four heals log as resolved auto-retry rows");
    assert!(rows.iter().all(|r| r.action == "auto_retry"));
    assert!(rows
        .iter()
        .all(|r| r.disposition.as_deref() == Some("retry_succeeded")));
}

#[tokio::test]
async fn max_retries_abort_names_the_classified_class_and_resolves_rows() {
    // MAX_RETRIES consecutive classified failures trip the cap: the abort
    // message names the last classified class (observability for a
    // fine-tuned pipeline), and the pending guidance rows resolve as
    // cap_reached — never guessed, never left dangling.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FlakyTool {
        name: "shell",
        calls: calls.clone(),
        mode: FlakyMode::AlwaysFail,
    }));
    let provider = Arc::new(CountingProvider::sequence(
        (1..=super::MAX_RETRIES)
            .map(|i| one_call_batch(&format!("call_{i}"), "shell"))
            .chain(std::iter::once(text_stop("unreached")))
            .collect(),
    ));
    let log = dir.path().join("triage.jsonl");
    let agent = AgentLoop::new(
        test_config(
            provider.clone(),
            Arc::new(registry),
            workflow,
            sandbox.clone(),
        ),
        crate::project::Constitution::default(),
    )
    .with_failure_triage(triage_gate("permanent", 0.9, true, log.clone()));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("run it")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        super::MAX_RETRIES as usize,
        "a permanent classification must not trigger a harness retry"
    );
    assert_eq!(
        provider.call_count(),
        super::MAX_RETRIES as usize,
        "the abort fires before one more request past the cap"
    );
    let texts = tool_texts(&messages);
    assert_eq!(texts.len(), super::MAX_RETRIES as usize);
    assert!(
        texts.iter().all(|t| t.contains("PERMANENT")),
        "every classified failure carries the permanent guidance; got: {texts:?}"
    );
    let errors = terminal_errors(&mut fanin_rx);
    let abort = errors
        .iter()
        .find(|e| e.contains("consecutive tool errors"))
        .unwrap_or_else(|| panic!("MAX_RETRIES must abort the turn; got: {errors:?}"));
    assert!(
        abort.contains("Last classified failure: permanent."),
        "the abort message must name the last classified class; got: {abort}"
    );
    let rows = super::failure_triage::read_rows(&log);
    assert_eq!(
        rows.len(),
        super::MAX_RETRIES as usize,
        "each classified failure logs exactly once"
    );
    assert!(rows.iter().all(|r| r.action == "guidance"));
    assert!(rows
        .iter()
        .all(|r| r.disposition.as_deref() == Some("cap_reached")));
}

#[tokio::test]
async fn disabled_triage_keeps_the_pre_classifier_failure_path() {
    // Acceptance (byte-identical while the flag is off): no classification,
    // no auto-retry, no guidance, the original abort message, and not a
    // single training-log write.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FlakyTool {
        name: "file_read",
        calls: calls.clone(),
        mode: FlakyMode::AlwaysFail,
    }));
    let provider = Arc::new(CountingProvider::sequence(
        (1..=super::MAX_RETRIES)
            .map(|i| one_call_batch(&format!("call_{i}"), "file_read"))
            .chain(std::iter::once(text_stop("unreached")))
            .collect(),
    ));
    let log = dir.path().join("triage.jsonl");
    let agent = AgentLoop::new(
        test_config(
            provider.clone(),
            Arc::new(registry),
            workflow,
            sandbox.clone(),
        ),
        crate::project::Constitution::default(),
    )
    .with_failure_triage(triage_gate("transient", 0.95, false, log.clone()));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read x.txt")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        super::MAX_RETRIES as usize,
        "a disabled gate must never auto-retry"
    );
    let texts = tool_texts(&messages);
    assert_eq!(texts.len(), super::MAX_RETRIES as usize);
    assert!(
        texts.iter().all(|t| t.contains("[tool error]")),
        "failures feed back exactly as before; got: {texts:?}"
    );
    assert!(
        texts.iter().all(|t| !t.contains("[harness triage]")),
        "no guidance may ride a disabled gate's failures; got: {texts:?}"
    );
    let errors = terminal_errors(&mut fanin_rx);
    let abort = errors
        .iter()
        .find(|e| e.contains("consecutive tool errors"))
        .unwrap_or_else(|| panic!("MAX_RETRIES must abort the turn; got: {errors:?}"));
    assert!(
        !abort.contains("Last classified failure"),
        "the abort message must stay byte-identical while triage is off; got: {abort}"
    );
    assert!(
        !log.exists(),
        "a disabled gate must not write a single training row"
    );
}

/// A counting pass-through over [`MockProvider`] — the "the harness auto-retry
/// cost ZERO model roundtrips" assertion hook. A wrapper (rather than a field
/// on the mock itself) keeps the ~23 existing `MockProvider { .. }` literals
/// untouched; the scripted queue alone cannot prove how many REQUESTS were
/// made, which is exactly what the retry tests must measure.
struct CountingProvider {
    inner: MockProvider,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl CountingProvider {
    /// A counting mock that returns `responses` in sequence.
    fn sequence(responses: Vec<Vec<LlmEvent>>) -> Self {
        Self {
            inner: MockProvider::sequence(responses),
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    /// Total `complete` calls served so far.
    fn call_count(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[async_trait]
impl LlmClient for CountingProvider {
    fn capabilities(&self) -> &Capabilities {
        self.inner.capabilities()
    }
    fn kind(&self) -> ProviderKind {
        self.inner.kind()
    }
    fn model(&self) -> &str {
        self.inner.model()
    }
    fn provider_name(&self) -> &str {
        self.inner.provider_name()
    }
    fn record_tools_phase_ms(&self, ms: u32) {
        self.inner.record_tools_phase_ms(ms);
    }
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.complete(messages, tools, tool_choice).await
    }
}
// ---------------------------------------------------------------------------
// Bad-JSON repair-loop triage (review HIGH-1 fix, plan 02deea7c): a confident
// `permanent` aborts the repair loop before its 8-strike cap; every other
// class, and any fallback, keeps today's ladder byte-identical.
// ---------------------------------------------------------------------------

/// One tool-call response batch with malformed arguments (the bad-JSON
/// trigger), ending in `ToolCalls`.
fn one_bad_json_call() -> Vec<LlmEvent> {
    vec![
        LlmEvent::ToolCallStart {
            index: 0,
            id: "call_1".to_string(),
            name: "file_read".to_string(),
        },
        LlmEvent::ToolCallArgumentDelta {
            index: 0,
            fragment: "{bad json}".to_string(),
        },
        LlmEvent::Finish {
            reason: FinishReason::ToolCalls,
        },
    ]
}

#[tokio::test]
async fn bad_json_confident_permanent_aborts_the_repair_loop_early() {
    // Acceptance: one malformed-arguments response with a confident
    // `permanent` classification ends the turn IMMEDIATELY — zero repair
    // roundtrips — the abort names the class, and the log records exactly one
    // abort_early row (site bad_json_repair) resolved as escalated.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let provider = Arc::new(CountingProvider::sequence(vec![one_bad_json_call()]));
    let log = dir.path().join("triage.jsonl");
    let agent = AgentLoop::new(
        test_config(
            provider.clone(),
            make_registry((*sandbox).clone(), workflow.clone()),
            workflow,
            sandbox.clone(),
        ),
        crate::project::Constitution::default(),
    )
    .with_failure_triage(triage_gate("permanent", 0.95, true, log.clone()));

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read a file")];
    let collector = tokio::spawn(async move {
        let mut events = Vec::new();
        while let Some((_id, event)) = fanin_rx.recv().await {
            events.push(event);
        }
        events
    });
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);
    let events = collector.await.unwrap();

    assert_eq!(
        provider.call_count(),
        1,
        "the confident-permanent abort must cost ZERO repair roundtrips"
    );
    let saw_abort = events.iter().any(|e| {
        matches!(
            e,
            AgentEvent::Error {
                retrying: false,
                error,
            } if error.contains("classified permanent")
                && error.contains("repair attempts cannot help")
        )
    });
    assert!(saw_abort, "the abort must name the class; got {events:?}");
    let rows = super::failure_triage::read_rows(&log);
    assert_eq!(rows.len(), 1, "one abort_early row, resolved immediately");
    assert_eq!(rows[0].site, "bad_json_repair");
    assert_eq!(rows[0].class, "permanent");
    assert_eq!(rows[0].action, "abort_early");
    assert_eq!(rows[0].disposition.as_deref(), Some("escalated"));
}

#[tokio::test]
async fn bad_json_below_threshold_or_non_permanent_keeps_the_ladder() {
    // Byte-identical acceptance at this site: a low-confidence reading and a
    // confident non-permanent class both fall through to today's 8-strike
    // ladder with the pre-classifier wording and no rows logged.
    for (class, confidence) in [("permanent", 0.50), ("needs_user", 0.95)] {
        let dir = tempdir().unwrap();
        let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
        let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
        let sequences: Vec<Vec<LlmEvent>> = (0..8).map(|_| one_bad_json_call()).collect();
        let provider = Arc::new(CountingProvider::sequence(sequences));
        let log = dir.path().join("triage.jsonl");
        let agent = AgentLoop::new(
            test_config(
                provider.clone(),
                make_registry((*sandbox).clone(), workflow.clone()),
            workflow,
                sandbox.clone(),
            ),
            crate::project::Constitution::default(),
        )
        .with_failure_triage(triage_gate(class, confidence, true, log.clone()));

        let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
        let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
        let mut messages = vec![Message::user_text("read a file")];
        let collector = tokio::spawn(async move {
            let mut events = Vec::new();
            while let Some((_id, event)) = fanin_rx.recv().await {
                events.push(event);
            }
            events
        });
        agent
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .unwrap();
        drop(fanin_tx);
        let events = collector.await.unwrap();

        assert_eq!(
            provider.call_count(),
            8,
            "the ladder must run to the 8-strike cap unchanged ({class}/{confidence})"
        );
        let saw_cap_abort = events.iter().any(|e| {
            matches!(
                e,
                AgentEvent::Error {
                    retrying: false,
                    error,
                } if error.contains("kept failing to parse as JSON")
            )
        });
        assert!(
            saw_cap_abort,
            "the pre-classifier cap wording must be byte-identical"
        );
        let rows = super::failure_triage::read_rows(&log);
        assert!(
            rows.is_empty(),
            "a fallback (low confidence / non-permanent) never logs a row"
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Mid-run model/reasoning changes land before the next call (2027-01-25,
// backlog fe499e37): a change made while a run is in flight must serve the
// immediately-next provider request of that SAME run (like a steering
// message), and the landing must be announced so the tab's model label
// updates. Pre-fix, the turn loop served its turn-start provider snapshot
// to the rest of the turn and ModelChanged only fired on a resolved_* flip,
// so a default-slot swap landed only on the next turn — silently.
// ─────────────────────────────────────────────────────────────────────────

/// A provider that performs a live swap into its own loop WHILE serving its
/// FIRST request — the exact mid-stream window of a user's model/reasoning
/// change — then answers with a tool call so the SAME run issues a second
/// request. The second request must already be served by the swap target.
struct MidStreamSwappingProvider {
    /// The loop to swap into — filled by the test after construction (the
    /// loop is built WITH this provider, so the handle is circular).
    agent: Arc<std::sync::OnceLock<Arc<AgentLoop>>>,
    /// The swap the "user" performs mid-stream.
    swap: Box<dyn Fn(&AgentLoop) + Send + Sync>,
    /// Swapped already? Only the first request performs it.
    swapped: std::sync::atomic::AtomicBool,
    /// The tool call answered to the first request (drives request #2 of the
    /// same run): `(name, arguments-json)`.
    tool_call: (&'static str, String),
    caps: Capabilities,
}

#[async_trait]
impl LlmClient for MidStreamSwappingProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "mock-default"
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        if !self
            .swapped
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            // Mid-stream: the user changed the model / reasoning effort while
            // request #1 was in flight.
            let agent = self
                .agent
                .get()
                .expect("the test must fill the agent slot before run_turn");
            (self.swap)(agent);
            // First request: answer with a tool call so the SAME run issues a
            // second request — the one the swap must already serve.
            return Ok(Box::pin(futures::stream::iter(vec![
                LlmEvent::ToolCallStart {
                    index: 0,
                    id: "call_1".into(),
                    name: self.tool_call.0.into(),
                },
                LlmEvent::ToolCallArgumentDelta {
                    index: 0,
                    fragment: self.tool_call.1.clone(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::ToolCalls,
                },
            ])));
        }
        // Later requests answer with a distinguishable text: if the swap did
        // NOT land, this is what the test observes and asserts against — a
        // regressed fix must FAIL fast, never hang the suite.
        Ok(Box::pin(futures::stream::iter(vec![
            LlmEvent::TextDelta {
                text: "from-old-default".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ])))
    }
}

/// The provider a mid-run change swaps IN ("the user's new pick"): reports
/// its own model id and answers with distinguishable text, so a test can
/// assert WHICH provider served the next request of the run.
struct SwapTargetProvider {
    model: String,
    text: String,
    caps: Capabilities,
}

#[async_trait]
impl LlmClient for SwapTargetProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        &self.model
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        Ok(Box::pin(futures::stream::iter(vec![
            LlmEvent::TextDelta {
                text: self.text.clone(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ])))
    }
}

/// Build a loop whose default provider performs `swap` mid-stream (while
/// serving request #1) and then answers with a `read_files` tool call against
/// an existing sandbox file, so the SAME run issues a second request — the
/// request the swap must already serve. `resolver` attaches a model resolver
/// when the test exercises the override chain (the forced-model guard).
fn mid_run_swap_agent(
    dir: &tempfile::TempDir,
    workflow: Arc<Mutex<Workflow>>,
    swap: Box<dyn Fn(&AgentLoop) + Send + Sync>,
    resolver: Option<Arc<dyn crate::model_resolver::ModelResolver>>,
) -> Arc<AgentLoop> {
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    // A real file inside the sandbox: the tool call must succeed for the run
    // to continue to request #2. Forward slashes keep the arguments JSON
    // valid on Windows too.
    let note = dir.path().join("note.txt");
    std::fs::write(&note, "hello").unwrap();
    let note_arg = note.display().to_string().replace('\\', "/");
    let agent_slot: Arc<std::sync::OnceLock<Arc<AgentLoop>>> =
        Arc::new(std::sync::OnceLock::new());
    let default_provider: Arc<dyn LlmClient> = Arc::new(MidStreamSwappingProvider {
        agent: agent_slot.clone(),
        swap,
        swapped: std::sync::atomic::AtomicBool::new(false),
        tool_call: ("read_files", format!(r#"{{"path": "{note_arg}"}}"#)),
        caps: Capabilities::openai(),
    });
    let mut agent = AgentLoop::new(
        test_config(default_provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    );
    if let Some(resolver) = resolver {
        agent = agent.with_model_resolver(resolver);
    }
    let agent = Arc::new(agent);
    assert!(
        agent_slot.set(agent.clone()).is_ok(),
        "the slot must be empty before the first request"
    );
    agent
}

/// Drain the fan-in channel and return `(model, reasoning_effort)` for every
/// `ModelChanged` event, in order.
fn take_model_changed(
    fanin_rx: &mut mpsc::Receiver<(crate::runtime::AgentId, AgentEvent)>,
) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    while let Ok((_, event)) = fanin_rx.try_recv() {
        if let AgentEvent::ModelChanged {
            model,
            reasoning_effort,
            ..
        } = event
        {
            out.push((model, reasoning_effort));
        }
    }
    out
}

#[tokio::test]
async fn mid_run_model_swap_lands_on_the_next_request() {
    // The reported symptom (2027-01-25): with a run in flight, changing the
    // model took effect only on the NEXT turn. This is the global picker /
    // Settings-rebuild path (`swap_live_provider` → plain `set_provider`).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let swap_target: Arc<dyn LlmClient> = Arc::new(SwapTargetProvider {
        model: "swap-target".into(),
        text: "from-swap-target".into(),
        caps: Capabilities::openai(),
    });
    let agent = mid_run_swap_agent(
        &dir,
        workflow,
        Box::new(move |agent: &AgentLoop| {
            agent.set_provider(
                swap_target.clone(),
                context::ContextManager::new(128_000, 0.5),
            );
        }),
        None,
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read the note")];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);

    assert_eq!(
        outcome.text, "from-swap-target",
        "the request after a mid-run swap must already be served by the new provider"
    );
    assert_eq!(
        take_model_changed(&mut fanin_rx),
        vec![("swap-target".to_string(), None)],
        "the landing must announce the newly-served model exactly once"
    );
}

#[tokio::test]
async fn mid_run_deferred_pick_lands_on_the_next_request() {
    // The per-agent picker path with a SMALLER context window and a live
    // conversation over its trigger: the swap is deferred so the old provider
    // could summarize first — but a mid-run pick may not wait for the next
    // turn, so the turn loop must complete it at the next iteration boundary.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let small_caps = Capabilities {
        max_context: 2_000,
        ..Capabilities::openai()
    };
    let swap_target: Arc<dyn LlmClient> = Arc::new(SwapTargetProvider {
        model: "swap-target".into(),
        text: "from-swap-target".into(),
        caps: small_caps,
    });
    let agent = mid_run_swap_agent(
        &dir,
        workflow,
        Box::new(move |agent: &AgentLoop| {
            // The pin defers on the INCLUSIVE count (conversation + tool-schema
            // overhead) against the new model's own trigger (2_000 × 0.5 =
            // 1_000), not on a window comparison — even a fresh, empty
            // conversation carries the tool schemas.
            agent.set_explicit_provider(
                swap_target.clone(),
                context::ContextManager::new(2_000, 0.5),
            );
        }),
        None,
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read the note")];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);

    assert_eq!(
        outcome.text, "from-swap-target",
        "the deferred pick must complete at the next iteration and serve request #2"
    );
    assert_eq!(
        take_model_changed(&mut fanin_rx),
        vec![("swap-target".to_string(), None)],
        "the completed deferred pick must announce the new model"
    );
}

#[tokio::test]
async fn mid_run_reasoning_effort_change_lands_on_the_next_request() {
    // A reasoning-effort-only change (Settings rebuild): the model id is
    // unchanged, only the effort differs — the very next request must carry
    // it, and the landing must announce the new effort, or the tab / status
    // bar keeps the stale one.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let effort_target: Arc<dyn LlmClient> = Arc::new(SwapTargetProvider {
        model: "mock-default".into(),
        text: "from-effort-target".into(),
        caps: Capabilities::openai(),
    });
    let agent = mid_run_swap_agent(
        &dir,
        workflow,
        Box::new(move |agent: &AgentLoop| {
            // Mirrors `swap_live_provider`: swap the slot and stamp the new
            // display effort (the rebuilt provider carries it on the wire).
            agent.set_provider(
                effort_target.clone(),
                context::ContextManager::new(128_000, 0.5),
            );
            agent.set_resolved_effort(None);
            agent.set_default_display_effort(Some("high".into()));
        }),
        None,
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read the note")];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);

    assert_eq!(
        outcome.text, "from-effort-target",
        "the next request must already run on the rebuilt (new-effort) provider"
    );
    assert_eq!(
        take_model_changed(&mut fanin_rx),
        vec![("mock-default".to_string(), Some("high".to_string()))],
        "the landing must announce the new effort under the unchanged model id"
    );
}

#[tokio::test]
async fn mid_run_swap_lands_while_reviewing() {
    // The user called out Reviewing explicitly: the change must land in every
    // workflow state, not only Executing — the per-request resolution is not
    // state-gated.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("T", "G", "C", vec!["a".into()]).unwrap();
        wf.complete_step(0).unwrap();
        assert_eq!(wf.state(), crate::app::workflow::WorkflowState::Reviewing);
    }
    let swap_target: Arc<dyn LlmClient> = Arc::new(SwapTargetProvider {
        model: "swap-target".into(),
        text: "from-swap-target".into(),
        caps: Capabilities::openai(),
    });
    let agent = mid_run_swap_agent(
        &dir,
        workflow,
        Box::new(move |agent: &AgentLoop| {
            agent.set_provider(
                swap_target.clone(),
                context::ContextManager::new(128_000, 0.5),
            );
        }),
        None,
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read the note")];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);

    assert_eq!(
        outcome.text, "from-swap-target",
        "a mid-run swap must land while the workflow is in Reviewing"
    );
    assert_eq!(
        take_model_changed(&mut fanin_rx),
        vec![("swap-target".to_string(), None)]
    );
}

#[tokio::test]
async fn mid_run_default_swap_never_overrides_a_forced_model() {
    // CONSTRAINT: a spawned reviewer runs on the configured reviewing model
    // (spawn_agent's forced model) — a mid-run swap of the MAIN agent's
    // default slot must not override it. The resolution chain (forced before
    // the default fallback) stays authoritative.
    use crate::config::ModelRef;
    use crate::model_resolver::{ModelContext, ModelResolver};

    /// Builds the forced model's provider — stands in for the factory
    /// resolver that spawn_agent relies on.
    struct CannedResolver {
        provider: Arc<dyn LlmClient>,
    }

    #[async_trait::async_trait]
    impl ModelResolver for CannedResolver {
        fn resolve(&self, _ctx: ModelContext) -> Option<ModelRef> {
            None
        }
        fn build_turn_provider(
            &self,
            _model: &ModelRef,
            _fill_rate: f64,
        ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
            Some((
                self.provider.clone(),
                context::ContextManager::new(128_000, 0.5),
            ))
        }
    }

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let forced_provider: Arc<dyn LlmClient> = Arc::new(SwapTargetProvider {
        model: "forced-canned".into(),
        text: "from-forced-canned".into(),
        caps: Capabilities::openai(),
    });
    let swap_target: Arc<dyn LlmClient> = Arc::new(SwapTargetProvider {
        model: "swap-target".into(),
        text: "from-swap-target".into(),
        caps: Capabilities::openai(),
    });
    let agent = mid_run_swap_agent(
        &dir,
        workflow,
        Box::new(move |agent: &AgentLoop| {
            agent.set_provider(
                swap_target.clone(),
                context::ContextManager::new(128_000, 0.5),
            );
        }),
        Some(Arc::new(CannedResolver {
            provider: forced_provider.clone(),
        })),
    );
    agent.set_forced_model(ModelRef {
        endpoint: "canned".into(),
        model: "forced-canned".into(),
        reasoning_effort: None,
    });

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read the note")];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();
    drop(fanin_tx);

    assert_eq!(
        outcome.text, "from-forced-canned",
        "the forced (reviewer) model must keep serving every request"
    );
    let events = take_model_changed(&mut fanin_rx);
    assert!(
        !events.is_empty(),
        "the forced model's first serve must still announce itself"
    );
    assert!(
        events.iter().all(|(m, _)| m == "forced-canned"),
        "a mid-run default swap must never serve/announce for a forced-model loop: {events:?}"
    );
}

use crate::agent::model_routing;
use crate::agent::TurnOutcome;

// --- Pre-prompt model routing (backlog 091e694d) ---------------------------

/// A classifier with one canned answer that counts how many times it was
/// asked -- `None` models a no-answer backend (disabled / unreachable).
struct CountingClassifier {
    answer: Option<Answer>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl Classifier for CountingClassifier {
    async fn classify(&self, _state: &str, _question: &Question) -> Option<Answer> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.answer.clone()
    }
}

/// Build a routing gate answering `answer` (a `(label, confidence)` pair, or
/// `None` for a no-answer backend), counting its calls, logging to `log_path`
/// -- always a tempdir file, never the real `~/.mnemo` routing log.
fn routing_gate(
    answer: Option<(&str, f64)>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    log_path: std::path::PathBuf,
) -> model_routing::RoutingGate {
    let answer = answer.map(|(label, confidence)| Answer::Choice {
        label: label.to_string(),
        confidence,
        probabilities: std::collections::BTreeMap::new(),
    });
    let classifier: Arc<dyn Classifier> = Arc::new(CountingClassifier { answer, calls });
    model_routing::RoutingGate::new(Arc::new(std::sync::RwLock::new(Some(classifier))))
        .with_log_path(log_path)
}

/// A classifier that signals its first call, then waits for a test-controlled
/// release before answering `hard`. Used to interleave a human model pick with
/// the first-prompt classification await.
struct BlockingRoutingClassifier {
    entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl Classifier for BlockingRoutingClassifier {
    async fn classify(&self, _state: &str, _question: &Question) -> Option<Answer> {
        if let Some(entered) = self
            .entered
            .lock()
            .expect("blocking-classifier entered lock poisoned")
            .take()
        {
            let _ = entered.send(());
        }
        let release = self
            .release
            .lock()
            .expect("blocking-classifier release lock poisoned")
            .take();
        if let Some(release) = release {
            let _ = release.await;
        }
        Some(Answer::Choice {
            label: "hard".to_string(),
            confidence: 0.99,
            probabilities: std::collections::BTreeMap::new(),
        })
    }
}

/// First answer is routine; the later drift answer blocks before returning
/// hard, allowing a manual pick to invalidate that detached check.
struct StaleDriftClassifier {
    calls: std::sync::Mutex<u32>,
    entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

#[async_trait::async_trait]
impl Classifier for StaleDriftClassifier {
    async fn classify(&self, _state: &str, _question: &Question) -> Option<Answer> {
        let call = {
            let mut calls = self.calls.lock().expect("stale-drift calls lock poisoned");
            *calls += 1;
            *calls
        };
        if call > 1 {
            if let Some(entered) = self
                .entered
                .lock()
                .expect("stale-drift entered lock poisoned")
                .take()
            {
                let _ = entered.send(());
            }
            let release = self
                .release
                .lock()
                .expect("stale-drift release lock poisoned")
                .take();
            if let Some(release) = release {
                let _ = release.await;
            }
        }
        Some(Answer::Choice {
            label: if call == 1 { "routine" } else { "hard" }.to_string(),
            confidence: 0.95,
            probabilities: std::collections::BTreeMap::new(),
        })
    }
}

/// Resolver that blocks only the medium target used by a tool-strike nudge
/// (a `routine` session now strikes toward `involved`, plan 87932c46). The
/// routine first-prompt probe stays immediate, so the test can Clear while
/// the strike path is resolving its post-snapshot target.
struct BlockingMediumResolver {
    inner: RoutingStubResolver,
    entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl crate::model_resolver::ModelResolver for BlockingMediumResolver {
    fn resolve(
        &self,
        _context: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        None
    }

    fn resolve_routed(
        &self,
        target: model_routing::RouteTarget,
        context: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        if target == model_routing::RouteTarget::Medium {
            if let Some(entered) = self
                .entered
                .lock()
                .expect("blocking-resolver entered lock poisoned")
                .take()
            {
                let _ = entered.send(());
            }
            let release = self
                .release
                .lock()
                .expect("blocking-resolver release lock poisoned")
                .take();
            if let Some(release) = release {
                let _ = release.recv();
            }
        }
        self.inner.resolve_routed(target, context)
    }

    fn routing_policy(&self) -> Option<model_routing::RoutingPolicy> {
        self.inner.routing_policy()
    }

    fn build_turn_provider(
        &self,
        model_ref: &crate::config::ModelRef,
        fill_rate: f64,
    ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
        self.inner.build_turn_provider(model_ref, fill_rate)
    }
}

/// A classifier with a scripted sequence of answers and an optional per-answer
/// delay. The delay makes the background drift check observably outlive the
/// provider turn without a network or a real classifier.
struct ScriptedRoutingClassifier {
    answers: std::sync::Mutex<
        std::collections::VecDeque<(Option<Answer>, std::time::Duration)>,
    >,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl Classifier for ScriptedRoutingClassifier {
    async fn classify(&self, _state: &str, _question: &Question) -> Option<Answer> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (answer, delay) = self
            .answers
            .lock()
            .expect("scripted answers lock poisoned")
            .pop_front()
            .unwrap_or((None, std::time::Duration::ZERO));
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        answer
    }
}

/// Build a gate whose classifier consumes `answers` in order. Each item is an
/// optional `(label, confidence)` answer and its artificial latency in ms.
fn scripted_routing_gate(
    answers: Vec<(Option<(&str, f64)>, u64)>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    log_path: std::path::PathBuf,
) -> model_routing::RoutingGate {
    let answers = answers
        .into_iter()
        .map(|(answer, delay_ms)| {
            let answer = answer.map(|(label, confidence)| Answer::Choice {
                label: label.to_string(),
                confidence,
                probabilities: std::collections::BTreeMap::new(),
            });
            (answer, std::time::Duration::from_millis(delay_ms))
        })
        .collect();
    let classifier: Arc<dyn Classifier> = Arc::new(ScriptedRoutingClassifier {
        answers: std::sync::Mutex::new(answers),
        calls,
    });
    model_routing::RoutingGate::new(Arc::new(std::sync::RwLock::new(Some(classifier))))
        .with_log_path(log_path)
}

/// A policy with a caller-selected drift threshold, offered as the full
/// four-label set (plan 87932c46): `trivial` / `routine` / `involved` /
/// `hard`, one per pickable tier. The first-prompt gate defaults to the
/// four-label calibration.
fn routing_policy_with_threshold(
    threshold: f64,
    enforce: bool,
) -> model_routing::RoutingPolicy {
    let offered = crate::agent::route_question::OfferedLabels {
        trivial: true,
        routine: true,
        involved: true,
        hard: true,
    };
    model_routing::RoutingPolicy {
        threshold,
        enforce,
        offered,
        first_prompt_min_confidence:
            crate::agent::route_question::default_min_confidence(offered.count()),
    }
}

/// The normal four-label first-prompt policy used by the route-once tests.
fn session_routing_policy(enforce: bool) -> model_routing::RoutingPolicy {
    routing_policy_with_threshold(0.80, enforce)
}

/// A routing target's provider stand-in: streams one text naming the model it
/// represents, then stops. Never touches the network.
struct RoutedProvider {
    model: String,
    text: String,
    caps: Capabilities,
    endpoint: Option<String>,
}

#[async_trait::async_trait]
impl LlmClient for RoutedProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn provider_name(&self) -> &str {
        self.endpoint.as_deref().unwrap_or("")
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        Ok(Box::pin(futures::stream::iter(vec![
            LlmEvent::TextDelta {
                text: self.text.clone(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ])))
    }
}

/// The provider a `RoutingStubResolver` hands out for a routed target.
fn routed_provider(model: &str, text: &str) -> Arc<dyn LlmClient> {
    Arc::new(RoutedProvider {
        model: model.to_string(),
        text: text.to_string(),
        caps: Capabilities::openai(),
        endpoint: None,
    })
}

/// A routed provider with a real endpoint identity for 429-fallback tests.
fn endpoint_routed_provider(
    endpoint: &str,
    model: &str,
    text: &str,
) -> Arc<dyn LlmClient> {
    Arc::new(RoutedProvider {
        model: model.to_string(),
        text: text.to_string(),
        caps: Capabilities::openai(),
        endpoint: Some(endpoint.to_string()),
    })
}

/// A routing resolver with an alternate endpoint for the high-tier model. The
struct FallbackRoutingResolver {
    inner: RoutingStubResolver,
}

#[async_trait::async_trait]
impl crate::model_resolver::ModelResolver for FallbackRoutingResolver {
    fn resolve(
        &self,
        _context: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        None
    }

    fn resolve_routed(
        &self,
        target: model_routing::RouteTarget,
        context: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        self.inner.resolve_routed(target, context)
    }

    fn routing_policy(&self) -> Option<model_routing::RoutingPolicy> {
        self.inner.routing_policy()
    }

    fn build_turn_provider(
        &self,
        model_ref: &crate::config::ModelRef,
        _fill_rate: f64,
    ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
        Some((
            endpoint_routed_provider(
                &model_ref.endpoint,
                &model_ref.model,
                &format!("from-{}", model_ref.endpoint),
            ),
            context::ContextManager::new(128_000, 0.5),
        ))
    }

    fn find_alternate_endpoint(
        &self,
        model_id: &str,
        exclude_endpoint: &str,
    ) -> Option<crate::config::ModelRef> {
        if model_id == "high-model" && exclude_endpoint == "stub" {
            Some(crate::config::ModelRef {
                endpoint: "alternate".into(),
            model: "high-model".into(),
                reasoning_effort: None,
            })
        } else {
            None
        }
    }
}

/// A routing resolver whose routed target advertises a tiny context window.
/// Exercises the first-prompt "needs compaction" refusal, which must never
/// create a deferred routed swap.
struct SmallWindowRoutingResolver {
    inner: RoutingStubResolver,
}

#[async_trait::async_trait]
impl crate::model_resolver::ModelResolver for SmallWindowRoutingResolver {
    fn resolve(
        &self,
        _context: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        None
    }

    fn resolve_routed(
        &self,
        target: model_routing::RouteTarget,
        context: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        self.inner.resolve_routed(target, context)
    }

    fn routing_policy(&self) -> Option<model_routing::RoutingPolicy> {
        self.inner.routing_policy()
    }

    fn build_turn_provider(
        &self,
        model_ref: &crate::config::ModelRef,
        _fill_rate: f64,
    ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
        Some((
            routed_provider(&model_ref.model, "from-small-window"),
            context::ContextManager::new(1_000, 0.5),
        ))
    }
}

/// A model ref on the stub endpoint the routing tests configure.
fn stub_model_ref(model: &str) -> crate::config::ModelRef {
    crate::config::ModelRef {
        endpoint: "stub".into(),
        model: model.into(),
        reasoning_effort: None,
    }
}

/// A routing-only resolver: `resolve` declines (so the turn's default provider
/// serves), `routing_policy` reports the caller's policy, and `resolve_routed`
/// answers with the configured target. No HTTP client is ever built.
struct RoutingStubResolver {
    policy: Option<model_routing::RoutingPolicy>,
    trivial: Option<crate::config::ModelRef>,
    medium: Option<crate::config::ModelRef>,
    high: Option<crate::config::ModelRef>,
    /// When set, every routed target builds THIS provider (a scripted mock for
    /// multi-iteration turns); otherwise a one-shot provider naming the model.
    routed_provider: Option<Arc<dyn LlmClient>>,
}

#[async_trait::async_trait]
impl crate::model_resolver::ModelResolver for RoutingStubResolver {
    fn resolve(
        &self,
        _ctx: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        None
    }

    fn routing_policy(&self) -> Option<model_routing::RoutingPolicy> {
        self.policy
    }

    fn resolve_routed(
        &self,
        target: model_routing::RouteTarget,
        _ctx: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        match target {
            model_routing::RouteTarget::Trivial => self.trivial.clone(),
            // A routine pick keeps the session's model (the first-prompt
            // behaviour these tests pin).
            model_routing::RouteTarget::Routine => None,
            model_routing::RouteTarget::Medium => self.medium.clone(),
            model_routing::RouteTarget::High => self.high.clone(),
            // The escalate rung has no canned target here; a step-lane test
            // that needs one builds its own resolver.
            model_routing::RouteTarget::Escalate => None,
        }
    }

    fn build_turn_provider(
        &self,
        model: &crate::config::ModelRef,
        _fill_rate: f64,
    ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
        let provider = match &self.routed_provider {
            Some(p) => p.clone(),
            None => routed_provider(&model.model, &format!("from-{}", model.model)),
        };
        Some((provider, context::ContextManager::new(128_000, 0.5)))
    }
}

/// A strike-test resolver whose targets use the real five-tier fold-down.
/// The session is settled directly by the test, so no provider is rebuilt.
struct StrikeLadderResolver {
    policy: Option<model_routing::RoutingPolicy>,
    ladder: crate::config::TierLadder,
}

#[async_trait::async_trait]
impl crate::model_resolver::ModelResolver for StrikeLadderResolver {
    fn resolve(
        &self,
        _ctx: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        None
    }

    fn routing_policy(&self) -> Option<model_routing::RoutingPolicy> {
        self.policy
    }

    fn resolve_routed(
        &self,
        target: model_routing::RouteTarget,
        _ctx: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        let (_, spec) = self.ladder.resolve(target.label())?;
        let (endpoint, model) = spec.split_once('/')?;
        Some(crate::config::ModelRef {
            endpoint: endpoint.into(),
            model: model.into(),
            reasoning_effort: None,
        })
    }

    fn build_turn_provider(
        &self,
        model_ref: &crate::config::ModelRef,
        _fill_rate: f64,
    ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
        Some((
            routed_provider(&model_ref.model, "from-strike-ladder"),
            context::ContextManager::new(128_000, 0.5),
        ))
    }
}

/// Build a routing test agent: `default_provider` serves unless a route fires,
/// `resolver` carries the policy + targets, `gate` holds the classifier and the
/// temp routing log.
fn routing_agent(
    dir: &std::path::Path,
    default_provider: Arc<dyn LlmClient>,
    resolver: Arc<dyn crate::model_resolver::ModelResolver>,
    gate: model_routing::RoutingGate,
) -> AgentLoop {
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(dir.join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    AgentLoop::new(
        test_config(default_provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver)
    .with_routing_gate(gate)
}

/// Read a routing log into its (decision rows, outcome rows). The file is
/// JSONL, one row per line; the two shapes are told apart by their required
/// fields.
fn read_routing_log(
    path: &std::path::Path,
) -> (Vec<model_routing::RouteDecisionRow>, Vec<model_routing::RouteOutcomeRow>) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return (Vec::new(), Vec::new());
    };
    let mut decisions = Vec::new();
    let mut outcomes = Vec::new();
    for line in text.lines() {
        if let Ok(row) = serde_json::from_str::<model_routing::RouteDecisionRow>(line) {
            decisions.push(row);
        } else if let Ok(row) = serde_json::from_str::<model_routing::RouteOutcomeRow>(line) {
            outcomes.push(row);
        }
    }
    (decisions, outcomes)
}

/// Drive one turn with a single user message and return its outcome plus text.
async fn run_routing_turn(agent: &AgentLoop, prompt: &str) -> TurnOutcome {
    let (fanin_tx, _fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text(prompt)];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("turn completes")
}

/// Drive one prompt while retaining its event stream, including notices sent by
/// a detached drift check after the provider turn has finished.
async fn run_routing_turn_observed(
    agent: &AgentLoop,
    prompt: &str,
) -> (
    TurnOutcome,
    mpsc::Receiver<(crate::runtime::AgentId, AgentEvent)>,
) {
    let (fanin_tx, fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text(prompt)];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("turn completes");
    (outcome, fanin_rx)
}

fn drain_routing_events(
    rx: &mut mpsc::Receiver<(crate::runtime::AgentId, AgentEvent)>,
) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    while let Ok((_id, event)) = rx.try_recv() {
        events.push(event);
    }
    events
}

fn session_log_path(routing_log: &std::path::Path) -> std::path::PathBuf {
    routing_log.with_file_name("session_routing.jsonl")
}

/// Build a session settled on a routine first prompt with NO nudge yet, plus
/// its redirected session-routing log.
async fn settled_route_agent(
    dir: &std::path::Path,
) -> (Arc<AgentLoop>, std::path::PathBuf) {
    let log_path = dir.join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("routine", 0.95)), calls, log_path.clone());
    let session_path = gate.session_log_path().to_path_buf();
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = Arc::new(routing_agent(
        dir,
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    ));
    assert_eq!(
        run_routing_turn(&agent, "implement this routine change").await.text,
        "from-default"
    );
    (agent, session_path)
}

fn read_session_routing_log(path: &std::path::Path) -> Vec<model_routing::SessionRoutingRow> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("valid session-routing row"))
        .collect()
}

#[tokio::test]
async fn routing_disabled_never_classifies_and_keeps_todays_model() {
    // The regression pin for the whole feature: with the `[general.laya]
    // routing` opt-in OFF (the resolver reports no policy) a turn is not
    // classified, nothing is logged, and the model is exactly today's.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.99)), calls.clone(), log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: None,
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );

    let outcome = run_routing_turn(&agent, "bump the version to 1.1.1").await;

    assert_eq!(outcome.text, "from-default", "model selection is unchanged");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "no classification without the opt-in"
    );
    assert!(
        !log_path.exists(),
        "no routing log is written without the opt-in"
    );
}

#[tokio::test]
async fn skip_turn_routing_writes_no_routing_rows() {
    // Plan 2ba2168a step 1: a session stamped with the skip (a Mnemo2
    // worker or lead, routed once at dispatch) never runs the per-turn
    // gate — no classification, no rows, and today's model.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.99)), calls.clone(), log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );
    agent.set_skip_turn_routing(true);

    let outcome = run_routing_turn(&agent, "bump the version to 1.1.1").await;

    assert_eq!(
        outcome.text, "from-default",
        "a skipped session keeps today's model"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "the turn is never classified"
    );
    let rows = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        rows.trim().is_empty(),
        "a skipped session writes no routing rows: {rows:?}"
    );
}

#[tokio::test]
async fn turn_routing_still_runs_by_default() {
    // The per-turn-gate regression pin (plan 2ba2168a step 1): without the
    // skip stamp the per-turn gate behaves exactly as before — one
    // classification, one decision row.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.99)), calls.clone(), log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );

    let outcome = run_routing_turn(&agent, "bump the version to 1.1.1").await;

    assert_eq!(
        outcome.text, "from-trivial-model",
        "the default session still routes to the trivial tier's model"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "classified exactly once"
    );
    let (decisions, outcomes) = read_routing_log(&log_path);
    assert_eq!(decisions.len(), 1, "one decision row");
    assert_eq!(outcomes.len(), 1, "one outcome row");
}

#[tokio::test]
async fn routing_with_an_empty_classifier_slot_keeps_todays_model() {
    // Laya disabled / unconfigured = an EMPTY shared slot. Routing is opted in
    // and a target is configured, but with no classifier the turn must not
    // classify, must not log, and must keep today's model.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let empty_slot = Arc::new(std::sync::RwLock::new(None));
    let gate = model_routing::RoutingGate::new(empty_slot).with_log_path(log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );

    let outcome = run_routing_turn(&agent, "bump the version to 1.1.1").await;

    assert_eq!(outcome.text, "from-default");
    assert!(!log_path.exists(), "no classifier means no rows at all");
}

#[tokio::test]
async fn routing_enforced_trivial_runs_the_turn_on_the_trivial_model() {
    // The acceptance path: routing on, enforcement on, a stub classifier
    // answering a confident "trivial", and a configured trivial tier -> the
    // turn runs on the trivial tier's model, and both log rows land.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.93)), calls.clone(), log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );

    let outcome = run_routing_turn(&agent, "bump the version to 1.1.1").await;

    assert_eq!(
        outcome.text, "from-trivial-model",
        "the routed trivial tier served the turn"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "classified exactly once"
    );

    let (decisions, outcomes) = read_routing_log(&log_path);
    assert_eq!(decisions.len(), 1, "one decision row");
    assert_eq!(outcomes.len(), 1, "one outcome row");
    let d = &decisions[0];
    assert_eq!(d.label, "trivial");
    assert!((d.confidence - 0.93).abs() < 1e-9);
    assert!((d.threshold - 0.40).abs() < 1e-9);
    assert_eq!(d.target.as_deref(), Some("trivial"));
    assert!(d.enforced, "enforcement was in effect");
    assert!(!d.shadow);
    assert_eq!(d.model.as_deref(), Some("stub/trivial-model"));
    assert_eq!(d.task_text, "bump the version to 1.1.1");
    assert_eq!(outcomes[0].turn_id, d.turn_id, "rows join on turn_id");
    assert_eq!(outcomes[0].outcome, "ok");
    assert!(outcomes[0].iterations >= 1);
}

#[tokio::test]
async fn routing_below_threshold_keeps_the_default_model_but_logs_the_answer() {
    // Low confidence must never change the model -- and the answer still lands
    // in the log, because a below-threshold pick is the calibration signal.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.30)), calls.clone(), log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );

    let outcome = run_routing_turn(&agent, "bump the version to 1.1.1").await;

    assert_eq!(outcome.text, "from-default", "low confidence changes nothing");
    let (decisions, outcomes) = read_routing_log(&log_path);
    assert_eq!(decisions.len(), 1);
    assert_eq!(outcomes.len(), 1);
    let d = &decisions[0];
    assert_eq!(d.label, "trivial");
    assert!((d.confidence - 0.30).abs() < 1e-9);
    assert_eq!(d.target, None, "below the gate no target is selected");
    assert!(!d.enforced);
    assert_eq!(d.model, None);
}

#[tokio::test]
async fn routing_no_answer_writes_nothing_and_keeps_todays_model() {
    // A dead classifier (disabled backend / timeout / malformed) answers
    // nothing: no target, no switch, and not a single row -- there is no label
    // to learn from.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(None, calls.clone(), log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );

    let outcome = run_routing_turn(&agent, "bump the version to 1.1.1").await;

    assert_eq!(outcome.text, "from-default");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the classifier WAS asked (it just had no answer)"
    );
    assert!(!log_path.exists(), "no answer means no rows");
}

#[tokio::test]
async fn routing_shadow_logs_the_decision_but_never_switches_the_model() {
    // Shadow mode (enforce off) is the shipping default: the decision --
    // including the target it WOULD have used -- is logged, the model is not.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.93)), calls.clone(), log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, false)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );

    let outcome = run_routing_turn(&agent, "bump the version to 1.1.1").await;

    assert_eq!(outcome.text, "from-default", "shadow never switches the model");
    let (decisions, outcomes) = read_routing_log(&log_path);
    assert_eq!(decisions.len(), 1);
    assert_eq!(outcomes.len(), 1);
    let d = &decisions[0];
    assert!(d.shadow);
    assert!(!d.enforced);
    assert_eq!(d.model.as_deref(), Some("stub/trivial-model"));
    assert_eq!(
        d.target.as_deref(),
        Some("trivial"),
        "the log records what shadow WOULD have used"
    );
    assert_eq!(outcomes[0].turn_id, d.turn_id);
    assert_eq!(outcomes[0].outcome, "ok");
}

#[tokio::test]
async fn routing_classifies_once_per_turn_across_iterations() {
    // A turn with two provider iterations (a tool round, then a stop) must
    // classify exactly ONCE -- the decision belongs to the turn, not to the
    // iteration -- and write exactly one decision + one outcome row, with the
    // iteration count on the outcome.
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("x.txt"), "ok").unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.93)), calls.clone(), log_path.clone());
    let scripted: Arc<dyn LlmClient> = Arc::new(MockProvider::sequence(vec![
        one_call_batch("call_1", "read_files"),
        text_stop("from-trivial-model"),
    ]));
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: Some(scripted),
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );

    let outcome = run_routing_turn(&agent, "bump the version to 1.1.1").await;

    assert_eq!(outcome.text, "from-trivial-model");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "one classification per turn, however many iterations it runs"
    );
    let (decisions, outcomes) = read_routing_log(&log_path);
    assert_eq!(decisions.len(), 1);
    assert_eq!(outcomes.len(), 1);
    assert!(
        outcomes[0].iterations >= 2,
        "the turn really ran multiple iterations (got {})",
        outcomes[0].iterations
    );
    assert_eq!(outcomes[0].outcome, "ok");
}

#[tokio::test]
async fn routing_never_classifies_a_subagent_turn() {
    // The invariant is that spawned agents are not routed -- and the routing
    // log stays user-task text: a subagent loop carrying the gate must not
    // classify and must not write rows, even with routing configured and
    // enforcement on.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.99)), calls.clone(), log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );
    agent.set_is_subagent(true);

    let outcome = run_routing_turn(&agent, "bump the version to 1.1.1").await;

    assert_eq!(
        outcome.text, "from-default",
        "a spawned turn keeps its model"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "a spawned turn is never classified"
    );
    assert!(
        !log_path.exists(),
        "a spawned turn writes no routing rows"
    );
}

#[tokio::test]
async fn first_prompt_routes_once_and_pins_the_model() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.90)), calls.clone(), log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );

    let (first, mut rx) = run_routing_turn_observed(&agent, "design the routing architecture").await;
    assert_eq!(first.text, "from-high-model");
    let events = drain_routing_events(&mut rx);
    let changed = events.iter().position(|event| matches!(
        event,
        AgentEvent::ModelChanged { model, provider, .. }
            if model == "high-model" && provider.as_deref() == Some("stub")
    )).expect("the routed model is announced");
    let noticed = events.iter().position(|event| matches!(
        event,
        AgentEvent::RoutingNotice { kind, text }
            if kind == "routed" && text.contains("high-model") && text.contains("0.90")
    )).expect("the route notice is emitted");
    assert!(changed < noticed, "the model change precedes its explanation");
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Settled { model: Some(model), .. }
            if model == "stub/high-model"
    ));

    let second = run_routing_turn(&agent, "now implement the approved design").await;
    assert_eq!(second.text, "from-high-model", "the state-scoped pin persists");
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1,
        "a top-label route has no higher drift target and classifies only once");
    let (decisions, outcomes) = read_routing_log(&log_path);
    assert_eq!(decisions.len(), 1);
    assert_eq!(outcomes.len(), 1, "the classified first turn still writes its outcome row");
    assert_eq!(read_session_routing_log(&session_log_path(&log_path)).len(), 1);
}

#[tokio::test]
async fn routed_target_needing_compaction_is_not_applied() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.99)), calls, log_path.clone());
    let resolver = Arc::new(SmallWindowRoutingResolver {
        inner: RoutingStubResolver {
            policy: Some(session_routing_policy(true)),
            trivial: Some(stub_model_ref("trivial-model")),
            medium: None,
            high: Some(stub_model_ref("high-model")),
            routed_provider: None,
        },
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );
    let mut messages = Vec::new();
    for index in 0..20 {
        messages.push(Message::user_text(format!(
            "history {index}: {}",
            "lorem ipsum dolor sit amet ".repeat(20)
        )));
        messages.push(Message::assistant_text("acknowledged"));
    }
    messages.push(Message::user_text("design the routing architecture"));
    agent.publish_message_tokens(&messages);

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("turn completes");

    assert_eq!(outcome.text, "from-default", "no under-window route is applied");
    assert_eq!(agent.current_model_spec(), "default-model");
    assert!(
        !agent.has_pending_swap(),
        "first-prompt routing never creates a deferred swap"
    );
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Settled { model: None, .. }
    ));
    let events = drain_routing_events(&mut fanin_rx);
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::ModelChanged { model, .. } if model == "high-model"
    )));
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::RoutingNotice { kind, .. } if kind == "routed"
    )));
    let rows = read_session_routing_log(&session_log_path(&log_path));
    assert!(rows.iter().any(|row| matches!(
        row,
        model_routing::SessionRoutingRow::Route {
            skip: Some(skip),
            model: None,
            enforced: false,
            ..
        } if skip == "needs_compaction"
    )), "{rows:?}");
}

#[tokio::test]
async fn later_turns_never_switch() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = scripted_routing_gate(
        vec![(Some(("trivial", 0.95)), 0), (Some(("hard", 0.99)), 0)],
        calls.clone(),
        log_path,
    );
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(), routed_provider("default-model", "from-default"), resolver, gate,
    );
    assert_eq!(run_routing_turn(&agent, "bump the package version").await.text, "from-trivial-model");
    assert_eq!(run_routing_turn(&agent, "redesign the whole persistence layer").await.text,
        "from-trivial-model", "a later harder answer may nudge but never switches");
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while calls.load(std::sync::atomic::Ordering::Relaxed) < 2 {
            tokio::task::yield_now().await;
        }
    }).await.expect("the detached drift check ran");
    assert_eq!(agent.current_model_spec(), "trivial-model");
}

#[tokio::test]
async fn shadow_first_prompt_notices_but_keeps_the_model() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.93)), calls, log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(false)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(dir.path(), routed_provider("default-model", "from-default"), resolver, gate);
    let (outcome, mut rx) = run_routing_turn_observed(&agent, "rename one local variable").await;
    assert_eq!(outcome.text, "from-default");
    let events = drain_routing_events(&mut rx);
    assert!(events.iter().any(|event| matches!(event,
        AgentEvent::RoutingNotice { kind, text }
            if kind == "routed" && text.contains("would pick trivial-model"))));
    assert!(!events.iter().any(|event| matches!(event, AgentEvent::ModelChanged { .. })));
    assert!(matches!(agent.route_once(), crate::agent::loop_impl::RouteOnce::Settled { model: None, .. }));
}

#[tokio::test]
async fn short_first_prompt_turns_routing_off() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.99)), calls.clone(), log_path);
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(dir.path(), routed_provider("default-model", "from-default"), resolver, gate);
    assert_eq!(run_routing_turn(&agent, "hi").await.text, "from-default");
    assert_eq!(run_routing_turn(&agent, "a later full prompt").await.text, "from-default");
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(matches!(agent.route_once(), crate::agent::loop_impl::RouteOnce::Off { reason: "too_short" }));
}

#[tokio::test]
async fn below_gate_settles_without_a_model() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.30)), calls, log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(dir.path(), routed_provider("default-model", "from-default"), resolver, gate);
    assert_eq!(run_routing_turn(&agent, "rename this local variable").await.text, "from-default");
    assert!(matches!(agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Settled { label: Some(label), confidence: Some(confidence), model: None }
            if label == "trivial" && (confidence - 0.30).abs() < 1e-9));
    let (decisions, _) = read_routing_log(&log_path);
    assert_eq!(decisions.len(), 1);
    // The first-prompt gate is now the four-label default (0.40), so the
    // scripted 0.30 answer settles below it with no model switch.
    assert!((decisions[0].threshold - 0.40).abs() < 1e-9);
    let session_rows = read_session_routing_log(&session_log_path(&log_path));
    assert!(matches!(&session_rows[0], model_routing::SessionRoutingRow::Route { cleared: false, model: None, .. }));
}

#[tokio::test]
async fn routine_without_a_target_keeps_the_model() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("routine", 0.95)), calls, log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(dir.path(), routed_provider("default-model", "from-default"), resolver, gate);
    assert_eq!(run_routing_turn(&agent, "implement this focused routine change").await.text, "from-default");
    assert!(matches!(agent.route_once(), crate::agent::loop_impl::RouteOnce::Settled { model: None, .. }));
    let (decisions, _) = read_routing_log(&log_path);
    assert_eq!(decisions[0].target.as_deref(), Some("routine"));
    assert!(!decisions[0].enforced);
    let session_rows = read_session_routing_log(&session_log_path(&log_path));
    assert!(matches!(
        &session_rows[0],
        model_routing::SessionRoutingRow::Route {
            label,
            cleared: true,
            enforced: false,
            model: None,
            skip: Some(skip),
            ..
        } if label == "routine" && skip == "kept"
    ));
}

#[tokio::test]
async fn resumed_session_is_never_routed() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.99)), calls.clone(), log_path);
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = Arc::new(routing_agent(
        dir.path(), routed_provider("default-model", "from-default"), resolver, gate,
    ));
    let mut task = crate::runtime::agent::AgentTask::new(1, "main".into(), agent.clone());
    task.seed_messages(vec![Message::user_text("earlier question"), Message::assistant_text("earlier answer")]);
    drop(task);
    assert_eq!(run_routing_turn(&agent, "a new full length prompt").await.text, "from-default");
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(matches!(agent.route_once(), crate::agent::loop_impl::RouteOnce::Off { reason: "resumed" }));
}

#[tokio::test]
async fn claimed_nudge_is_published_before_clear_can_run() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("routine", 0.95)), calls, log_path.clone());
    let session_path = gate.session_log_path().to_path_buf();
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = Arc::new(routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    ));
    assert_eq!(
        run_routing_turn(&agent, "implement this routine change").await.text,
        "from-default"
    );
    let (_, epoch) = agent.route_once_with_epoch();
    let (fanin_tx, mut fanin_rx) = mpsc::channel(8);
    assert!(
        AgentLoop::claim_and_publish_nudge(
            &agent.route_session,
            crate::agent::route_question::LABEL_HARD,
            Some(epoch),
            crate::agent::loop_impl::NudgeNotice {
                agent_id: 1,
                reason: "drift",
                text: "this got harder; consider high-model".into(),
                log_path: Some(session_path.clone()),
                fanin_tx: fanin_tx.clone(),
            },
        )
        .await
    );

    // Publication is complete before Clear is even called: the nudge is the
    // first event, and its row precedes Clear's nudge_ignored row.
    let (_, event) = fanin_rx.recv().await.expect("published nudge");
    assert!(matches!(
        event,
        AgentEvent::RoutingNotice { kind, .. } if kind == "nudge"
    ));
    let mut task = crate::runtime::agent::AgentTask::new(1, "main".into(), agent.clone());
    task.clear_context(&fanin_tx).await;
    let events = drain_routing_events(&mut fanin_rx);
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::RoutingNotice { kind, .. } if kind == "nudge"
    )), "no nudge may arrive during or after Clear: {events:?}");
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(fanin_rx.try_recv().is_err(), "nothing arrives after Clear returns");

    let rows = read_session_routing_log(&session_path);
    let nudge = rows
        .iter()
        .position(|row| matches!(row, model_routing::SessionRoutingRow::Nudge { .. }))
        .expect("nudge row");
    let ignored = rows
        .iter()
        .position(|row| matches!(row, model_routing::SessionRoutingRow::NudgeIgnored { .. }))
        .expect("nudge_ignored row");
    assert!(nudge < ignored, "nudge must be durable before Clear's ignored row: {rows:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_event_channel_never_consumes_the_nudge_silently() {
    let dir = tempdir().unwrap();
    let (agent, session_path) = settled_route_agent(dir.path()).await;
    let (_, epoch) = agent.route_once_with_epoch();
    let (fanin_tx, mut fanin_rx) = mpsc::channel(1);
    fanin_tx
        .try_send((1, AgentEvent::Started))
        .expect("pre-fill the capacity-1 channel");

    let claim_agent = agent.clone();
    let claim_tx = fanin_tx.clone();
    let path = session_path.clone();
    let claim = tokio::spawn(async move {
        AgentLoop::claim_and_publish_nudge(
            &claim_agent.route_session,
            crate::agent::route_question::LABEL_HARD,
            Some(epoch),
            crate::agent::loop_impl::NudgeNotice {
                agent_id: 1,
                reason: "drift",
                text: "this got harder; consider high-model".into(),
                log_path: Some(path),
                fanin_tx: claim_tx,
            },
        )
        .await
    });

    // While no capacity exists the nudge stays UNCLAIMED and unlogged.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        !agent.routing_nudged(),
        "a full channel must not consume the one nudge"
    );
    assert!(!read_session_routing_log(&session_path)
        .iter()
        .any(|row| matches!(row, model_routing::SessionRoutingRow::Nudge { .. })));

    // Draining one slot lets the reserved permit publish exactly once.
    let (_, prefill) = fanin_rx.recv().await.expect("the pre-filled event");
    assert!(matches!(prefill, AgentEvent::Started));
    assert!(claim.await.expect("claim task joins"));
    let (_, event) = fanin_rx.recv().await.expect("the published nudge");
    assert!(matches!(
        event,
        AgentEvent::RoutingNotice { kind, .. } if kind == "nudge"
    ));
    assert!(agent.routing_nudged());
    let nudge_rows = |rows: &Vec<model_routing::SessionRoutingRow>| {
        rows.iter()
            .filter(|row| matches!(row, model_routing::SessionRoutingRow::Nudge { .. }))
            .count()
    };
    assert_eq!(nudge_rows(&read_session_routing_log(&session_path)), 1);

    // A CLOSED channel can never publish, so that attempt claims nothing.
    {
        let mut state = agent.route_session.lock().expect("route-session lock");
        let epoch = state.epoch + 1;
        state.epoch = epoch;
        state.route_once = crate::agent::loop_impl::RouteOnce::Settled {
            label: Some("routine".into()),
            confidence: Some(0.95),
            model: None,
        };
        state.nudge_sent = false;
        state.nudge_to_label = None;
    }
    let (_, closed_epoch) = agent.route_once_with_epoch();
    let (closed_tx, closed_rx) = mpsc::channel(4);
    drop(closed_rx);
    assert!(
        !AgentLoop::claim_and_publish_nudge(
            &agent.route_session,
            crate::agent::route_question::LABEL_HARD,
            Some(closed_epoch),
            crate::agent::loop_impl::NudgeNotice {
                agent_id: 1,
                reason: "drift",
                text: "closed channel".into(),
                log_path: Some(session_path.clone()),
                fanin_tx: closed_tx,
            },
        )
        .await,
        "a closed channel cannot publish, so the nudge is not consumed"
    );
    assert!(!agent.routing_nudged());
    assert_eq!(nudge_rows(&read_session_routing_log(&session_path)), 1);
}

#[tokio::test]
async fn clear_makes_the_next_prompt_routable() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = scripted_routing_gate(
        vec![(Some(("trivial", 0.95)), 0), (Some(("hard", 0.95)), 0)],
        calls.clone(), log_path,
    );
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = Arc::new(routing_agent(
        dir.path(), routed_provider("default-model", "from-default"), resolver, gate,
    ));
    assert_eq!(run_routing_turn(&agent, "rename one local variable").await.text, "from-trivial-model");
    let mut task = crate::runtime::agent::AgentTask::new(1, "main".into(), agent.clone());
    let (fanin_tx, _fanin_rx) = mpsc::channel(16);
    task.clear_context(&fanin_tx).await;
    assert!(matches!(agent.route_once(), crate::agent::loop_impl::RouteOnce::Pending));
    assert_eq!(run_routing_turn(&agent, "design a new storage engine").await.text, "from-high-model");
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[tokio::test]
async fn manual_pick_turns_routing_off_and_logs_a_reroute() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.95)), calls.clone(), log_path.clone());
    let session_path = gate.session_log_path().to_path_buf();
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(dir.path(), routed_provider("default-model", "from-default"), resolver, gate);
    assert_eq!(run_routing_turn(&agent, "rename one local variable").await.text, "from-trivial-model");
    let (_, epoch) = agent.route_once_with_epoch();
    assert!(AgentLoop::claim_nudge(
        &agent.route_session,
        crate::agent::route_question::LABEL_HARD,
        Some(epoch),
    ));
    let (from, nudged) = agent.record_manual_model_choice("stub/manual-model");
    assert_eq!(from.as_deref(), Some("stub/trivial-model"));
    assert!(nudged, "H3: the reroute captures the outstanding nudge");
    assert!(matches!(agent.route_once(), crate::agent::loop_impl::RouteOnce::Off { reason: "manual" }));
    let rows = read_session_routing_log(&session_path);
    assert!(rows.iter().any(|row| matches!(row,
        model_routing::SessionRoutingRow::Reroute { from: Some(from), to, nudged: true, .. }
            if from == "stub/trivial-model" && to == "stub/manual-model")));
    assert_eq!(run_routing_turn(&agent, "classify this later prompt").await.text, "from-trivial-model");
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1, "a manual choice is final");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_pick_during_first_classification_wins() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let classifier: Arc<dyn Classifier> = Arc::new(BlockingRoutingClassifier {
        entered: std::sync::Mutex::new(Some(entered_tx)),
        release: std::sync::Mutex::new(Some(release_rx)),
    });
    let gate = model_routing::RoutingGate::new(Arc::new(std::sync::RwLock::new(Some(
        classifier,
    ))))
    .with_log_path(log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = Arc::new(routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    ));
    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let turn_agent = agent.clone();
    let turn = tokio::spawn(async move {
        let mut messages = vec![Message::user_text("design the routing architecture")];
        turn_agent
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .expect("turn completes")
    });
    entered_rx.await.expect("the first classifier call started");

    // This is the picker path's ordering: install the human pin, then mark the
    // route-once session manual while Laya is still awaiting its answer.
    agent.set_explicit_provider(
        routed_provider("manual-model", "from-manual"),
        context::ContextManager::new(128_000, 0.5),
    );
    agent.note_manual_model_choice("stub/manual-model");
    release_tx.send(()).expect("release the classifier");
    let outcome = turn.await.expect("turn task joins");

    assert_eq!(outcome.text, "from-manual");
    assert_eq!(agent.current_model_spec(), "manual-model");
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Off { reason: "manual" }
    ));
    let events = drain_routing_events(&mut fanin_rx);
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::ModelChanged { model, .. } if model == "high-model"
    )), "the superseded route must not announce or serve its model: {events:?}");
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::RoutingNotice { kind, .. } if kind == "routed"
    )));
    let rows = read_session_routing_log(&session_log_path(&log_path));
    assert!(rows.iter().any(|row| matches!(
        row,
        model_routing::SessionRoutingRow::Route { skip: Some(skip), .. }
            if skip == "superseded"
    )));
}

#[tokio::test]
async fn manual_mark_before_human_pin_wins() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let classifier: Arc<dyn Classifier> = Arc::new(BlockingRoutingClassifier {
        entered: std::sync::Mutex::new(Some(entered_tx)),
        release: std::sync::Mutex::new(Some(release_rx)),
    });
    let gate = model_routing::RoutingGate::new(Arc::new(std::sync::RwLock::new(Some(
        classifier,
    ))))
    .with_log_path(log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = Arc::new(routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    ));
    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let turn_agent = agent.clone();
    let turn = tokio::spawn(async move {
        let mut messages = vec![Message::user_text("design the routing architecture")];
        turn_agent
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .expect("turn completes")
    });
    entered_rx.await.expect("the first classifier call started");

    // Production H1 order: Off{manual}/epoch is committed FIRST. Only then is
    // the classifier released, and the human pin installed before the test
    // yields back to the turn on this current-thread runtime.
    let _ = agent.record_manual_model_choice("stub/manual-model");
    release_tx.send(()).expect("release the classifier after the manual mark");
    agent.set_explicit_provider(
        routed_provider("manual-model", "from-manual"),
        context::ContextManager::new(128_000, 0.5),
    );
    let outcome = turn.await.expect("turn task joins");

    assert_eq!(outcome.text, "from-manual");
    assert_eq!(agent.current_model_spec(), "manual-model");
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Off { reason: "manual" }
    ));
    let events = drain_routing_events(&mut fanin_rx);
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::ModelChanged { model, .. } if model == "high-model"
    )));
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::RoutingNotice { kind, .. } if kind == "routed"
    )));
    assert!(read_session_routing_log(&session_log_path(&log_path))
        .iter()
        .any(|row| matches!(
            row,
            model_routing::SessionRoutingRow::Route { skip: Some(skip), .. }
                if skip == "superseded"
        )));
}

#[tokio::test]
async fn global_set_provider_after_routing_serves_the_human_model() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.95)), calls, log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );
    assert_eq!(
        run_routing_turn(&agent, "design the routing architecture").await.text,
        "from-high-model"
    );

    // This is the GLOBAL set_model / Engine::swap_model surface: plain
    // set_provider, not the per-agent explicit-pin picker.
    agent.set_provider(
        routed_provider("human-model", "from-human"),
        context::ContextManager::new(128_000, 0.5),
    );
    assert_eq!(
        run_routing_turn(&agent, "serve the next full prompt").await.text,
        "from-human",
        "the external default swap clears Laya's explicit routed pin"
    );
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Off { reason: "manual" }
    ));
    let rows = read_session_routing_log(&session_log_path(&log_path));
    assert_eq!(
        rows.iter()
            .filter(|row| matches!(row, model_routing::SessionRoutingRow::Reroute { .. }))
            .count(),
        1,
        "the kernel records exactly one reroute for the external pick: {rows:?}"
    );
}

#[tokio::test]
async fn engine_swap_model_counts_as_manual() {
    let dir = tempdir().unwrap();
    let engine_config = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let classifier: Arc<dyn Classifier> = Arc::new(BlockingRoutingClassifier {
        entered: std::sync::Mutex::new(Some(entered_tx)),
        release: std::sync::Mutex::new(Some(release_rx)),
    });
    let gate = model_routing::RoutingGate::new(Arc::new(std::sync::RwLock::new(Some(
        classifier,
    ))))
    .with_log_path(log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = Arc::new(routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    ));
    let engine = crate::headless::Engine::builder(crate::headless::EngineOptions {
        workspace: crate::workspace::Workspace::new(dir.path()),
        config_dir: Some(engine_config.path().to_path_buf()),
        permissions: crate::agent::policy::PermissionPolicy::OverridePermissions,
        memory: crate::headless::MemoryBackend::Disabled,
        index_codegraph: false,
        require_git: false,
        auto_install_embedder: false,
    })
    .provider(routed_provider("engine-default", "engine-default"))
    .start()
    .await
    .expect("start headless engine");
    engine
        .host()
        .agent_loops
        .lock()
        .await
        .insert(42, agent.clone());

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let turn_agent = agent.clone();
    let turn = tokio::spawn(async move {
        let mut messages = vec![Message::user_text("design the routing architecture")];
        turn_agent
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .expect("turn completes")
    });
    entered_rx.await.expect("the gated first classification started");
    let switched = engine
        .swap_model(routed_provider("human-model", "from-human"), None)
        .await;
    assert!(switched.contains(&42));
    release_tx.send(()).expect("release the classifier after the engine swap");
    let outcome = turn.await.expect("turn joins");
    assert_eq!(outcome.text, "from-human");
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Off { reason: "manual" }
    ));
    assert!(read_session_routing_log(&session_log_path(&log_path))
        .iter()
        .any(|row| matches!(
            row,
            model_routing::SessionRoutingRow::Route { skip: Some(skip), .. }
                if skip == "superseded"
        )));
    let events = drain_routing_events(&mut fanin_rx);
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::ModelChanged { model, .. } if model == "high-model"
    )));
    engine.shutdown().await.expect("engine shutdown");
}

#[tokio::test]
async fn skip_turn_routing_session_model_change_writes_no_session_row() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.99)), calls, log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );
    agent.set_skip_turn_routing(true);

    agent.set_explicit_provider(
        routed_provider("human-model", "from-human"),
        context::ContextManager::new(128_000, 0.5),
    );
    assert_eq!(
        run_routing_turn(&agent, "serve this short prompt").await.text,
        "from-human",
        "the external provider change must still take effect"
    );
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Pending
    ));
    assert!(
        !session_log_path(&log_path).exists(),
        "a skip-turn-routing session writes no per-turn routing session rows"
    );
}

#[tokio::test]
async fn subagent_model_change_writes_no_session_row() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.99)), calls, log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );
    agent.set_is_subagent(true);

    agent.set_explicit_provider(
        routed_provider("human-model", "from-human"),
        context::ContextManager::new(128_000, 0.5),
    );
    assert_eq!(
        run_routing_turn(&agent, "serve this short prompt").await.text,
        "from-human",
        "the external provider change must still take effect"
    );
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Pending
    ));
    assert!(
        !session_log_path(&log_path).exists(),
        "a subagent writes no per-turn routing session rows"
    );
}

#[tokio::test]
async fn same_spec_or_effort_only_change_is_not_manual() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.95)), calls, log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );
    assert_eq!(
        run_routing_turn(&agent, "design the routing architecture").await.text,
        "from-high-model"
    );
    agent.set_provider(
        routed_provider("high-model", "from-same-default"),
        context::ContextManager::new(128_000, 0.5),
    );
    agent.set_explicit_provider(
        routed_provider("high-model", "from-same-pin"),
        context::ContextManager::new(128_000, 0.5),
    );
    assert_eq!(
        run_routing_turn(&agent, "serve the next full prompt").await.text,
        "from-same-pin"
    );
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Settled { .. }
    ));
    assert!(!read_session_routing_log(&session_log_path(&log_path))
        .iter()
        .any(|row| matches!(row, model_routing::SessionRoutingRow::Reroute { .. })));
}

#[tokio::test]
async fn internal_429_fallback_is_not_a_manual_pick() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.95)), calls, log_path.clone());
    let resolver = Arc::new(FallbackRoutingResolver {
        inner: RoutingStubResolver {
            policy: Some(session_routing_policy(true)),
            trivial: Some(stub_model_ref("trivial-model")),
            medium: None,
        high: Some(stub_model_ref("high-model")),
            routed_provider: None,
        },
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    );
    assert_eq!(
        run_routing_turn(&agent, "design the routing architecture").await.text,
        "from-stub"
    );
    let info = agent.try_429_fallback().expect("alternate endpoint");
    assert_eq!(info.to_endpoint, "alternate");
    let (provider, _context_manager) = agent
        .resolve_turn_provider(None)
        .await
        .expect("routed provider after fallback");
    assert_eq!(provider.provider_name(), "alternate");
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Settled { .. }
    ));
    assert!(!read_session_routing_log(&session_log_path(&log_path))
        .iter()
        .any(|row| matches!(row, model_routing::SessionRoutingRow::Reroute { .. })));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_drift_nudge_is_dropped_after_manual_pick() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let classifier: Arc<dyn Classifier> = Arc::new(StaleDriftClassifier {
        calls: std::sync::Mutex::new(0),
        entered: std::sync::Mutex::new(Some(entered_tx)),
        release: std::sync::Mutex::new(Some(release_rx)),
    });
    let gate = model_routing::RoutingGate::new(Arc::new(std::sync::RwLock::new(Some(
        classifier,
    ))))
    .with_log_path(log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = Arc::new(routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    ));
    assert_eq!(
        run_routing_turn(&agent, "implement this routine change").await.text,
        "from-default"
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let turn_agent = agent.clone();
    let turn = tokio::spawn(async move {
        let mut messages = vec![Message::user_text("now design the concurrent protocol")];
        turn_agent
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .expect("turn completes")
    });
    entered_rx.await.expect("the drift classifier started");
    turn.await.expect("provider turn joins");
    let _ = drain_routing_events(&mut fanin_rx);

    agent.note_manual_model_choice("stub/manual-model");
    release_tx.send(()).expect("release the stale drift answer");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let events = drain_routing_events(&mut fanin_rx);
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::RoutingNotice { kind, .. } if kind == "nudge"
    )), "a stale drift answer must not nudge after the manual pick: {events:?}");
    assert!(!agent.routing_nudged());
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Off { reason: "manual" }
    ));
    let rows = read_session_routing_log(&session_log_path(&log_path));
    assert!(!rows.iter().any(|row| matches!(
        row,
        model_routing::SessionRoutingRow::Nudge { reason, .. } if reason == "drift"
    )));
}

#[tokio::test]
async fn three_failing_tool_calls_nudge_once() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("routine", 0.95)), calls, log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: Some(stub_model_ref("medium-model")),
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let mut rounds = Vec::new();
    for index in 0..6u32 {
        rounds.push(vec![
            LlmEvent::ToolCallStart { index, id: format!("failure-{index}"), name: format!("missing_tool_{index}") },
            LlmEvent::ToolCallArgumentDelta { index, fragment: "{}".into() },
        ]);
    }
    rounds.push(text_stop("done"));
    let provider: Arc<dyn LlmClient> = Arc::new(MockProvider::sequence(rounds));
    let agent = routing_agent(dir.path(), provider, resolver, gate);
    let (_outcome, mut rx) = run_routing_turn_observed(&agent, "exercise the failing tools").await;
    let events = drain_routing_events(&mut rx);
    let nudges: Vec<_> = events.iter().filter_map(|event| match event {
        AgentEvent::RoutingNotice { kind, text } if kind == "nudge" => Some(text),
        _ => None,
    }).collect();
    assert_eq!(nudges.len(), 1, "three failures nudge; three more do not nudge again: {nudges:?}");
    assert!(nudges[0].contains("tools keep failing") && nudges[0].contains("medium-model"));
    let rows = read_session_routing_log(&session_log_path(&log_path));
    assert_eq!(rows.iter().filter(|row| matches!(row, model_routing::SessionRoutingRow::Nudge { .. })).count(), 1);
}

async fn hard_strike_nudges(
    escalate_model: Option<&str>,
) -> (Vec<String>, Vec<model_routing::SessionRoutingRow>) {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.95)), calls, log_path.clone());
    let mut ladder = crate::config::TierLadder::default();
    for rung in &mut ladder.tiers {
        rung.models = match rung.id.as_str() {
            "trivial" => vec!["stub/trivial-model".into()],
            "routine" => vec!["stub/routine-model".into()],
            "medium" => vec!["stub/medium-model".into()],
            "high" => vec!["stub/high-model".into()],
            "escalate" => escalate_model
                .map(|model| vec![format!("stub/{model}")])
                .unwrap_or_default(),
            _ => Vec::new(),
        };
    }
    let resolver = Arc::new(StrikeLadderResolver {
        policy: Some(session_routing_policy(true)),
        ladder,
    });
    let mut rounds = Vec::new();
    for index in 0..3u32 {
        rounds.push(vec![
            LlmEvent::ToolCallStart {
                index,
                id: format!("hard-strike-{index}"),
                name: format!("missing_tool_{index}"),
            },
            LlmEvent::ToolCallArgumentDelta {
                index,
                fragment: "{}".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]);
    }
    rounds.push(text_stop("done"));
    let provider: Arc<dyn LlmClient> = Arc::new(MockProvider::sequence(rounds));
    let agent = routing_agent(dir.path(), provider, resolver, gate);
    {
        let mut state = agent.route_session.lock().expect("route-session lock");
        state.route_once = crate::agent::loop_impl::RouteOnce::Settled {
            label: Some("hard".into()),
            confidence: Some(0.95),
            model: Some("stub/high-model".into()),
        };
    }
    let (_outcome, mut rx) = run_routing_turn_observed(&agent, "exercise the failing tools").await;
    let events = drain_routing_events(&mut rx);
    let nudges = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::RoutingNotice { kind, text } if kind == "nudge" => Some(text.clone()),
            _ => None,
        })
        .collect();
    let rows = read_session_routing_log(&session_log_path(&log_path));
    (nudges, rows)
}

#[tokio::test]
async fn a_hard_session_strikes_toward_the_escalate_tier() {
    let (nudges, rows) = hard_strike_nudges(Some("escalate-model")).await;
    assert_eq!(nudges.len(), 1, "the top ordinary tier escalates once: {nudges:?}");
    assert!(nudges[0].contains("escalate-model"), "{nudges:?}");
    assert_eq!(
        rows.iter()
            .filter(|row| matches!(
                row,
                model_routing::SessionRoutingRow::Nudge { to_label, .. }
                    if to_label == "escalate"
            ))
            .count(),
        1,
        "the escalation tier id is logged like every other nudge: {rows:?}"
    );
}

#[tokio::test]
async fn a_hard_session_does_not_nudge_when_escalate_folds_to_its_model() {
    let (nudges, rows) = hard_strike_nudges(None).await;
    assert!(nudges.is_empty(), "folding back to high is not an escalation: {nudges:?}");
    assert!(
        !rows.iter().any(|row| matches!(
            row,
            model_routing::SessionRoutingRow::Nudge { .. }
        )),
        "a same-model fold must not claim or log a nudge: {rows:?}"
    );
}

#[tokio::test]
async fn an_involved_session_strikes_toward_the_high_tier() {
    // Plan 87932c46: a confidently `involved` first prompt settles the session
    // on the `medium` tier and runs it there (the first-prompt arm), and
    // repeated tool failures strike from that rung: `label_above("involved")`
    // offers `hard`, so the nudge suggests the high tier's model.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("involved", 0.95)), calls, log_path.clone());
    let mut rounds = Vec::new();
    for index in 0..3u32 {
        rounds.push(vec![
            LlmEvent::ToolCallStart { index, id: format!("involved-strike-{index}"), name: format!("missing_tool_{index}") },
            LlmEvent::ToolCallArgumentDelta { index, fragment: "{}".into() },
            LlmEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ]);
    }
    rounds.push(text_stop("done"));
    let provider: Arc<dyn LlmClient> = Arc::new(MockProvider::sequence(rounds));
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: Some(stub_model_ref("medium-model")),
        high: Some(stub_model_ref("high-model")),
        routed_provider: Some(provider),
    });
    let agent = routing_agent(dir.path(), routed_provider("default-model", "from-default"), resolver, gate);
    let (_outcome, mut rx) = run_routing_turn_observed(&agent, "wire the feature across modules").await;
    // Three consecutive tool errors strike the nudge (the turn itself now
    // runs on to the MAX_RETRIES cap of 5, so it ends on the scripted
    // "done" response), and the events still show the whole path: the
    // involved first prompt served the turn on the medium tier's model,
    // and the strike nudge fired toward the high tier.
    let events = drain_routing_events(&mut rx);
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::RoutingNotice { kind, text } if kind == "routed" && text.contains("medium-model")
    )), "the involved first prompt ran on the medium tier: {events:?}");
    let nudges: Vec<_> = events.iter().filter_map(|event| match event {
        AgentEvent::RoutingNotice { kind, text } if kind == "nudge" => Some(text),
        _ => None,
    }).collect();
    assert_eq!(nudges.len(), 1, "three failures on an involved session nudge once: {nudges:?}");
    assert!(nudges[0].contains("tools keep failing") && nudges[0].contains("high-model"));
    // The first prompt itself ran on the medium tier, and the row records the
    // ladder id.
    let (decisions, _) = read_routing_log(&log_path);
    assert_eq!(decisions[0].label, "involved");
    assert_eq!(decisions[0].target.as_deref(), Some("medium"));
    assert_eq!(decisions[0].model.as_deref(), Some("stub/medium-model"));
    assert!(decisions[0].enforced, "enforcement was in effect");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_strike_nudge_is_dropped_after_clear() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("routine", 0.95)), calls, log_path.clone());
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let resolver = Arc::new(BlockingMediumResolver {
        inner: RoutingStubResolver {
            policy: Some(session_routing_policy(true)),
            trivial: Some(stub_model_ref("trivial-model")),
            medium: Some(stub_model_ref("medium-model")),
            high: Some(stub_model_ref("high-model")),
            routed_provider: None,
        },
        entered: std::sync::Mutex::new(Some(entered_tx)),
        release: std::sync::Mutex::new(Some(release_rx)),
    });
    let mut rounds = Vec::new();
    for index in 0..3u32 {
        rounds.push(vec![
            LlmEvent::ToolCallStart {
                index,
                id: format!("stale-strike-{index}"),
                name: format!("missing_tool_{index}"),
            },
            LlmEvent::ToolCallArgumentDelta {
                index,
                fragment: "{}".into(),
            },
        ]);
    }
    rounds.push(text_stop("done"));
    let provider: Arc<dyn LlmClient> = Arc::new(MockProvider::sequence(rounds));
    let agent = Arc::new(routing_agent(dir.path(), provider, resolver, gate));
    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let turn_agent = agent.clone();
    let turn = tokio::spawn(async move {
        let mut messages = vec![Message::user_text("exercise the failing tools")];
        turn_agent
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .expect("turn completes")
    });
    entered_rx
        .await
        .expect("strike target resolution started after its Settled/epoch snapshot");

    let mut task = crate::runtime::agent::AgentTask::new(1, "main".into(), agent.clone());
    let (clear_tx, _clear_rx) = mpsc::channel(8);
    task.clear_context(&clear_tx).await;
    release_tx.send(()).expect("release stale strike resolution");
    turn.await.expect("turn joins after Clear");

    let events = drain_routing_events(&mut fanin_rx);
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::RoutingNotice { kind, .. } if kind == "nudge"
    )), "the pre-Clear strike must not claim a nudge in the new epoch: {events:?}");
    assert!(matches!(
        agent.route_once(),
        crate::agent::loop_impl::RouteOnce::Pending
    ));
    let rows = read_session_routing_log(&session_log_path(&log_path));
    assert!(!rows.iter().any(|row| matches!(
        row,
        model_routing::SessionRoutingRow::Nudge { .. }
    )));
}

#[tokio::test]
async fn drift_nudges_once_in_the_background() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = scripted_routing_gate(
        vec![(Some(("routine", 0.95)), 0), (Some(("hard", 0.95)), 2_000)],
        calls.clone(), log_path.clone(),
    );
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(dir.path(), routed_provider("default-model", "from-default"), resolver, gate);
    assert_eq!(run_routing_turn(&agent, "implement this routine change").await.text, "from-default");
    let (second, mut rx) = run_routing_turn_observed(&agent, "now redesign the concurrent persistence protocol").await;
    assert_eq!(second.text, "from-default", "the provider turn never waits for drift classification");
    assert!(!drain_routing_events(&mut rx).iter().any(|event| matches!(event, AgentEvent::RoutingNotice { kind, .. } if kind == "nudge")),
        "the delayed answer has not arrived when the turn finishes");
    let notice = tokio::time::timeout(std::time::Duration::from_secs(4), async {
        loop {
            let (_, event) = rx.recv().await.expect("the detached sender stays alive");
            if matches!(&event, AgentEvent::RoutingNotice { kind, .. } if kind == "nudge") {
                break event;
            }
        }
    }).await.expect("the background nudge arrives after the turn");
    assert!(matches!(notice, AgentEvent::RoutingNotice { text, .. } if text.contains("this got harder") && text.contains("high-model")));
    assert_eq!(agent.current_model_spec(), "default-model", "a drift nudge never switches");
    assert_eq!(run_routing_turn(&agent, "a third full prompt").await.text, "from-default");
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2, "the one nudge suppresses later drift calls");
}

/// Build a settled session with a real three-failure tool nudge outstanding.
async fn agent_with_tool_nudge(
    dir: &std::path::Path,
) -> (Arc<AgentLoop>, std::path::PathBuf) {
    let log_path = dir.join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("routine", 0.95)), calls, log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: Some(stub_model_ref("medium-model")),
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let mut rounds = Vec::new();
    for index in 0..3u32 {
        rounds.push(vec![
            LlmEvent::ToolCallStart {
                index,
                id: format!("end-nudge-{index}"),
                name: format!("missing_tool_{index}"),
            },
            LlmEvent::ToolCallArgumentDelta {
                index,
                fragment: "{}".into(),
            },
        ]);
    }
    rounds.push(text_stop("done"));
    let provider: Arc<dyn LlmClient> = Arc::new(MockProvider::sequence(rounds));
    let agent = Arc::new(routing_agent(dir, provider, resolver, gate));
    let (_outcome, mut rx) = run_routing_turn_observed(&agent, "exercise the failing tools").await;
    assert!(drain_routing_events(&mut rx).iter().any(|event| matches!(
        event,
        AgentEvent::RoutingNotice { kind, .. } if kind == "nudge"
    )));
    assert!(agent.routing_nudged());
    (agent, session_log_path(&log_path))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drift_claim_during_clear_is_never_lost() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("routine", 0.95)), calls, log_path);
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = Arc::new(routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    ));

    // Race the drift claim's linearization point directly against Clear. A
    // winning claim MUST be returned as Clear's outstanding nudge; a Clear
    // that wins first must make the old-epoch claim fail. Neither may vanish.
    for _ in 0..64 {
        let epoch = {
            let mut state = agent.route_session.lock().expect("route-session lock");
            state.route_once = crate::agent::loop_impl::RouteOnce::Settled {
                label: Some("routine".into()),
                confidence: Some(0.95),
                model: None,
            };
            state.epoch
        };
        let claim_agent = agent.clone();
        let claim = tokio::spawn(async move {
            AgentLoop::claim_nudge(
                &claim_agent.route_session,
                crate::agent::route_question::LABEL_HARD,
                Some(epoch),
            )
        });
        let clear_agent = agent.clone();
        let clear = tokio::spawn(async move { clear_agent.clear_route_session() });
        let (claimed, outstanding) = tokio::join!(claim, clear);
        let claimed = claimed.expect("claim task joins");
        let outstanding = outstanding.expect("clear task joins");
        assert_eq!(
            claimed,
            outstanding.is_some(),
            "a successful drift claim must be handed to Clear for logging"
        );
        if claimed {
            assert_eq!(outstanding.as_deref(), Some("hard"));
        }
    }
}

#[tokio::test]
async fn nudge_ignored_is_logged_when_a_nudged_session_ends() {
    let dir = tempdir().unwrap();
    let (agent, session_path) = agent_with_tool_nudge(dir.path()).await;
    let task = crate::runtime::agent::AgentTask::new(1, "main".into(), agent);
    let (cmd_tx, cmd_rx) = mpsc::channel(1);
    drop(cmd_tx);
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    task.run(cmd_rx, fanin_tx).await;
    let rows = read_session_routing_log(&session_path);
    assert_eq!(
        rows.iter()
            .filter(|row| matches!(row, model_routing::SessionRoutingRow::NudgeIgnored { .. }))
            .count(),
        1,
        "session termination records the ignored nudge exactly once: {rows:?}"
    );
    assert!(rows.iter().any(|row| matches!(
        row,
        model_routing::SessionRoutingRow::NudgeIgnored { agent_id, to_label, .. }
            if agent_id == "1" && to_label == "involved"
    )));
}

#[tokio::test]
async fn nudge_ignored_is_logged_once_for_clear_then_end() {
    let dir = tempdir().unwrap();
    let (agent, session_path) = agent_with_tool_nudge(dir.path()).await;
    let mut task = crate::runtime::agent::AgentTask::new(1, "main".into(), agent);
    let (fanin_tx, _fanin_rx) = mpsc::channel(8);
    task.clear_context(&fanin_tx).await;
    assert_eq!(
        read_session_routing_log(&session_path)
            .iter()
            .filter(|row| matches!(row, model_routing::SessionRoutingRow::NudgeIgnored { .. }))
            .count(),
        1
    );
    let (cmd_tx, cmd_rx) = mpsc::channel(1);
    drop(cmd_tx);
    task.run(cmd_rx, fanin_tx).await;
    let rows = read_session_routing_log(&session_path);
    assert_eq!(
        rows.iter()
            .filter(|row| matches!(row, model_routing::SessionRoutingRow::NudgeIgnored { .. }))
            .count(),
        1,
        "Clear consumes the outstanding nudge, so termination adds no duplicate: {rows:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drift_after_session_end_emits_nothing() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let classifier: Arc<dyn Classifier> = Arc::new(StaleDriftClassifier {
        calls: std::sync::Mutex::new(0),
        entered: std::sync::Mutex::new(Some(entered_tx)),
        release: std::sync::Mutex::new(Some(release_rx)),
    });
    let gate = model_routing::RoutingGate::new(Arc::new(std::sync::RwLock::new(Some(
        classifier,
    ))))
    .with_log_path(log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: Some(session_routing_policy(true)),
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = Arc::new(routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
    ));
    assert_eq!(
        run_routing_turn(&agent, "implement this routine change").await.text,
        "from-default"
    );

    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let turn_agent = agent.clone();
    let turn = tokio::spawn(async move {
        let mut messages = vec![Message::user_text("now design the concurrent protocol")];
        turn_agent
            .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
            .await
            .expect("turn completes")
    });
    entered_rx.await.expect("the drift classifier started");
    turn.await.expect("provider turn joins");
    let _ = drain_routing_events(&mut fanin_rx);

    let task = crate::runtime::agent::AgentTask::new(1, "main".into(), agent);
    let (cmd_tx, end_cmd_rx) = mpsc::channel(1);
    drop(cmd_tx);
    let (end_tx, _end_rx) = mpsc::channel(8);
    task.run(end_cmd_rx, end_tx).await;
    release_tx.send(()).expect("release drift after session termination");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let events = drain_routing_events(&mut fanin_rx);
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::RoutingNotice { kind, .. } if kind == "nudge"
    )), "a terminated session must not emit a late drift nudge: {events:?}");
    let rows = read_session_routing_log(&session_log_path(&log_path));
    assert!(!rows.iter().any(|row| matches!(
        row,
        model_routing::SessionRoutingRow::Nudge { .. }
    )), "a terminated session must not append a late drift row: {rows:?}");
}

#[tokio::test]
async fn routing_off_is_byte_identical() {
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("hard", 0.99)), calls.clone(), log_path.clone());
    let resolver = Arc::new(RoutingStubResolver {
        policy: None,
        trivial: Some(stub_model_ref("trivial-model")),
        medium: None,
        high: Some(stub_model_ref("high-model")),
        routed_provider: None,
    });
    let agent = routing_agent(dir.path(), routed_provider("default-model", "from-default"), resolver, gate);
    assert!(!agent.session_routing_enabled());
    let (first, mut rx) = run_routing_turn_observed(&agent, "design the routing architecture").await;
    let second = run_routing_turn(&agent, "implement the approved architecture").await;
    assert_eq!((first.text, second.text), ("from-default".into(), "from-default".into()));
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(!log_path.exists() && !session_log_path(&log_path).exists(), "routing off writes neither corpus");
    assert!(!drain_routing_events(&mut rx).iter().any(|event| matches!(event, AgentEvent::RoutingNotice { .. } | AgentEvent::ModelChanged { .. })));
}

/// A resolver whose routed target only appears AFTER the turn-start probe:
/// `resolve_routed` answers `None` on its first call (the turn-start
/// resolution inside `route_turn_start`) and the trivial tier's model on
/// every later call -- the mid-turn Settings save that must not route a turn
/// whose decision row already recorded `enforced: false, model: None`
/// (review L2).
struct LateTargetResolver {
    calls: std::sync::atomic::AtomicUsize,
    trivial: crate::config::ModelRef,
}

#[async_trait::async_trait]
impl crate::model_resolver::ModelResolver for LateTargetResolver {
    fn resolve(
        &self,
        _ctx: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        None
    }

    fn routing_policy(&self) -> Option<model_routing::RoutingPolicy> {
        Some(routing_policy_with_threshold(0.80, true))
    }

    fn resolve_routed(
        &self,
        _target: model_routing::RouteTarget,
        _ctx: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        // Call 1 = the turn-start resolution; later calls = the per-iteration
        // arm re-resolving after the target appeared mid-turn.
        let call = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if call == 0 {
            None
        } else {
            Some(self.trivial.clone())
        }
    }

    fn build_turn_provider(
        &self,
        model: &crate::config::ModelRef,
        _fill_rate: f64,
    ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
        Some((
            routed_provider(&model.model, &format!("from-{}", model.model)),
            context::ContextManager::new(128_000, 0.5),
        ))
    }
}

#[tokio::test]
async fn routing_memoizes_an_unresolved_target_so_a_mid_turn_target_cannot_route() {
    // Review L2: the turn-start resolution finds no target (first call ->
    // None), so the decision row records `enforced: false, model: None`. A
    // target that appears afterwards (a Settings save mid-turn, visible to the
    // arm's re-resolution) must NOT route this turn -- the miss is memoized,
    // so the whole turn stays on today's model and matches its own row.
    let dir = tempdir().unwrap();
    let log_path = dir.path().join("routing.jsonl");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = routing_gate(Some(("trivial", 0.99)), calls.clone(), log_path.clone());
    let resolver = Arc::new(LateTargetResolver {
        calls: std::sync::atomic::AtomicUsize::new(0),
        trivial: stub_model_ref("trivial-model"),
    });
    let agent = routing_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver.clone(),
        gate,
    );

    let outcome = run_routing_turn(&agent, "say hi briefly").await;

    assert_eq!(
        outcome.text, "from-default",
        "a target that only resolved after turn start never serves the turn"
    );
    assert_eq!(
        resolver.calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the arm never re-resolved: the memoized miss kept the turn off routing"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "classified exactly once"
    );

    let (decisions, outcomes) = read_routing_log(&log_path);
    assert_eq!(decisions.len(), 1, "one decision row");
    assert_eq!(outcomes.len(), 1, "one outcome row");
    let d = &decisions[0];
    assert_eq!(d.target.as_deref(), Some("trivial"));
    assert!(!d.enforced, "the row records the miss: nothing was enforced");
    assert_eq!(d.model, None, "no model was routed onto");
    assert_eq!(outcomes[0].outcome, "ok");
}

/// The harness knows when a tool call FAILED (`ToolResult::error`), and the
/// provider request must say so: the Anthropic builder maps a failed result to
/// the `tool_result` block's `is_error: true` — Anthropic's first-class "this
/// call failed, change approach" signal. Without it the model reads a bare
/// failure text as an odd success and re-issues the identical call (the live
/// retry loop this test pins). Asserted on the SERIALIZED message: the
/// property under test is what the provider is handed, not an internal field.
#[tokio::test]
async fn failed_tool_result_is_serialized_for_the_provider_as_an_error() {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());

    let scripted = MockProvider::sequence(vec![
        // Round 1: a call the tool deterministically REJECTS (an empty files
        // array executes and fails) — the failure result must be serialized
        // for the provider as an error. (A missing path merely surfaces as a
        // tolerated inline error inside a SUCCESS — read_files is lenient on
        // missing files — so it can no longer fixture a tool FAILURE.)
        failing_read_call(0, "call_missing"),
        // Round 2: the model's follow-up turn, ending normally.
        vec![LlmEvent::Finish {
            reason: FinishReason::Stop,
        }],
    ]);
    let provider = Arc::new(RecordingProvider::new(scripted));
    let probe = provider.clone();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox: sandbox.clone(),
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store),
            vision: None,
        },
        crate::project::Constitution::default(),
    );

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("read it")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let requests = probe
        .requests
        .lock()
        .expect("request capture lock poisoned");
    let second = requests
        .get(1)
        .expect("two provider requests: the tool round, then the follow-up");
    let tool_msg = second
        .iter()
        .find(|m| m.role == Role::Tool)
        .expect("the failed tool result was fed back to the provider");
    assert!(
        tool_msg.content.as_text().starts_with("[tool error]"),
        "scenario sanity: the tool really failed, got: {}",
        tool_msg.content.as_text()
    );
    let serialized = serde_json::to_value(tool_msg).unwrap();
    assert_eq!(
        serialized["tool_is_error"],
        serde_json::json!(true),
        "a failed tool result must reach the provider as an error, not as a success"
    );
}

/// A hard stop that cuts a tool batch short must still tell the provider the
/// truth about the calls that never ran. `synthesize_not_run_results` feeds
/// back one "interrupted: not run (turn stopped)" result per remaining call;
/// each must carry the structured failure flag, or the Anthropic wire says
/// `is_error: false` while the text says not-run -- the exact mismatch that
/// lets the model build on a result that never happened (review finding 1,
/// plan 49f53bf5: this was the last unflagged not-run path).
#[tokio::test]
async fn hard_stop_synthesis_marks_not_run_results_as_errors() {
    let (fanin_tx, mut fanin_rx) = mpsc::channel(16);
    let calls = vec![
        crate::provider::ToolCall::new("c1", "file_write", r#"{"path":"a.txt","content":"one"}"#),
        crate::provider::ToolCall::new("c2", "file_write", r#"{"path":"b.txt","content":"two"}"#),
    ];
    let mut messages: Vec<Message> = vec![Message::user_text("write both files")];

    crate::agent::synthesize_not_run_results_for_test(&mut messages, &fanin_tx, 1, &calls).await;

    // N calls -> N results, so the history stays valid for the next request.
    let tool_msgs: Vec<&Message> = messages.iter().filter(|m| m.role == Role::Tool).collect();
    assert_eq!(tool_msgs.len(), 2, "one synthesized result per unrun call");
    for (m, call) in tool_msgs.iter().zip(calls.iter()) {
        assert_eq!(
            m.tool_call_id.as_deref(),
            Some(call.id.as_str()),
            "the result answers its own call"
        );
        assert!(
            m.content.as_text().contains("not run"),
            "the text explains why nothing ran, got: {}",
            m.content.as_text()
        );
        assert!(
            m.tool_is_error,
            "a not-run result must be flagged as an error, not as a success"
        );
        let serialized = serde_json::to_value(m).unwrap();
        assert_eq!(
            serialized["tool_is_error"],
            serde_json::json!(true),
            "the serialized form is what the provider sees"
        );
    }

    // Terminal events: the UI cards end instead of spinning "running" forever.
    let mut terminal_events = 0;
    while let Ok((_agent_id, event)) = fanin_rx.try_recv() {
        if let AgentEvent::ToolResult { .. } = event {
            terminal_events += 1;
        }
    }
    assert_eq!(
        terminal_events, 2,
        "one terminal ToolResult event per unrun call"
    );
}

// --- Escalation lane ladder (backlog ad56c7bd) ------------------------------

/// A classifier for the REFLEX question set (backlog a8495cc1): answers the
/// three compound questions from canned labels and counts one call per PASS —
/// a pass is one `classify_many`, the ladder's unit of classification.
struct ReflexStubClassifier {
    complexity: String,
    action: String,
    confidence: f64,
    passes: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl Classifier for ReflexStubClassifier {
    async fn classify(&self, _state: &str, _question: &Question) -> Option<Answer> {
        // The ladder never asks single questions; a single ask would mean the
        // wiring fell back to the non-batched path, so answer nothing.
        None
    }

    async fn classify_many(
        &self,
        _state: &str,
        questions: &[(&str, Question)],
    ) -> Vec<Option<Answer>> {
        self.passes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        questions
            .iter()
            .map(|(_key, question)| {
                let label = match question {
                    // The complexity question's criteria carries the smallest
                    // label; the action question's carries `continue`. The
                    // remaining (risk) question answers the safe label.
                    Question::Choice { criteria, .. } if criteria.contains_key("small") => {
                        self.complexity.clone()
                    }
                    Question::Choice { criteria, .. } if criteria.contains_key("continue") => {
                        self.action.clone()
                    }
                    _ => "none".to_string(),
                };
                Some(Answer::Choice {
                    label,
                    confidence: self.confidence,
                    probabilities: std::collections::BTreeMap::new(),
                })
            })
            .collect()
    }
}

/// The reflex handle for a lane test: the canned classifier on the shared slot,
/// the enable flag set, logging to a tempdir file (never the real corpus).
fn reflex_handle(
    classifier: Arc<ReflexStubClassifier>,
    enabled: bool,
    log_path: std::path::PathBuf,
) -> crate::agent::reflex::ReflexHandle {
    let classifier: Arc<dyn Classifier> = classifier;
    crate::agent::reflex::ReflexHandle::new(
        Arc::new(std::sync::RwLock::new(Some(classifier))),
        Arc::new(std::sync::atomic::AtomicBool::new(enabled)),
    )
    .with_log_path(log_path)
}

/// A lane-only resolver: the pre-prompt path declines (`resolve` → None, no
/// first-prompt tier models), while the step-lane rungs answer with the
/// configured tier models. No HTTP client is ever built.
struct LaneStubResolver {
    policy: Option<model_routing::RoutingPolicy>,
    medium: Option<crate::config::ModelRef>,
    high: Option<crate::config::ModelRef>,
    escalate: Option<crate::config::ModelRef>,
}

#[async_trait::async_trait]
impl crate::model_resolver::ModelResolver for LaneStubResolver {
    fn resolve(
        &self,
        _ctx: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        None
    }

    fn routing_policy(&self) -> Option<model_routing::RoutingPolicy> {
        self.policy
    }

    fn resolve_routed(
        &self,
        target: model_routing::RouteTarget,
        _ctx: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        match target {
            // The lane tests never configure the first-prompt tiers.
            model_routing::RouteTarget::Trivial | model_routing::RouteTarget::Routine => None,
            model_routing::RouteTarget::Medium => self.medium.clone(),
            model_routing::RouteTarget::High => self.high.clone(),
            model_routing::RouteTarget::Escalate => self.escalate.clone(),
        }
    }

    fn build_turn_provider(
        &self,
        model: &crate::config::ModelRef,
        _fill_rate: f64,
    ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
        Some((
            routed_provider(&model.model, &format!("from-{}", model.model)),
            context::ContextManager::new(128_000, 0.5),
        ))
    }
}

/// Build a lane test agent over an EXISTING workflow handle — the seam the
/// plan-identity regression test needs to push a second plan mid-run.
fn lane_agent_with_workflow(
    dir: &std::path::Path,
    workflow: Arc<tokio::sync::Mutex<Workflow>>,
    default_provider: Arc<dyn LlmClient>,
    resolver: Arc<dyn crate::model_resolver::ModelResolver>,
    gate: model_routing::RoutingGate,
    reflex: crate::agent::reflex::ReflexHandle,
) -> AgentLoop {
    let sandbox = Arc::new(Sandbox::new(dir).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    AgentLoop::new(
        test_config(default_provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    )
    .with_model_resolver(resolver)
    .with_routing_gate(gate)
    .with_reflex(reflex)
}

/// Build a lane test agent: the workflow starts with an ACTIVE plan (one
/// unchecked step, titled `Lane plan`), the default provider serves unless a
/// lane fires, and the reflex handle carries the canned classifier.
fn lane_agent(
    dir: &std::path::Path,
    default_provider: Arc<dyn LlmClient>,
    resolver: Arc<dyn crate::model_resolver::ModelResolver>,
    gate: model_routing::RoutingGate,
    reflex: crate::agent::reflex::ReflexHandle,
    steps: &[&str],
) -> AgentLoop {
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(dir.join("plans"))));
    // The ladder resolves a STEP: the plan must be live before the turn runs.
    workflow
        .try_lock()
        .expect("fresh workflow")
        .create_plan(
            "Lane plan",
            "goal",
            "context",
            steps.iter().map(|s| s.to_string()).collect(),
        )
        .expect("plan created");
    lane_agent_with_workflow(dir, workflow, default_provider, resolver, gate, reflex)
}

/// Drive one turn and hand back the fan-in receiver so the caller can inspect
/// the `ModelChanged` events a lane switch emits.
async fn run_lane_turn(
    agent: &AgentLoop,
    prompt: &str,
) -> (
    TurnOutcome,
    mpsc::Receiver<(crate::runtime::AgentId, AgentEvent)>,
) {
    let (fanin_tx, fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text(prompt)];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("turn completes");
    drop(fanin_tx);
    (outcome, fanin_rx)
}

/// Build a budget test agent over an EXISTING workflow handle (backlog
/// a25a5323) — no lane machinery needed: the cap gate is independent of the
/// reflex handle and the routing gate.
fn budget_agent(
    dir: &std::path::Path,
    workflow: Arc<tokio::sync::Mutex<Workflow>>,
    provider: Arc<dyn LlmClient>,
    cfg: crate::config::BudgetConfig,
) -> AgentLoop {
    let sandbox = Arc::new(Sandbox::new(dir).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    )
    .with_budget_config(Arc::new(std::sync::RwLock::new(cfg)))
}

/// A budget test workflow with one ACTIVE plan (one unchecked step) — and the
/// live plan id, which counter seeding must match (`note_plan` resets on a
/// mismatched id).
fn budget_workflow(dir: &std::path::Path) -> (Arc<tokio::sync::Mutex<Workflow>>, String) {
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(dir.join("plans"))));
    workflow
        .try_lock()
        .expect("fresh workflow")
        .create_plan(
            "Budget plan",
            "goal",
            "context",
            vec!["Step 1".to_string()],
        )
        .expect("plan created");
    let plan_id = workflow
        .try_lock()
        .expect("fresh workflow")
        .plan_id()
        .expect("a live plan")
        .to_string();
    (workflow, plan_id)
}

/// Drive one turn while answering the FIRST budget question the loop emits
/// (backlog a25a5323). Returns the outcome, the emitted question texts (empty
/// when the turn never paused), and the non-question events.
async fn run_budget_turn(
    agent: &AgentLoop,
    prompt: &str,
    answer: crate::runtime::UserAnswer,
) -> (TurnOutcome, Vec<String>, Vec<AgentEvent>) {
    let (fanin_tx, mut fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text(prompt)];
    let mut answer = Some(answer);
    let mut questions = Vec::new();
    let mut events = Vec::new();
    let turn = agent.run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None);
    tokio::pin!(turn);
    let outcome = loop {
        tokio::select! {
            result = &mut turn => break result.expect("turn completes"),
            event = fanin_rx.recv() => {
                if let Some((_id, event)) = event {
                    if let AgentEvent::UserQuestion {
                        question,
                        responder,
                        ..
                    } = event
                    {
                        questions.push(question);
                        if let Some(answer) = answer.take() {
                            let _ = responder.send(answer);
                        }
                    } else {
                        events.push(event);
                    }
                }
            }
        }
    };
    (outcome, questions, events)
}

#[tokio::test]
async fn budget_cap_pauses_the_plan_and_a_bypass_continues_the_turn() {
    // Backlog a25a5323: a reached cap PAUSES the plan through a pending
    // question — never a hard kill. Answering "continue" resumes the SAME
    // turn with cap checks off for this plan.
    let dir = tempdir().unwrap();
    let (workflow, plan_id) = budget_workflow(dir.path());
    let provider: Arc<dyn LlmClient> = routed_provider("default-model", "ran on");
    let agent = budget_agent(
        dir.path(),
        workflow.clone(),
        provider,
        crate::config::BudgetConfig {
            enabled: true,
            max_tokens_per_plan: 10,
            max_escalations_per_plan: 1,
            max_retries_per_lane: 3,
        },
    );
    // Counters AT the cap: seed AFTER reading the live plan id (any other id
    // would reset them).
    agent.with_plan_spend(|spend| {
        spend.note_plan(&plan_id);
        spend.note_tokens(10, 0);
    });

    let (outcome, questions, _events) = run_budget_turn(
        &agent,
        "work the plan",
        crate::runtime::UserAnswer::Choice { index: 0 },
    )
    .await;

    // The pause asked with REAL numbers, and the turn ran on after the answer.
    assert_eq!(questions.len(), 1, "exactly one pause: {questions:?}");
    assert!(
        questions[0].contains("spent 10 tokens (cap 10)"),
        "the question cites the real spend: {questions:?}"
    );
    assert!(outcome.stop_reason.is_none());
    assert!(
        !outcome.text.is_empty(),
        "the provider ran after the bypass answer"
    );
    // "Continue" turned cap checks off for this plan...
    assert!(agent.with_plan_spend(|spend| spend.bypassed));
    // ...and the plan was never killed: still live, still Executing.
    let wf = workflow.lock().await;
    assert_eq!(wf.plan_id(), Some(plan_id.as_str()));
    assert_eq!(wf.state(), crate::app::workflow::WorkflowState::Executing);
}

#[tokio::test]
async fn budget_cap_end_turn_answer_leaves_the_plan_paused_and_resumable() {
    // The third answer ends the turn EARLY — before any request goes out —
    // and leaves the plan exactly as it was: live, Executing, resumable.
    let dir = tempdir().unwrap();
    let (workflow, plan_id) = budget_workflow(dir.path());
    let provider: Arc<dyn LlmClient> = routed_provider("default-model", "must not run");
    let agent = budget_agent(
        dir.path(),
        workflow.clone(),
        provider,
        crate::config::BudgetConfig {
            enabled: true,
            max_tokens_per_plan: 10,
            max_escalations_per_plan: 1,
            max_retries_per_lane: 3,
        },
    );
    agent.with_plan_spend(|spend| {
        spend.note_plan(&plan_id);
        spend.note_tokens(10, 0);
    });

    let (outcome, questions, _events) = run_budget_turn(
        &agent,
        "work the plan",
        crate::runtime::UserAnswer::Choice { index: 2 },
    )
    .await;

    assert_eq!(questions.len(), 1, "{questions:?}");
    // No request reached the provider — the turn ended at the gate.
    assert!(outcome.text.is_empty(), "{}", outcome.text);
    assert_eq!(outcome.tool_calls_made, 0);
    assert!(outcome.stop_reason.is_none());
    // The plan is still live and Executing — paused, never killed.
    let wf = workflow.lock().await;
    assert_eq!(wf.state(), crate::app::workflow::WorkflowState::Executing);
    assert!(
        wf.plan_id().is_some(),
        "the plan survives the end-turn answer"
    );
}

#[tokio::test]
async fn disabled_budget_never_asks_and_never_counts() {
    // The inert default (no `with_budget_config`): no question, no counter
    // touched — the turn runs exactly as before the layer existed, even with
    // seeded spend far past any cap.
    let dir = tempdir().unwrap();
    let (workflow, plan_id) = budget_workflow(dir.path());
    let provider: Arc<dyn LlmClient> = routed_provider("default-model", "ran on");
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let agent = AgentLoop::new(
        test_config(provider, registry, workflow, sandbox),
        crate::project::Constitution::default(),
    );
    agent.with_plan_spend(|spend| {
        spend.note_plan(&plan_id);
        spend.note_tokens(1_000_000, 0);
    });

    let (outcome, questions, _events) = run_budget_turn(
        &agent,
        "work the plan",
        crate::runtime::UserAnswer::Choice { index: 0 },
    )
    .await;

    assert!(
        questions.is_empty(),
        "a disabled budget never pauses: {questions:?}"
    );
    assert!(!outcome.text.is_empty());
    assert!(!agent.with_plan_spend(|spend| spend.bypassed));
    assert_eq!(
        agent.with_plan_spend(|spend| spend.total_tokens()),
        1_000_000,
        "the disabled gate leaves the counters alone"
    );
}

#[tokio::test]
async fn the_pending_lane_retry_lands_on_the_live_step_at_the_gate() {
    // A failed-cycle retry (flagged by `note_lane_escalation` via the triage
    // sites) is counted against the step that runs next — the counter the
    // retry cap reads. The flag is one-shot: a later gate run adds nothing.
    let dir = tempdir().unwrap();
    let (workflow, plan_id) = budget_workflow(dir.path());
    let step_index = workflow
        .try_lock()
        .expect("fresh workflow")
        .current_step()
        .expect("a live step")
        .index;
    let provider: Arc<dyn LlmClient> = routed_provider("default-model", "ran on");
    let agent = budget_agent(
        dir.path(),
        workflow.clone(),
        provider,
        crate::config::BudgetConfig {
            enabled: true,
            max_tokens_per_plan: 0,
            max_escalations_per_plan: 1,
            max_retries_per_lane: 3,
        },
    );
    agent.with_plan_spend(|spend| spend.note_plan(&plan_id));
    agent.set_pending_lane_retry();

    let (_outcome, questions, _events) = run_budget_turn(
        &agent,
        "work the plan",
        crate::runtime::UserAnswer::Choice { index: 0 },
    )
    .await;

    assert!(questions.is_empty(), "under every cap: no pause");
    assert_eq!(
        agent.with_plan_spend(|spend| spend.lane_retries.get(&step_index).copied()),
        Some(1),
        "the failed cycle counts against the live step"
    );
    // One-shot: the next turn's gate adds nothing.
    let (_outcome2, _q2, _e2) = run_budget_turn(
        &agent,
        "again",
        crate::runtime::UserAnswer::Choice { index: 0 },
    )
    .await;
    assert_eq!(
        agent.with_plan_spend(|spend| spend.lane_retries.get(&step_index).copied()),
        Some(1)
    );
}

/// Poll the store for `n` spend rows on `plan_id` (the row write is
/// fire-and-forget, mirroring the stats recorder) — a hard deadline keeps a
/// regression failing instead of hanging.
async fn wait_for_spend_rows(
    store: &Arc<dyn crate::memory::MemoryStoreTrait>,
    plan_id: &str,
    n: usize,
) -> Vec<crate::memory::SpendEvent> {
    for _ in 0..100 {
        let rows = store.spend_rows_for_plan(plan_id).await.unwrap();
        if rows.len() >= n {
            return rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    store.spend_rows_for_plan(plan_id).await.unwrap()
}

/// An in-memory store for the spend-ledger tests.
fn spend_store() -> Arc<dyn crate::memory::MemoryStoreTrait> {
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    Arc::new(MemoryStore::open_in_memory(embedder).unwrap())
}

/// A usage-REPORTING provider: the spend ledger only writes on REAL usage, so
/// the ledger tests must serve requests that report tokens (the routing stubs
/// emit text only).
fn usage_provider(prompt_tokens: u32, completion_tokens: u32, cached: u32) -> Arc<dyn LlmClient> {
    Arc::new(MockProvider::sequence(vec![vec![
        LlmEvent::TextDelta {
            text: "ran".into(),
        },
        LlmEvent::Usage {
            prompt_tokens,
            completion_tokens,
            reasoning_tokens: 0,
            cached_tokens: cached,
            ttft_ms: Some(50),
            generation_ms: Some(120),
        },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]]))
}

#[tokio::test]
async fn spend_rows_carry_the_plan_step_and_real_usage() {
    // Backlog a25a5323: every main plan request records ONE per-decision row
    // with the real usage — plan, step, reason and tokens — regardless of the
    // budget flag (the flag gates only the caps).
    let dir = tempdir().unwrap();
    let (workflow, plan_id) = budget_workflow(dir.path());
    let store = spend_store();
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let mut cfg = test_config(
        usage_provider(1_200, 50, 800),
        registry,
        workflow.clone(),
        sandbox,
    );
    cfg.memory = Some(store.clone());
    let agent = AgentLoop::new(cfg, crate::project::Constitution::default());

    let (outcome, _questions, _events) = run_budget_turn(
        &agent,
        "work the plan",
        crate::runtime::UserAnswer::Choice { index: 0 },
    )
    .await;
    assert!(!outcome.text.is_empty(), "the provider served the turn");

    let rows = wait_for_spend_rows(&store, &plan_id, 1).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.plan_id, plan_id);
    assert_eq!(row.step_index, Some(0));
    assert_eq!(row.reason, "default", "no lane decision applied");
    assert!(row.lane.is_none());
    assert_eq!(row.tokens_in, 1_200);
    assert_eq!(row.tokens_out, 50);
    assert_eq!(row.cached_tokens, Some(800));
    assert!(row.turn_id.is_some(), "rows join the routing logs by turn id");
}

#[tokio::test]
async fn spend_rows_mark_the_failed_cycle_retry() {
    // A pending failed-cycle retry makes the next request's row reason=retry,
    // and the cap gate counts the same fact against the live step — the
    // ledger and the caps read one truth.
    let dir = tempdir().unwrap();
    let (workflow, plan_id) = budget_workflow(dir.path());
    let store = spend_store();
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let mut cfg = test_config(
        usage_provider(500, 20, 0),
        registry,
        workflow.clone(),
        sandbox,
    );
    cfg.memory = Some(store.clone());
    let agent = AgentLoop::new(cfg, crate::project::Constitution::default())
        .with_budget_config(Arc::new(std::sync::RwLock::new(crate::config::BudgetConfig {
            enabled: true,
            max_tokens_per_plan: 0,
            max_escalations_per_plan: 1,
            max_retries_per_lane: 3,
        })));
    agent.with_plan_spend(|spend| spend.note_plan(&plan_id));
    agent.set_pending_lane_retry();

    let (_outcome, questions, _events) = run_budget_turn(
        &agent,
        "work the plan",
        crate::runtime::UserAnswer::Choice { index: 0 },
    )
    .await;
    assert!(questions.is_empty(), "under every cap: no pause");

    let rows = wait_for_spend_rows(&store, &plan_id, 1).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].reason, "retry");
    assert_eq!(rows[0].tokens_in, 500);
    let step_index = workflow
        .try_lock()
        .expect("fresh workflow")
        .current_step()
        .map(|s| s.index);
    assert_eq!(
        agent.with_plan_spend(|spend| spend.lane_retries.get(&step_index.unwrap()).copied()),
        Some(1),
        "the gate counted the same failed cycle"
    );
}

#[tokio::test]
async fn a_planless_turn_never_consumes_a_stale_spend_attribution() {
    // Regression (round-1 finding L1, backlog a25a5323): a request that
    // reports no usage leaves its stamp in the slot; the next PLANLESS turn
    // must clear it rather than write a phantom row billed to a finished plan
    // (and re-key the live counters to a dead plan id). The counters update
    // inline; the durable row lands on a spawned task, so the store assertion
    // settles first.
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let store = spend_store();
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let mut cfg = test_config(usage_provider(700, 30, 0), registry, workflow, sandbox);
    cfg.memory = Some(store.clone());
    let agent = AgentLoop::new(cfg, crate::project::Constitution::default());
    // An unconsumed stamp from an earlier errored request on a plan that has
    // since gone away.
    agent.set_spend_attribution(crate::agent::budget::SpendAttribution {
        plan_id: "dead-plan".into(),
        turn_id: "turn-x".into(),
        step_index: Some(0),
        lane: Some("medium".into()),
        reason: crate::agent::budget::BudgetReason::Route,
    });

    let (outcome, _questions, _events) = run_budget_turn(
        &agent,
        "just chatting",
        crate::runtime::UserAnswer::Choice { index: 0 },
    )
    .await;
    assert!(!outcome.text.is_empty(), "the provider served the turn");

    // Deterministic: the counters were never re-keyed to the dead plan.
    assert_eq!(agent.with_plan_spend(|spend| spend.total_tokens()), 0);
    assert_eq!(agent.with_plan_spend(|spend| spend.plan_id.clone()), None);
    // Let any spawned ledger write land, then assert none was made.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        store
            .spend_rows_for_plan("dead-plan")
            .await
            .unwrap()
            .is_empty(),
        "a planless turn must not consume a stale stamp"
    );
}

/// A lane resolver that serves the MEDIUM lane with a usage-REPORTING
/// provider (the routed spend-row test needs real tokens from the lane that
/// actually served); everything else delegates to the standard stub.
struct LaneUsageResolver {
    inner: LaneStubResolver,
    medium_provider: Arc<dyn LlmClient>,
}

#[async_trait::async_trait]
impl crate::model_resolver::ModelResolver for LaneUsageResolver {
    fn resolve(
        &self,
        ctx: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        self.inner.resolve(ctx)
    }

    fn routing_policy(&self) -> Option<model_routing::RoutingPolicy> {
        self.inner.routing_policy()
    }

    fn resolve_routed(
        &self,
        target: model_routing::RouteTarget,
        ctx: crate::model_resolver::ModelContext,
    ) -> Option<crate::config::ModelRef> {
        self.inner.resolve_routed(target, ctx)
    }

    fn build_turn_provider(
        &self,
        model: &crate::config::ModelRef,
        fill_rate: f64,
    ) -> Option<(Arc<dyn LlmClient>, context::ContextManager)> {
        if model.model == "medium-model" {
            return Some((
                self.medium_provider.clone(),
                context::ContextManager::new(128_000, 0.5),
            ));
        }
        self.inner.build_turn_provider(model, fill_rate)
    }
}

#[tokio::test]
async fn spend_rows_follow_the_enforced_lane_switch() {
    // The ledger's lane-switch acceptance (backlog a25a5323): an ENFORCED
    // medium-lane iteration records the row with the lane and reason that
    // priced it — plus the real tokens the lane provider reported.
    let dir = tempdir().unwrap();
    let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reflex = reflex_handle(
        Arc::new(ReflexStubClassifier {
            complexity: "medium".into(),
            action: "continue".into(),
            confidence: 0.9,
            passes: passes.clone(),
        }),
        true,
        dir.path().join("reflex.jsonl"),
    );
    let gate = routing_gate(
        None,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        dir.path().join("routing.jsonl"),
    );
    let resolver = Arc::new(LaneUsageResolver {
        inner: LaneStubResolver {
            policy: Some(routing_policy_with_threshold(0.80, true)),
            medium: Some(stub_model_ref("medium-model")),
            high: None,
            escalate: None,
        },
        medium_provider: usage_provider(900, 40, 0),
    });
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(dir.path().join("plans"))));
    workflow
        .try_lock()
        .expect("fresh workflow")
        .create_plan(
            "Lane plan",
            "goal",
            "context",
            vec!["classify the step".to_string()],
        )
        .expect("plan created");
    let plan_id = workflow
        .try_lock()
        .expect("fresh workflow")
        .plan_id()
        .expect("a live plan")
        .to_string();
    let store = spend_store();
    let mut agent = lane_agent_with_workflow(
        dir.path(),
        workflow.clone(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
        reflex,
    );
    agent.memory = Some(store.clone());

    let (outcome, _fanin) = run_lane_turn(&agent, "work the next plan step").await;
    assert_eq!(outcome.text, "ran", "the medium lane served the step");

    let rows = wait_for_spend_rows(&store, &plan_id, 1).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.reason, "route", "a lane decision priced the request");
    assert_eq!(row.lane.as_deref(), Some("medium"));
    assert_eq!(row.model, "mock", "the provider that actually served");
    assert_eq!(row.tokens_in, 900);
    assert_eq!(row.tokens_out, 40);
    assert_eq!(row.step_index, Some(0));
}

/// The harness-run verify handle for a loop test (see
/// [`crate::agent::step_verify`]): the shared config handle + the default
/// optimizer config, rooted at `root`.
fn step_verify_handle(
    enabled: bool,
    command: &str,
    root: &std::path::Path,
) -> crate::agent::step_verify::StepVerifyHandle {
    let cfg = Arc::new(std::sync::RwLock::new(crate::config::VerifyConfig {
        enabled,
        test_command: command.to_string(),
        timeout_secs: 60,
    }));
    let optimizer = Arc::new(std::sync::RwLock::new(
        crate::config::OptimizerConfig::default(),
    ));
    crate::agent::step_verify::StepVerifyHandle::new(cfg, optimizer).with_root(root.to_path_buf())
}

#[tokio::test]
async fn lane_verify_action_re_runs_the_checks_and_rides_the_note_on_the_tail() {
    // The action=verify wiring (the cost-saving chain's verification item): a
    // decided `verify` makes the HARNESS re-run the configured checks and the
    // compact evidence note rides the next request's volatile tail — no model
    // roundtrip spent deciding to run them. Shadow mode (enforce off) proves
    // it is evidence, not routing.
    let dir = tempdir().unwrap();
    let routing_log = dir.path().join("routing.jsonl");
    let reflex_log = dir.path().join("reflex.jsonl");
    let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reflex = reflex_handle(
        Arc::new(ReflexStubClassifier {
            complexity: "medium".into(),
            action: "verify".into(),
            confidence: 0.9,
            passes: passes.clone(),
        }),
        true,
        reflex_log.clone(),
    );
    let gate = routing_gate(
        None,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        routing_log.clone(),
    );
    let resolver = Arc::new(LaneStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, false)),
        medium: None,
        high: None,
        escalate: None,
    });
    let recorder = Arc::new(RecordingProvider::new(MockProvider::sequence(vec![vec![
        LlmEvent::TextDelta {
            text: "done".into(),
        },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]])));
    let provider: Arc<dyn LlmClient> = recorder.clone();
    let agent = lane_agent(
        dir.path(),
        provider,
        resolver,
        gate,
        reflex,
        &["classify the step"],
    )
    .with_step_verify(step_verify_handle(true, "echo ok", dir.path()));

    let (_outcome, _rx) = run_lane_turn(&agent, "work the next plan step").await;

    let tails = recorder.request_tails();
    assert!(
        tails
            .iter()
            .any(|tail| tail.contains("[verify] `echo ok` — passed (exit 0)")),
        "the evidence note must ride the volatile tail: {tails:?}"
    );
}

#[tokio::test]
async fn lane_verify_action_without_a_handle_stashes_no_note() {
    // The action is inert without the handle: no checks run, no note, and the
    // tail stays byte-identical to a ladder-free turn.
    let dir = tempdir().unwrap();
    let routing_log = dir.path().join("routing.jsonl");
    let reflex_log = dir.path().join("reflex.jsonl");
    let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reflex = reflex_handle(
        Arc::new(ReflexStubClassifier {
            complexity: "medium".into(),
            action: "verify".into(),
            confidence: 0.9,
            passes: passes.clone(),
        }),
        true,
        reflex_log.clone(),
    );
    let gate = routing_gate(
        None,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        routing_log.clone(),
    );
    let resolver = Arc::new(LaneStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, false)),
        medium: None,
        high: None,
        escalate: None,
    });
    let recorder = Arc::new(RecordingProvider::new(MockProvider::sequence(vec![vec![
        LlmEvent::TextDelta {
            text: "done".into(),
        },
        LlmEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]])));
    let provider: Arc<dyn LlmClient> = recorder.clone();
    let agent = lane_agent(
        dir.path(),
        provider,
        resolver,
        gate,
        reflex,
        &["classify the step"],
    );

    let (_outcome, _rx) = run_lane_turn(&agent, "work the next plan step").await;

    let tails = recorder.request_tails();
    assert!(
        !tails.iter().any(|tail| tail.contains("[verify]")),
        "no handle must mean no note: {tails:?}"
    );
}

#[tokio::test]
async fn verify_note_is_one_shot() {
    // The request seam DRAINS the note, so it is delivered exactly once and
    // the volatile tail stays byte-identical when the slot is empty.
    let dir = tempdir().unwrap();
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(dir.path().join("plans"))));
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let agent = AgentLoop::new(
        test_config(routed_provider("m", "from-m"), registry, workflow, sandbox),
        crate::project::Constitution::default(),
    );
    agent.set_verify_note("the evidence note".to_string());
    assert_eq!(agent.take_verify_note().as_deref(), Some("the evidence note"));
    assert_eq!(agent.take_verify_note(), None, "one-shot by construction");
}

#[tokio::test]
async fn lane_enforced_medium_serves_the_step_and_announces_the_switch() {
    // The acceptance path: the ladder is armed (reflex on + routing opted in +
    // enforce), the reflex call answers `medium`, and the medium lane target
    // is configured -> the iteration runs on that model and the switch is
    // announced so the tab's model label follows.
    let dir = tempdir().unwrap();
    let routing_log = dir.path().join("routing.jsonl");
    let reflex_log = dir.path().join("reflex.jsonl");
    let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reflex = reflex_handle(
        Arc::new(ReflexStubClassifier {
            complexity: "medium".into(),
            action: "continue".into(),
            confidence: 0.9,
            passes: passes.clone(),
        }),
        true,
        reflex_log.clone(),
    );
    let gate = routing_gate(
        None,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        routing_log.clone(),
    );
    let resolver = Arc::new(LaneStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        medium: Some(stub_model_ref("medium-model")),
        high: None,
        escalate: None,
    });
    let agent = lane_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
        reflex,
        &["classify the step"],
    );

    let (outcome, mut fanin_rx) = run_lane_turn(&agent, "work the next plan step").await;

    assert_eq!(
        outcome.text, "from-medium-model",
        "the medium lane must serve the step"
    );
    let events = take_model_changed(&mut fanin_rx);
    assert!(
        events.iter().any(|(model, _)| model == "medium-model"),
        "a mid-run lane switch must be announced: {events:?}"
    );
    assert_eq!(
        passes.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "one compound pass per step per attempt"
    );

    let (decisions, _) = read_routing_log(&routing_log);
    let lane = decisions
        .iter()
        .find(|row| row.lane.is_some())
        .expect("a lane decision row");
    assert_eq!(lane.lane.as_deref(), Some("medium"));
    assert_eq!(lane.label, "medium");
    assert_eq!(lane.target.as_deref(), Some("medium"));
    assert_eq!(lane.step_index, Some(0));
    assert!(!lane.shadow);
    assert!(lane.enforced);
    assert_eq!(lane.model.as_deref(), Some("stub/medium-model"));

    let corpus = std::fs::read_to_string(&reflex_log).expect("reflex corpus row");
    assert!(
        corpus.contains("medium"),
        "the compound decision is logged: {corpus}"
    );
}

#[tokio::test]
async fn lane_shadow_logs_the_decision_but_never_switches_the_model() {
    // Shadow-first (enforce off): the ladder classifies and logs, and the
    // model is byte-identical to a ladder-free turn.
    let dir = tempdir().unwrap();
    let routing_log = dir.path().join("routing.jsonl");
    let reflex_log = dir.path().join("reflex.jsonl");
    let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reflex = reflex_handle(
        Arc::new(ReflexStubClassifier {
            complexity: "medium".into(),
            action: "continue".into(),
            confidence: 0.9,
            passes: passes.clone(),
        }),
        true,
        reflex_log.clone(),
    );
    let gate = routing_gate(
        None,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        routing_log.clone(),
    );
    let resolver = Arc::new(LaneStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, false)),
        medium: Some(stub_model_ref("medium-model")),
        high: None,
        escalate: None,
    });
    let agent = lane_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
        reflex,
        &["classify the step"],
    );

    let (outcome, mut fanin_rx) = run_lane_turn(&agent, "work the next plan step").await;

    assert_eq!(outcome.text, "from-default", "shadow never switches a model");
    assert_eq!(
        passes.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "shadow still classifies -- the corpus is what validates the ladder"
    );
    let events = take_model_changed(&mut fanin_rx);
    assert!(
        events.iter().all(|(model, _)| model != "medium-model"),
        "shadow must not announce the lane model: {events:?}"
    );

    let (decisions, _) = read_routing_log(&routing_log);
    let lane = decisions
        .iter()
        .find(|row| row.lane.is_some())
        .expect("a lane decision row");
    assert_eq!(lane.lane.as_deref(), Some("medium"));
    assert!(lane.shadow);
    assert!(!lane.enforced);
    assert!(lane.model.is_none());
}

#[tokio::test]
async fn lane_reflex_flag_off_never_asks_the_classifier() {
    // The `[general.laya] reflex` opt-in is off: zero classifier calls, no
    // corpus row, no lane row, and the model selection is untouched.
    let dir = tempdir().unwrap();
    let routing_log = dir.path().join("routing.jsonl");
    let reflex_log = dir.path().join("reflex.jsonl");
    let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reflex = reflex_handle(
        Arc::new(ReflexStubClassifier {
            complexity: "medium".into(),
            action: "continue".into(),
            confidence: 0.9,
            passes: passes.clone(),
        }),
        false,
        reflex_log.clone(),
    );
    let gate = routing_gate(
        None,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        routing_log.clone(),
    );
    let resolver = Arc::new(LaneStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        medium: Some(stub_model_ref("medium-model")),
        high: None,
        escalate: None,
    });
    let agent = lane_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
        reflex,
        &["classify the step"],
    );

    let (outcome, _fanin_rx) = run_lane_turn(&agent, "work the next plan step").await;

    assert_eq!(outcome.text, "from-default");
    assert_eq!(
        passes.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "flag off = zero classifier calls"
    );
    assert!(!reflex_log.exists(), "no corpus without the opt-in");
    let (decisions, _) = read_routing_log(&routing_log);
    assert!(
        decisions.iter().all(|row| row.lane.is_none()),
        "no lane rows without the opt-in"
    );
}

#[tokio::test]
async fn lane_skip_turn_routing_never_asks_the_classifier() {
    // The acceptance path is fully armed (reflex on, a live routing policy,
    // enforce, an active plan step) but the session routes once at dispatch
    // (`skip_turn_routing`, set by Mnemo2 for its lead and workers): it
    // enters neither the per-turn router nor the per-step lane — the
    // classifier call counter stays at zero, no corpus row is written, no
    // lane decision lands in the log, and the iteration's model is
    // untouched.
    let dir = tempdir().unwrap();
    let routing_log = dir.path().join("routing.jsonl");
    let reflex_log = dir.path().join("reflex.jsonl");
    let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reflex = reflex_handle(
        Arc::new(ReflexStubClassifier {
            complexity: "medium".into(),
            action: "continue".into(),
            confidence: 0.9,
            passes: passes.clone(),
        }),
        true,
        reflex_log.clone(),
    );
    let gate = routing_gate(
        None,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        routing_log.clone(),
    );
    let resolver = Arc::new(LaneStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        medium: Some(stub_model_ref("medium-model")),
        high: None,
        escalate: None,
    });
    let agent = lane_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
        reflex,
        &["classify the step"],
    );
    agent.set_skip_turn_routing(true);

    let (outcome, mut fanin_rx) = run_lane_turn(&agent, "work the next plan step").await;

    assert_eq!(
        outcome.text, "from-default",
        "the lane must not switch a session that routes once at dispatch"
    );
    assert_eq!(
        passes.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "skip_turn_routing = zero classifier calls"
    );
    assert!(!reflex_log.exists(), "no corpus without a lane entry");
    let (decisions, _) = read_routing_log(&routing_log);
    assert!(
        decisions.iter().all(|row| row.lane.is_none()),
        "no lane rows for a session that routes once at dispatch"
    );
    let events = take_model_changed(&mut fanin_rx);
    assert!(
        events.iter().all(|(model, _)| model != "medium-model"),
        "the lane model must never be announced: {events:?}"
    );
}

#[tokio::test]
async fn lane_routing_flag_off_never_asks_the_classifier() {
    // The `[general.laya] routing` opt-in is off (no policy): the ladder must
    // not classify either -- one gate, both routing layers.
    let dir = tempdir().unwrap();
    let routing_log = dir.path().join("routing.jsonl");
    let reflex_log = dir.path().join("reflex.jsonl");
    let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reflex = reflex_handle(
        Arc::new(ReflexStubClassifier {
            complexity: "medium".into(),
            action: "continue".into(),
            confidence: 0.9,
            passes: passes.clone(),
        }),
        true,
        reflex_log.clone(),
    );
    let gate = routing_gate(
        None,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        routing_log.clone(),
    );
    let resolver = Arc::new(LaneStubResolver {
        policy: None,
        medium: Some(stub_model_ref("medium-model")),
        high: None,
        escalate: None,
    });
    let agent = lane_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
        reflex,
        &["classify the step"],
    );

    let (outcome, _fanin_rx) = run_lane_turn(&agent, "work the next plan step").await;

    assert_eq!(outcome.text, "from-default");
    assert_eq!(
        passes.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "no routing policy = no lane classification"
    );
    assert!(!reflex_log.exists());
}

#[tokio::test]
async fn lane_without_a_target_falls_through_without_error() {
    // The rung is selected but its target is UNSET: the ladder records the
    // rung and keeps the configured model (the fail-safe -- never a built-in
    // model id, never an error).
    let dir = tempdir().unwrap();
    let routing_log = dir.path().join("routing.jsonl");
    let reflex_log = dir.path().join("reflex.jsonl");
    let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reflex = reflex_handle(
        Arc::new(ReflexStubClassifier {
            complexity: "medium".into(),
            action: "continue".into(),
            confidence: 0.9,
            passes: passes.clone(),
        }),
        true,
        reflex_log.clone(),
    );
    let gate = routing_gate(
        None,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        routing_log.clone(),
    );
    let resolver = Arc::new(LaneStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        medium: None,
        high: None,
        escalate: None,
    });
    let agent = lane_agent(
        dir.path(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
        reflex,
        &["classify the step"],
    );

    let (outcome, _fanin_rx) = run_lane_turn(&agent, "work the next plan step").await;

    assert_eq!(
        outcome.text, "from-default",
        "an unset lane target keeps the turn's configured model"
    );
    assert_eq!(passes.load(std::sync::atomic::Ordering::Relaxed), 1);

    let (decisions, _) = read_routing_log(&routing_log);
    let lane = decisions
        .iter()
        .find(|row| row.lane.is_some())
        .expect("the rung is still recorded");
    assert_eq!(lane.lane.as_deref(), Some("medium"));
    assert!(!lane.enforced, "an unarmed rung is not enforced");
    assert!(lane.model.is_none());
}

#[tokio::test]
async fn lane_memo_is_fresh_for_a_new_plan_that_repeats_the_title() {
    // Review finding L1 (backlog ad56c7bd): the memo keys a plan by its ID, so
    // a second plan carrying the SAME title — entering the same step index
    // under an unchanged escalation epoch — must classify its own first
    // attempt instead of reusing its predecessor's decision.
    let dir = tempdir().unwrap();
    let routing_log = dir.path().join("routing.jsonl");
    let reflex_log = dir.path().join("reflex.jsonl");
    let passes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reflex = reflex_handle(
        Arc::new(ReflexStubClassifier {
            complexity: "medium".into(),
            action: "continue".into(),
            confidence: 0.9,
            passes: passes.clone(),
        }),
        true,
        reflex_log.clone(),
    );
    let gate = routing_gate(
        None,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        routing_log.clone(),
    );
    let resolver = Arc::new(LaneStubResolver {
        policy: Some(routing_policy_with_threshold(0.80, true)),
        medium: Some(stub_model_ref("medium-model")),
        high: None,
        escalate: None,
    });
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(dir.path().join("plans"))));
    workflow
        .lock()
        .await
        .create_plan(
            "Lane plan",
            "goal",
            "context",
            vec!["classify the step".into()],
        )
        .expect("plan created");
    let agent = lane_agent_with_workflow(
        dir.path(),
        workflow.clone(),
        routed_provider("default-model", "from-default"),
        resolver,
        gate,
        reflex,
    );

    let (first, _rx) = run_lane_turn(&agent, "work the first plan").await;
    assert_eq!(first.text, "from-medium-model");
    assert_eq!(passes.load(std::sync::atomic::Ordering::Relaxed), 1);

    // A SECOND plan with the SAME title and the same step index: only its
    // generated id differs — exactly what the memo must key on.
    workflow
        .lock()
        .await
        .create_plan(
            "Lane plan",
            "goal",
            "context",
            vec!["classify the step".into()],
        )
        .expect("second plan created");

    let (second, _rx) = run_lane_turn(&agent, "work the second plan").await;
    assert_eq!(second.text, "from-medium-model");
    assert_eq!(
        passes.load(std::sync::atomic::Ordering::Relaxed),
        2,
        "a new plan must classify again, never reuse the previous plan's memo"
    );
}
/// The shared fixture of the `external_policy_*` tests: a real loop, its
/// fan-in channel (the emission needs the agent id + the fan-in, the ask
/// site's two loop facts) and the base policy the layer wraps. The tempdir is
/// returned so it outlives the test.
async fn external_policy_fixture() -> (
    tempfile::TempDir,
    Arc<AgentLoop>,
    Arc<dyn crate::agent::policy::AgentPolicy>,
    mpsc::Receiver<(u64, AgentEvent)>,
) {
    let dir = tempdir().unwrap();
    let workflow = Arc::new(tokio::sync::Mutex::new(Workflow::new(
        dir.path().join("plans"),
    )));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    // The provider is never consulted — the test drives the hook
    // methods directly; the loop only needs a legal client to build.
    let provider = Arc::new(MockProvider::single(vec![LlmEvent::Finish {
        reason: FinishReason::Stop,
    }]));
    let agent = Arc::new(AgentLoop::new(
        test_config(provider, registry, workflow.clone(), sandbox),
        crate::project::Constitution::default(),
    ));
    // The emission needs the id + the fan-in (the ask site's two loop
    // facts): mirror the production stamps.
    *agent.agent_id.lock().expect("agent_id lock poisoned") = Some(7);
    let (fanin_tx, fanin_rx) = mpsc::channel(64);
    agent.set_event_fanin(fanin_tx);
    let base = agent.policy();
    (dir, agent, base, fanin_rx)
}

/// G6 tier 3 (row 32's unit half): an answered gate carries a fresh
/// monotonic `hook_{n}` id, the kind and the tool gate's payload out, and the
/// host's verdict back.
#[tokio::test]
async fn external_policy_gate_answered_verdict_rides_back() {
    use crate::agent::policy::{
        ExternalPolicy, ExternalPolicySpec, GateVerdict, TimeoutAction, AgentPolicy,
    };
    use crate::runtime::channels::{HookKind, PolicyAnswer};

    let (_dir, agent, base, mut fanin_rx) = external_policy_fixture().await;
    let gate_args = serde_json::json!({"city": "Oslo"});
    // Layer A — on_timeout: Allow, both the gate and the turn end
    // selected.
    let a = Arc::new(ExternalPolicy::new(
        base.clone(),
        ExternalPolicySpec {
            hooks: vec![HookKind::ToolGate, HookKind::TurnEnd],
            timeout_ms: 80,
            on_timeout: TimeoutAction::Allow,
        },
    ));
    a.set_loop(Arc::downgrade(&agent));

    let (verdict, ()) = tokio::join!(
        a.gate_call("get_weather", &gate_args),
        async {
            let (id, event) = fanin_rx.recv().await.expect("the gate hook event");
            assert_eq!(id, 7);
            let AgentEvent::PolicyHook {
                hook_id,
                hook_kind,
                payload,
                responder,
            } = event
            else {
                panic!("the emission is a PolicyHook: {event:?}");
            };
            assert_eq!(hook_id, "hook_1", "ids are monotonic from hook_1");
            assert_eq!(hook_kind, HookKind::ToolGate);
            assert_eq!(
                payload,
                serde_json::json!({"tool": "get_weather", "args": {"city": "Oslo"}})
            );
            responder
                .send(PolicyAnswer::Gate {
                    verdict: GateVerdict::Deny {
                        message: "vetoed by the host".into(),
                    },
                })
                .expect("the answer is accepted");
        }
    );
    match verdict {
        GateVerdict::Deny { message } => assert_eq!(message, "vetoed by the host"),
        other => panic!("the host's Deny rides back: {other:?}"),
    }

}

/// G6 tier 3: a wrong-form answer is a protocol error and maps like the
/// `on_timeout` default (Allow here).
#[tokio::test]
async fn external_policy_gate_wrong_form_answer_maps_like_a_timeout() {
    use crate::agent::policy::{
        ExternalPolicy, ExternalPolicySpec, GateVerdict, PromptHook, TimeoutAction, AgentPolicy,
    };
    use crate::runtime::channels::{HookKind, PolicyAnswer};

    let (_dir, agent, base, mut fanin_rx) = external_policy_fixture().await;
    let gate_args = serde_json::json!({"city": "Oslo"});
    // Layer A — on_timeout: Allow, both the gate and the turn end
    // selected.
    let a = Arc::new(ExternalPolicy::new(
        base.clone(),
        ExternalPolicySpec {
            hooks: vec![HookKind::ToolGate, HookKind::TurnEnd],
            timeout_ms: 80,
            on_timeout: TimeoutAction::Allow,
        },
    ));
    a.set_loop(Arc::downgrade(&agent));

    // (2) A wrong-form answer is a protocol error: the gate falls to
    // on_timeout (Allow).
    let (verdict, ()) = tokio::join!(
        a.gate_call("get_weather", &gate_args),
        async {
            let (_, event) = fanin_rx.recv().await.expect("the gate hook event");
            let AgentEvent::PolicyHook {
                hook_id, responder, ..
            } = event
            else {
                panic!("the emission is a PolicyHook: {event:?}");
            };
            assert_eq!(hook_id, "hook_1");
            responder
                .send(PolicyAnswer::Prompt {
                    hook: PromptHook::default(),
                })
                .expect("the answer is accepted");
        }
    );
    assert!(
        matches!(verdict, GateVerdict::Allow),
        "a wrong-form answer resolves like a timeout (Allow): {verdict:?}"
    );

}

/// G6 tier 3: an answered turn end returns the host's `Continue { note }`
/// verbatim, with the turn-end payload and kind on the way out.
#[tokio::test]
async fn external_policy_turn_end_answered_continue_rides_back() {
    use crate::agent::policy::{
        AgentPolicy, Continuation, ExternalPolicy, ExternalPolicySpec, TimeoutAction, TurnSummary,
    };
    use crate::runtime::channels::{HookKind, PolicyAnswer};

    let (_dir, agent, base, mut fanin_rx) = external_policy_fixture().await;
    // Layer A — on_timeout: Allow, both the gate and the turn end
    // selected.
    let a = Arc::new(ExternalPolicy::new(
        base.clone(),
        ExternalPolicySpec {
            hooks: vec![HookKind::ToolGate, HookKind::TurnEnd],
            timeout_ms: 80,
            on_timeout: TimeoutAction::Allow,
        },
    ));
    a.set_loop(Arc::downgrade(&agent));

    let summary = TurnSummary {
        success: true,
        stop_reason: None,
        unattended: false,
    };
    let (continuation, ()) = tokio::join!(
        a.on_turn_end(&summary),
        async {
            let (_, event) = fanin_rx
                .recv()
                .await
                .expect("the turn-end hook event");
            let AgentEvent::PolicyHook {
                hook_id,
                hook_kind,
                payload,
                responder,
            } = event
            else {
                panic!("the emission is a PolicyHook: {event:?}");
            };
            assert_eq!(hook_id, "hook_1");
            assert_eq!(hook_kind, HookKind::TurnEnd);
            assert_eq!(
                payload,
                serde_json::json!({
                    "success": true,
                    "unattended": false,
                    "stop_reason": null,
                })
            );
            responder
                .send(PolicyAnswer::Continuation {
                    continuation: Continuation::Continue {
                        note: Some("the host says continue".into()),
                    },
                })
                .expect("the answer is accepted");
        }
    );
    match continuation {
        Continuation::Continue { note } => {
            assert_eq!(note.as_deref(), Some("the host says continue"))
        }
        other => panic!("the host's Continue rides back: {other:?}"),
    }

}

/// G6 tier 3 (row 32's unit half, §D): the unanswered legs of the
/// [`ExternalPolicy`] mapping table. A gate resolves by `on_timeout` (Allow
/// proceeds after the real timeout / Deny vetoes with the spec's message),
/// while a turn end ALWAYS parks, even under `on_timeout: Allow` (an
/// auto-continue is an explicit act, never a timeout default). The answered
/// legs and the unselected-kind delegation are the sibling
/// `external_policy_gate_*` / `external_policy_turn_end_*` tests.
#[tokio::test]
async fn external_policy_on_timeout_mapping() {
    use crate::agent::policy::{
        AgentPolicy, Continuation, ExternalPolicy, ExternalPolicySpec, GateVerdict, TimeoutAction, TurnSummary,
    };
    use crate::runtime::channels::{HookKind};

    let (_dir, agent, base, mut fanin_rx) = external_policy_fixture().await;
    // Layer A — on_timeout: Allow, both the gate and the turn end
    // selected.
    let a = Arc::new(ExternalPolicy::new(
        base.clone(),
        ExternalPolicySpec {
            hooks: vec![HookKind::ToolGate, HookKind::TurnEnd],
            timeout_ms: 80,
            on_timeout: TimeoutAction::Allow,
        },
    ));
    a.set_loop(Arc::downgrade(&agent));

    // (3) An unanswered gate: the 80 ms timeout elapses, then Allow.
    let started = std::time::Instant::now();
    let verdict = a
        .gate_call("get_weather", &serde_json::json!({"city": "Oslo"}))
        .await;
    assert!(
        matches!(verdict, GateVerdict::Allow),
        "on_timeout: Allow proceeds: {verdict:?}"
    );
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(80),
        "the gate actually waited the timeout"
    );
    let (_, event) = fanin_rx.recv().await.expect("the timed-out gate's event");
    let AgentEvent::PolicyHook {
        hook_id, hook_kind, ..
    } = event
    else {
        panic!("the emission is a PolicyHook: {event:?}");
    };
    assert_eq!(hook_id, "hook_1");
    assert_eq!(hook_kind, HookKind::ToolGate);

    let summary = TurnSummary {
        success: true,
        stop_reason: None,
        unattended: false,
    };
    // (5) An unanswered turn end parks even under on_timeout: Allow —
    // the documented deviation (an auto-continue is never a timeout
    // default).
    let continuation = a.on_turn_end(&summary).await;
    assert!(
        matches!(continuation, Continuation::Stop),
        "an unanswered turn end ALWAYS parks: {continuation:?}"
    );
    let (_, event) = fanin_rx
        .recv()
        .await
        .expect("the timed-out turn end's event");
    let AgentEvent::PolicyHook {
        hook_id, hook_kind, ..
    } = event
    else {
        panic!("the emission is a PolicyHook: {event:?}");
    };
    assert_eq!(hook_id, "hook_2");
    assert_eq!(hook_kind, HookKind::TurnEnd);

    // Layer B — on_timeout: Deny, ToolGate only: the gate vetoes on
    // timeout with the spec's message; the unselected turn end
    // delegates to the base (NoPolicy parks) and never emits.
    let b = Arc::new(ExternalPolicy::new(
        base.clone(),
        ExternalPolicySpec {
            hooks: vec![HookKind::ToolGate],
            timeout_ms: 80,
            on_timeout: TimeoutAction::Deny,
        },
    ));
    b.set_loop(Arc::downgrade(&agent));
    let verdict = b
        .gate_call("get_weather", &serde_json::json!({"city": "Oslo"}))
        .await;
    match verdict {
        GateVerdict::Deny { message } => assert_eq!(
            message,
            "the external policy's tool gate timed out after 80 ms without an answer"
        ),
        other => panic!("on_timeout: Deny vetoes: {other:?}"),
    }
    let (_, event) = fanin_rx.recv().await.expect("the timed-out gate's event");
    let AgentEvent::PolicyHook {
        hook_id, hook_kind, ..
    } = event
    else {
        panic!("the emission is a PolicyHook: {event:?}");
    };
    assert_eq!(hook_id, "hook_1", "layer B's own counter starts fresh");
    assert_eq!(hook_kind, HookKind::ToolGate);

}

/// G6 tier 3: an answered Allow rides back, and a kind the spec did not
/// select delegates to the base policy and never emits.
#[tokio::test]
async fn external_policy_gate_answered_allow_and_unselected_turn_end_delegates() {
    use crate::agent::policy::{
        AgentPolicy, Continuation, ExternalPolicy, ExternalPolicySpec, GateVerdict, TimeoutAction, TurnSummary,
    };
    use crate::runtime::channels::{HookKind, PolicyAnswer};

    let (_dir, agent, base, mut fanin_rx) = external_policy_fixture().await;
    let gate_args = serde_json::json!({"city": "Oslo"});
    // Layer B — on_timeout: Deny, ToolGate only: the gate vetoes on
    // timeout with the spec's message; the unselected turn end
    // delegates to the base (NoPolicy parks) and never emits.
    let b = Arc::new(ExternalPolicy::new(
        base.clone(),
        ExternalPolicySpec {
            hooks: vec![HookKind::ToolGate],
            timeout_ms: 80,
            on_timeout: TimeoutAction::Deny,
        },
    ));
    b.set_loop(Arc::downgrade(&agent));
    let (verdict, ()) = tokio::join!(
        b.gate_call("get_weather", &gate_args),
        async {
            let (_, event) = fanin_rx.recv().await.expect("the gate hook event");
            let AgentEvent::PolicyHook {
                hook_id, responder, ..
            } = event
            else {
                panic!("the emission is a PolicyHook: {event:?}");
            };
            assert_eq!(hook_id, "hook_1");
            responder
                .send(PolicyAnswer::Gate {
                    verdict: GateVerdict::Allow,
                })
                .expect("the answer is accepted");
        }
    );
    assert!(
        matches!(verdict, GateVerdict::Allow),
        "the answered Allow rides back: {verdict:?}"
    );
    let summary = TurnSummary {
        success: true,
        stop_reason: None,
        unattended: false,
    };
    let continuation = b.on_turn_end(&summary).await;
    assert!(
        matches!(continuation, Continuation::Stop),
        "the unselected kind delegates to the base policy (NoPolicy parks)"
    );
    assert!(
        fanin_rx.try_recv().is_err(),
        "an unselected kind never emits"
    );

}

/// G6 tier 2 (D4, row 32's declarative half): the [`Guardrails`]
/// default is exactly today's free session (`is_default`), the
/// non-default flips, and `DeclarativePolicy` enforces the spec — the
/// gate rules (exact tool match, the arg-pattern regex over the
/// JSON-serialized args, `None` matching every call, first-wins,
/// `Allow` when nothing matches), the route override, the turn-end
/// verb, and the free-agent defaults for everything else (the same
/// ungated surface FreePolicyFactory builds). The tool SELECTION is
/// not asserted here — the engine threads it through the per-spawn
/// factory clone (engine.rs's spawn; the integration test covers the
/// array).
#[tokio::test]
async fn guardrails_is_default_and_gate_rules() {
    use crate::agent::policy::{
        AgentPolicy, Continuation, DeclarativePolicy, GateRule, GateVerdict, Guardrails,
        QuestionPolicy, TurnSummary,
    };

    // The default IS today's free session.
    let default = Guardrails::default();
    assert!(default.is_default());
    // Every non-default flip breaks is_default — the engine's
    // exclusivity helper must see each shape.
    assert!(!Guardrails {
        route: vec!["gpt4".to_string()],
        ..Guardrails::default()
    }
    .is_default());
    assert!(!Guardrails {
        gate_rules: vec![GateRule {
            tool: "shell".into(),
            arg_pattern: None,
            verdict: GateVerdict::Allow,
        }],
        ..Guardrails::default()
    }
    .is_default());
    assert!(!Guardrails {
        tools: crate::agent::factory::ToolSelection {
            include: vec![crate::agent::factory::ToolGroup::Read],
            exclude: vec![],
        },
        ..Guardrails::default()
    }
    .is_default());
    assert!(!Guardrails {
        question_policy: QuestionPolicy::AnswerConstant("decide yourself".into()),
        ..Guardrails::default()
    }
    .is_default());
    assert!(!Guardrails {
        limits: Some(crate::runtime::channels::SessionLimits {
            ..Default::default()
        }),
        ..Guardrails::default()
    }
    .is_default());
    assert!(!Guardrails {
        prompt: Some(crate::agent::prompt::PromptSpec::coding_default()),
        ..Guardrails::default()
    }
    .is_default());

    // The policy over a spec: the gate rules + the route + the
    // turn-end verb, everything else on the free-agent base.
    let spec = Guardrails {
        gate_rules: vec![
            GateRule {
                tool: "shell".into(),
                arg_pattern: Some("rm\\s+-rf".into()),
                verdict: GateVerdict::Deny {
                    message: "no destructive shell".into(),
                },
            },
            GateRule {
                tool: "file_write".into(),
                arg_pattern: None,
                verdict: GateVerdict::RequireApproval,
            },
        ],
        route: vec!["gpt4".to_string()],
        ..Guardrails::default()
    };
    let policy = DeclarativePolicy::new(std::sync::Arc::new(spec)).expect("the spec compiles");

    // The arg-pattern regex matches over the JSON-serialized args.
    let verdict = policy
        .gate_call("shell", &serde_json::json!({"command": "rm -rf /"}))
        .await;
    match verdict {
        GateVerdict::Deny { message } => assert_eq!(message, "no destructive shell"),
        other => panic!("the matching rule's Deny: {other:?}"),
    }
    // A tool match without the pattern match falls through.
    assert!(
        matches!(
            policy
                .gate_call("shell", &serde_json::json!({"command": "ls"}))
                .await,
            GateVerdict::Allow
        ),
        "the rule's pattern gates the match"
    );
    // `None` matches EVERY call of the tool.
    assert!(
        matches!(
            policy
                .gate_call("file_write", &serde_json::json!({"path": "a"}))
                .await,
            GateVerdict::RequireApproval
        )
    );
    // No rule matches another tool.
    assert!(
        matches!(
            policy.gate_call("file_read", &serde_json::json!({})).await,
            GateVerdict::Allow
        )
    );
    // The route override.
    assert_eq!(policy.route().await.slots, vec!["gpt4".to_string()]);
    // The turn-end verb parks.
    let summary = TurnSummary {
        success: true,
        stop_reason: None,
        unattended: false,
    };
    assert!(matches!(
        policy.on_turn_end(&summary).await,
        Continuation::Stop
    ));

    // The registry narrows the selected groups; the policy must not inherit
    // the unwired workflow's read-only Complete filter.
    let plain = DeclarativePolicy::new(std::sync::Arc::new(Guardrails::default()))
        .expect("the default spec compiles");
    let surface = plain.tool_surface().await;
    assert!(matches!(
        surface.advertise,
        Some(crate::tool::ToolFilter::Free)
    ));
    assert!(matches!(
        surface.gate,
        Some(crate::tool::ToolFilter::Free)
    ));
    // A bad pattern errors the build — never a silent match-nothing.
    assert!(DeclarativePolicy::new(std::sync::Arc::new(Guardrails {
        gate_rules: vec![GateRule {
            tool: "shell".into(),
            arg_pattern: Some("(unclosed".into()),
            verdict: GateVerdict::Allow,
        }],
        ..Guardrails::default()
    }))
    .is_err());
}#[tokio::test]
async fn recall_delta_all_elided_set_costs_one_sentinel_line() {
    // (d) Set-level sentinel (backlog c68a8c3b): when EVERY recalled row
    // was already injected (the set is unchanged since its last
    // sighting), the block collapses into ONE sentinel line — an N-row
    // repeat costs one line, not N per-row references. Pre-fix, turn 2
    // below rendered the per-row references (red).
    const M1: &str = "how to merge feature branches into main safely: rebase the working branch onto main, run the whole test suite, then land through the approved merge path so the history stays linear";
    const M2: &str = "steps to merge a release branch into main";
    const M3: &str = "merge checklist: run the workspace suite before landing the release branch merge";

    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
    let store: Arc<dyn crate::memory::MemoryStoreTrait> =
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap());
    store
        .write(crate::memory::Memory::new(
            MemoryTier::Semantic,
            "merge instructions",
            M1,
            1_700_000_000,
        ))
        .await
        .unwrap();
    store
        .write(crate::memory::Memory::new(
            MemoryTier::Procedural,
            "merge checklist",
            M2,
            1_700_000_100,
        ))
        .await
        .unwrap();

    let scripted = MockProvider::sequence(vec![
        vec![
            LlmEvent::TextDelta {
                text: "one".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        vec![
            LlmEvent::TextDelta {
                text: "two".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
        vec![
            LlmEvent::TextDelta {
                text: "three".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]);
    let provider = Arc::new(RecordingProvider::new(scripted));
    let probe = provider.clone();
    let agent = AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(128_000, 0.5),
            memory: Some(store.clone()),
            vision: None,
        },
        crate::project::Constitution::default(),
    )
    .with_optimizer(Arc::new(std::sync::RwLock::new(
        crate::config::OptimizerConfig::default(),
    )));

    let (fanin_tx, _fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("merge it")];
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // Turn 2 — same query, same corpus: every row is already injected.
    messages.push(Message::user_text("merge it"));
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    // A new equally-matching memory lands between turns 2 and 3: turn 3
    // is a MIXED set and must still render the delta block (the new row
    // full, the repeats as references) — the sentinel only fires when
    // the WHOLE set is unchanged.
    store
        .write(crate::memory::Memory::new(
            MemoryTier::Procedural,
            "release checklist",
            M3,
            1_700_000_200,
        ))
        .await
        .unwrap();
    messages.push(Message::user_text("merge it"));
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .unwrap();

    let tails = probe.request_tails();
    let turn1 = &tails[0];
    let turn2 = &tails[1];
    let turn3 = &tails[2];

    // Turn 1: both rows arrive in full.
    assert!(
        turn1.contains("how to merge feature branches into main safely") && turn1.contains(M2),
        "turn 1 injects both rows in full: {turn1}"
    );

    // Turn 2: the UNCHANGED set costs ONE line — the sentinel names the
    // count and the first injection turn, and no per-row references
    // render (RED pre-fix: turn 2 rendered the references).
    assert!(
        turn2.contains(
            "2 recalled memories unchanged since injection (first at turn 1); re-read with memory_search if needed."
        ),
        "the all-elided set renders the one-line sentinel: {turn2}"
    );
    assert!(
        !turn2.contains("unchanged since injection (turn 1);"),
        "no per-row references when the whole set is elided: {turn2}"
    );

    // Turn 3: the MIXED set still renders the delta block — the new row
    // in full, the repeats as per-row references.
    assert!(
        turn3.contains("unchanged since injection (turn 1);"),
        "a mixed set keeps per-row references: {turn3}"
    );
    assert!(
        turn3.contains(M3),
        "the newly recalled row arrives in full: {turn3}"
    );

    // The savings ledger records the sentinel's saved chars — the write is
    // spawned, so poll for the row the turns emitted instead of reading once.
    fn sentinel_row(r: &crate::memory::SavingsEvent) -> bool {
        r.kind == "recall_delta"
            && r
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("sentinel"))
    }
    let rows = wait_for_savings_row(&store, sentinel_row, std::time::Duration::from_secs(5)).await;
    assert!(
        rows.iter().any(sentinel_row),
        "a savings row names the sentinel: {rows:?}"
    );
}
/// Serves the in-turn auto-compaction's summarization first, then fires `swap`
/// on the request that FOLLOWS the rewrite — the moment a stale pre-compaction
/// count would wrongly defer a switch.
struct SwapAfterCompactionProvider {
    agent: Arc<std::sync::OnceLock<Arc<AgentLoop>>>,
    swap: Box<dyn Fn(&AgentLoop) + Send + Sync>,
    /// Calls served so far (1 = the summarizer's, 2 = the request).
    calls: std::sync::atomic::AtomicUsize,
    caps: Capabilities,
}

#[async_trait]
impl LlmClient for SwapAfterCompactionProvider {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAI
    }
    fn model(&self) -> &str {
        "compacting-model"
    }
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _tool_choice: Option<crate::provider::ToolChoice>,
    ) -> crate::error::Result<BoxStream<'_, LlmEvent>> {
        let call = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        if call == 1 {
            // The auto-compaction's summarizer call.
            return Ok(Box::pin(futures::stream::iter(vec![
                LlmEvent::TextDelta {
                    text: "Summary of the earlier work.".into(),
                },
                LlmEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ])));
        }
        // The request the compaction left behind: the user switches model right
        // here, while it is in flight.
        let agent = self
            .agent
            .get()
            .expect("the test must fill the agent slot before run_turn");
        (self.swap)(agent);
        Ok(Box::pin(futures::stream::iter(vec![
            LlmEvent::TextDelta {
                text: "served after the compaction".into(),
            },
            LlmEvent::Finish {
                reason: FinishReason::Stop,
            },
        ])))
    }
}
#[tokio::test]
async fn a_switch_after_an_in_turn_compaction_reports_next_request() {
    // In-turn rewrites must publish the FINAL conversation: once the
    // auto-compaction shrinks it, a switch landing on the request that follows
    // reports NextRequest and sets no pending swap (a stale pre-compaction count
    // would defer it wrongly).
    let dir = tempdir().unwrap();
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.path().join("plans"))));
    let sandbox = Arc::new(Sandbox::new(dir.path()).unwrap());
    let registry = make_registry((*sandbox).clone(), workflow.clone());
    let slot: Arc<std::sync::OnceLock<Arc<AgentLoop>>> = Arc::new(std::sync::OnceLock::new());
    let target: Arc<dyn LlmClient> = Arc::new(SwapTargetProvider {
        model: "swap-target".into(),
        text: "from-swap-target".into(),
        caps: Capabilities::openai(),
    });
    let seen: Arc<std::sync::Mutex<(bool, bool)>> =
        Arc::new(std::sync::Mutex::new((true, true)));
    let seen_in_swap = seen.clone();
    let target_in_swap = target.clone();
    let provider: Arc<dyn LlmClient> = Arc::new(SwapAfterCompactionProvider {
        agent: slot.clone(),
        swap: Box::new(move |agent: &AgentLoop| {
            let next = context::ContextManager::new(80_000, 0.5);
            agent.set_explicit_provider(target_in_swap.clone(), next.clone());
            *seen_in_swap.lock().unwrap() =
                (agent.swap_needs_compaction(&next), agent.has_pending_swap());
        }),
        calls: std::sync::atomic::AtomicUsize::new(0),
        caps: Capabilities {
            max_context: 100_000,
            ..Capabilities::openai()
        },
    });
    let agent = Arc::new(AgentLoop::new(
        AgentLoopConfig {
            provider,
            tools: registry,
            workflow: crate::app::workflow::as_handle(workflow.clone()),
            sandbox,
            safety_mode: SafetyMode::Autonomous,
            context_manager: context::ContextManager::new(100_000, 0.5),
            memory: None,
            vision: None,
        },
        crate::project::Constitution::default(),
    ));
    assert!(slot.set(agent.clone()).is_ok());
    // ~350K chars of prose ≈ 90K tokens: far over the 50K auto-compaction
    // trigger, in 60 messages so the summary really rewrites the conversation.
    let mut messages: Vec<Message> = (0..60)
        .map(|i| {
            Message::text(
                Role::User,
                format!("{i} {}", "lorem ipsum dolor sit amet ".repeat(220)),
            )
        })
        .collect();
    let (fanin_tx, mut fanin_rx) = mpsc::channel(64);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("the turn runs");
    drop(fanin_tx);
    // The auto-compaction really rewrote the conversation (summary + keep-recent).
    assert!(
        messages.len() <= 10,
        "the turn must have auto-compacted the seeded history (got {} messages)",
        messages.len()
    );
    let (deferred, pending) = *seen.lock().unwrap();
    assert!(
        !deferred,
        "the compacted conversation fits — the switch must report NextRequest"
    );
    assert!(!pending, "a fitting switch must not set a deferred swap");
    assert!(!agent.has_pending_swap());
    while let Ok((_id, _event)) = fanin_rx.try_recv() {}
}
// ---------------------------------------------------------------------------
// Steering redirects are neutral (plan 5b85ab61 step 4): the stale-read
// gate's EDIT INTERCEPTED and an unknown read receipt are the harness
// pointing the model at its next step, so they must not count toward the
// stuck worker's counters — not as a strike, not as a tool error, and not
// toward the repeat-failure "your call shape is wrong" correction.
// ---------------------------------------------------------------------------

/// One `file_edit` call: `path`, a `old_string` that will not match, and a
/// one-byte replacement. The building block of the stale-read-gate tests.
fn drift_file_edit_call(index: u32, id: &str, path: &str, old_string: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::ToolCallStart {
            index,
            id: id.into(),
            name: "file_edit".into(),
        },
        LlmEvent::ToolCallArgumentDelta {
            index,
            fragment: format!(
                r#"{{"path":"{path}","old_string":"{old_string}","new_string":"X"}}"#
            ),
        },
    ]
}

/// One scripted batch ending in a tool-call finish.
fn drift_batch(mut calls: Vec<LlmEvent>) -> Vec<LlmEvent> {
    calls.push(LlmEvent::Finish {
        reason: FinishReason::ToolCalls,
    });
    calls
}

/// Run one turn with the REAL `read_files` and `file_edit` tools in a live
/// plan (Executing, so the workflow ToolFilter admits write tools) and a
/// scripted provider. Returns the provider-facing message list.
async fn drift_gate_turn_harness(
    responses: Vec<Vec<LlmEvent>>,
    dir: &std::path::Path,
) -> Vec<Message> {
    let workflow = Arc::new(Mutex::new(Workflow::new(dir.join("plans"))));
    {
        let mut wf = workflow.lock().await;
        wf.create_plan("t", "g", "c", vec!["step one".into()])
            .expect("create_plan starts the plan (Planning -> Executing)");
    }
    let sandbox = Arc::new(Sandbox::new(dir).unwrap());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadFilesTool::new((*sandbox).clone())));
    registry.register(Box::new(crate::tool::agent::file_edit::FileEditTool::new(
        (*sandbox).clone(),
    )));
    let provider = Arc::new(MockProvider::sequence(responses));
    let agent = AgentLoop::new(
        test_config(provider, Arc::new(registry), workflow, sandbox.clone()),
        crate::project::Constitution::default(),
    );
    let (fanin_tx, _fanin_rx) = mpsc::channel(256);
    let (_cmd_tx, mut cmd_rx) = mpsc::channel(8);
    let mut messages = vec![Message::user_text("fix the file")];
    let outcome = agent
        .run_turn(&mut messages, &fanin_tx, 1, &mut cmd_rx, None)
        .await
        .expect("the turn must finish");
    assert_eq!(outcome.finish_reason, FinishReason::Stop);
    messages
}

/// Is `m` the harness's repeat-failure correction, not a user message?
fn is_harness_correction(m: &Message) -> bool {
    m.role == Role::User
        && m.content
            .as_text()
            .contains("[harness tool-call correction")
}

#[tokio::test]
async fn steering_redirects_never_queue_the_call_shape_correction() {
    // Regression (plan 5b85ab61 step 4). A worker re-calls `file_edit` with
    // the same arguments after the gate intercepted it: the gate answers with
    // the SAME "EDIT INTERCEPTED … re-read the file" text both times, which
    // the repeat-failure breaker used to read as "your call shape is wrong"
    // and answer with a harness correction. That advice is false for a
    // "re-read, then retry" answer the worker is already following, so a
    // steering redirect must not reach the breaker.
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("drift.txt"), "one\ntwo\n").unwrap();
    let responses = vec![
        // The read that arms nothing and mints the freshness the edit needs.
        drift_batch(read_files_call(0, "call_read", "drift.txt")),
        // Drift-class failure: arms the gate on drift.txt.
        drift_batch(drift_file_edit_call(0, "call_e1", "drift.txt", "nope")),
        // Two identical intercepted retries.
        drift_batch(drift_file_edit_call(0, "call_e2", "drift.txt", "nope")),
        drift_batch(drift_file_edit_call(0, "call_e3", "drift.txt", "nope")),
        text_stop("done"),
    ];
    let messages = drift_gate_turn_harness(responses, dir.path()).await;

    let tool_texts: Vec<String> = messages
        .iter()
        .filter(|m| m.role == Role::Tool)
        .map(|m| m.content.as_text())
        .collect();
    assert_eq!(tool_texts.len(), 4, "all four calls must run: {tool_texts:?}");
    assert!(
        tool_texts[1].contains("old_string not found"),
        "the first edit must be the drift failure that arms the gate: {}",
        tool_texts[1]
    );
    assert!(
        tool_texts[2].contains(crate::agent::EDIT_GATE_MARK),
        "the retry must be intercepted: {}",
        tool_texts[2]
    );
    assert_eq!(
        tool_texts[2], tool_texts[3],
        "the two interceptions are byte-identical (the breaker's repeat condition)"
    );
    assert!(
        !messages.iter().any(is_harness_correction),
        "an intercepted retry must not draw a call-shape correction: {messages:?}"
    );
    // The file is untouched: nothing was written by an intercepted call.
    assert_eq!(
        std::fs::read_to_string(dir.path().join("drift.txt")).unwrap(),
        "one\ntwo\n"
    );
}
