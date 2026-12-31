use super::*;

use std::collections::VecDeque;

use mnemo::app::worktrees::{
    agent_branch, agent_short_id, discard_and_release_pool_checkout, provision_agent_worktree,
    release_pool_checkout,
};
use mnemo::project::git_seam::CliGit;
use crate::mnemo2::test_git::{TestGit, TEAM_SEED};
use mnemo::headless::{GateVerdict, SessionCommand, Transcript};
use mnemo::SerializableAgentEvent;
use mnemo::tool::{SafetyLevel, ToolResult};
use serde_json::{json, Value};

use crate::mnemo2::runtime::finished_notice;
use crate::mnemo2::dispatch_routing::{outcome_label, DispatchRoutingRow, RoutingMode};
use crate::mnemo2::phase3::{Finding, MergeRecord, ReviewEvidence, ReviewLane, ReviewRecord};

use super::control::recover_worker;
use super::deletion::{
    branch_exists, checkout_is_registered, move_checkout_to_trash, sweep_trash, trash_entries,
    validated_checkout, worktree_list_paths,
};
use super::dispatch::{
    claude_agent_block, dispatch_result, dispatch_routing_line,
    require_acceptance_scenarios, DispatchRequest, DispatchSource, PlanRef,
};
use super::guardrails::{audit_guardrails, executor_guardrails};
use super::lead_tools::{worker_status_view, worker_tool_tier};
use super::merge::{
    delete_merged_branch, merge_outcome_line, merge_tip, validate_merge, WORKTREE_CLEANUP_ERROR,
};
use super::nudge::{
    note_tool_outcome, route_fix_brief, TOOL_ERROR_CHARS, NUDGE_STRIKE_LIMIT,
};
use super::persistence::{
    PersistedTeam, TEAM_PRE_TIERS_BACKUP, TEAM_STATE_FILE, TRANSCRIPTS_DIR,
};
use super::pump::{
    counted_check, counted_checks, cost_notice_due, count_session_search, usage_cost_micros,
    worker_host_tool_result, pump_worker,
};
use super::review::CheckRecorder;
use super::record::{append_inbox, audit_finished, MessageSender, WORKER_INBOX_LIMIT};
use super::review::clear_review_for_a_newer_tip;
use super::routing::{final_tier, logs_label, logs_routing};
use super::worker_session::{LocalWorkerSession, SharedWorkerSession};

macro_rules! tiers_dto {
    (difficult: $difficult:expr, average: $average:expr, simple: $simple:expr $(,)?) => {{
        let mut dto = mnemo::headless::TiersDto::default();
        dto.tiers[0].models = $simple;
        dto.tiers[1].models = $average;
        dto.tiers[3].models = $difficult;
        dto
    }};
    (simple: $simple:expr, average: $average:expr, difficult: $difficult:expr $(,)?) => {{
        tiers_dto!(difficult: $difficult, average: $average, simple: $simple)
    }};
}

fn lifecycle_git(root: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .expect("git process");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn cleanup_worker(
    id: &str,
    branch: &str,
    worktree: &Path,
    status: WorkerStatus,
) -> WorkerRecord {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "name": format!("Worker {id}"),
        "brief": "Implement a scoped change",
        "model": null,
        "model_id": "test-model",
        "branch": branch,
        "worktree": worktree,
        "status": status,
        "generation": 1,
        "transcript": { "messages": [] },
        "pending": null,
        "used_tokens": 0,
        "max_tokens": 1000,
        "checks": [],
        "error": null,
    }))
    .expect("worker fixture")
}

fn run_git(root: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_git(git: &TestGit, root: &std::path::Path) {
    git.init(root, "main", TEAM_SEED);
}

pub(super) fn worker(root: &std::path::Path, id: &str) -> WorkerRecord {
    let branch = agent_branch(id);
    WorkerRecord {
        id: id.to_string(),
        inbox: Vec::new(),
        name: id.to_string(),
        brief: "test worker".to_string(),
        opening_prompt: None,
        model: None,
        model_id: None,
        reasoning_effort: None,
        claude_agent: None,
        finish_dirty: Vec::new(),
        claude_agent_effort: None,
        claude_agent_id: None,
        claude_agent_transcript: None,
        claude_agent_run_floor: None,
        claude_agent_cost_floor: None,
        claude_agent_closed_at: None,
        handed_back: None,
        launch_token: None,
        claude_session: None,
        integrations: Vec::new(),
        integration_note: None,
        base_commit: None,
        report: None,
        branch,
        worktree: root
            .join(".worktrees")
            .join(format!("agent-{}", agent_short_id(id))),
        remote: None,
        status: WorkerStatus::Completed,
        generation: 0,
        transcript: Arc::default(),
        saved_messages: 0,
        pending: None,
        used_tokens: 0,
        max_tokens: 0,
        brief_sent: true,
        read_back: false,
        compacting: false,
        total_tokens: 0,
        prompt_tokens: 0,
        completion_tokens: 0,
        cached_tokens: 0,
        requests: 0,
        cost_micros: None,
        agent_cost_micros: None,
        cost_notified_micros: 0,
        created_at_ms: 0,
        elapsed_ms: 0,
        turns: 0,
        last_activity_ms: 0,
        checks: Vec::new(),
        review_risk: "standard".to_string(),
        kind: "implementation".to_string(),
        audit_target: None,
        audit_tip: None,
        audit_previous: None,
        report_delivered: false,
        findings: Vec::new(),
        review: None,
        review_rounds: 0,
        review_turns: None,
        fix_rounds: 0,
        audits: 0,
        session_searches: 0,
        models_used: Vec::new(),
        fixer_finding_id: None,
        merge: None,
        error: None,
        tool_errors: Vec::new(),
        plan_id: None,
        plan_step: None,
        tier: None,
        routing: None,
        reroutes: Vec::new(),
        audit_violation: None,
        spec_warnings: Vec::new(),
    }
}

fn deregister_worktree(root: &std::path::Path, worker_id: &str) {
    let admin = root
        .join(".git")
        .join("worktrees")
        .join(format!("agent-{}", agent_short_id(worker_id)));
    std::fs::remove_dir_all(&admin).expect("remove the worktree admin data");
    run_git(root, &["worktree", "prune"]);
}

async fn open_test_team(
    git: &TestGit,
    root: &std::path::Path,
    state: &std::path::Path,
    workers: Vec<WorkerRecord>,
) -> TeamRuntime {
    let config = tempfile::tempdir().expect("config");
    open_test_team_with_config(git, root, state, workers, config.path()).await
}

async fn open_test_team_with_config(
    git: &TestGit,
    root: &std::path::Path,
    state: &std::path::Path,
    workers: Vec<WorkerRecord>,
    config: &std::path::Path,
) -> TeamRuntime {
    std::fs::write(
        config.join("config.toml"),
        "[general]\ndefault_provider = \"test\"\ndefault_model = \"scripted-a\"\n",
    )
    .expect("config.toml");
    std::fs::write(
        config.join("endpoints.toml"),
        "[[endpoint]]
name = \"test\"
kind = \"local\"
base_url = \"http://127.0.0.1:9/v1/\"
models = [\"scripted-a\", \"scripted-b\"]
",
    )
    .expect("endpoints.toml");
    TeamPersistence::new(state)
        .save(&PersistedTeam {
            workers,
            slots: Some(2),
            finished_kept: None,
            usage: ProjectUsage::default(),
        })
        .expect("save the team ledger");
    open_saved_test_team(git, root, state, config).await
}

/// Open a test team on the ledger already saved in `state`, without
/// rewriting it: a reopen after a shutdown reads what the first run saved.
async fn open_saved_test_team(
    git: &TestGit,
    root: &std::path::Path,
    state: &std::path::Path,
    config: &std::path::Path,
) -> TeamRuntime {
    let engine = mnemo::headless::Engine::start(mnemo::headless::EngineOptions {
        workspace: mnemo::workspace::Workspace::new(root),
        config_dir: Some(config.to_path_buf()),
        permissions: mnemo::agent::policy::PermissionPolicy::OverridePermissions,
        memory: mnemo::headless::MemoryBackend::Disabled,
        index_codegraph: false,
        require_git: true,
        auto_install_embedder: false,
    })
    .await
    .expect("start the test engine");
    TeamRuntime::open(TeamRuntimeOptions {
        engine: Arc::new(engine),
        workspace_root: root.to_path_buf(),
        state_dir: state.to_path_buf(),
        config_dir: config.to_path_buf(),
        routing_log_path: Some(state.join("dispatch_routing.jsonl")),
        slots: Some(2),
        models: Vec::new(),
        pricing: Vec::new(),
        git: git.handle(),
    })
    .await
    .expect("open the test team")
}

async fn spawn_live_worker(team: &TeamRuntime, worker: &WorkerRecord) {
    let session = team
        .spawn_worker_session(WorkerSessionSpec {
            model: None,
            reasoning_effort: None,
            worktree: worker.worktree.clone(),
            resume: None,
            kind: "implementation".to_string(),
            tier: worker.tier.clone(),
            trace_identity: TeamRuntime::worker_trace_identity(worker),
            pinned_task: None,
            check_commands: std::sync::Arc::new(Vec::new()),
            remote: None,
        })
        .await
        .expect("spawn worker session");
    team.live.lock().await.insert(
        worker.id.clone(),
        LiveWorker {
            session,
            pump: tokio::spawn(std::future::pending::<()>()),
            cleanup_retry_only: false,
            busy: Arc::new(AtomicBool::new(false)),
            strikes: Arc::new(Mutex::new(route_question::Strikes::new(NUDGE_STRIKE_LIMIT))),
            steer_pending: Arc::new(AtomicBool::new(false)),
        },
    );
}

#[cfg(windows)]
fn create_directory_link(link: &std::path::Path, target: &std::path::Path) {
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("create a junction");
    assert!(
        output.status.success(),
        "mklink failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
fn create_directory_link(link: &std::path::Path, target: &std::path::Path) {
    std::os::unix::fs::symlink(target, link).expect("create a directory symlink");
}

/// Complete structured review evidence for the merge-gate fixtures.
fn evidence() -> ReviewEvidence {
    ReviewEvidence {
        unanchored_pass: true,
        intent: "the worker implements the scoped brief".into(),
        execution: "the change flows through the documented path".into(),
        integration: "the module fits the surrounding runtime".into(),
        test_quality: "the regression reproduces the defect before the fix".into(),
        residual_risk: "no residual risk beyond the reviewed diff".into(),
        independent_reviewer_id: None,
        audit_adjudication: None,
    }
}

/// The full review lane for the merge-gate fixtures: a diff that is not
/// light, so the gate demands the complete evidence.
fn full_lane() -> ReviewLane {
    ReviewLane {
        light: false,
        reason: "62 changed lines in 3 non-test files".to_string(),
    }
}

/// A worker parked in review at one exact tip with passing checks.
fn in_review_worker(evidence: Option<ReviewEvidence>) -> WorkerRecord {
    let mut worker = cleanup_worker(
        "evidence0001",
        "wt/agent-evidence0001",
        Path::new("unused"),
        WorkerStatus::InReview,
    );
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: "tip0001".into(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip: "tip0001".into(),
        reviewed_at_ms: 1,
        evidence,
        lane: None,
    });
    worker
}

/// One audit-worker record for linkage tests.
fn audit_worker(status: WorkerStatus, target: &str, tip: &str) -> WorkerRecord {
    let mut worker = cleanup_worker(
        "auditor0001",
        "wt/agent-auditor0001",
        Path::new("unused"),
        status,
    );
    worker.kind = "audit".into();
    worker.audit_target = Some(target.into());
    worker.audit_tip = Some(tip.into());
    worker
}

/// The parsed answer of one in-app lead `team_status` call.
async fn team_status_answer(team: &TeamRuntime, args: Value) -> Value {
    let result = team.handle_lead_host_tool("team_status", args).await;
    assert!(result.success, "{}", result.output);
    serde_json::from_str(&result.output).expect("team_status answers with JSON")
}

fn reviewed_worker(root: &std::path::Path, id: &str) -> WorkerRecord {
    let mut worker = worker(root, id);
    worker.brief = "the whole brief".to_string();
    worker.opening_prompt = Some("the whole opening prompt".to_string());
    worker.model = Some("test/scripted-a".to_string());
    worker.model_id = Some("scripted-a".to_string());
    worker.plan_id = Some("plan0001".to_string());
    worker.plan_step = Some(2);
    worker.tier = Some("routine".to_string());
    worker.status = WorkerStatus::InReview;
    worker.error = Some("a recorded error".to_string());
    worker.cost_micros = Some(1234);
    worker.last_activity_ms = 42;
    worker.findings = vec![
        Finding {
            id: "finding1".to_string(),
            severity: "high".to_string(),
            title: "the open one".to_string(),
            detail: "the whole finding detail".to_string(),
            file: "src/a.rs".to_string(),
            line: 7,
            status: "open".to_string(),
            fix_commit: None,
            evidence: None,
            justification: None,
            category: None,
            enforce: None,
        },
        Finding {
            id: "finding2".to_string(),
            severity: "low".to_string(),
            title: "the fixed one".to_string(),
            detail: "the closed finding detail".to_string(),
            file: "src/b.rs".to_string(),
            line: 9,
            status: "fixed".to_string(),
            fix_commit: Some("1234567890abcdef".to_string()),
            evidence: None,
            justification: None,
            category: None,
            enforce: None,
        },
    ];
    worker.checks = vec![WorkerCheck {
        name: "cargo test".to_string(),
        status: "passed".to_string(),
        detail: Some("the whole check output".to_string()),
        tip: "0123456789abcdef".to_string(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "looks right".to_string(),
        tip: "0123456789abcdef".to_string(),
        reviewed_at_ms: 5,
        evidence: Some(ReviewEvidence {
            unanchored_pass: true,
            intent: "the whole intent".to_string(),
            execution: "the whole execution".to_string(),
            integration: "the whole integration".to_string(),
            test_quality: "the whole test quality".to_string(),
            residual_risk: "the whole residual risk".to_string(),
            independent_reviewer_id: None,
            audit_adjudication: None,
        }),
        lane: None,
    });
    worker
}

fn merged_worker(root: &std::path::Path, id: &str) -> WorkerRecord {
    let mut worker = worker(root, id);
    worker.status = WorkerStatus::Merged;
    worker.merge = Some(MergeRecord {
        commit: "abcdef0123456789".to_string(),
        worker_tip: "0123456789abcdef".to_string(),
        branch: agent_branch(id),
        target: "wt/agent-lead".to_string(),
        checks: vec!["cargo test".to_string()],
        review_summary: "looks right".to_string(),
        review_risk: Some("standard".to_string()),
        review_evidence: None,
        files: 1,
        additions: 2,
        deletions: 3,
        worker_model: Some("scripted-a".to_string()),
        worker_tokens: 10,
        cost_micros: Some(5),
        merged_at_ms: 7,
        revert_commit: None,
    });
    worker
}

/// An open high finding for the round counters.
fn open_finding(id: &str) -> Finding {
    Finding {
        id: id.to_string(),
        severity: "high".to_string(),
        title: "the unchecked path".to_string(),
        detail: "the whole finding detail".to_string(),
        file: "src/a.rs".to_string(),
        line: 7,
        status: "open".to_string(),
        fix_commit: None,
        evidence: None,
        justification: None,
        category: None,
        enforce: None,
    }
}

struct ReviewFixture {
    _root: tempfile::TempDir,
    state: tempfile::TempDir,
    _config: tempfile::TempDir,
    team: TeamRuntime,
    record: WorkerRecord,
    /// The git the fixture's repositories live in.
    git: TestGit,
}

impl ReviewFixture {
    fn rows(&self) -> Vec<DispatchRoutingRow> {
        std::fs::read_to_string(self.state.path().join("dispatch_routing.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("routing row"))
            .collect()
    }
}

async fn review_fixture(
    mode: crate::mnemo2::dispatch_routing::RoutingMode,
    id: &str,
) -> ReviewFixture {
    use crate::mnemo2::dispatch_routing::{save_routing_settings, RoutingSettings};
    let git = TestGit::fake();
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(&git, root.path());
    save_routing_settings(
        config.path(),
        &RoutingSettings {
            mode,
            ..RoutingSettings::default()
        },
    )
    .expect("routing settings");
    let mut record = worker(root.path(), id);
    record.model = Some("test/scripted-difficult".into());
    record.tier = Some("high".into());
    record.routing = Some(WorkerRouting {
        hint_tier: Some("high".into()),
        confidence: Some(0.8),
        cleared: true,
        lead_tier: Some("high".into()),
        routed_by: "lead".into(),
        ran_tier: Some("high".into()),
        nudged: None,
    });
    provision_agent_worktree(
        git.as_git(),
        root.path().to_path_buf(),
        record.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("worker checkout");
    let team = open_test_team_with_config(
        &git,
        root.path(),
        state.path(),
        vec![record.clone()],
        config.path(),
    )
    .await;
    let mut tiers = tiers_dto! {
        difficult: vec!["test/scripted-difficult".into()],
        average: vec!["test/scripted-average".into()],
        simple: vec!["test/scripted-simple".into()],
    };
    tiers.tiers[4].models = vec!["test/scripted-escalate".into()];
    team.set_catalog(
        vec![
            lead_model("scripted-difficult"),
            lead_model("scripted-average"),
            lead_model("scripted-simple"),
            lead_model("scripted-escalate"),
        ],
        tiers,
        Vec::new(),
    );
    ReviewFixture {
        _root: root,
        state,
        _config: config,
        team,
        record,
        git,
    }
}

/// One configured model in the team's catalog, so `change_model` accepts
/// the spec the test endpoint also serves.
fn lead_model(model: &str) -> LeadModel {
    LeadModel {
        endpoint: "test".to_string(),
        model: model.to_string(),
        spec: format!("test/{model}"),
        is_default: model == "scripted-a",
        reasoning_efforts: Vec::new(),
        default_effort: None,
    }
}

struct RoutingFixture {
    _root: tempfile::TempDir,
    state: tempfile::TempDir,
    _config: tempfile::TempDir,
    team: std::sync::Arc<TeamRuntime>,
    plan_id: String,
    /// The git the fixture's repositories live in.
    git: TestGit,
}

impl RoutingFixture {
    fn log_path(&self) -> std::path::PathBuf {
        self.state.path().join("dispatch_routing.jsonl")
    }

    /// The rows written so far; an absent log (routing off, never
    /// touched) reads as no rows.
    fn rows(&self) -> Vec<crate::mnemo2::dispatch_routing::DispatchRoutingRow> {
        std::fs::read_to_string(self.log_path())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("routing row"))
            .collect()
    }

    async fn dispatch(&self, tier: Option<&str>, model: Option<&str>) -> ToolResult {
        let mut args = json!({
            "worker_id": "routingworker",
            "plan_id": self.plan_id,
            "step": 1,
            "brief": "Implement the step exactly and run its focused regression tests.",
        });
        if let Some(tier) = tier {
            args["tier"] = json!(tier);
        }
        if let Some(model) = model {
            args["model"] = json!(model);
        }
        self.team.handle_lead_host_tool("team_dispatch", args).await
    }

    /// Add a plan to the fixture's board with the fixture plan's step text:
    /// `kind` and `acceptance` let a test dispatch high-stakes work.
    fn add_plan(
        &self,
        kind: mnemo::memory::plan_format::PlanKind,
        acceptance: Vec<String>,
    ) -> String {
        let board = self.team.board().expect("board");
        let bug = (kind == mnemo::memory::plan_format::PlanKind::BugFixing)
            .then(|| "A dispatch right after a rebuild runs on the routine tier".to_string());
        board
            .create(mnemo::app::plan_board::PlanDraft {
                title: "High-stakes routing test".into(),
                goal: "Exercise the risk-aware Auto fallback through the real worker lifecycle".into(),
                context: "A persisted board step supplies the exact implementation text and worker brief. \
                          Regression test: the routing test in src-tauri/src/mnemo2/team/tests.rs \
                          fails without the fix."
                    .into(),
                kind,
                bug,
                steps: vec!["Implement the requested routing behavior in src-tauri/src/mnemo2/team.rs and verify it with focused regression tests".into()],
                acceptance,
                ..mnemo::app::plan_board::PlanDraft::default()
            })
            .expect("create plan")
            .id
    }

    /// Dispatch the routing worker on `plan_id` step 1 with no tier.
    async fn dispatch_on(&self, plan_id: &str, review_risk: Option<&str>) -> ToolResult {
        let mut args = json!({
            "worker_id": "routingworker",
            "plan_id": plan_id,
            "step": 1,
            "brief": "Implement the step exactly and run its focused regression tests.",
        });
        if let Some(review_risk) = review_risk {
            args["review_risk"] = json!(review_risk);
        }
        self.team.handle_lead_host_tool("team_dispatch", args).await
    }
}

/// The tier the kNN overlay votes for when it is seeded with `label` (`None`
/// for a label that is not a ladder tier). The seeded share is always 1.00, so
/// `_confidence` is ignored.
fn routing_answer(label: &str, _confidence: f64) -> Option<&'static str> {
    crate::mnemo2::dispatch_routing::label_tier(label)
}

/// A kNN overlay seeded with 30 labelled steps all finishing at `tier` (share
/// 1.00 for any text), or an empty one for `None` (cold: no hint). The seed log
/// is its own file, so `fixture.rows()` never sees it.
async fn seeded_route_knn(
    dir: &std::path::Path,
    tier: Option<&str>,
) -> std::sync::Arc<mnemo::RouteKnn> {
    let path = dir.join("knn_seed.jsonl");
    if let Some(tier) = tier {
        let mut text = String::new();
        for i in 0..30 {
            text.push_str(
                &serde_json::json!({"event":"route","worker_id":format!("seed{i}"),"text":format!("Seeded step {i}: implement the routing behavior and verify it")})
                    .to_string(),
            );
            text.push('\n');
            text.push_str(
                &serde_json::json!({"event":"outcome","worker_id":format!("seed{i}"),"label":tier})
                    .to_string(),
            );
            text.push('\n');
        }
        std::fs::write(&path, text).expect("seed the kNN log");
    }
    let embedder: std::sync::Arc<dyn mnemo::memory::Embedder> =
        std::sync::Arc::new(mnemo::memory::HashEmbedder::new());
    let getter: mnemo::EmbedderGetter = std::sync::Arc::new(move || embedder.clone());
    let knn = std::sync::Arc::new(mnemo::RouteKnn::new(getter, path));
    knn.indexed_rows().await;
    knn
}

async fn routing_fixture_with(
    settings: crate::mnemo2::dispatch_routing::RoutingSettings,
    hint: Option<&'static str>,
    install_knn: bool,
) -> RoutingFixture {
    routing_fixture_on(TestGit::fake(), settings, hint, install_knn).await
}

/// [`routing_fixture_with`] on the given git.
async fn routing_fixture_on(
    git: TestGit,
    settings: crate::mnemo2::dispatch_routing::RoutingSettings,
    hint: Option<&'static str>,
    install_knn: bool,
) -> RoutingFixture {
    use crate::mnemo2::dispatch_routing::save_routing_settings;
    use mnemo::app::plan_board::{PlanBoard, PlanDraft};

    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(&git, root.path());
    save_routing_settings(config.path(), &settings).expect("save routing mode");
    let mut team = open_test_team_with_config(
        &git,
        root.path(),
        state.path(),
        Vec::new(),
        config.path(),
    )
    .await;
    let models = vec![
        lead_model("scripted-difficult"),
        lead_model("scripted-average"),
        lead_model("scripted-simple"),
    ];
    team.set_catalog(
        models,
        tiers_dto! {
            difficult: vec!["test/scripted-difficult".into()],
            average: vec!["test/scripted-average".into()],
            simple: vec!["test/scripted-simple".into()],
        },
        Vec::new(),
    );
    if install_knn {
        team.route_knn = Some(seeded_route_knn(config.path(), hint).await);
    }
    let board = Arc::new(
        PlanBoard::new(
            root.path().join(".coding/plans"),
            root.path().join(".coding/reviews"),
        ),
    );
    let plan = board
        .create(PlanDraft {
            title: "Dispatch routing test".into(),
            goal: "Exercise the dispatch routing hint through the real worker lifecycle".into(),
            context: "A persisted board step supplies the exact implementation text and worker brief.".into(),
            steps: vec!["Implement the requested routing behavior in src-tauri/src/mnemo2/team.rs and verify it with focused regression tests".into()],
            ..PlanDraft::default()
        })
        .expect("create routing plan");
    let team = Arc::new(team);
    team.attach_board(board);
    RoutingFixture {
        _root: root,
        state,
        _config: config,
        team,
        plan_id: plan.id,
        git,
    }
}

async fn routing_fixture(
    mode: crate::mnemo2::dispatch_routing::RoutingMode,
    hint: Option<&'static str>,
    install_knn: bool,
) -> RoutingFixture {
    routing_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        hint,
        install_knn,
    )
    .await
}

/// Poll `probe` every 25 ms until it resolves to `Some`, or fail after
/// 120 s by deadline: the worker pumps and the detached drift work run
/// concurrently with the test, and a loaded machine can stretch any step.
async fn eventually<T, F, Fut>(probe: F) -> T
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        if let Some(value) = probe().await {
            return value;
        }
        if std::time::Instant::now() >= deadline {
            panic!("the polled condition never became true within 120 s");
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// The `Route` row a dispatch wrote — the sync point for every assertion about
/// a dispatch's corpus and record, since rows land once provisioning finishes.
async fn wait_route_row(fixture: &RoutingFixture) -> DispatchRoutingRow {
    eventually(|| async {
        fixture
            .rows()
            .into_iter()
            .find(|row| matches!(row, DispatchRoutingRow::Route { .. }))
    })
    .await
}

/// The routing block on a worker's record, which lands with the dispatch.
async fn routing_of(team: &TeamRuntime, worker_id: &str) -> WorkerRouting {
    team.worker(worker_id)
        .await
        .expect("worker")
        .routing
        .expect("routing record")
}

/// A scripted LLM client (the team module's scripted-mock seam): every
/// `complete` serves the next scripted batch, then a plain text stop —
/// so a dispatched worker runs real turns, executes real tool calls,
/// and the pump observes real tool events.
struct ScriptedLlm {
    responses: std::sync::Mutex<VecDeque<Vec<mnemo::provider::LlmEvent>>>,
}

impl ScriptedLlm {
    fn new(responses: Vec<Vec<mnemo::provider::LlmEvent>>) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses.into()),
        }
    }
}

#[async_trait::async_trait]
impl mnemo::provider::LlmClient for ScriptedLlm {
    fn capabilities(&self) -> &mnemo::provider::Capabilities {
        static CAPS: std::sync::OnceLock<mnemo::provider::Capabilities> =
            std::sync::OnceLock::new();
        CAPS.get_or_init(mnemo::provider::Capabilities::openai)
    }

    fn kind(&self) -> mnemo::provider::ProviderKind {
        mnemo::provider::ProviderKind::OpenAI
    }

    fn model(&self) -> &str {
        "scripted"
    }

    async fn complete(
        &self,
        _messages: &[mnemo::provider::Message],
        _tools: &[mnemo::provider::ToolSchema],
        _tool_choice: Option<mnemo::provider::ToolChoice>,
    ) -> mnemo::error::Result<
        futures::stream::BoxStream<'_, mnemo::provider::LlmEvent>,
    > {
        let events = self
            .responses
            .lock()
            .map(|mut queue| queue.pop_front())
            .unwrap_or_default()
            .unwrap_or_else(|| {
                vec![
                    mnemo::provider::LlmEvent::TextDelta {
                        text: "done".to_string(),
                    },
                    mnemo::provider::LlmEvent::Finish {
                        reason: mnemo::provider::FinishReason::Stop,
                    },
                ]
            });
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

/// One scripted batch: a single tool call the session executes for
/// real. An unknown tool name deterministically fails; `read_files` on
/// the worktree's seeded README.md deterministically succeeds.
fn tool_call_batch(call_id: &str, name: &str, args: &str) -> Vec<mnemo::provider::LlmEvent> {
    vec![
        mnemo::provider::LlmEvent::ToolCallStart {
            index: 0,
            id: call_id.to_string(),
            name: name.to_string(),
        },
        mnemo::provider::LlmEvent::ToolCallArgumentDelta {
            index: 0,
            fragment: args.to_string(),
        },
        mnemo::provider::LlmEvent::Finish {
            reason: mnemo::provider::FinishReason::ToolCalls,
        },
    ]
}

/// A team whose engine serves scripted LLM batches (plan 9a6cffc1's
/// report-streak tests): a dispatched worker runs real turns and makes
/// real `message_parent` host-tool calls, which the pump answers. When
/// the scripted batches run out, the LLM serves a plain "done" text
/// turn, so a turn the host does not cut short ends naturally. Returns
/// the team plus a `TeamEvent` subscription taken before any dispatch,
/// so a test sees exactly what the pump forwards.
async fn report_streak_team(responses: Vec<Vec<mnemo::provider::LlmEvent>>) -> StreakTeam {
    report_streak_team_on(TestGit::fake(), responses).await
}

type StreakTeam = (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    TeamRuntime,
    broadcast::Receiver<TeamEvent>,
    TestGit,
);

/// [`report_streak_team`] on the given git.
async fn report_streak_team_on(
    git: TestGit,
    responses: Vec<Vec<mnemo::provider::LlmEvent>>,
) -> StreakTeam {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(&git, root.path());
    std::fs::write(
        config.path().join("config.toml"),
        "[general]\ndefault_provider = \"test\"\ndefault_model = \"scripted-a\"\n",
    )
    .expect("config.toml");
    std::fs::write(
        config.path().join("endpoints.toml"),
        "[[endpoint]]\nname = \"test\"\nkind = \"local\"\nbase_url = \"http://127.0.0.1:9/v1/\"\nmodels = [\"scripted-a\", \"scripted-b\"]\n",
    )
    .expect("endpoints.toml");
    TeamPersistence::new(state.path())
        .save(&PersistedTeam {
            workers: Vec::new(),
            slots: Some(2),
            finished_kept: None,
            usage: ProjectUsage::default(),
        })
        .expect("save the team ledger");
    let engine = mnemo::headless::EngineBuilder::new(mnemo::headless::EngineOptions {
        workspace: mnemo::workspace::Workspace::new(root.path()),
        config_dir: Some(config.path().to_path_buf()),
        permissions: mnemo::agent::policy::PermissionPolicy::OverridePermissions,
        memory: mnemo::headless::MemoryBackend::Disabled,
        index_codegraph: false,
        require_git: true,
        auto_install_embedder: false,
    })
    .provider(Arc::new(ScriptedLlm::new(responses)))
    .start()
    .await
    .expect("start the scripted engine");
    let team = TeamRuntime::open(TeamRuntimeOptions {
        engine: Arc::new(engine),
        workspace_root: root.path().to_path_buf(),
        state_dir: state.path().to_path_buf(),
        config_dir: config.path().to_path_buf(),
        routing_log_path: Some(state.path().join("dispatch_routing.jsonl")),
        slots: Some(2),
        models: Vec::new(),
        pricing: Vec::new(),
        git: git.handle(),
    })
    .await
    .expect("open the team");
    let events = team.subscribe();
    (root, state, config, team, events, git)
}

/// The events the pump has forwarded so far (plan 9a6cffc1): the raw
/// event bodies, in order, tolerating lag. What is missing from this
/// list never reaches the runtime — so it never becomes a lead notice.
async fn forwarded_events(
    events: &mut broadcast::Receiver<TeamEvent>,
) -> Vec<SerializableAgentEvent> {
    let mut forwarded = Vec::new();
    loop {
        match events.try_recv() {
            Ok(event) => forwarded.push(event.event.event),
            Err(broadcast::error::TryRecvError::Empty) => return forwarded,
            Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(broadcast::error::TryRecvError::Closed) => return forwarded,
        }
    }
}

/// Drain forwarded events until the turn's `Finished` arrives (plan
/// 9a6cffc1): the pump forwards a turn's events after the record update the
/// tests wait on, so a plain drain can return before the tail. The 120 s
/// bound turns a turn that never finishes into a failure, not a hung suite.
async fn forwarded_until_finished(
    events: &mut broadcast::Receiver<TeamEvent>,
) -> Vec<SerializableAgentEvent> {
    let mut forwarded = Vec::new();
    let wait = async {
        loop {
            forwarded.extend(forwarded_events(events).await);
            if forwarded
                .iter()
                .any(|event| matches!(event, SerializableAgentEvent::Finished { .. }))
            {
                return;
            }
            match events.recv().await {
                Ok(event) => forwarded.push(event.event.event),
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("the event stream closed before the turn finished")
                }
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), wait)
        .await
        .unwrap_or_else(|_| panic!("the turn never forwarded its Finished event: {forwarded:?}"));
    forwarded
}

/// The nudge fixture with the routing settings and one seeded hint tier.
async fn nudge_fixture_with(
    settings: crate::mnemo2::dispatch_routing::RoutingSettings,
    hint: Option<&'static str>,
    responses: Vec<Vec<mnemo::provider::LlmEvent>>,
) -> (RoutingFixture, broadcast::Receiver<BoardSignal>) {
    nudge_fixture_on(TestGit::fake(), settings, NUDGE_STEP_TEXT, hint, responses).await
}

/// [`nudge_fixture`] on real git, for the real-git tier.
async fn nudge_fixture_real(
    responses: Vec<Vec<mnemo::provider::LlmEvent>>,
) -> (RoutingFixture, broadcast::Receiver<BoardSignal>) {
    nudge_fixture_on(
        TestGit::Real,
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        NUDGE_STEP_TEXT,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        responses,
    )
    .await
}

/// The nudge tests' live team (design §4.6): the routing settings come from
/// the config dir, all three tiers are in the catalog, and the worker sessions
/// run real turns served by the scripted LLM — so the pump observes real tool
/// results and the strike counter counts real failures. Returns the usual
/// routing fixture plus a board-signal subscription taken before any dispatch,
/// to catch nudge notices. `hint` seeds the kNN overlay's vote (or leaves it
/// cold).
async fn nudge_fixture_on(
    git: TestGit,
    settings: crate::mnemo2::dispatch_routing::RoutingSettings,
    step_text: &str,
    hint: Option<&'static str>,
    responses: Vec<Vec<mnemo::provider::LlmEvent>>,
) -> (RoutingFixture, broadcast::Receiver<BoardSignal>) {
    use crate::mnemo2::dispatch_routing::save_routing_settings;
    use mnemo::app::plan_board::{PlanBoard, PlanDraft};

    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(&git, root.path());
    save_routing_settings(config.path(), &settings).expect("save routing settings");
    std::fs::write(
        config.path().join("config.toml"),
        "[general]\ndefault_provider = \"test\"\ndefault_model = \"scripted-a\"\n",
    )
    .expect("config.toml");
    std::fs::write(
        config.path().join("endpoints.toml"),
        "[[endpoint]]\nname = \"test\"\nkind = \"local\"\nbase_url = \"http://127.0.0.1:9/v1/\"\nmodels = [\"scripted-a\", \"scripted-b\"]\n",
    )
    .expect("endpoints.toml");
    TeamPersistence::new(state.path())
        .save(&PersistedTeam {
            workers: Vec::new(),
            slots: Some(2),
            finished_kept: None,
            usage: ProjectUsage::default(),
        })
        .expect("save the team ledger");
    let engine = mnemo::headless::EngineBuilder::new(mnemo::headless::EngineOptions {
        workspace: mnemo::workspace::Workspace::new(root.path()),
        config_dir: Some(config.path().to_path_buf()),
        permissions: mnemo::agent::policy::PermissionPolicy::OverridePermissions,
        memory: mnemo::headless::MemoryBackend::Disabled,
        index_codegraph: false,
        require_git: true,
        auto_install_embedder: false,
    })
    .provider(Arc::new(ScriptedLlm::new(responses)))
    .start()
    .await
    .expect("start the scripted engine");
    let mut team = TeamRuntime::open(TeamRuntimeOptions {
        engine: Arc::new(engine),
        workspace_root: root.path().to_path_buf(),
        state_dir: state.path().to_path_buf(),
        config_dir: config.path().to_path_buf(),
        routing_log_path: Some(state.path().join("dispatch_routing.jsonl")),
        slots: Some(2),
        models: Vec::new(),
        pricing: Vec::new(),
        git: git.handle(),
    })
    .await
    .expect("open the team");
    team.set_catalog(
        vec![
            lead_model("scripted-difficult"),
            lead_model("scripted-average"),
            lead_model("scripted-simple"),
        ],
        tiers_dto! {
            difficult: vec!["test/scripted-difficult".into()],
            average: vec!["test/scripted-average".into()],
            simple: vec!["test/scripted-simple".into()],
        },
        Vec::new(),
    );
    if hint.is_some() {
        team.route_knn = Some(seeded_route_knn(config.path(), hint).await);
    }
    let board = Arc::new(PlanBoard::new(
        root.path().join(".coding/plans"),
        root.path().join(".coding/reviews"),
    ));
    let plan = board
        .create(PlanDraft {
            title: "Nudge test".into(),
            goal: "Exercise the nudge paths through the real worker lifecycle".into(),
            context: "A persisted board step supplies the exact implementation text and worker brief.".into(),
            steps: vec![step_text.into()],
            ..PlanDraft::default()
        })
        .expect("create the nudge plan");
    let team = Arc::new(team);
    team.attach_board(board);
    let notices = team.subscribe_board();
    (
        RoutingFixture {
            _root: root,
            state,
            _config: config,
            team,
            plan_id: plan.id,
            git,
        },
        notices,
    )
}

/// A shadow-mode nudge fixture with the scripted responses.
async fn nudge_fixture(
    responses: Vec<Vec<mnemo::provider::LlmEvent>>,
) -> (RoutingFixture, broadcast::Receiver<BoardSignal>) {
    nudge_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),

        responses,
    )
    .await
}

/// Wait until the live worker's turn settles: the pump processes the
/// turn's tool events synchronously, so once the status flips the
/// nudge decision has also been made.
async fn wait_worker_settled(team: &TeamRuntime, worker_id: &str) -> WorkerRecord {
    eventually(|| async {
        let worker = team.worker(worker_id).await.expect("worker");
        matches!(
            worker.status,
            WorkerStatus::Idle
                | WorkerStatus::Completed
                | WorkerStatus::Stopped
                | WorkerStatus::Failed
        )
        .then_some(worker)
    })
    .await
}

/// The nudge fixture plan's one step.
const NUDGE_STEP_TEXT: &str = "Implement the requested nudge behavior in src-tauri/src/mnemo2/team.rs and verify it with focused regression tests";

/// Every argument the `team_dispatch` handler reads must be declared in its
/// schema, or a lead that follows the schema can never send it.
#[tokio::test]
async fn team_dispatch_schema_declares_every_argument_its_handler_reads() {
    crate::mnemo2::test_budget::within_budget("team_dispatch_schema_declares_every_argument_its_handler_reads", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let tools = team.lead_host_tools();
        let dispatch = tools.iter().find(|tool| tool.name == "team_dispatch").expect("dispatch");
        let declared = dispatch.parameters["properties"].as_object().expect("properties");
        let source = include_str!("lead_tools.rs");
        let start = source
            .find("if name == \"team_dispatch\" {")
            .expect("the team_dispatch handler");
        let end = source
            .find("if name == \"team_audit_dispatch\" {")
            .expect("the handler after team_dispatch");
        let read: Vec<&str> = source[start..end]
            .split(".get(\"")
            .skip(1)
            .map(|rest| rest.split('"').next().expect("an argument name"))
            .collect();
        // A renamed accessor must not turn this into a scan that finds nothing.
        assert!(read.contains(&"review_risk"), "the scan sees the handler's reads: {read:?}");
        assert!(read.contains(&"worker_id"), "the scan sees the handler's reads: {read:?}");
        let undeclared: Vec<&str> = read
            .iter()
            .copied()
            .filter(|arg| !declared.contains_key(*arg))
            .collect();
        assert!(undeclared.is_empty(), "read but not declared: {undeclared:?}");
        team.shutdown().await;
    })
    .await;
}

/// A record-based team with one routine-tier worker and no live session, for
/// the repeated-finding escalation: nothing but the test itself can bump the
/// worker's turn count.
async fn repeated_finding_fixture(mode: RoutingMode, id: &str) -> ReviewFixture {
    use crate::mnemo2::dispatch_routing::{save_routing_settings, RoutingSettings};
    let git = TestGit::fake();
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(&git, root.path());
    save_routing_settings(
        config.path(),
        &RoutingSettings {
            mode,
            ..RoutingSettings::default()
        },
    )
    .expect("save routing settings");
    let mut record = worker(root.path(), id);
    record.tier = Some("routine".to_string());
    record.model = Some("test/scripted-simple".to_string());
    record.routing = Some(WorkerRouting {
        hint_tier: Some("routine".to_string()),
        confidence: Some(0.62),
        cleared: true,
        lead_tier: Some("routine".to_string()),
        routed_by: "lead".to_string(),
        ran_tier: Some("routine".to_string()),
        nudged: None,
    });
    provision_agent_worktree(
        git.as_git(),
        root.path().to_path_buf(),
        record.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    let team =
        open_test_team_with_config(&git, root.path(), state.path(), vec![record.clone()], config.path())
            .await;
    team.set_catalog(
        vec![
            lead_model("scripted-difficult"),
            lead_model("scripted-average"),
            lead_model("scripted-simple"),
        ],
        tiers_dto! {
            difficult: vec!["test/scripted-difficult".into()],
            average: vec!["test/scripted-average".into()],
            simple: vec!["test/scripted-simple".into()],
        },
        Vec::new(),
    );
    ReviewFixture {
        _root: root,
        state,
        _config: config,
        team,
        record,
        git,
    }
}

async fn provision_pool_worker(team: &TeamRuntime, id: &str) -> WorkerRecord {
    team.provision_worker(
        "pool test worker".to_string(),
        None,
        None,
        None,
        Some(id.to_string()),
        "standard".to_string(),
        None,
        None,
    )
    .await
    .expect("provision pool worker")
}

/// Wait up to 120 s (the file's guard) for one lead notice whose text contains
/// `needle`: a notice that must come, so a loaded machine cannot flake it.
async fn drain_notice(
    receiver: &mut tokio::sync::broadcast::Receiver<BoardSignal>,
    needle: &str,
) -> Option<String> {
    drain_notice_within(receiver, needle, std::time::Duration::from_secs(120)).await
}

/// Wait up to `limit` for one lead notice whose text contains `needle`,
/// polling every 25 ms. A run that outlives the limit returns `None`.
async fn drain_notice_within(
    receiver: &mut tokio::sync::broadcast::Receiver<BoardSignal>,
    needle: &str,
    limit: std::time::Duration,
) -> Option<String> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        while let Ok(signal) = receiver.try_recv() {
            if let BoardSignal::Notice { text, .. } = signal {
                if text.contains(needle) {
                    return Some(text);
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// The next lead notice whose text contains `needle`, for a background run
/// (a check run, a proof) whose notice always comes. It wakes on the board
/// event itself, not on a poll. The 120 s bound only turns a run that never
/// sends its notice into a failure instead of a hung suite; it is no
/// estimate of how long the run takes on a loaded machine.
async fn next_notice(
    receiver: &mut tokio::sync::broadcast::Receiver<BoardSignal>,
    needle: &str,
) -> String {
    let wait = async {
        loop {
            match receiver.recv().await {
                Ok(BoardSignal::Notice { text, .. }) if text.contains(needle) => return text,
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    panic!("the board closed before a notice containing {needle:?}")
                }
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), wait)
        .await
        .unwrap_or_else(|_| panic!("no notice containing {needle:?} within 120 s"))
}

/// A team whose board holds a `bug_fixing` plan naming `regression_proves_red`
/// as its regression test, with a provisioned worker whose checkout carries a
/// commit that adds that name in `fix.rs`.
async fn proof_fixture(
    id: &str,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<TeamRuntime>,
    String,
) {
    proof_fixture_with_change(id, "fix.rs").await
}

/// The same fixture, whose worker's one commit adds `rel` instead of `fix.rs`,
/// so a proof can be exercised on a change of another shape (a test-only one).
async fn proof_fixture_with_change(
    id: &str,
    rel: &str,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<TeamRuntime>,
    String,
) {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    std::fs::create_dir_all(root.path().join(".coding")).expect("coding dir");
    std::fs::write(
        root.path().join(".coding/checks.toml"),
        "[regression]\ncommand = \"cargo test -- {name}\"\nran = \"{name} ... \"\n\n[mutation]\ncommand = \"cargo mutants --in-diff {diff} --output {out}\"\nmissed = \"{out}/missed.txt\"\n",
    )
    .expect("checks.toml");
    let plans_dir = root.path().join(".coding/plans");
    std::fs::create_dir_all(&plans_dir).expect("plans dir");
    let board = PlanBoard::new(&plans_dir, root.path().join(".coding/reviews"));
    let plan = board
        .create(mnemo::app::plan_board::PlanDraft {
            title: "Prove the fix".to_string(),
            goal: "The regression test fails without the fix".to_string(),
            context: "verified: the proof wiring lives in src-tauri/src/mnemo2/team/proving.rs; verify with cargo test.".to_string(),
            kind: mnemo::memory::plan_format::PlanKind::BugFixing,
            bug: Some("a filter accepts everything".to_string()),
            steps: vec![
                "**Wire** the proof in src-tauri/src/mnemo2/team/proving.rs".to_string(),
            ],
            ..Default::default()
        })
        .expect("create the plan");
    board
        .update(
            &plan.id,
            mnemo::app::plan_board::PlanEdit {
                regression_test: Some("regression_proves_red".to_string()),
                ..Default::default()
            },
        )
        .expect("record the regression test");
    let team = Arc::new(open_test_team(&TestGit::Real, root.path(), state.path(), Vec::new()).await);
    team.attach_board(Arc::new(board));
    let worker = provision_pool_worker(&team, id).await;
    let change = worker.worktree.join(rel);
    if let Some(parent) = change.parent() {
        std::fs::create_dir_all(parent).expect("change parent");
    }
    std::fs::write(&change, "fn regression_proves_red() {}\n").expect("worker change");
    run_git(&worker.worktree, &["add", rel]);
    run_git(
        &worker.worktree,
        &["commit", "-m", "add the regression test"],
    );
    team.update_worker(&worker.id, |current| {
        current.plan_id = Some(plan.id.clone());
        current.plan_step = Some(1);
        // A finished worker reads Completed: the claim's idle test (F1)
        // accepts only a settled worker.
        current.status = WorkerStatus::Completed;
    })
    .await;
    let record = team.worker(&worker.id).await.expect("worker");
    assert!(
        team.proof_ctx().worker_plan(&record).await.is_some(),
        "the fixture's plan parses back from the board"
    );
    assert!(
        proof::load_proof_config(root.path()).regression.is_some(),
        "the fixture configures a regression command: {:?}",
        std::fs::read_to_string(root.path().join(".coding/checks.toml"))
    );
    (root, state, team, worker.id)
}

// ---------------------------------------------------------------------------
// Claude Code agent tiers (plan e21c4820): a tier may run as the lead's own
// Claude Code agent, with team_agent_done closing the worker.
// ---------------------------------------------------------------------------

/// The routing fixture with the high tier set to run as a Claude Code agent
/// (`claude_model`): a dispatch that settles on high from the external lead
/// hands the step to the lead's agent instead of a Mnemo session.
async fn agent_fixture(
    mode: RoutingMode,
    hint: Option<&'static str>,
    install_knn: bool,
    claude_model: &str,
    high_models: Vec<String>,
) -> RoutingFixture {
    agent_fixture_with_settings(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        hint,
        install_knn,
        claude_model,
        high_models,
    )
    .await
}

/// The agent fixture with explicit routing settings, for the Auto fallback.
async fn agent_fixture_with_settings(
    settings: crate::mnemo2::dispatch_routing::RoutingSettings,
    hint: Option<&'static str>,
    install_knn: bool,
    claude_model: &str,
    high_models: Vec<String>,
) -> RoutingFixture {
    agent_fixture_on(
        TestGit::fake(),
        settings,
        hint,
        install_knn,
        claude_model,
        high_models,
    )
    .await
}

/// [`agent_fixture`] on real git, for the real-git tier.
async fn agent_fixture_real(
    mode: RoutingMode,
    hint: Option<&'static str>,
    install_knn: bool,
    claude_model: &str,
    high_models: Vec<String>,
) -> RoutingFixture {
    agent_fixture_on(
        TestGit::Real,
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        hint,
        install_knn,
        claude_model,
        high_models,
    )
    .await
}

/// [`agent_fixture_with_settings`] on the given git.
async fn agent_fixture_on(
    git: TestGit,
    settings: crate::mnemo2::dispatch_routing::RoutingSettings,
    hint: Option<&'static str>,
    install_knn: bool,
    claude_model: &str,
    high_models: Vec<String>,
) -> RoutingFixture {
    let fixture = routing_fixture_on(
        git,
        settings,
        hint,
        install_knn,
    )
    .await;
    let mut dto = tiers_dto! {
        difficult: high_models,
        average: vec!["test/scripted-average".into()],
        simple: vec!["test/scripted-simple".into()],
    };
    dto.tiers[3].claude_agent = Some(claude_model.into());
    fixture.team.set_catalog(
        vec![
            lead_model("scripted-difficult"),
            lead_model("scripted-average"),
            lead_model("scripted-simple"),
        ],
        dto,
        Vec::new(),
    );
    fixture
}

/// An explicit dispatch on the high tier from the external lead, the way
/// Claude Code's `team_dispatch` lands.
fn agent_dispatch_request(plan_id: &str, brief: &str, worker_id: &str) -> DispatchRequest {
    DispatchRequest {
        brief: brief.into(),
        tier: Some("high".into()),
        model: None,
        reasoning_effort: None,
        worker_id: Some(worker_id.into()),
        review_risk: Some("standard".into()),
        source: DispatchSource::LeadTool,
        sender: MessageSender::ExternalLead,
        dispatch_routing: true,
        plan: Some(PlanRef {
            plan_id: plan_id.into(),
            step: 0,
        }),
        read_back: false,
    }
}

/// A git command's trimmed stdout.
fn git_stdout(root: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The lead commits `file` on the fixture's lead branch.
fn lead_commit(git: &TestGit, root: &std::path::Path, file: &str, message: &str) -> String {
    git.commit_files(root, message, &[(file, &format!("{message}\n"))])
}

/// The worker's transcript as one JSON string, for what a session received.
async fn transcript_text(team: &TeamRuntime, worker_id: &str) -> String {
    let worker = team.worker(worker_id).await.expect("worker record");
    serde_json::to_string(&worker.transcript.messages).expect("transcript json")
}

/// A team whose `.coding/checks.toml` lists `commands` and whose one pool
/// worker sits idle on a committed change. Returns the workspace, the state
/// dir, the config dir, the team and the worker id.
async fn check_run_fixture(id: &str, commands: &[&str]) -> CheckRunFixture {
    check_run_fixture_on(TestGit::fake(), id, commands).await
}

type CheckRunFixture = (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<TeamRuntime>,
    String,
    TestGit,
);

/// [`check_run_fixture`] on the given git.
async fn check_run_fixture_on(git: TestGit, id: &str, commands: &[&str]) -> CheckRunFixture {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(&git, root.path());
    // Mnemo2 never merges into main: the lead works on its own branch.
    git.create_branch(root.path(), "wt/mnemo");
    std::fs::create_dir_all(root.path().join(".coding")).expect("coding dir");
    let list = commands
        .iter()
        .map(|command| format!("{command:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(
        root.path().join(".coding/checks.toml"),
        format!("commands = [{list}]\n"),
    )
    .expect("checks.toml");
    let team = Arc::new(
        open_test_team_with_config(&git, root.path(), state.path(), Vec::new(), config.path()).await,
    );
    let worker = provision_pool_worker(&team, id).await;
    git.commit_files(&worker.worktree, "worker change", &[("change.txt", "change\n")]);
    team.update_worker(&worker.id, |current| {
        current.status = WorkerStatus::Completed;
    })
    .await;
    (root, state, config, team, worker.id, git)
}

/// Take every heavy-command slot of the fixture's machine (the default two),
/// so a check run started now waits until the returned guards drop.
fn hold_all_slots(config: &std::path::Path) -> Vec<mnemo::machine_slots::SlotGuard> {
    let slots = mnemo::machine_slots::HeavySlots::new(
        mnemo::machine_slots::default_dir(config),
        2,
    );
    (0..slots.slots())
        .map(|_| slots.try_take().guard().expect("a free slot"))
        .collect()
}

const LEAD_A: &str = "mnemo-lead-a --version";
const LEAD_B: &str = "mnemo-lead-b --version";
const BRANCH_C: &str = "mnemo-branch-c --version";

/// A `.coding/checks.toml` text listing `commands`, then `extra` verbatim.
fn checks_toml(commands: &[&str], extra: &str) -> String {
    let list = commands
        .iter()
        .map(|command| format!("{command:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("commands = [{list}]\n{extra}")
}

/// Commit `checks` as the worker's own `.coding/checks.toml` (the team seed
/// ignores `.coding/`, so the commit un-ignores it, as the real repository
/// tracks it) plus `files`; returns the new tip.
fn commit_branch_checks(
    git: &TestGit,
    worktree: &std::path::Path,
    checks: &str,
    files: &[(&str, &str)],
) -> String {
    let mut all = vec![(".gitignore", ".worktrees/\n"), (".coding/checks.toml", checks)];
    all.extend_from_slice(files);
    git.commit_files(worktree, "branch checks", &all)
}

// --- One full check run at a time on this machine (plan f8088ffd, step 7) ---

/// A check command that marks its checkout's run in `dir` while it runs: it
/// creates `<checkout>.running`, writes how many runs are marked running at
/// its start to `<checkout>.seen`, appends the checkout name to `order`,
/// sleeps two seconds and removes its mark. Writes nothing into the checkout.
/// A check command may not chain, so the steps live in a script in `dir`.
fn recording_check(dir: &std::path::Path) -> String {
    let shown = dir.display();
    if cfg!(windows) {
        let script = dir.join("record.ps1");
        std::fs::write(
            &script,
            format!(
                "$n = Split-Path -Leaf (Get-Location)\n\
                 New-Item -ItemType File -Force -Path \"{shown}\\$n.running\" | Out-Null\n\
                 (Get-ChildItem -LiteralPath '{shown}' -Filter *.running).Count | Set-Content -LiteralPath \"{shown}\\$n.seen\"\n\
                 Add-Content -LiteralPath '{shown}\\order' -Value $n\n\
                 Start-Sleep -Seconds 2\n\
                 Remove-Item -LiteralPath \"{shown}\\$n.running\"\n"
            ),
        )
        .expect("record.ps1");
        format!(
            "powershell -NoProfile -ExecutionPolicy Bypass -File \"{}\"",
            script.display()
        )
    } else {
        let script = dir.join("record.sh");
        std::fs::write(
            &script,
            format!(
                "n=$(basename \"$PWD\")\n\
                 touch \"{shown}/$n.running\"\n\
                 ls \"{shown}\" | grep -c '\\.running$' > \"{shown}/$n.seen\"\n\
                 echo \"$n\" >> \"{shown}/order\"\n\
                 sleep 2\n\
                 rm \"{shown}/$n.running\"\n"
            ),
        )
        .expect("record.sh");
        format!("sh \"{}\"", script.display())
    }
}

/// Another idle pool worker on a committed change in `team`.
async fn add_checked_worker(team: &TeamRuntime, id: &str) -> WorkerRecord {
    let worker = provision_pool_worker(team, id).await;
    std::fs::write(worker.worktree.join("change.txt"), "change\n").expect("worker change");
    // The team's own git: real for the real-git tier, the fake otherwise.
    team.git
        .stage(&worker.worktree, &["change.txt"])
        .await
        .expect("stage the worker change");
    team.git
        .commit(&worker.worktree, "worker change")
        .await
        .expect("commit the worker change");
    team.update_worker(&worker.id, |current| {
        current.status = WorkerStatus::Completed;
    })
    .await;
    team.worker(&worker.id).await.expect("worker")
}

/// Take the machine-wide check-run lock, as another Mnemo instance's run would.
fn hold_check_run_lock(config: &std::path::Path) -> mnemo::machine_slots::SlotGuard {
    mnemo::machine_slots::HeavySlots::new(super::check_run::check_run_lock_dir(config), 1)
        .try_take()
        .guard()
        .expect("the check-run lock is free")
}

// --- Claude Code agent workers are observable (plan ca7f2177, step 1) -------

/// A transcript with two tool_use blocks across two assistant lines, one
/// garbage line, and usage that sums to 1125 tokens.
const AGENT_TRANSCRIPT: &str = concat!(
    "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"do the step\"}}\n",
    "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\",\"input\":{}}],\"usage\":{\"input_tokens\":10,\"output_tokens\":5,\"cache_read_input_tokens\":100,\"cache_creation_input_tokens\":1000}}}\n",
    "this line is not json\n",
    "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"ok\"},{\"type\":\"tool_use\",\"id\":\"t2\",\"name\":\"Read\",\"input\":{}}],\"usage\":{\"input_tokens\":1,\"output_tokens\":2,\"cache_read_input_tokens\":3,\"cache_creation_input_tokens\":4}}}\n",
);

/// A started agent worker, a projects folder to find its transcript in, and
/// the transcript path it will have.
async fn agent_watch_fixture(
    worker_id: &str,
) -> (RoutingFixture, tempfile::TempDir, std::path::PathBuf) {
    agent_watch_fixture_on(TestGit::fake(), worker_id).await
}

/// [`agent_watch_fixture`] on the given git.
async fn agent_watch_fixture_on(
    git: TestGit,
    worker_id: &str,
) -> (RoutingFixture, tempfile::TempDir, std::path::PathBuf) {
    agent_watch_fixture_with(git, worker_id, false).await
}

/// [`agent_watch_fixture_on`], dispatched with `read_back` as given.
async fn agent_watch_fixture_with(
    git: TestGit,
    worker_id: &str,
    read_back: bool,
) -> (RoutingFixture, tempfile::TempDir, std::path::PathBuf) {
    let fixture = agent_fixture_on(
        git,
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: RoutingMode::Off,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    fixture
        .team
        .dispatch_request(DispatchRequest {
            read_back,
            ..agent_dispatch_request(&fixture.plan_id, "implement the agent-tier handling", worker_id)
        })
        .await
        .expect("the agent dispatch");
    let projects = tempfile::tempdir().expect("projects folder");
    fixture
        .team
        .agent_watch
        .set_projects_root_for_test(projects.path().to_path_buf());
    // The transcript path is stored canonical, so the tests compare to it.
    let transcript = std::fs::canonicalize(projects.path())
        .expect("canonical projects folder")
        .join("D--proj")
        .join("session1")
        .join("subagents")
        .join("agent-a1b2c3.jsonl");
    (fixture, projects, transcript)
}

fn write_agent_transcript(path: &std::path::Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("folders");
    std::fs::write(path, text).expect("write the transcript");
}

async fn start_agent(team: &TeamRuntime, worker_id: &str, extra: serde_json::Value) -> ToolResult {
    let mut args = serde_json::json!({"worker_id": worker_id, "agent_id": "a1b2c3"});
    if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            args.insert(key.clone(), value.clone());
        }
    }
    team.handle_lead_host_tool("team_agent_started", args).await
}

async fn status_agent(team: &TeamRuntime, worker_id: &str) -> serde_json::Value {
    let result = team
        .handle_lead_host_tool("team_status", serde_json::json!({"worker_id": worker_id, "include": ["agent"]}))
        .await;
    assert!(result.success, "{}", result.output);
    let parsed: serde_json::Value = serde_json::from_str(&result.output).expect("status json");
    parsed["result"][0]["agent"].clone()
}

fn count_notices(
    receiver: &mut tokio::sync::broadcast::Receiver<BoardSignal>,
    needle: &str,
) -> Vec<String> {
    let mut found = Vec::new();
    while let Ok(signal) = receiver.try_recv() {
        if let BoardSignal::Notice { text, .. } = signal {
            if text.contains(needle) {
                found.push(text);
            }
        }
    }
    found
}

/// A transcript whose agent ended with a final answer.
const FINISHED_TRANSCRIPT: &str = concat!(
    "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"do the step\"}}\n",
    "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Looking.\"},{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\",\"input\":{}}]}}\n",
    "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"t1\",\"content\":\"ok\"}]}}\n",
    "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Committed abc1234; the tests pass.\"}]}}\n",
);

/// The agent's hand-back of [`FINISHED_TRANSCRIPT`]'s answer, and the tool
/// result Claude Code writes after it.
const FINISHED_HANDBACK: &str = concat!(
    "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_h1\",\"name\":\"SubagentHandback\",\"input\":{\"message\":\"Committed abc1234; the tests pass.\"}}],\"stop_reason\":\"tool_use\"}}\n",
    "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"tool_use_id\":\"toolu_h1\",\"type\":\"tool_result\",\"content\":[{\"type\":\"text\",\"text\":\"Report delivered to your caller.\"}]}]}}\n",
);

/// One `SubagentHandback` call handing back `text`, as Claude Code writes it.
fn handback_line(id: &str, text: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [{
                "type": "tool_use",
                "id": id,
                "name": "SubagentHandback",
                "input": {"message": text},
            }],
            "stop_reason": "tool_use",
        },
    })
    .to_string()
        + "\n"
}

/// Append raw JSONL to an agent transcript.
fn append_agent_jsonl(path: &std::path::Path, jsonl: &str) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).expect("open");
    file.write_all(jsonl.as_bytes()).expect("append");
}

fn finished_notices(team: &TeamRuntime, worker_id: &str) -> Vec<String> {
    team.drain_external_notices()
        .into_iter()
        .filter(|notice| notice.contains(worker_id) && notice.contains("finished its turn"))
        .collect()
}

/// `team_message` from the external lead: the agent worker goes back to
/// work for a continuation.
async fn continue_agent(team: &TeamRuntime, worker_id: &str) {
    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            serde_json::json!({"worker_id": worker_id, "text": "Run the tests again."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    assert!(matches!(
        team.worker(worker_id).await.expect("worker").status,
        WorkerStatus::Working | WorkerStatus::Fixing
    ));
}

/// Append one final assistant answer to an agent transcript.
fn append_agent_line(path: &std::path::Path, text: &str) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).expect("open");
    writeln!(
        file,
        "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}"
    )
    .expect("append");
}

/// Sets the projects folder every agent watch on this test thread uses,
/// `TeamRuntime::open`'s included, and clears it when dropped.
struct ThreadProjectsRoot;

impl ThreadProjectsRoot {
    fn set(root: &std::path::Path) -> Self {
        super::agent_watch::TEST_PROJECTS_ROOT
            .with(|slot| *slot.borrow_mut() = Some(root.to_path_buf()));
        Self
    }
}

impl Drop for ThreadProjectsRoot {
    fn drop(&mut self) {
        super::agent_watch::TEST_PROJECTS_ROOT.with(|slot| *slot.borrow_mut() = None);
    }
}

/// Set an open team's hand-back grace period, in minutes.
fn set_hand_back_grace(team: &TeamRuntime, minutes: u64) {
    let mut settings = team.routing_settings_for_test();
    settings.agent_hand_back_minutes = minutes;
    *team.routing.write().unwrap_or_else(|e| e.into_inner()) = settings;
}

/// The handed-back notices waiting for the next lead that name `worker_id`.
fn handed_back_notices(team: &TeamRuntime, worker_id: &str) -> Vec<String> {
    team.take_undelivered_notices()
        .into_iter()
        .filter(|notice| notice.contains(&format!("{worker_id} was handed back")))
        .collect()
}

// --- plan e52e0be1 step 3: a move onto an agent tier hands the step to the lead's agent ---

/// The continuation paragraph an agent block's prompt ends with.
fn continuation(previous: &str, base: &str) -> String {
    format!(
        "A Mnemo worker on {previous} already worked on this step in this checkout. Before you change anything, run git status, git log --oneline {base}..HEAD and git diff to see where it stopped, then finish the step."
    )
}

/// A reviewed implementation worker on `wt/mnemo`, ready to merge, beside
/// the audit records `audits` builds for its id and tip.
async fn mergeable_with_audits(
    audits: impl FnOnce(&str, &str) -> Vec<WorkerRecord>,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    TeamRuntime,
    WorkerRecord,
    TestGit,
) {
    let git = TestGit::fake();
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&git, root.path());
    git.create_branch(root.path(), "wt/mnemo");
    let mut target = worker(root.path(), "00000001000000000001");
    target.status = WorkerStatus::InReview;
    provision_agent_worktree(
        git.as_git(),
        root.path().to_path_buf(),
        target.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    let tip = git.commit_files(&target.worktree, "worker change", &[("merged.txt", "merged\n")]);
    target.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    target.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip: tip.clone(),
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let mut records = vec![target.clone()];
    records.extend(audits(&target.id, &tip));
    let team = open_test_team(&git, root.path(), state.path(), records).await;
    (root, state, team, target, git)
}

/// One reported audit record of `target` at `tip`.
fn reported_audit(target: &str, tip: &str) -> WorkerRecord {
    let mut audit = audit_worker(WorkerStatus::Completed, target, tip);
    audit.report_delivered = true;
    audit.report = Some("Read-only audit: no findings.".into());
    audit
}

use crate::mnemo2::team::check_run::remote_testkit::Rig;

/// Start the worker's check run and return its notice, recorded checks and tip.
async fn run_worker_checks_for_test(
    team: &TeamRuntime,
    worker_id: &str,
) -> (String, Vec<WorkerCheck>, String) {
    let mut notices = team.signals.subscribe();
    team.run_checks_tool(Some(worker_id))
        .await
        .expect("start the check run");
    let notice = next_notice(&mut notices, &format!("worker_id={worker_id}")).await;
    let record = team.worker(worker_id).await.expect("worker");
    let tip = phase3::tip(&*team.git, &record.worktree).await.expect("worker tip");
    (notice, record.checks, tip)
}

/// A [`mnemo::app::openspec::SpecCommitter`] that reports one uncommitted file
/// under `.coding/openspec` and never touches git, so `team_status` has
/// hygiene debt to report.
#[cfg(test)]
struct PendingSpecCommitter;

#[cfg(test)]
#[async_trait::async_trait]
impl mnemo::app::openspec::SpecCommitter for PendingSpecCommitter {
    async fn commit(
        &self,
        _repo_root: &std::path::Path,
        _paths: &[String],
        _message: &str,
    ) -> Result<String, String> {
        Ok("abc1234".to_string())
    }

    async fn uncommitted(
        &self,
        _repo_root: &std::path::Path,
        _prefix: &str,
    ) -> Result<Vec<String>, String> {
        Ok(vec![".coding/openspec/specs/importer/spec.md".to_string()])
    }
}

/// `team_status` carries the spec-hygiene line when the project has debt and
/// omits the key entirely when it has none (decision D10).
#[cfg(test)]
#[tokio::test]
async fn team_status_shows_spec_hygiene_line() {
    crate::mnemo2::test_budget::within_budget("team_status_shows_spec_hygiene_line", async move {
            let git = TestGit::fake();
            let clean_root = tempfile::tempdir().expect("workspace");
            let clean_state = tempfile::tempdir().expect("state");
            init_git(&git, clean_root.path());
            let clean = Arc::new(
                open_test_team(&git, clean_root.path(), clean_state.path(), Vec::new()).await,
            );
            clean.attach_board(Arc::new(mnemo::app::plan_board::PlanBoard::new(
                clean_root.path().join(".coding/plans"),
                clean_root.path().join(".coding/reviews"),
            )));
            let answer = team_status_answer(&clean, json!({})).await;
            assert!(answer.get("spec_hygiene").is_none(), "{answer}");
            clean.shutdown().await;

            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            init_git(&git, root.path());
            let team =
                Arc::new(open_test_team(&git, root.path(), state.path(), Vec::new()).await);
            team.attach_board(Arc::new(
                mnemo::app::plan_board::PlanBoard::new(
                    root.path().join(".coding/plans"),
                    root.path().join(".coding/reviews"),
                )
                .with_committer(Arc::new(PendingSpecCommitter)),
            ));
            let answer = team_status_answer(&team, json!({})).await;
            assert_eq!(
                answer["spec_hygiene"], "uncommitted spec files 1",
                "{answer}"
            );
            // The line is cached for a minute: the second call reuses it.
            let again = team_status_answer(&team, json!({})).await;
            assert_eq!(
                again["spec_hygiene"], "uncommitted spec files 1",
                "{again}"
            );
            team.shutdown().await;
        },
    )
    .await;
}

/// The lead's ledger lists the merge commits a backfill's History names, oldest
/// first, and never one a revert undid.
#[tokio::test]
async fn lead_ledger_lists_merge_commits_without_reverted() {
    crate::mnemo2::test_budget::within_budget("lead_ledger_lists_merge_commits_without_reverted", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut older = merged_worker(root.path(), "00000008000000000008");
        older.plan_id = Some("plan0002".to_string());
        {
            let merge = older.merge.as_mut().expect("merge");
            merge.commit = "1111111aaaa".to_string();
            merge.merged_at_ms = 10;
        }
        let mut newer = merged_worker(root.path(), "00000009000000000009");
        newer.plan_id = Some("plan0002".to_string());
        {
            let merge = newer.merge.as_mut().expect("merge");
            merge.commit = "2222222bbbb".to_string();
            merge.merged_at_ms = 20;
        }
        let mut reverted = merged_worker(root.path(), "0000000a00000000000a");
        reverted.plan_id = Some("plan0002".to_string());
        {
            let merge = reverted.merge.as_mut().expect("merge");
            merge.commit = "3333333cccc".to_string();
            merge.merged_at_ms = 30;
            merge.revert_commit = Some("deadbeef".to_string());
        }
        // Seeded out of order: merge time, not list order, is what the
        // History line must read in.
        let team = Arc::new(
            open_test_team(&git, root.path(), state.path(), vec![newer, reverted, older]).await,
        );
        let slot: crate::mnemo2::ledger::TeamSlot =
            Arc::new(tokio::sync::Mutex::new(Some(team.clone())));
        let ledger = crate::mnemo2::ledger::LeadTeamLedger::new(slot);
        use mnemo::app::team_ledger::TeamLedger as _;
        assert_eq!(
            ledger.merge_commits("plan0002").await,
            vec!["1111111aaaa".to_string(), "2222222bbbb".to_string()],
            "oldest first, the reverted merge skipped"
        );
        team.shutdown().await;
    })
    .await;
}

#[cfg(test)]
#[path = "tests/ledger_tests.rs"]
mod ledger_tests;

#[cfg(test)]
#[path = "tests/check_record_tests.rs"]
mod check_record_tests;

#[cfg(test)]
#[path = "tests/deletion_tests.rs"]
mod deletion_tests;

#[cfg(test)]
#[path = "tests/review_gate_tests.rs"]
mod review_gate_tests;

#[cfg(test)]
#[path = "tests/nudge_tests.rs"]
mod nudge_tests;

#[cfg(test)]
#[path = "tests/routing_tests.rs"]
mod routing_tests;

#[cfg(test)]
#[path = "tests/fix_round_tests.rs"]
mod fix_round_tests;

#[cfg(test)]
#[path = "tests/pool_tests.rs"]
mod pool_tests;

#[cfg(test)]
#[path = "tests/proof_tests.rs"]
mod proof_tests;

#[cfg(test)]
#[path = "tests/agent_tier_tests.rs"]
mod agent_tier_tests;

#[cfg(test)]
#[path = "tests/check_run_tests.rs"]
mod check_run_tests;

#[cfg(test)]
#[path = "tests/merge_train_tests.rs"]
mod merge_train_tests;

#[cfg(test)]
#[path = "tests/agent_watch_tests.rs"]
mod agent_watch_tests;

#[cfg(test)]
#[path = "tests/agent_dispatch_tests.rs"]
mod agent_dispatch_tests;

#[cfg(test)]
#[path = "tests/remote_tests.rs"]
mod remote_tests;

#[cfg(test)]
#[path = "tests/audit_agent_tests.rs"]
mod audit_agent_tests;

#[cfg(test)]
#[path = "tests/audit_followup_tests.rs"]
mod audit_followup_tests;

#[cfg(test)]
#[path = "tests/finish_tests.rs"]
mod finish_tests;

#[cfg(test)]
#[path = "tests/history_query_tests.rs"]
mod history_query_tests;
