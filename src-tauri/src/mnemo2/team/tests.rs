use super::*;

use std::collections::VecDeque;

use mnemo::app::worktrees::{
    agent_branch, agent_short_id, discard_and_release_pool_checkout, provision_agent_worktree,
    release_pool_checkout,
};
use mnemo::headless::{GateVerdict, SessionCommand, Transcript};
use mnemo::SerializableAgentEvent;
use mnemo::tool::{SafetyLevel, ToolResult};
use serde_json::{json, Value};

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
use super::lead_tools::worker_status_view;
use super::merge::{
    delete_merged_branch, merge_outcome_line, merge_tip, validate_merge, WORKTREE_CLEANUP_ERROR,
};
use super::nudge::{
    drift_text, message_can_show_drift, note_tool_outcome, route_fix_brief, TOOL_ERROR_CHARS,
    NUDGE_STRIKE_LIMIT,
};
use super::persistence::{
    PersistedTeam, TEAM_PRE_TIERS_BACKUP, TEAM_STATE_FILE, TRANSCRIPTS_DIR,
};
use super::pump::{
    counted_check, counted_checks, cost_notice_due, usage_cost_micros, worker_host_tool_result,
    pump_worker,
};
use super::review::CheckRecorder;
use super::record::{append_inbox, audit_finished, MessageSender, WORKER_INBOX_LIMIT};
use super::review::clear_review_for_a_newer_tip;
use super::routing::final_tier;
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

#[tokio::test]

async fn phase_two_ledgers_load_with_phase_three_defaults() {
    let legacy = json!({
        "workers": [{
            "id": "00000001000000000001",
            "name": "Worker 00000001",
            "brief": "implement the task",
            "model": "test/scripted-a",
            "model_id": "scripted-a",
            "branch": "wt/agent-00000001",
            "worktree": "repo/.worktrees/agent-00000001",
            "status": "completed",
            "generation": 1,
            "transcript": { "messages": [] },
            "pending": null,
            "used_tokens": 120,
            "max_tokens": 128000,
            "token_budget": 200000,
            "checks": [{
                "name": "cargo test --workspace",
                "status": "passed",
                "detail": null
            }],
            "error": "worker token budget of 200000 was exhausted; increase the budget before continuing"
        }]
    });

    let mut persisted: PersistedTeam = serde_json::from_value(legacy).expect("legacy ledger");
    let worker = &persisted.workers[0];
    assert!(serde_json::to_value(worker)
        .expect("worker JSON")
        .get("token_budget")
        .is_none());
    assert_eq!(worker.turns, 0);
    assert_eq!(worker.last_activity_ms, 0);
    assert!(worker.findings.is_empty());
    assert!(worker.review.is_none());
    assert!(worker.fixer_finding_id.is_none());
    assert!(worker.merge.is_none());
    assert_eq!(worker.checks[0].tip, "");
    assert!(worker.inbox.is_empty());
    // Legacy ledgers predate review risk: they decode as standard.
    assert_eq!(worker.review_risk, "standard");
    recover_worker(
        std::path::Path::new("unused"),
        &mut persisted.workers[0],
        &[],
        std::path::Path::new("unused"),
    )
    .await
    .expect("legacy recovery");
    assert!(persisted.workers[0].error.is_none());
    assert_eq!(persisted.workers[0].total_tokens, 120);
    assert_eq!(persisted.workers[0].prompt_tokens, 120);
}

#[test]
fn worker_record_clones_share_the_transcript() {
    let dir = tempfile::tempdir().expect("dir");
    let mut record = worker(dir.path(), "arcshare01");
    record.transcript = Arc::new(Transcript {
        messages: vec![mnemo::provider::Message::text(
            mnemo::provider::Role::User,
            "hello",
        )],
    });
    let copy = record.clone();
    assert!(Arc::ptr_eq(&record.transcript, &copy.transcript));
}

#[test]
fn worker_record_transcript_json_shape_is_unchanged() {
    let dir = tempfile::tempdir().expect("dir");
    let mut record = worker(dir.path(), "arcshare02");
    record.transcript = Arc::new(Transcript {
        messages: vec![mnemo::provider::Message::text(
            mnemo::provider::Role::User,
            "hello",
        )],
    });
    let value = serde_json::to_value(&record).unwrap();
    assert_eq!(value["transcript"]["messages"].as_array().unwrap().len(), 1);
    let back: WorkerRecord = serde_json::from_value(value).unwrap();
    assert_eq!(back.transcript.messages.len(), 1);
}

#[test]
fn inbox_entries_use_the_stable_snapshot_shape() {
    let entry = InboxEntry {
        sender: MessageSender::ExternalLead,
        kind: InboxKind::Fix,
        text: "repair this".to_string(),
        at_ms: 7,
    };
    assert_eq!(
        serde_json::to_value(entry).expect("inbox JSON"),
        json!({
            "sender": "external_lead",
            "kind": "fix",
            "text": "repair this",
            "at_ms": 7,
        })
    );
}

#[test]
fn inbox_keeps_only_the_latest_200_entries() {
    let mut record = worker(std::path::Path::new("unused"), "inboxcap");
    for index in 0..(WORKER_INBOX_LIMIT + 5) {
        append_inbox(
            &mut record,
            InboxEntry {
                sender: MessageSender::User,
                kind: InboxKind::Prompt,
                text: format!("message {index}"),
                at_ms: index as u128,
            },
        );
    }
    assert_eq!(record.inbox.len(), WORKER_INBOX_LIMIT);
    assert_eq!(record.inbox.first().expect("oldest retained").text, "message 5");
    assert_eq!(
        record.inbox.last().expect("newest retained").text,
        "message 204"
    );
}

#[tokio::test]
async fn team_snapshots_leave_out_transcripts_the_caller_holds() {
    let root = tempfile::tempdir().expect("root");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut record = worker(root.path(), "transcriptrevs");
    record.transcript = Arc::new(Transcript {
        messages: vec![mnemo::provider::Message::text(
            mnemo::provider::Role::User,
            "hello",
        )],
    });
    let team = open_test_team(root.path(), state.path(), vec![record]).await;
    let id = "transcriptrevs".to_string();

    // A caller that holds nothing receives the whole thread and its revision.
    let first = team.snapshot_known(&HashMap::new()).await;
    assert_eq!(first.workers.len(), 1);
    assert_eq!(first.workers[0].transcript.messages.len(), 1);
    let rev = first.transcript_revs[&id];
    assert!(first.omitted_transcripts.is_empty());

    // A caller that already holds that revision receives no transcript.
    let known = HashMap::from([(id.clone(), rev)]);
    let second = team.snapshot_known(&known).await;
    assert!(second.workers[0].transcript.messages.is_empty());
    assert_eq!(second.omitted_transcripts, vec![id.clone()]);
    assert_eq!(second.transcript_revs[&id], rev);

    // A replaced transcript is a new revision, so it travels in full again.
    {
        let mut records = team.records.lock().await;
        records[0].transcript = Arc::new(Transcript {
            messages: vec![
                mnemo::provider::Message::text(mnemo::provider::Role::User, "hello"),
                mnemo::provider::Message::text(mnemo::provider::Role::Assistant, "hi"),
            ],
        });
    }
    let third = team.snapshot_known(&known).await;
    assert_eq!(third.workers[0].transcript.messages.len(), 2);
    assert_ne!(third.transcript_revs[&id], rev);
    assert!(third.omitted_transcripts.is_empty());

    // The plain snapshot every other caller uses always carries the thread.
    let full = team.snapshot().await;
    assert_eq!(full.workers[0].transcript.messages.len(), 2);
    assert!(full.omitted_transcripts.is_empty());
    team.shutdown().await;
}

/// Workers do the bulk of the work and run without any session limit.
/// The old 64-request cap and 30-minute wall clock (counted from spawn,
/// idle review time included) parked real implementation workers
/// mid-task.
#[test]
fn executor_sessions_have_no_limits() {
    assert_eq!(executor_guardrails().limits, None);
}

/// Runs a call through the executor's declarative gate and reports
/// whether it was denied.
async fn executor_denies(tool: &str, args: Value) -> bool {
    use mnemo::agent::policy::{AgentPolicy, DeclarativePolicy};
    let policy =
        DeclarativePolicy::new(Arc::new(executor_guardrails())).expect("rules compile");
    matches!(
        policy.gate_call(tool, &args).await,
        GateVerdict::Deny { message } if message.contains("TeamManager owns")
    )
}

/// Runs a call through the executor's declarative gate and reports the
/// refusal message — `None` when the call is allowed — so tests can tell
/// the shared-stash refusal from the integration one.
async fn executor_refusal(tool: &str, args: Value) -> Option<String> {
    use mnemo::agent::policy::{AgentPolicy, DeclarativePolicy};
    let policy =
        DeclarativePolicy::new(Arc::new(executor_guardrails())).expect("rules compile");
    match policy.gate_call(tool, &args).await {
        GateVerdict::Deny { message } => Some(message),
        // Not a refusal: the call is either allowed outright or proceeds
        // to the regular approval flow.
        GateVerdict::Allow | GateVerdict::RequireApproval => None,
    }
}

/// Runs a call through the executor's declarative gate and reports
/// whether it was denied as a shared-stash violation.
async fn executor_denies_stash(tool: &str, args: Value) -> bool {
    executor_refusal(tool, args)
        .await
        .is_some_and(|message| message.contains("shared by every worker checkout"))
}

#[tokio::test]
async fn executor_gate_denies_integration_through_the_git_tool() {
    for args in [
        json!({"subcommand": "push"}),
        json!({"subcommand": "PUSH", "branch": "main"}),
        json!({"action": "push"}),
        json!({"subcommand": "merge", "branch": "wt/other"}),
        json!({"subcommand": "checkout", "branch": "main"}),
        json!({"subcommand": "branch", "action": "delete", "branch": "x"}),
        json!({"subcommand": "delete", "branch": "x"}),
    ] {
        assert!(executor_denies("git", args.clone()).await, "{args}");
    }
    for args in [
        json!({"subcommand": "status"}),
        json!({"subcommand": "diff", "args": ["--stat"]}),
        json!({"subcommand": "log", "args": ["-5"]}),
        json!({"subcommand": "commit", "message": "push the button"}),
        // `stash push` is no longer in the allowed set: the shared-stash
        // refusal covers it (executor_gate_refuses_the_shared_stash_stack).
        json!({"subcommand": "branch", "action": "list"}),
        json!({"subcommand": "restore", "paths": ["src/lib.rs"]}),
    ] {
        assert!(!executor_denies("git", args.clone()).await, "{args}");
    }
}

#[tokio::test]
async fn executor_gate_denies_integration_through_the_shell() {
    for command in [
        "git push",
        "git push origin HEAD",
        "git -C ../repo push",
        "git -c user.name=x push --force",
        "git --no-pager merge wt/other",
        "cargo test && git push",
        "cargo test;git push",
        "echo hi\ngit push",
        "bash -c \"git push\"",
        "git rebase main",
        "git switch main",
        "git checkout main",
        "git checkout -b feature",
        "git checkout -- a.rs && git checkout main",
        "git branch -d old",
        "git branch -D old",
        "git branch --delete old",
        "git branch -f x -D y",
        "git worktree add ../x",
        "git worktree remove ../x",
        "gh pr create",
        "GIT push",
    ] {
        assert!(
            executor_denies("shell", json!({"command": command, "purpose": "p"})).await,
            "{command}"
        );
    }
    for command in [
        "git status",
        "git diff --stat",
        "git log -5 --oneline",
        "git add -A",
        "git commit -m \"push the fix, merge later\"",
        "git checkout -- a.rs",
        "git checkout HEAD~1 -- a.rs b.rs",
        "git -C ../repo checkout abc123 -- src/",
        "git branch --list",
        "git branch -a -v",
        "cargo test --workspace",
        "echo digit push",
        "ls .git",
        "gh issue list",
    ] {
        assert!(
            !executor_denies("shell", json!({"command": command, "purpose": "p"})).await,
            "{command}"
        );
    }
    // The purpose text is not a command.
    assert!(
        !executor_denies(
            "shell",
            json!({"command": "ls", "purpose": "never git push"})
        )
        .await
    );
}

/// A job runs the same commands as `shell`, so the gate that keeps workers out
/// of integration must cover `job` too (plans 5b85ab61 step 2, 5b498359) —
/// otherwise a worker could push or merge by wrapping the command in a job.
#[tokio::test]
async fn executor_gate_denies_integration_through_job() {
    for command in [
        "git push",
        "git -C ../repo push",
        "cargo test && git push",
        "git merge wt/other",
        "git checkout main",
        "gh pr create",
    ] {
        assert!(
            executor_denies(
                "job",
                json!({"command": command, "purpose": "building"})
            )
            .await,
            "{command}"
        );
    }
    for command in [
        "cargo test --workspace",
        "cargo clippy --workspace --all-targets",
        "git status",
    ] {
        assert!(
            !executor_denies(
                "job",
                json!({"command": command, "purpose": "building"})
            )
            .await,
            "{command}"
        );
    }
}

/// Every worker checkout is a worktree of the same repository, so they all
/// share one git stash stack (`refs/stash`): a worker's pop or drop takes
/// whatever is on top — another worker's WIP (2026-11-20: symVec01's pop
/// applied hostToken01's stash in the wrong checkout) or a months-old stash
/// from the lead checkout. The executor gate must refuse every push, pop and
/// drop on that shared stack — through the structured git tool, `shell` and
/// `job` alike — while the read-only forms and `git stash apply <sha>`
/// (recovering a known dangling commit) still run.
#[tokio::test]
async fn executor_gate_refuses_the_shared_stash_stack() {
    // The structured git tool has no ref parameter, so every stash pop and
    // drop through it lands on the shared stack: every carrier of a push,
    // pop or drop is refused.
    for args in [
        json!({"subcommand": "stash", "action": "push"}),
        json!({"subcommand": "stash", "action": "pop"}),
        json!({"subcommand": "stash", "action": "drop"}),
        // No action — or the subcommand repeated in `action` — defaults
        // to push.
        json!({"subcommand": "stash"}),
        json!({"subcommand": "stash", "action": "stash"}),
        // Stash action names ride either field.
        json!({"subcommand": "pop"}),
        json!({"subcommand": "drop"}),
        json!({"action": "pop"}),
        json!({"action": "drop"}),
        json!({"action": "stash"}),
    ] {
        assert!(executor_denies_stash("git", args.clone()).await, "{args}");
    }
    // `stash list` is read-only: both carrier spellings stay allowed.
    for args in [
        json!({"subcommand": "stash", "action": "list"}),
        json!({"subcommand": "list", "action": "stash"}),
    ] {
        assert!(!executor_denies_stash("git", args.clone()).await, "{args}");
    }
    // A bare `git stash` is a push ("you can omit push"), and so is a bare
    // `git stash <push-option>` (`-m`, `-- pathspec`); the named mutators
    // and `apply` without a SHA — no argument, or a `stash@{…}` ref — all
    // touch the shared stack.
    for command in [
        "git stash",
        "git stash push",
        "git stash save",
        "git stash pop",
        "git stash drop",
        "git stash clear",
        "git stash store",
        "git stash branch",
        "git stash -m \"wip\"",
        "git stash -- src/",
        "git -C x stash pop",
        "cargo test && git stash",
        "cargo test && git stash pop",
        "git stash apply",
        "git stash apply stash@{0}",
        "git stash apply stash@{1}",
        "git stash apply -q",
    ] {
        for tool in ["shell", "job"] {
            assert!(
                executor_denies_stash(tool, json!({"command": command, "purpose": "p"})).await,
                "{tool}: {command}"
            );
        }
    }
    // The read-only forms and the SHA recovery run.
    for command in [
        "git stash list",
        "git stash list --format=%gd",
        "git stash show -p",
        "git stash show --stat stash@{0}",
        "git stash create",
        "git stash apply 78b29bbd",
        "git stash apply 78b29bbd1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f",
    ] {
        for tool in ["shell", "job"] {
            assert!(
                !executor_denies_stash(tool, json!({"command": command, "purpose": "p"}))
                    .await,
                "{tool}: {command}"
            );
        }
    }
    // The refusal names the WIP-commit alternative and the SHA recovery.
    let refusal = executor_refusal("git", json!({"subcommand": "stash", "action": "pop"}))
        .await
        .expect("stash pop is refused");
    assert!(
        refusal.contains("Park work as a WIP commit"),
        "the stash refusal must name the WIP-commit alternative: {refusal}"
    );
    assert!(
        refusal.contains("git stash apply"),
        "the stash refusal must name the stash-apply recovery: {refusal}"
    );
}

/// The audit worker is read-only by construction: the job tools ride
/// `ToolGroup::Shell`, so they must be excluded from its surface by name
/// (plans 5b85ab61 step 2, 5b498359).
#[test]
fn audit_surface_excludes_the_job_tools() {
    let audit = audit_guardrails().tools.exclude;
    let executor = executor_guardrails().tools.exclude;
    for tool in ["job", "job_wait", "job_tail", "job_kill"] {
        assert!(
            audit.iter().any(|excluded| excluded == tool),
            "the audit surface still allows {tool}"
        );
        assert!(
            !executor.iter().any(|excluded| excluded == tool),
            "the executor surface lost {tool}"
        );
    }
}

#[test]
fn interrupted_ledger_replacement_recovers_the_backup() {
    let dir = tempfile::tempdir().expect("ledger dir");
    let persistence = TeamPersistence::new(dir.path());
    persistence
        .save(&PersistedTeam::default())
        .expect("initial save");
    let path = dir.path().join(TEAM_STATE_FILE);
    let backup = dir.path().join("team.json.bak");
    std::fs::rename(&path, &backup).expect("simulate interrupted replacement");
    std::fs::write(&path, "not json").expect("corrupt current ledger");
    assert!(persistence.load().expect("backup is readable").is_some());

    persistence
        .save(&PersistedTeam::default())
        .expect("replacement save");
    assert!(path.exists());
    assert!(!backup.exists());
    assert!(persistence.load().expect("valid replacement").is_some());
    std::fs::write(&path, "not json").expect("corrupt replacement");
    assert!(
        persistence.load().is_err(),
        "corruption must not become an empty team"
    );
}

#[test]
fn legacy_ledger_without_usage_decodes_with_an_empty_accumulator() {
    // Regression: team.json files written before the durable usage
    // accumulator existed have no `usage` key; they must decode to an
    // empty accumulator instead of failing the ledger load.
    let dir = tempfile::tempdir().expect("ledger dir");
    let path = dir.path().join(TEAM_STATE_FILE);
    std::fs::write(
        &path,
        serde_json::json!({ "workers": [], "slots": 4 }).to_string(),
    )
    .expect("legacy ledger");
    let persistence = TeamPersistence::new(dir.path());
    let loaded = persistence
        .load()
        .expect("legacy ledger decodes")
        .expect("some ledger");
    assert_eq!(loaded.slots, Some(4));
    assert!(loaded.usage.models.is_empty());

    // A usage-bearing ledger round-trips its raw token rows verbatim.
    let mut usage = ProjectUsage::default();
    usage.record("glm-5.3", 1_000, 250, 100);
    persistence
        .save(&PersistedTeam {
            workers: Vec::new(),
            slots: Some(4),
            usage: usage.clone(),
        })
        .expect("usage-bearing save");
    let restored = persistence.load().expect("reload").expect("some ledger");
    assert_eq!(restored.usage, usage);
}

#[test]
fn ledger_saves_are_compact_json() {
    // Regression (PERF-1): the ledger is rewritten on every state change, so
    // it must not pay for pretty-printed indentation on top of every record.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    persistence
        .save(&PersistedTeam {
            workers: vec![worker(root.path(), "00000004000000000004")],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("compact save");
    let bytes = std::fs::read(dir.path().join(TEAM_STATE_FILE)).expect("read team.json");
    assert!(
        !bytes.contains(&b'\n'),
        "team.json must be one compact JSON document"
    );
    let loaded = persistence.load().expect("reload").expect("some ledger");
    assert_eq!(loaded.workers.len(), 1);
    assert_eq!(loaded.workers[0].id, "00000004000000000004");
}

/// Backdate a file so the temp-file grace treats it as a crash leftover.
fn age_file(path: &Path, by: std::time::Duration) {
    let old = std::time::SystemTime::now() - by;
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open the aged file")
        .set_modified(old)
        .expect("age the file");
}

#[test]
fn a_crash_leftover_temp_is_swept_on_load() {
    // A crash mid-save leaves a uniquely-named temp (`team.json.<pid>.<seq>.tmp`)
    // that no later save overwrites; load sweeps it once it is old enough that
    // no save running right now can own it.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    persistence
        .save(&PersistedTeam {
            workers: vec![worker(root.path(), "00000005000000000005")],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("compact save");
    let stale = dir.path().join("team.json.123.0.tmp");
    std::fs::write(&stale, b"{\"workers\":[]}").expect("stale temp");
    age_file(&stale, std::time::Duration::from_secs(120));
    let loaded = persistence.load().expect("load").expect("some ledger");
    assert!(!stale.exists(), "the crash-leftover temp is swept on load");
    assert_eq!(loaded.workers.len(), 1);
    assert_eq!(loaded.workers[0].id, "00000005000000000005");
}

#[test]
fn a_young_ledger_temp_survives_a_load() {
    // Regression: a load through a fresh TeamPersistence must not delete the
    // temp file of a save running right now, or that save's rename fails and
    // its coalesced flush is lost.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    persistence
        .save(&PersistedTeam {
            workers: vec![worker(root.path(), "00000006000000000006")],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("compact save");
    let live = dir.path().join("team.json.456.1.tmp");
    std::fs::write(&live, b"{\"workers\":[]}").expect("live temp");
    let loaded = persistence.load().expect("load").expect("some ledger");
    assert!(live.exists(), "a young ledger temp is not swept");
    assert_eq!(loaded.workers.len(), 1);
}

#[test]
fn a_reader_never_sees_the_ledger_missing() {
    // Regression: a save replaces the ledger atomically. Moving the live ledger
    // aside first left `team.json` absent for a window a reader could observe,
    // and a concurrent `decode` would report "no ledger".
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = Arc::new(TeamPersistence::new(dir.path()));
    let team = PersistedTeam {
        workers: vec![worker(root.path(), "00000007000000000007")],
        slots: Some(4),
        usage: ProjectUsage::default(),
    };
    persistence.save(&team).expect("first save");

    let writer = {
        let persistence = Arc::clone(&persistence);
        let team = team.clone();
        std::thread::spawn(move || {
            for _ in 0..200 {
                persistence.save(&team).expect("save the ledger");
            }
        })
    };
    let path = dir.path().join(TEAM_STATE_FILE);
    let mut reads = 0_u32;
    while !writer.is_finished() {
        match std::fs::read(&path) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                panic!("team.json was missing while a save replaced it");
            }
            // A share violation while the file is being replaced is fine.
            Err(_) => {}
        }
        reads += 1;
    }
    writer.join().expect("the writer finishes");
    assert!(reads > 0, "the reader ran while the writer was saving");
}

#[tokio::test]
async fn usage_reports_reach_the_ledger_within_the_flush_delay() {
    // Regression (PERF-2): every usage report used to rewrite the whole
    // ledger. Reports now coalesce into one flush, which must still reach
    // team.json within the flush delay.
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    for _ in 0..3 {
        team.record_usage(Some("perf-model"), 10, 0, 5)
            .await
            .expect("record usage");
    }
    // The three reports rode one pending flush: the first set the flag and
    // the rest found it set (the coalescer's contract), and that single flush
    // still reaches team.json.
    let persistence = TeamPersistence::new(state.path());
    let pending = &team.persistence.flush_scheduled;
    let prompt_tokens = eventually(|| {
        let persistence = &persistence;
        async move {
            // A concurrent save renames team.json while it writes, so a miss
            // is just "not yet", not an error.
            let prompt_tokens = persistence
                .load()
                .expect("load the ledger")
                .and_then(|loaded| {
                    loaded
                        .usage
                        .models
                        .get("perf-model")
                        .map(|row| row.prompt_tokens)
                });
            (prompt_tokens == Some(30) && !pending.load(Ordering::SeqCst)).then_some(prompt_tokens)
        }
    })
    .await;
    assert_eq!(
        prompt_tokens,
        Some(30),
        "the coalesced usage save reaches the ledger"
    );
    team.shutdown().await;
}

#[tokio::test]
async fn telemetry_saves_coalesce_into_one_pending_flush() {
    // Regression (PERF-2): usage and context-size updates arrive with every
    // LLM request. Twenty reports in a row must leave exactly one flush
    // pending, and that flush must still write the current state.
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    {
        let mut usage = team.usage.lock().await;
        usage.record("coalesced-model", 7, 0, 0);
    }
    // Twenty synchronous reports must schedule exactly one ledger write. The
    // runtime's live-task count is that write count here: each scheduled
    // flush is one spawned task, and no task can complete between these
    // synchronous calls, so the delta is exact — twenty writes would show 20.
    let alive_before = tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks();
    for _ in 0..20 {
        super::pump::save_workers_soon(
            &team.records,
            &team.usage,
            &team.save_lock,
            &team.persistence,
        );
    }
    let scheduled = tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks()
        - alive_before;
    assert_eq!(
        scheduled, 1,
        "twenty telemetry reports schedule one ledger write, not twenty"
    );
    assert!(
        team.persistence.flush_scheduled.load(Ordering::SeqCst),
        "the first call schedules the flush, the rest ride along"
    );
    let persistence = TeamPersistence::new(state.path());
    let pending = &team.persistence.flush_scheduled;
    let saved = eventually(|| {
        let persistence = &persistence;
        async move {
            let saved = persistence
                .load()
                .expect("load the ledger")
                .and_then(|loaded| {
                    loaded
                        .usage
                        .models
                        .get("coalesced-model")
                        .map(|row| row.prompt_tokens)
                });
            (saved == Some(7) && !pending.load(Ordering::SeqCst)).then_some(saved)
        }
    })
    .await;
    assert_eq!(
        saved,
        Some(7),
        "the one coalesced flush writes the current state"
    );
    team.shutdown().await;
}

/// One user-message transcript, as the transcript-file tests store it.
fn transcript_of(texts: &[&str]) -> Arc<Transcript> {
    Arc::new(Transcript {
        messages: texts
            .iter()
            .map(|text| mnemo::provider::Message::text(mnemo::provider::Role::User, *text))
            .collect(),
    })
}

/// `team.json` decoded as raw JSON, to assert what is (not) embedded there.
fn ledger_json(dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join(TEAM_STATE_FILE)).expect("read team.json"))
        .expect("decode team.json")
}

#[test]
fn transcripts_are_saved_beside_the_ledger() {
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "trans0001");
    record.transcript = transcript_of(&["hello"]);
    persistence
        .save(&PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("save the ledger");

    let file = dir.path().join(TRANSCRIPTS_DIR).join("trans0001.json");
    let stored: Transcript = serde_json::from_slice(&std::fs::read(&file).expect("transcript file"))
        .expect("decode the transcript file");
    assert_eq!(stored.messages.len(), 1);
    assert_eq!(
        ledger_json(dir.path())["workers"][0]["transcript"]["messages"],
        json!([])
    );

    let loaded = TeamPersistence::new(dir.path())
        .load()
        .expect("load the ledger")
        .expect("some ledger");
    assert_eq!(loaded.workers[0].transcript.messages.len(), 1);
}

#[test]
fn an_unchanged_transcript_is_not_rewritten() {
    // Regression (PERF-7): the ledger is saved on every state change, so a
    // transcript that did not change must not be rewritten. The sentinel proves
    // it: an unchanged save leaves the file's bytes alone.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "steady001");
    record.transcript = transcript_of(&["hello"]);
    let team = PersistedTeam {
        workers: vec![record],
        slots: Some(4),
        usage: ProjectUsage::default(),
    };
    persistence.save(&team).expect("first save");
    let file = dir.path().join(TRANSCRIPTS_DIR).join("steady001.json");
    assert!(file.exists());

    std::fs::write(&file, b"sentinel").expect("overwrite with sentinel bytes");
    persistence.save(&team).expect("unchanged save");
    assert_eq!(
        std::fs::read(&file).expect("read the transcript file"),
        b"sentinel",
        "an unchanged transcript is not rewritten"
    );

    let mut changed = team.clone();
    changed.workers[0].transcript = transcript_of(&["hello"]);
    persistence.save(&changed).expect("changed save");
    let stored: Transcript = serde_json::from_slice(&std::fs::read(&file).expect("transcript file"))
        .expect("valid transcript file");
    assert_eq!(stored.messages.len(), 1, "a new transcript Arc is written");
}

#[test]
fn a_deleted_transcript_file_is_written_again() {
    // Regression: `written` is not the sole authority. team.json keeps only a
    // placeholder, so a transcript file deleted out of band must come back on
    // the next save even though the worker's transcript `Arc` never changed.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "vanish001");
    record.transcript = transcript_of(&["hello"]);
    let team = PersistedTeam {
        workers: vec![record],
        slots: Some(4),
        usage: ProjectUsage::default(),
    };
    persistence.save(&team).expect("first save");
    let file = dir.path().join(TRANSCRIPTS_DIR).join("vanish001.json");
    assert!(file.exists());

    std::fs::remove_file(&file).expect("delete the transcript file");
    persistence.save(&team).expect("restoring save");
    let stored: Transcript = serde_json::from_slice(&std::fs::read(&file).expect("restored file"))
        .expect("valid restored transcript");
    assert_eq!(stored.messages.len(), 1, "the deleted file is written again");
    let reloaded = TeamPersistence::new(dir.path())
        .load()
        .expect("load")
        .expect("some ledger");
    assert_eq!(
        reloaded.workers[0].transcript.messages.len(),
        1,
        "a restart still sees the conversation"
    );
}

#[test]
fn a_legacy_embedded_transcript_migrates_to_its_file() {
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let mut record = worker(root.path(), "legacy001");
    record.transcript = transcript_of(&["first", "second"]);
    let legacy = PersistedTeam {
        workers: vec![record],
        slots: Some(4),
        usage: ProjectUsage::default(),
    };
    std::fs::write(
        dir.path().join(TEAM_STATE_FILE),
        serde_json::to_vec(&legacy).expect("legacy JSON"),
    )
    .expect("write the legacy ledger");
    let file = dir.path().join(TRANSCRIPTS_DIR).join("legacy001.json");
    assert!(!file.exists());

    let persistence = TeamPersistence::new(dir.path());
    let loaded = persistence.load().expect("load").expect("some ledger");
    assert_eq!(loaded.workers[0].transcript.messages.len(), 2);

    persistence.save(&loaded).expect("migrating save");
    assert!(file.exists(), "the migrated transcript has its own file");
    assert_eq!(
        ledger_json(dir.path())["workers"][0]["transcript"]["messages"],
        json!([])
    );
    let reloaded = TeamPersistence::new(dir.path())
        .load()
        .expect("reload")
        .expect("some ledger");
    assert_eq!(reloaded.workers[0].transcript.messages.len(), 2);
}

#[test]
fn a_transcript_file_wins_over_the_embedded_one() {
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let mut record = worker(root.path(), "embedded1");
    record.transcript = transcript_of(&["embedded only"]);
    std::fs::write(
        dir.path().join(TEAM_STATE_FILE),
        serde_json::to_vec(&PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("ledger JSON"),
    )
    .expect("write the legacy ledger");
    let transcripts = dir.path().join(TRANSCRIPTS_DIR);
    std::fs::create_dir_all(&transcripts).expect("transcripts dir");
    std::fs::write(
        transcripts.join("embedded1.json"),
        serde_json::to_vec(&Transcript {
            messages: vec![
                mnemo::provider::Message::text(mnemo::provider::Role::User, "newer"),
                mnemo::provider::Message::text(mnemo::provider::Role::User, "newest"),
            ],
        })
        .expect("transcript JSON"),
    )
    .expect("write the transcript file");

    let loaded = TeamPersistence::new(dir.path())
        .load()
        .expect("load")
        .expect("some ledger");
    assert_eq!(loaded.workers[0].transcript.messages.len(), 2);
}

#[test]
fn a_removed_worker_loses_its_transcript_file() {
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut keep = worker(root.path(), "keepme001");
    keep.transcript = transcript_of(&["keep"]);
    let mut drop = worker(root.path(), "dropme001");
    drop.transcript = transcript_of(&["drop"]);
    persistence
        .save(&PersistedTeam {
            workers: vec![keep.clone(), drop],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("first save");
    let transcripts = dir.path().join(TRANSCRIPTS_DIR);
    assert!(transcripts.join("keepme001.json").exists());
    assert!(transcripts.join("dropme001.json").exists());

    persistence
        .save(&PersistedTeam {
            workers: vec![keep],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("second save");
    assert!(
        !transcripts.join("dropme001.json").exists(),
        "a removed worker's transcript file is deleted"
    );
    assert!(transcripts.join("keepme001.json").exists());
}

#[test]
fn a_failed_transcript_removal_is_retried() {
    // A denied removal keeps the id recorded, because an unknown file is
    // deliberately preserved and would otherwise never be removed.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "stubborn01");
    record.transcript = transcript_of(&["drop"]);
    persistence
        .save(&PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("first save");
    let file = dir.path().join(TRANSCRIPTS_DIR).join("stubborn01.json");

    std::fs::remove_file(&file).expect("remove the transcript file");
    std::fs::create_dir(&file).expect("block the transcript path");
    std::fs::write(file.join("child"), "blocker").expect("non-empty directory");
    persistence
        .save(&PersistedTeam {
            workers: Vec::new(),
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("a failed removal does not fail the save");

    std::fs::remove_dir_all(&file).expect("unblock the transcript path");
    std::fs::write(&file, "stale").expect("a stale transcript file");
    persistence
        .save(&PersistedTeam {
            workers: Vec::new(),
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("the retried removal succeeds");
    assert!(!file.exists(), "the kept entry retries and removes the file");
}

#[test]
fn a_transcript_this_instance_never_knew_survives_a_save() {
    // Two instances can share a state dir ("Open anyway"), so an unknown
    // `<id>.json` belongs to the other instance's worker, not to an orphan this
    // instance may delete.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut mine = worker(root.path(), "keepmine01");
    mine.transcript = transcript_of(&["mine"]);
    let team = PersistedTeam {
        workers: vec![mine],
        slots: Some(4),
        usage: ProjectUsage::default(),
    };
    persistence.save(&team).expect("first save");
    let transcripts = dir.path().join(TRANSCRIPTS_DIR);
    let theirs = transcripts.join("otherinst1.json");
    let bytes = serde_json::to_vec(&Transcript {
        messages: vec![mnemo::provider::Message::text(
            mnemo::provider::Role::User,
            "theirs",
        )],
    })
    .expect("their transcript JSON");
    std::fs::write(&theirs, &bytes).expect("another instance's transcript");

    persistence.save(&team).expect("second save");
    assert_eq!(
        std::fs::read(&theirs).expect("their transcript survives"),
        bytes,
        "a transcript this instance never wrote is left alone"
    );
    assert!(transcripts.join("keepmine01.json").exists());
}

#[test]
fn a_corrupt_transcript_file_keeps_the_embedded_one() {
    // Decode failure only: the bytes are damaged, so the file is kept aside as
    // `.corrupt` and the embedded transcript stands until the next save.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let mut record = worker(root.path(), "broken0001");
    record.transcript = transcript_of(&["survives"]);
    std::fs::write(
        dir.path().join(TEAM_STATE_FILE),
        serde_json::to_vec(&PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("ledger JSON"),
    )
    .expect("write the ledger");
    let transcripts = dir.path().join(TRANSCRIPTS_DIR);
    std::fs::create_dir_all(&transcripts).expect("transcripts dir");
    let file = transcripts.join("broken0001.json");
    std::fs::write(&file, "not json").expect("corrupt transcript file");

    let persistence = TeamPersistence::new(dir.path());
    let loaded = persistence.load().expect("load").expect("some ledger");
    assert_eq!(
        loaded.workers[0].transcript.messages.len(),
        1,
        "a corrupt file keeps the embedded transcript"
    );
    assert_eq!(
        std::fs::read(transcripts.join("broken0001.json.corrupt")).expect("the kept bytes"),
        b"not json".to_vec(),
        "the damaged bytes are kept aside, not destroyed"
    );

    persistence.save(&loaded).expect("repairing save");
    let stored: Transcript = serde_json::from_slice(&std::fs::read(&file).expect("repaired file"))
        .expect("valid transcript file");
    assert_eq!(stored.messages.len(), 1);
}

#[test]
fn a_worker_whose_transcript_is_damaged_is_quarantined_not_deleted() {
    // One damaged conversation must not take the rest of the ledger with it:
    // its bytes are kept aside as `.corrupt` and its record is flagged, while
    // every other worker still loads its own transcript file.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut damaged = worker(root.path(), "damaged001");
    damaged.transcript = transcript_of(&["the embedded damaged word"]);
    let mut healthy = worker(root.path(), "healthy001");
    healthy.transcript = transcript_of(&["the embedded healthy word"]);
    persistence
        .save(&PersistedTeam {
            workers: vec![damaged, healthy],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("first save");
    let transcripts = dir.path().join(TRANSCRIPTS_DIR);
    std::fs::write(transcripts.join("damaged001.json"), "not json")
        .expect("corrupt transcript file");
    std::fs::write(
        transcripts.join("healthy001.json"),
        serde_json::to_vec(&transcript_of(&["the newer healthy word"]).as_ref())
            .expect("transcript JSON"),
    )
    .expect("the healthy worker's file");

    let reopened = TeamPersistence::new(dir.path());
    let loaded = reopened.load().expect("load").expect("some ledger");
    let damaged = loaded
        .workers
        .iter()
        .find(|worker| worker.id == "damaged001")
        .expect("the damaged worker still loads");
    assert_eq!(
        damaged.transcript.messages.len(),
        0,
        "the damaged worker's placeholder stands"
    );
    assert!(
        damaged
            .error
            .as_deref()
            .is_some_and(|error| error.contains("damaged001.json.corrupt")),
        "the damage is flagged with the kept file: {:?}",
        damaged.error
    );
    assert_eq!(
        std::fs::read(transcripts.join("damaged001.json.corrupt")).expect("the kept bytes"),
        b"not json".to_vec(),
        "the damaged bytes are kept, not deleted"
    );
    let healthy = loaded
        .workers
        .iter()
        .find(|worker| worker.id == "healthy001")
        .expect("the healthy worker loads");
    assert_eq!(
        healthy.transcript.messages[0].content.as_text(),
        "the newer healthy word",
        "the rest of the ledger keeps its own transcript"
    );
    assert!(healthy.error.is_none(), "{:?}", healthy.error);
}

#[test]
fn a_corrupt_transcript_is_kept_aside() {
    // A saved conversation whose file is damaged must not vanish silently: the
    // file is renamed aside, the record is flagged, and the next save leaves no
    // empty file behind to hide it.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "damaged001");
    record.transcript = transcript_of(&["hello"]);
    persistence
        .save(&PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("first save");
    let transcripts = dir.path().join(TRANSCRIPTS_DIR);
    let file = transcripts.join("damaged001.json");
    assert!(file.exists());
    std::fs::write(&file, "not json").expect("corrupt transcript file");

    let reopened = TeamPersistence::new(dir.path());
    let loaded = reopened.load().expect("load").expect("some ledger");
    assert_eq!(
        loaded.workers[0].transcript.messages.len(),
        0,
        "the placeholder stands"
    );
    let error = loaded.workers[0]
        .error
        .clone()
        .expect("the damage is flagged");
    assert!(
        error.contains("damaged001.json.corrupt"),
        "the flag names the kept file: {error}"
    );
    let kept = transcripts.join("damaged001.json.corrupt");
    assert_eq!(
        std::fs::read(&kept).expect("the kept bytes"),
        b"not json".to_vec()
    );
    assert!(!file.exists(), "the damaged file is moved aside");

    reopened.save(&loaded).expect("repairing save");
    assert!(
        !file.exists(),
        "an empty transcript does not recreate the file"
    );
}

#[test]
fn a_lost_conversation_keeps_the_earlier_error_too() {
    // An error the worker already carried must not hide the loss.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "bothloss01");
    record.transcript = transcript_of(&["hello"]);
    record.error = Some("the last merge failed".to_string());
    persistence
        .save(&PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("first save");
    let file = dir.path().join(TRANSCRIPTS_DIR).join("bothloss01.json");
    std::fs::remove_file(&file).expect("delete the conversation file");

    let loaded = TeamPersistence::new(dir.path())
        .load()
        .expect("load")
        .expect("some ledger");
    let error = loaded.workers[0]
        .error
        .clone()
        .expect("the loss is flagged beside the earlier error");
    assert!(
        error.contains("saved conversation is missing"),
        "the loss is named: {error}"
    );
    assert!(
        error.contains("the last merge failed"),
        "the earlier error is kept: {error}"
    );
}

#[test]
fn a_transcript_that_became_empty_rewrites_its_file() {
    // The other half of the skip rule: a worker whose file exists is rewritten,
    // so a transcript that really became empty cannot leave stale content
    // winning.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "emptied001");
    record.transcript = transcript_of(&["hello"]);
    let mut team = PersistedTeam {
        workers: vec![record],
        slots: Some(4),
        usage: ProjectUsage::default(),
    };
    persistence.save(&team).expect("first save");
    let file = dir.path().join(TRANSCRIPTS_DIR).join("emptied001.json");
    assert!(file.exists());

    team.workers[0].transcript = Arc::default();
    persistence.save(&team).expect("emptying save");
    let stored: Transcript =
        serde_json::from_slice(&std::fs::read(&file).expect("the emptied file"))
            .expect("valid transcript");
    assert_eq!(stored.messages.len(), 0, "the stale content is replaced");

    let loaded = TeamPersistence::new(dir.path())
        .load()
        .expect("load")
        .expect("some ledger");
    assert_eq!(loaded.workers[0].transcript.messages.len(), 0);
    assert!(
        loaded.workers[0].error.is_none(),
        "an empty transcript is not a loss: {:?}",
        loaded.workers[0].error
    );
}

#[test]
fn a_missing_conversation_is_flagged_not_recreated() {
    // A deleted conversation file must stay visible: the record is flagged and
    // no empty file is written in its place, which would make the loss look
    // like a worker that never spoke.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "lostconv01");
    record.transcript = transcript_of(&["hello"]);
    record.requests = 3;
    persistence
        .save(&PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("first save");
    let file = dir.path().join(TRANSCRIPTS_DIR).join("lostconv01.json");
    assert!(file.exists());
    std::fs::remove_file(&file).expect("delete the conversation file");

    let reopened = TeamPersistence::new(dir.path());
    let loaded = reopened.load().expect("load").expect("some ledger");
    assert!(loaded.workers[0].transcript.messages.is_empty());
    let error = loaded.workers[0]
        .error
        .clone()
        .expect("the lost conversation is flagged");
    assert_eq!(
        loaded.workers[0].saved_messages, 0,
        "the in-memory record never carries the saved count"
    );
    assert!(
        error.contains("lostconv01"),
        "the flag names the missing file: {error}"
    );

    reopened.save(&loaded).expect("save the loaded ledger");
    assert!(
        !file.exists(),
        "an empty transcript does not recreate a missing file"
    );

    let again = TeamPersistence::new(dir.path())
        .load()
        .expect("load")
        .expect("some ledger");
    assert!(
        again.workers[0].error.is_some(),
        "a fresh load still flags the loss"
    );
}

#[test]
fn a_new_worker_is_not_flagged_and_gets_no_file() {
    // A worker that never ran has nothing to lose: no flag, and an empty
    // transcript needs no file.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "fresh00001");
    record.requests = 0;
    record.turns = 0;
    record.brief_sent = false;
    record.transcript = Arc::default();
    persistence
        .save(&PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("save the ledger");
    assert!(!dir
        .path()
        .join(TRANSCRIPTS_DIR)
        .join("fresh00001.json")
        .exists());

    let loaded = TeamPersistence::new(dir.path())
        .load()
        .expect("load")
        .expect("some ledger");
    assert!(
        loaded.workers[0].error.is_none(),
        "a worker that never ran is not flagged: {:?}",
        loaded.workers[0].error
    );
}

#[test]
fn a_worker_interrupted_in_its_first_turn_is_not_flagged() {
    // A worker stopped or interrupted during its first turn has requests but
    // never saved a conversation, which is not a loss: only a file the ledger
    // recorded as written can go missing.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "interrupted1");
    record.requests = 3;
    record.turns = 0;
    record.brief_sent = true;
    record.transcript = Arc::default();
    persistence
        .save(&PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("save the ledger");
    let file = dir
        .path()
        .join(TRANSCRIPTS_DIR)
        .join("interrupted1.json");
    assert!(!file.exists(), "an empty transcript gets no file");

    let loaded = TeamPersistence::new(dir.path())
        .load()
        .expect("load")
        .expect("some ledger");
    assert!(
        loaded.workers[0].error.is_none(),
        "nothing was saved, so nothing is missing: {:?}",
        loaded.workers[0].error
    );
    assert_eq!(loaded.workers[0].saved_messages, 0);
    assert!(!file.exists());
}

#[test]
fn a_damaged_transcript_that_cannot_be_moved_refuses_to_load() {
    // If the damaged file cannot be kept aside, the load must refuse: the open
    // save would otherwise replace the only copy of the bytes.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let ledger = PersistedTeam {
        workers: vec![worker(root.path(), "stuck00001")],
        slots: Some(4),
        usage: ProjectUsage::default(),
    };
    std::fs::write(
        dir.path().join(TEAM_STATE_FILE),
        serde_json::to_vec(&ledger).expect("ledger JSON"),
    )
    .expect("write the ledger");
    let transcripts = dir.path().join(TRANSCRIPTS_DIR);
    std::fs::create_dir_all(&transcripts).expect("transcripts dir");
    let file = transcripts.join("stuck00001.json");
    std::fs::write(&file, "not json").expect("corrupt transcript file");
    let blocked = transcripts.join("stuck00001.json.corrupt");
    std::fs::create_dir(&blocked).expect("block the corrupt path");
    std::fs::write(blocked.join("child"), "blocker").expect("non-empty directory");

    let error = TeamPersistence::new(dir.path())
        .load()
        .expect_err("the load refuses to overwrite the damaged bytes");
    assert!(
        error.contains("stuck00001"),
        "the failure names the worker: {error}"
    );
    assert_eq!(
        std::fs::read(&file).expect("the original bytes"),
        b"not json".to_vec(),
        "the damaged bytes are still there"
    );
}

#[test]
fn a_transcript_read_failure_refuses_to_load() {
    // A read that does not succeed must fail the load: the ledger holds only a
    // placeholder, so the save that follows an open would erase the
    // conversation with it.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "denied0001");
    record.transcript = transcript_of(&["first"]);
    persistence
        .save(&PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("first save");
    let file = dir.path().join(TRANSCRIPTS_DIR).join("denied0001.json");
    std::fs::remove_file(&file).expect("remove the transcript file");
    std::fs::create_dir(&file).expect("make the transcript path unreadable");

    let error = TeamPersistence::new(dir.path())
        .load()
        .expect_err("the load refuses to continue");
    assert!(
        error.contains("denied0001"),
        "the failure names the worker: {error}"
    );
    assert!(file.is_dir(), "the unreadable path is left untouched");
}

#[test]
fn a_non_alphanumeric_worker_id_stays_embedded() {
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut odd = worker(root.path(), "worker-1");
    odd.transcript = transcript_of(&["stays embedded"]);
    let mut plain = worker(root.path(), "alnum0001");
    plain.transcript = transcript_of(&["moves out"]);
    persistence
        .save(&PersistedTeam {
            workers: vec![odd, plain],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("save the ledger");

    let transcripts = dir.path().join(TRANSCRIPTS_DIR);
    assert!(
        !transcripts.join("worker-1.json").exists(),
        "a worker id that cannot name a file stays in team.json"
    );
    assert!(transcripts.join("alnum0001.json").exists());
    assert_eq!(
        ledger_json(dir.path())["workers"][0]["transcript"]["messages"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
}

#[test]
fn a_failed_transcript_write_leaves_the_ledger_untouched() {
    // A directory where the transcript file belongs makes the rename fail on
    // both platforms; the save must report it before replacing team.json.
    let dir = tempfile::tempdir().expect("ledger dir");
    let root = tempfile::tempdir().expect("workspace");
    let persistence = TeamPersistence::new(dir.path());
    let mut record = worker(root.path(), "blocked01");
    record.transcript = transcript_of(&["first"]);
    let mut team = PersistedTeam {
        workers: vec![record],
        slots: Some(4),
        usage: ProjectUsage::default(),
    };
    persistence.save(&team).expect("first save");
    let ledger_path = dir.path().join(TEAM_STATE_FILE);
    let before = std::fs::read(&ledger_path).expect("read team.json");

    let file = dir.path().join(TRANSCRIPTS_DIR).join("blocked01.json");
    std::fs::remove_file(&file).expect("remove the transcript file");
    std::fs::create_dir(&file).expect("block the transcript file path");
    team.workers[0].transcript = transcript_of(&["second"]);
    team.slots = Some(8);
    let error = persistence.save(&team).expect_err("the transcript write fails");
    assert!(
        error.contains("transcript"),
        "the failure names the transcript write: {error}"
    );
    assert_eq!(
        std::fs::read(&ledger_path).expect("read team.json"),
        before,
        "team.json is not replaced when a transcript write fails"
    );
    // Unblock the path first: an unreadable transcript correctly refuses a load.
    std::fs::remove_dir(&file).expect("unblock the transcript path");
    assert_eq!(
        TeamPersistence::new(dir.path())
            .load()
            .expect("load")
            .expect("some ledger")
            .slots,
        Some(4),
        "the previous ledger still stands"
    );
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

#[tokio::test]
async fn cleanup_keeps_branches_and_dirty_work_but_removes_clean_checkouts() {
    let repo = tempfile::tempdir().expect("repo");
    let state = tempfile::tempdir().expect("state");
    let root = repo.path();
    lifecycle_git(root, &["init", "-b", "wt/test"]);
    lifecycle_git(root, &["config", "user.name", "Test"]);
    lifecycle_git(root, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(root.join("file.txt"), "base\n").expect("base");
    lifecycle_git(root, &["add", "file.txt"]);
    lifecycle_git(root, &["commit", "-m", "base"]);
    let (clean_path, clean_branch) = provision_agent_worktree(
        root.to_path_buf(),
        "clean001".to_string(),
        "wt/test".to_string(),
    )
    .await
    .expect("clean worktree");
    let (dirty_path, dirty_branch) = provision_agent_worktree(
        root.to_path_buf(),
        "dirty002".to_string(),
        "wt/test".to_string(),
    )
    .await
    .expect("dirty worktree");
    std::fs::write(clean_path.join("file.txt"), "worker\n").expect("clean edit");
    lifecycle_git(&clean_path, &["add", "file.txt"]);
    lifecycle_git(&clean_path, &["commit", "-m", "clean change"]);
    std::fs::write(dirty_path.join("uncommitted.txt"), "keep me\n").expect("dirty edit");
    let clean = cleanup_worker(
        "clean001",
        &clean_branch,
        &clean_path,
        WorkerStatus::Stopped,
    );
    let dirty = cleanup_worker(
        "dirty002",
        &dirty_branch,
        &dirty_path,
        WorkerStatus::InReview,
    );
    let persistence = TeamPersistence::new(state.path());
    persistence
        .save(&PersistedTeam {
            workers: vec![clean.clone(), dirty.clone()],
            slots: Some(4),
            usage: ProjectUsage::default(),
        })
        .expect("ledger");

    let report = cleanup_workspace(
        root,
        state.path(),
        &state.path().join("dispatch_routing.jsonl"),
        &[],
    )
    .await
    .expect("cleanup");
    assert_eq!(report.removed, vec![clean_branch.clone()]);
    assert!(report
        .skipped
        .iter()
        .any(|reason| reason.contains("uncommitted")));
    assert!(!clean_path.exists());
    assert!(dirty_path.join("uncommitted.txt").exists());
    let restored = persistence.load().expect("ledger").expect("saved team");
    assert_eq!(restored.slots, Some(4));
    let cleaned = restored
        .workers
        .iter()
        .find(|worker| worker.id == clean.id)
        .expect("clean record");
    assert_eq!(cleaned.status, WorkerStatus::Cancelled);
    assert!(cleaned.worktree.as_os_str().is_empty());
    let dirty_after = restored
        .workers
        .iter()
        .find(|worker| worker.id == dirty.id)
        .expect("dirty record");
    assert_eq!(dirty_after.status, WorkerStatus::InReview);
    assert!(dirty_after.worktree.exists());
    let diff = crate::mnemo2::workbench::worker_diff(root, cleaned)
        .await
        .expect("the cleaned branch remains reviewable");
    assert_eq!(diff.total_files, 1);
    assert!(phase3::git_value(root, &["rev-parse", &clean_branch])
        .await
        .is_ok());
    assert!(phase3::git_value(root, &["rev-parse", &dirty_branch])
        .await
        .is_ok());
}

#[tokio::test]
async fn the_lead_clean_check_ignores_plans_but_the_worker_check_does_not() {
    let repo = tempfile::tempdir().expect("repo");
    let root = repo.path();
    lifecycle_git(root, &["init", "-b", "wt/test"]);
    lifecycle_git(root, &["config", "user.name", "Test"]);
    lifecycle_git(root, &["config", "user.email", "test@example.invalid"]);
    std::fs::create_dir_all(root.join(".coding/plans")).expect("plans dir");
    std::fs::create_dir_all(root.join(".coding/knowledge")).expect("knowledge dir");
    std::fs::write(root.join("file.txt"), "base").expect("base");
    std::fs::write(root.join(".coding/plans/tracked.md"), "plan").expect("tracked plan");
    std::fs::write(root.join(".coding/plans/moved.md"), "plan").expect("moved plan");
    lifecycle_git(root, &["add", "."]);
    lifecycle_git(root, &["commit", "-m", "base"]);

    // Edited, new, renamed, and staged plan files do not dirty the lead.
    std::fs::write(root.join(".coding/plans/tracked.md"), "edited").expect("edit plan");
    std::fs::write(root.join(".coding/plans/new.md"), "new").expect("new plan");
    lifecycle_git(
        root,
        &["mv", ".coding/plans/moved.md", ".coding/plans/renamed.md"],
    );
    phase3::require_clean_lead(root, "lead")
        .await
        .expect("plans are ignored");
    let strict = phase3::require_clean(root, "worker")
        .await
        .expect_err("strict check");
    assert!(strict.contains("must be clean"), "{strict}");

    // Knowledge records are lead bookkeeping too; a source change still
    // blocks.
    std::fs::write(root.join(".coding/knowledge/note.md"), "note").expect("knowledge");
    phase3::require_clean_lead(root, "lead")
        .await
        .expect("knowledge records are lead bookkeeping too");
    std::fs::remove_file(root.join(".coding/knowledge/note.md")).expect("remove note");
    std::fs::create_dir_all(root.join(".coding/openspec/specs/importer"))
        .expect("OpenSpec dir");
    std::fs::write(
        root.join(".coding/openspec/specs/importer/spec.md"),
        "# Importer\n",
    )
    .expect("OpenSpec spec");
    phase3::require_clean_lead(root, "lead")
        .await
        .expect("OpenSpec specs and archives are lead bookkeeping too");
    std::fs::remove_dir_all(root.join(".coding/openspec")).expect("remove OpenSpec dir");
    std::fs::write(root.join("file.txt"), "changed").expect("change source");
    phase3::require_clean_lead(root, "lead")
        .await
        .expect_err("source change");
    lifecycle_git(root, &["checkout", "--", "file.txt"]);
    // A rename out of the plans dir is not a plan-only change.
    lifecycle_git(root, &["mv", ".coding/plans/renamed.md", "stolen.md"]);
    phase3::require_clean_lead(root, "lead")
        .await
        .expect_err("rename out of plans");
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

fn init_git(root: &std::path::Path) {
    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Mnemo2 Test"]);
    run_git(root, &["config", "user.email", "mnemo2@example.invalid"]);
    std::fs::write(root.join("README.md"), "seed\n").expect("seed file");
    std::fs::write(root.join(".gitignore"), ".worktrees/\n.coding/\n")
        .expect("ignore worktrees and state");
    run_git(root, &["add", "README.md", ".gitignore"]);
    run_git(root, &["commit", "-m", "seed"]);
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
        claude_agent_effort: None,
        claude_agent_id: None,
        claude_agent_transcript: None,
        claude_agent_run_floor: None,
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
        report_delivered: false,
        findings: Vec::new(),
        review: None,
        review_rounds: 0,
        review_turns: None,
        fix_rounds: 0,
        audits: 0,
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
    root: &std::path::Path,
    state: &std::path::Path,
    workers: Vec<WorkerRecord>,
) -> TeamRuntime {
    let config = tempfile::tempdir().expect("config");
    open_test_team_with_config(root, state, workers, config.path()).await
}

async fn open_test_team_with_config(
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
            usage: ProjectUsage::default(),
        })
        .expect("save the team ledger");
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
        classifier: None,
        routing_log_path: Some(state.join("dispatch_routing.jsonl")),
        slots: Some(2),
        models: Vec::new(),
        pricing: Vec::new(),
    })
    .await
    .expect("open the test team")
}

async fn worker_check_fixture(
    id: &str,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    TeamRuntime,
    WorkerRecord,
) {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let worker = worker(root.path(), id);
    provision_agent_worktree(
        root.path().to_path_buf(),
        id.to_string(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker worktree");
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    (root, state, team, worker)
}

fn shell_result(exit_code: i64, tree_before: Option<&str>, tree_after: Option<&str>) -> ToolResult {
    let mut data = json!({ "exit_code": exit_code });
    if let Some(tree) = tree_before {
        data["tree_before"] = json!(tree);
    }
    if let Some(tree) = tree_after {
        data["tree_after"] = json!(tree);
    }
    ToolResult::success("command ran").with_data(data)
}

/// The repository's own allow-list, as `load_check_commands` trims it.
fn allow_list() -> Vec<String> {
    vec![
        "cargo test --workspace".to_string(),
        "cargo clippy --workspace --all-targets".to_string(),
        "npm test --workspace mnemo2".to_string(),
        "npm run check --workspace mnemo2".to_string(),
    ]
}

async fn finish_worker_checks(
    team: &TeamRuntime,
    worker: &WorkerRecord,
    mut observations: HashMap<String, String>,
) {
    CheckRecorder::new(
        &team.records,
        &team.usage,
        &team.save_lock,
        &team.persistence,
    )
    .record_worker_checks(
        &team.merge_lock,
        &worker.id,
        worker.generation,
        &mut observations,
    )
    .await;
}

#[test]
fn check_allow_list_comes_only_from_valid_lead_root_config() {
    let lead = tempfile::tempdir().expect("lead root");
    let worker = tempfile::tempdir().expect("worker checkout");
    std::fs::create_dir_all(worker.path().join(".coding")).expect("worker coding dir");
    std::fs::write(
        worker.path().join(".coding/checks.toml"),
        "commands = [\"cargo test --workspace\"]\n",
    )
    .expect("worker allow-list");
    assert!(
        super::spawn::load_check_commands(lead.path()).is_empty(),
        "a worker-local file must not enable automatic checks"
    );

    std::fs::create_dir_all(lead.path().join(".coding")).expect("lead coding dir");
    std::fs::write(
        lead.path().join(".coding/checks.toml"),
        "commands = [\"  cargo test --workspace  \"]\n",
    )
    .expect("lead allow-list");
    assert_eq!(
        super::spawn::load_check_commands(lead.path()).as_slice(),
        ["cargo test --workspace".to_string()]
    );

    let invalid_commands = [
        "",
        "   ",
        "cargo test --workspace; echo no",
        "cargo test --workspace | Select-String x",
        "cargo test --workspace && echo no",
        "cargo test --workspace > log.txt",
        "cargo test --workspace < input.txt",
        "cargo test --workspace `echo no`",
        "cargo test --workspace $(echo no)",
        "cargo\ntest --workspace",
        "cargo\rtest --workspace",
        "cargo\ttest --workspace",
    ];
    let encoded = invalid_commands
        .iter()
        .map(|command| format!("{command:?}"))
        .chain([r#""cargo test --workspace""#.to_string()])
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(
        lead.path().join(".coding/checks.toml"),
        format!("commands = [{encoded}]\n"),
    )
    .expect("compound lead allow-list");
    let commands = super::spawn::load_check_commands(lead.path());
    assert_eq!(
        commands.as_slice(),
        ["cargo test --workspace".to_string()],
        "every empty, compound, or control-character entry is dropped"
    );
    let checkout = tempfile::tempdir().expect("checkout");
    let tree = "0123456789abcdef0123456789abcdef01234567";
    for command in invalid_commands {
        assert_eq!(
            counted_check(
                "shell",
                &json!({ "command": command }),
                &shell_result(0, Some(tree), Some(tree)),
                checkout.path(),
                &commands,
            ),
            None,
            "invalid allow-list entry {command:?} must never count"
        );
    }

    std::fs::write(lead.path().join(".coding/checks.toml"), "commands = 42\n")
        .expect("malformed lead allow-list");
    assert!(
        super::spawn::load_check_commands(lead.path()).is_empty(),
        "a malformed file disables automatic checks"
    );
}

#[test]
fn counted_check_accepts_only_allow_listed_unchanging_runs() {
    let checkout = tempfile::tempdir().expect("checkout");
    let checkout = checkout.path();
    let foreign = tempfile::tempdir().expect("foreign cwd");
    let allowed = allow_list();
    let tree = "0123456789abcdef0123456789abcdef01234567";
    let listed = json!({ "command": "cargo test --workspace" });
    // An allow-listed command, exit 0, no cwd, equal trees: counted.
    assert_eq!(
        counted_check(
            "shell",
            &listed,
            &shell_result(0, Some(tree), Some(tree)),
            checkout,
            &allowed,
        ),
        Some(("cargo test --workspace".to_string(), tree.to_string()))
    );
    // Only leading and trailing whitespace is trimmed; internal bytes matter.
    assert_eq!(
        counted_check(
            "shell",
            &json!({ "command": "  cargo test --workspace  " }),
            &shell_result(0, Some(tree), Some(tree)),
            checkout,
            &allowed,
        ),
        Some(("cargo test --workspace".to_string(), tree.to_string()))
    );
    for command in ["cargo\ntest --workspace", "cargo  test --workspace"] {
        assert_eq!(
            counted_check(
                "shell",
                &json!({ "command": command }),
                &shell_result(0, Some(tree), Some(tree)),
                checkout,
                &allowed,
            ),
            None,
            "{command:?} must not count"
        );
    }
    // A cwd that canonicalizes to the checkout root still counts.
    assert_eq!(
        counted_check(
            "shell",
            &json!({ "command": "cargo test --workspace", "cwd": checkout.display().to_string() }),
            &shell_result(0, Some(tree), Some(tree)),
            checkout,
            &allowed,
        ),
        Some(("cargo test --workspace".to_string(), tree.to_string()))
    );
    // Not on the allow-list.
    assert_eq!(
        counted_check(
            "shell",
            &json!({ "command": "cargo test --workspace --no-run" }),
            &shell_result(0, Some(tree), Some(tree)),
            checkout,
            &allowed,
        ),
        None
    );
    // A foreign cwd is never the worker's checkout.
    assert_eq!(
        counted_check(
            "shell",
            &json!({ "command": "cargo test --workspace", "cwd": foreign.path().display().to_string() }),
            &shell_result(0, Some(tree), Some(tree)),
            checkout,
            &allowed,
        ),
        None
    );
    // Missing tree fields — the run was not measured.
    assert_eq!(
        counted_check(
            "shell",
            &listed,
            &shell_result(0, None, None),
            checkout,
            &allowed,
        ),
        None
    );
    // The tree changed while the command ran.
    assert_eq!(
        counted_check(
            "shell",
            &listed,
            &shell_result(0, Some(tree), Some("fedcba9876543210")),
            checkout,
            &allowed,
        ),
        None
    );
    // A non-zero exit code.
    assert_eq!(
        counted_check(
            "shell",
            &listed,
            &shell_result(1, Some(tree), Some(tree)),
            checkout,
            &allowed,
        ),
        None
    );
    // A failed tool result.
    assert_eq!(
        counted_check(
            "shell",
            &listed,
            &ToolResult::error("tool failed")
                .with_data(json!({ "exit_code": 0, "tree_before": tree, "tree_after": tree })),
            checkout,
            &allowed,
        ),
        None
    );
    // Another tool never counts.
    assert_eq!(
        counted_check(
            "file_read",
            &listed,
            &shell_result(0, Some(tree), Some(tree)),
            checkout,
            &allowed,
        ),
        None
    );
}

#[tokio::test]
async fn a_worker_run_check_on_the_committed_tree_is_recorded() {
    let (_root, _state, team, worker) = worker_check_fixture("workercheck1").await;
    std::fs::write(worker.worktree.join("checked.txt"), "checked\n").expect("worker edit");
    let index = phase3::git_value(&worker.worktree, &["rev-parse", "--git-path", "index"])
        .await
        .expect("locate the real index");
    let index = std::path::PathBuf::from(index);
    let index = if index.is_absolute() {
        index
    } else {
        worker.worktree.join(index)
    };
    let index_before = std::fs::read(&index).expect("read the real index");
    let tree = phase3::content_tree(&worker.worktree)
        .await
        .expect("hash the worker content");
    assert_eq!(
        std::fs::read(&index).expect("reread the real index"),
        index_before,
        "content_tree must not change the worker's real index"
    );
    let allowed = allow_list();
    let (name, observed_tree) = counted_check(
        "shell",
        &json!({ "command": "cargo test --workspace" }),
        &shell_result(0, Some(&tree), Some(&tree)),
        &worker.worktree,
        &allowed,
    )
    .expect("the measured passing command counts");
    run_git(&worker.worktree, &["add", "checked.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");

    finish_worker_checks(&team, &worker, HashMap::from([(name, observed_tree)])).await;

    let recorded = team.worker(&worker.id).await.expect("worker record");
    assert_eq!(recorded.checks.len(), 1);
    let check = &recorded.checks[0];
    assert_eq!(check.name, "cargo test --workspace");
    assert_eq!(check.status, "passed");
    assert_eq!(check.tip, tip);
    let detail = check.detail.as_deref().expect("worker detail");
    assert!(detail.contains("run by the worker"), "{detail}");
    assert!(detail.contains(&tip[..7]), "{detail}");
    let persisted = team
        .persistence
        .load()
        .expect("load the persisted team")
        .expect("persisted team");
    let persisted_worker = persisted
        .workers
        .iter()
        .find(|record| record.id == worker.id)
        .expect("persisted worker");
    assert_eq!(persisted_worker.checks.len(), 1);
    assert_eq!(persisted_worker.checks[0].tip, tip);
    team.shutdown().await;
}

#[tokio::test]
async fn a_check_run_before_a_later_edit_is_not_recorded() {
    let (_root, _state, team, worker) = worker_check_fixture("workercheck2").await;
    std::fs::write(worker.worktree.join("checked.txt"), "tested\n").expect("tested edit");
    let tested_tree = phase3::content_tree(&worker.worktree)
        .await
        .expect("hash the tested tree");
    let allowed = allow_list();
    let (name, observed_tree) = counted_check(
        "shell",
        &json!({ "command": "cargo test --workspace" }),
        &shell_result(0, Some(&tested_tree), Some(&tested_tree)),
        &worker.worktree,
        &allowed,
    )
    .expect("the measured passing command counts");
    std::fs::write(worker.worktree.join("checked.txt"), "edited later\n")
        .expect("edit after the test");
    run_git(&worker.worktree, &["add", "checked.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "commit the later edit"]);

    finish_worker_checks(&team, &worker, HashMap::from([(name, observed_tree)])).await;

    let recorded = team.worker(&worker.id).await.expect("worker record");
    assert!(
        recorded.checks.is_empty(),
        "a different committed tree must not inherit the earlier run: {:?}",
        recorded.checks
    );
    team.shutdown().await;
}

#[tokio::test]
async fn a_failed_foreign_or_unmeasured_run_is_not_recorded() {
    let (_root, _state, team, worker) = worker_check_fixture("workercheck3").await;
    let foreign = tempfile::tempdir().expect("foreign cwd");
    std::fs::write(worker.worktree.join("checked.txt"), "committed\n").expect("worker edit");
    run_git(&worker.worktree, &["add", "checked.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tree = phase3::content_tree(&worker.worktree)
        .await
        .expect("hash the committed tree");
    let allowed = allow_list();
    let cases = [
        (
            json!({ "command": "cargo test --workspace" }),
            shell_result(1, Some(&tree), Some(&tree)),
        ),
        (
            json!({
                "command": "cargo test --workspace",
                "cwd": foreign.path().display().to_string(),
            }),
            shell_result(0, Some(&tree), Some(&tree)),
        ),
        (
            json!({ "command": "cargo test --workspace" }),
            shell_result(0, None, None),
        ),
        (
            json!({ "command": "cargo test --workspace --no-run" }),
            shell_result(0, Some(&tree), Some(&tree)),
        ),
        (
            json!({ "command": "cargo test --workspace" }),
            shell_result(0, Some(&tree), Some("fedcba9876543210")),
        ),
    ];
    let mut observations = HashMap::new();
    for (args, result) in &cases {
        if let Some((name, observed_tree)) =
            counted_check("shell", args, result, &worker.worktree, &allowed)
        {
            observations.insert(name, observed_tree);
        }
    }

    finish_worker_checks(&team, &worker, observations).await;

    let recorded = team.worker(&worker.id).await.expect("worker record");
    assert!(recorded.checks.is_empty(), "{:?}", recorded.checks);
    team.shutdown().await;
}

#[tokio::test]
async fn a_lead_check_with_the_same_name_still_replaces_it() {
    let (_root, _state, team, worker) = worker_check_fixture("workercheck4").await;
    std::fs::write(worker.worktree.join("checked.txt"), "committed\n").expect("worker edit");
    run_git(&worker.worktree, &["add", "checked.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tree = phase3::content_tree(&worker.worktree)
        .await
        .expect("hash the committed tree");
    let allowed = allow_list();
    let (name, observed_tree) = counted_check(
        "shell",
        &json!({ "command": "cargo test --workspace" }),
        &shell_result(0, Some(&tree), Some(&tree)),
        &worker.worktree,
        &allowed,
    )
    .expect("the measured passing command counts");
    finish_worker_checks(&team, &worker, HashMap::from([(name.clone(), observed_tree)])).await;

    let recorded = team
        .record_check(
            &worker.id,
            name,
            "passed".to_string(),
            Some("recorded by the lead".to_string()),
        )
        .await
        .expect("the lead check replaces the worker observation");

    assert_eq!(recorded.checks.len(), 1);
    assert_eq!(recorded.checks[0].name, "cargo test --workspace");
    assert_eq!(
        recorded.checks[0].detail.as_deref(),
        Some("recorded by the lead")
    );
    team.shutdown().await;
}

/// A real `shell` tool call with equal `tree_before`/`tree_after` fields rides
/// the whole pump path: the worker session executes the command for real, the
/// pump keeps the observation, and the finished turn records the check bound
/// to the committed tip.
#[tokio::test]
async fn a_real_shell_check_run_records_a_check_at_turn_end() {
    let (root, _state, _config, team, mut events) = report_streak_team(vec![tool_call_batch(
        "check-1",
        "shell",
        r#"{"command":"git status","purpose":"verify the checkout"}"#,
    )])
    .await;
    std::fs::create_dir_all(root.path().join(".coding")).expect("checks dir");
    std::fs::write(
        root.path().join(".coding/checks.toml"),
        "commands = [\"git status\"]\n",
    )
    .expect("checks.toml");
    let worker = team
        .dispatch("run the allowed check".to_string(), None)
        .await
        .expect("the worker dispatches");
    // The pump records the checks BEFORE it forwards `Finished` — waiting for
    // that event, not for the `Completed` status, proves the ordering.
    let _forwarded = forwarded_until_finished(&mut events).await;
    let finished = team.worker(&worker.id).await.expect("worker record");

    assert_eq!(finished.checks.len(), 1, "{:?}", finished.checks);
    let check = &finished.checks[0];
    assert_eq!(check.name, "git status");
    assert_eq!(check.status, "passed");
    let tip = phase3::tip(&finished.worktree).await.expect("worker tip");
    assert_eq!(check.tip, tip);
    let detail = check.detail.as_deref().expect("worker detail");
    assert!(detail.contains("run by the worker"), "{detail}");
    team.shutdown().await;
}

/// One `data.checks` entry of the `run_checks` fixture: command, exit code,
/// tree before, tree after (`None` is a JSON `null` / a missing tree).
type CheckEntry<'a> = (&'a str, Option<i64>, Option<&'a str>, Option<&'a str>);

/// A `run_checks` result: one `data.checks` entry per command, each claiming
/// `checkout` as its cwd, exactly as `RunChecksTool` writes them.
fn run_checks_result(checkout: &Path, entries: &[CheckEntry<'_>]) -> ToolResult {
    let checks: Vec<Value> = entries
        .iter()
        .map(|(command, exit_code, tree_before, tree_after)| {
            json!({
                "command": command,
                "exit_code": exit_code,
                "tree_before": tree_before.unwrap_or(""),
                "tree_after": tree_after.unwrap_or(""),
                "cwd": checkout.display().to_string(),
            })
        })
        .collect();
    ToolResult::success("checks ran").with_data(json!({ "checks": checks }))
}

/// One `run_checks` result yields one observation per PASSING check, so the
/// turn records every passing check of the run, and no failing one.
#[test]
fn run_checks_result_counts_each_passing_check() {
    let checkout = tempfile::tempdir().expect("checkout");
    let checkout = checkout.path();
    let tree = "0123456789abcdef0123456789abcdef01234567";
    let result = run_checks_result(
        checkout,
        &[
            ("cargo test --workspace", Some(0), Some(tree), Some(tree)),
            (
                "cargo clippy --workspace --all-targets",
                Some(0),
                Some(tree),
                Some(tree),
            ),
            ("npm test --workspace mnemo2", Some(1), Some(tree), Some(tree)),
        ],
    );

    assert_eq!(
        counted_checks(
            "run_checks",
            &json!({ "purpose": "run the checks" }),
            &result,
            checkout,
            &allow_list(),
        ),
        vec![
            ("cargo test --workspace".to_string(), tree.to_string()),
            (
                "cargo clippy --workspace --all-targets".to_string(),
                tree.to_string()
            ),
        ]
    );
}

/// A run_checks entry that changed the tree, never exited (`exit_code: null`,
/// a killed check), or could not be measured records nothing.
#[test]
fn run_checks_tree_change_is_not_counted() {
    let checkout = tempfile::tempdir().expect("checkout");
    let checkout = checkout.path();
    let tree = "0123456789abcdef0123456789abcdef01234567";
    let result = run_checks_result(
        checkout,
        &[
            (
                "cargo test --workspace",
                Some(0),
                Some(tree),
                Some("fedcba9876543210"),
            ),
            (
                "cargo clippy --workspace --all-targets",
                None,
                Some(tree),
                Some(tree),
            ),
            ("npm test --workspace mnemo2", Some(0), Some(tree), Some("")),
        ],
    );

    assert!(
        counted_checks(
            "run_checks",
            &json!({ "purpose": "run the checks" }),
            &result,
            checkout,
            &allow_list(),
        )
        .is_empty(),
        "none of these runs may certify the tip"
    );
}

/// A real `run_checks` tool call rides the whole pump path like a counted
/// `shell` run: the worker session executes every allow-listed check for real,
/// and the finished turn records each passing one against the committed tip.
#[tokio::test]
async fn a_real_run_checks_run_records_every_passing_check_at_turn_end() {
    let (root, _state, _config, team, mut events) = report_streak_team(vec![tool_call_batch(
        "check-1",
        "run_checks",
        r#"{"purpose":"run the checks"}"#,
    )])
    .await;
    std::fs::create_dir_all(root.path().join(".coding")).expect("checks dir");
    std::fs::write(
        root.path().join(".coding/checks.toml"),
        "commands = [\"git status\", \"git diff --stat\"]\n",
    )
    .expect("checks.toml");
    let worker = team
        .dispatch("run the checks".to_string(), None)
        .await
        .expect("the worker dispatches");
    let _forwarded = forwarded_until_finished(&mut events).await;
    let finished = team.worker(&worker.id).await.expect("worker record");

    let mut names: Vec<&str> = finished
        .checks
        .iter()
        .map(|check| check.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["git diff --stat", "git status"],
        "{:?}",
        finished.checks
    );
    let tip = phase3::tip(&finished.worktree).await.expect("worker tip");
    for check in &finished.checks {
        assert_eq!(check.status, "passed", "{:?}", finished.checks);
        assert_eq!(check.tip, tip, "{:?}", finished.checks);
        let detail = check.detail.as_deref().expect("worker detail");
        assert!(detail.contains("run by the worker"), "{detail}");
    }
    team.shutdown().await;
}

async fn spawn_live_worker(team: &TeamRuntime, worker: &WorkerRecord) {
    let session = team
        .spawn_worker_session(WorkerSessionSpec {
            model: None,
            reasoning_effort: None,
            worktree: worker.worktree.clone(),
            resume: None,
            kind: "implementation".to_string(),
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

#[tokio::test]
async fn a_half_removed_checkout_is_finished_after_merge() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let worker = worker(root.path(), "00000001000000000001");
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    deregister_worktree(root.path(), &worker.id);
    assert!(worker.worktree.join(".git").is_file());

    cleanup_agent_worktree(root.path(), &worker, &[], state.path())
        .await
        .expect("finish removing the half-removed checkout");

    assert!(!worker.worktree.exists());
}

#[tokio::test]
async fn a_leftover_checkout_does_not_block_deleting_its_worker() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let dangling = worker(root.path(), "00000001000000000001");
    provision_agent_worktree(
        root.path().to_path_buf(),
        dangling.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    deregister_worktree(root.path(), &dangling.id);
    let fragment = worker(root.path(), "00000002000000000002");
    run_git(root.path(), &["branch", &fragment.branch, "main"]);
    std::fs::create_dir_all(&fragment.worktree).expect("fragment checkout");
    std::fs::write(fragment.worktree.join("fragment.txt"), "leftover\n")
        .expect("fragment file");
    let team = open_test_team(
        root.path(),
        state.path(),
        vec![dangling.clone(), fragment.clone()],
    )
    .await;
    for worker in [&dangling, &fragment] {
        let session = team
            .spawn_worker_session(WorkerSessionSpec {
                model: None,
                reasoning_effort: None,
                worktree: worker.worktree.clone(),
                resume: None,
                kind: "implementation".to_string(),
                trace_identity: TeamRuntime::worker_trace_identity(worker),
                pinned_task: None,
                check_commands: std::sync::Arc::new(Vec::new()),
            remote: None,
            })
            .await
            .expect("open a worktree-bound session and its code graph");
        assert!(worker.worktree.join(".coding/codegraph.db").is_file());
        team.live.lock().await.insert(
            worker.id.clone(),
            LiveWorker {
                session,
                pump: tokio::spawn(async {}),
                cleanup_retry_only: false,
                busy: Arc::new(AtomicBool::new(false)),
                strikes: Arc::new(Mutex::new(route_question::Strikes::new(NUDGE_STRIKE_LIMIT))),
                steer_pending: Arc::new(AtomicBool::new(false)),
            },
        );
    }
    let ids = vec![dangling.id.clone(), fragment.id.clone()];

    let previews = team.deletion_preview(&ids).await.expect("preview leftovers");
    assert!(previews.iter().all(|preview| preview.blocked.is_none()));
    let outcome = team
        .delete_workers(&ids, false)
        .await
        .expect("delete workers with leftover checkouts");

    assert!(outcome.snapshot.workers.is_empty());
    assert!(team.live.lock().await.is_empty());
    assert!(!dangling.worktree.exists());
    assert!(!fragment.worktree.exists());
    team.shutdown().await;
}

/// One worker whose checkout refuses to delete must not keep the other
/// workers from being deleted: the flow reports that worker's error and
/// still listed, and removes every other worker.
#[tokio::test]
async fn delete_workers_continues_past_a_failed_worker() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let first = worker(root.path(), "00000001000000000001");
    let stuck = worker(root.path(), "00000002000000000002");
    let third = worker(root.path(), "00000003000000000003");
    for record in [&first, &stuck, &third] {
        run_git(root.path(), &["branch", &record.branch, "main"]);
        std::fs::create_dir_all(&record.worktree).expect("checkout folder");
        std::fs::write(record.worktree.join("note.txt"), "left\n").expect("checkout file");
    }
    // The stuck worker's checkout path is a file, so its removal is
    // refused — the other two workers must still be deleted.
    std::fs::remove_dir_all(&stuck.worktree).expect("clear the stuck path");
    std::fs::write(&stuck.worktree, "not a directory\n").expect("undeletable checkout");
    let team = open_test_team(
        root.path(),
        state.path(),
        vec![first.clone(), stuck.clone(), third.clone()],
    )
    .await;
    let ids = vec![first.id.clone(), stuck.id.clone(), third.id.clone()];

    let outcome = team
        .delete_workers(&ids, false)
        .await
        .expect("delete every worker that can be deleted");

    // One result per requested worker, in request order.
    assert_eq!(outcome.results.len(), 3, "{:?}", outcome.results);
    assert!(outcome.results[0].error.is_none(), "{:?}", outcome.results);
    let stuck_error = outcome.results[1]
        .error
        .as_ref()
        .expect("the stuck worker is reported with its error");
    assert!(stuck_error.contains("refus"), "unexpected error: {stuck_error}");
    assert!(outcome.results[2].error.is_none(), "{:?}", outcome.results);
    // The first and third workers are gone; the stuck one is still listed.
    assert!(team.worker(&first.id).await.is_err());
    assert!(team.worker(&third.id).await.is_err());
    assert!(team.worker(&stuck.id).await.is_ok());
    assert_eq!(outcome.snapshot.workers.len(), 1);
    assert_eq!(outcome.snapshot.workers[0].id, stuck.id);
    // The deletable checkouts and branches are gone; the stuck
    // worker's branch and checkout stay.
    assert!(!first.worktree.exists());
    assert!(!third.worktree.exists());
    assert!(!branch_exists(root.path(), &first.branch).await);
    assert!(!branch_exists(root.path(), &third.branch).await);
    assert!(stuck.worktree.exists());
    assert!(branch_exists(root.path(), &stuck.branch).await);
    team.shutdown().await;
}

/// A deleted worker's checkout is renamed away with one move and its
/// worktree registration is pruned, so the delete flow never waits for
/// the file-by-file removal of a large checkout. The renamed folder is
/// removed by the trash sweep.
#[tokio::test]
async fn a_deleted_checkout_is_renamed_to_trash_and_deregistered() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let first = worker(root.path(), "00000001000000000001");
    provision_agent_worktree(
        root.path().to_path_buf(),
        first.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    let team = open_test_team(root.path(), state.path(), vec![first.clone()]).await;

    let outcome = team
        .delete_workers(std::slice::from_ref(&first.id), true)
        .await
        .expect("delete the worker");

    assert!(outcome.results[0].error.is_none(), "{:?}", outcome.results);
    // The checkout path is gone at once: the folder was renamed away,
    // not deleted file by file.
    assert!(!first.worktree.exists());
    // The worktree registration is pruned and the branch is gone —
    // the branch delete would refuse while a worktree still uses it.
    assert!(
        !checkout_is_registered(root.path(), &first.worktree)
            .await
            .expect("worktree registry"),
        "the renamed checkout is deregistered"
    );
    assert!(!branch_exists(root.path(), &first.branch).await);
    // The renamed folder leaves the trash with the sweep.
    sweep_trash(root.path()).await;
    assert!(trash_entries(root.path()).is_empty());
    team.shutdown().await;
}

/// The trash sweep removes every renamed-away checkout folder, one
/// locked folder never keeping the others.
#[tokio::test]
async fn the_trash_sweep_removes_renamed_checkouts() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(root.path());
    let record = worker(root.path(), "00000001000000000001");
    std::fs::create_dir_all(&record.worktree).expect("checkout folder");
    std::fs::write(record.worktree.join("note.txt"), "left\n").expect("checkout file");
    let canonical = validated_checkout(root.path(), &record, &[])
        .expect("the checkout validates")
        .expect("it exists")
        .path()
        .to_path_buf();

    move_checkout_to_trash(root.path(), &canonical)
        .await
        .expect("rename into trash");

    assert!(!record.worktree.exists());
    assert_eq!(trash_entries(root.path()).len(), 1);
    sweep_trash(root.path()).await;
    assert!(trash_entries(root.path()).is_empty());
}

/// The streamed preview emits one update per worker as each finishes,
/// while the returned previews stay in request order.
#[tokio::test]
async fn deletion_preview_streams_each_worker_as_it_checks() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let first = worker(root.path(), "00000001000000000001");
    let second = worker(root.path(), "00000002000000000002");
    for record in [&first, &second] {
        run_git(root.path(), &["branch", &record.branch, "main"]);
        std::fs::create_dir_all(&record.worktree).expect("checkout folder");
    }
    let team = open_test_team(
        root.path(),
        state.path(),
        vec![first.clone(), second.clone()],
    )
    .await;
    let ids = vec![first.id.clone(), second.id.clone()];

    let streamed: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let previews = team
        .deletion_preview_streaming(&ids, |preview| {
            streamed.lock().expect("stream lock").push(preview.worker_id.clone());
        })
        .await
        .expect("preview");

    let mut seen = streamed.into_inner().expect("stream lock");
    seen.sort();
    assert_eq!(seen, ids, "every worker streamed exactly once");
    let returned: Vec<String> = previews.iter().map(|preview| preview.worker_id.clone()).collect();
    assert_eq!(returned, ids, "previews return in request order");
    team.shutdown().await;
}

/// On Windows, a held checkout refuses the rename into trash: the
/// removal falls back to the foreground path, reports the holder, and
/// still deletes every other worker in the batch.
#[cfg(windows)]
#[tokio::test]
async fn a_held_checkout_falls_back_to_the_foreground_removal_and_reports_it() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let held = worker(root.path(), "00000001000000000001");
    let other = worker(root.path(), "00000002000000000002");
    for record in [&held, &other] {
        provision_agent_worktree(
            root.path().to_path_buf(),
            record.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the worker checkout");
    }
    // One exclusively-open file inside the checkout refuses both the
    // rename and any file-by-file delete.
    let hold = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .share_mode(0)
        .open(held.worktree.join("held.txt"))
        .expect("hold a file inside the checkout");
    let team = open_test_team(
        root.path(),
        state.path(),
        vec![held.clone(), other.clone()],
    )
    .await;

    let outcome = team
        .delete_workers(&[held.id.clone(), other.id.clone()], true)
        .await
        .expect("delete every worker that can be deleted");

    let held_error = outcome.results[0]
        .error
        .as_ref()
        .expect("the held worker is reported with its error");
    assert!(
        held_error.contains("could not remove"),
        "unexpected error: {held_error}"
    );
    assert!(team.worker(&held.id).await.is_ok());
    assert!(held.worktree.exists());
    assert!(outcome.results[1].error.is_none(), "{:?}", outcome.results);
    assert!(team.worker(&other.id).await.is_err());
    assert!(!other.worktree.exists());
    drop(hold);
    team.shutdown().await;
}

#[tokio::test]
async fn leftover_removal_never_leaves_the_worker_folder() {
    let root = tempfile::tempdir().expect("workspace");
    let outside = tempfile::tempdir().expect("outside");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let leftover = worker(root.path(), "00000001000000000001");
    std::fs::create_dir_all(&leftover.worktree).expect("leftover checkout");
    std::fs::write(leftover.worktree.join("fragment.txt"), "leftover\n")
        .expect("leftover file");
    let sibling = root.path().join(".worktrees").join("keep.txt");
    std::fs::write(&sibling, "keep\n").expect("sibling file");
    let main_marker = root.path().join("README.md");
    let original_main = std::fs::read(&main_marker).expect("main checkout marker");

    cleanup_agent_worktree(root.path(), &leftover, &[], state.path())
        .await
        .expect("remove only the leftover checkout");
    assert!(!leftover.worktree.exists());
    assert_eq!(std::fs::read_to_string(&sibling).expect("sibling"), "keep\n");
    assert_eq!(
        std::fs::read(&main_marker).expect("main checkout survives"),
        original_main
    );

    let linked = worker(root.path(), "00000002000000000002");
    let outside_marker = outside.path().join("keep.txt");
    std::fs::write(&outside_marker, "outside\n").expect("outside marker");
    create_directory_link(&linked.worktree, outside.path());
    let error = cleanup_agent_worktree(root.path(), &linked, &[], state.path())
        .await
        .expect_err("a junction or symlink at the checkout path is refused");
    assert!(error.contains("refus"), "unexpected error: {error}");
    assert!(linked.worktree.exists());
    assert_eq!(
        std::fs::read_to_string(&outside_marker).expect("outside marker survives"),
        "outside\n"
    );
}

#[tokio::test]
async fn stop_close_error_is_persisted_and_retryable() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let worker = worker(root.path(), "00000001000000000001");
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision worker");
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    spawn_live_worker(&team, &worker).await;
    assert!(!team
        .live
        .lock()
        .await
        .get(&worker.id)
        .expect("pending live worker")
        .pump
        .is_finished());
    team.fail_next_close_for_test();

    let error = team.stop_inner(&worker.id).await.expect_err("injected close failure");
    assert!(error.contains("injected close failure"), "{error}");
    assert!(team.live.lock().await.contains_key(&worker.id));
    let persisted = TeamPersistence::new(state.path())
        .load()
        .expect("load team")
        .expect("saved team");
    assert!(persisted.workers[0]
        .error
        .as_deref()
        .is_some_and(|error| error.contains("injected close failure")));
    let busy = team
        .live
        .lock()
        .await
        .get(&worker.id)
        .expect("retained live worker")
        .busy
        .clone();
    for _ in 0..10 {
        if team
            .live
            .lock()
            .await
            .get(&worker.id)
            .expect("retained live worker")
            .pump
            .is_finished()
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(team
        .live
        .lock()
        .await
        .get(&worker.id)
        .expect("retained live worker")
        .pump
        .is_finished());
    let message = team
        .message_inner(
            &worker.id,
            "must not run without a pump".into(),
            MessageSender::Lead,
        )
        .await
        .expect_err("a cleanup-retry-only worker rejects messages");
    assert!(message.contains("cleanup"), "{message}");
    let resume = team
        .resume_inner(&worker.id)
        .await
        .expect_err("a cleanup-retry-only worker rejects resume");
    assert!(resume.contains("cleanup"), "{resume}");
    let before_commands = team.worker(&worker.id).await.expect("worker before commands");
    let compact = team
        .compact(&worker.id)
        .await
        .expect_err("a cleanup-retry-only worker rejects compact");
    assert!(compact.contains("cleanup"), "{compact}");
    let after_compact = team.worker(&worker.id).await.expect("worker after compact");
    assert_eq!(after_compact.status, before_commands.status);
    assert_eq!(after_compact.compacting, before_commands.compacting);
    assert!(!busy.load(Ordering::SeqCst));
    let pause = team
        .pause(&worker.id)
        .await
        .expect_err("a cleanup-retry-only worker rejects pause");
    assert!(pause.contains("cleanup"), "{pause}");
    let interrupt = team
        .interrupt(&worker.id)
        .await
        .expect_err("a cleanup-retry-only worker rejects interrupt");
    assert!(interrupt.contains("cleanup"), "{interrupt}");
    let after_commands = team.worker(&worker.id).await.expect("worker after commands");
    assert_eq!(after_commands.status, before_commands.status);
    assert_eq!(after_commands.compacting, before_commands.compacting);
    assert!(!busy.load(Ordering::SeqCst));

    let stopped = team.stop_inner(&worker.id).await.expect("stop retry");
    assert_eq!(stopped.status, WorkerStatus::Stopped);
    assert!(!team.live.lock().await.contains_key(&worker.id));
    team.shutdown().await;
}

#[tokio::test]
async fn merge_close_error_returns_to_review_and_retries_cleanup() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000001000000000001");
    worker.status = WorkerStatus::InReview;
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    spawn_live_worker(&team, &worker).await;
    team.fail_next_close_for_test();

    let failed = team.merge(&worker.id).await.expect("merge close diagnostic");
    assert_eq!(failed.status, WorkerStatus::InReview);
    assert_eq!(failed.merge, None);
    assert!(failed
        .error
        .as_deref()
        .is_some_and(|error| error.contains("retry merge")));
    assert!(team.live.lock().await.contains_key(&worker.id));
    assert!(worker.worktree.exists());
    assert!(
        branch_exists(root.path(), &worker.branch).await,
        "a failed close keeps the branch"
    );
    let persisted = TeamPersistence::new(state.path())
        .load()
        .expect("load team")
        .expect("saved team");
    assert_eq!(persisted.workers[0].status, WorkerStatus::InReview);
    assert!(persisted.workers[0].error.is_some());

    let merged = team.merge(&worker.id).await.expect("merge retry");
    assert_eq!(merged.status, WorkerStatus::Merged);
    assert_eq!(merged.error, None);
    assert!(!worker.worktree.exists());
    assert!(!team.live.lock().await.contains_key(&worker.id));
    assert!(!branch_exists(root.path(), &worker.branch).await);
    team.shutdown().await;
}

#[tokio::test]
async fn merge_closes_a_live_session_before_finishing_its_checkout() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000001000000000001");
    worker.status = WorkerStatus::InReview;
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    let session = team
        .spawn_worker_session(WorkerSessionSpec {
            model: None,
            reasoning_effort: None,
            worktree: worker.worktree.clone(),
            resume: None,
            kind: "implementation".to_string(),
            trace_identity: TeamRuntime::worker_trace_identity(&worker),
            pinned_task: None,
            check_commands: std::sync::Arc::new(Vec::new()),
            remote: None,
        })
        .await
        .expect("open a worktree-bound session and its code graph");
    assert!(worker.worktree.join(".coding/codegraph.db").is_file());
    team.live.lock().await.insert(
        worker.id.clone(),
        LiveWorker {
            session,
            pump: tokio::spawn(async {}),
            cleanup_retry_only: false,
            busy: Arc::new(AtomicBool::new(false)),
            strikes: Arc::new(Mutex::new(route_question::Strikes::new(NUDGE_STRIKE_LIMIT))),
            steer_pending: Arc::new(AtomicBool::new(false)),
        },
    );

    let merged = team.merge(&worker.id).await.expect("merge the worker");

    assert_eq!(merged.status, WorkerStatus::Merged);
    assert_eq!(merged.error, None);
    assert!(!worker.worktree.exists());
    assert!(!team.live.lock().await.contains_key(&worker.id));
    assert_eq!(
        std::fs::read_to_string(root.path().join("merged.txt"))
            .expect("merged file")
            .trim_end(),
        "merged"
    );
    let persisted = TeamPersistence::new(state.path())
        .load()
        .expect("load persisted team")
        .expect("saved team");
    assert_eq!(persisted.workers[0].error, None);
    team.shutdown().await;
}

/// A clean merge deletes the worker's branch with Git's safe delete, and
/// the merge commit keeps the reviewed tip as its second parent, so the
/// work is still there without the branch ref.
#[tokio::test]
async fn merge_deletes_the_merged_branch_and_keeps_the_work() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000001000000000001");
    worker.status = WorkerStatus::InReview;
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip: tip.clone(),
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    assert!(branch_exists(root.path(), &worker.branch).await);

    let merged = team.merge(&worker.id).await.expect("merge");

    assert_eq!(merged.status, WorkerStatus::Merged);
    assert_eq!(merged.error, None);
    assert!(!worker.worktree.exists());
    assert!(
        !branch_exists(root.path(), &worker.branch).await,
        "the merge deletes the worker branch"
    );
    let commit = merged
        .merge
        .as_ref()
        .expect("the merge record")
        .commit
        .clone();
    assert_eq!(
        phase3::git_value(root.path(), &["rev-parse", &format!("{commit}^2")])
            .await
            .expect("the merge commit's second parent"),
        tip,
        "the merge commit keeps the reviewed tip as its second parent"
    );
    run_git(root.path(), &["merge-base", "--is-ancestor", &tip, "HEAD"]);
    team.shutdown().await;
}

#[tokio::test]
async fn delete_merged_branch_deletes_a_fully_merged_branch() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let worker = worker(root.path(), "00000001000000000001");
    run_git(root.path(), &["branch", &worker.branch, "main"]);

    assert_eq!(delete_merged_branch(root.path(), &worker).await, Ok(true));
    assert!(!branch_exists(root.path(), &worker.branch).await);
}

#[tokio::test]
async fn delete_merged_branch_refuses_a_branch_that_is_not_fully_merged() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let worker = worker(root.path(), "00000001000000000001");
    run_git(root.path(), &["checkout", "-b", &worker.branch]);
    std::fs::write(root.path().join("unmerged.txt"), "unmerged\n").expect("worker file");
    run_git(root.path(), &["add", "unmerged.txt"]);
    run_git(root.path(), &["commit", "-m", "unmerged work"]);
    run_git(root.path(), &["checkout", "wt/mnemo"]);

    let deleted = delete_merged_branch(root.path(), &worker).await;

    assert!(
        deleted.is_err(),
        "Git refuses to delete an unmerged branch: {deleted:?}"
    );
    assert!(branch_exists(root.path(), &worker.branch).await);
}

#[tokio::test]
async fn delete_merged_branch_skips_a_branch_the_worker_does_not_own() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut other = worker(root.path(), "00000001000000000001");
    other.branch = "wt/other".to_string();
    run_git(root.path(), &["branch", "wt/other", "main"]);

    assert_eq!(delete_merged_branch(root.path(), &other).await, Ok(false));
    assert!(branch_exists(root.path(), "wt/other").await);

    let missing = worker(root.path(), "00000002000000000002");
    assert_eq!(delete_merged_branch(root.path(), &missing).await, Ok(false));
}

/// The leftover branch of an earlier merged worker — its checkout already
/// gone — is deleted by the next merge's sweep.
#[tokio::test]
async fn a_later_merge_sweeps_an_earlier_merged_workers_leftover_branch() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let early = merged_worker(root.path(), "00000001000000000001");
    run_git(root.path(), &["branch", &early.branch, "main"]);
    let mut worker = worker(root.path(), "00000002000000000002");
    worker.status = WorkerStatus::InReview;
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team =
        open_test_team(root.path(), state.path(), vec![early.clone(), worker.clone()]).await;

    let merged = team.merge(&worker.id).await.expect("merge");

    assert_eq!(merged.status, WorkerStatus::Merged);
    assert!(!branch_exists(root.path(), &worker.branch).await);
    assert!(
        !branch_exists(root.path(), &early.branch).await,
        "the sweep deletes the earlier merged worker's leftover branch"
    );
    assert_eq!(team.worker(&early.id).await.expect("early worker").error, None);
    team.shutdown().await;
}

/// The sweep keeps every branch it must not touch: a reverted merge, an
/// unreleased checkout, and a branch with commits that never reached the
/// lead branch.
#[tokio::test]
async fn the_sweep_keeps_reverted_held_and_unmerged_branches() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut reverted = merged_worker(root.path(), "00000003000000000003");
    reverted
        .merge
        .as_mut()
        .expect("the merge record")
        .revert_commit = Some("deadbeef".into());
    run_git(root.path(), &["branch", &reverted.branch, "main"]);
    let held = merged_worker(root.path(), "00000004000000000004");
    std::fs::create_dir_all(&held.worktree).expect("held checkout");
    run_git(root.path(), &["branch", &held.branch, "main"]);
    let unmerged = merged_worker(root.path(), "00000005000000000005");
    run_git(root.path(), &["checkout", "-b", &unmerged.branch]);
    std::fs::write(root.path().join("unmerged.txt"), "unmerged\n").expect("unmerged file");
    run_git(root.path(), &["add", "unmerged.txt"]);
    run_git(root.path(), &["commit", "-m", "unmerged work"]);
    run_git(root.path(), &["checkout", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000002000000000002");
    worker.status = WorkerStatus::InReview;
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(
        root.path(),
        state.path(),
        vec![reverted.clone(), held.clone(), unmerged.clone(), worker.clone()],
    )
    .await;

    let merged = team.merge(&worker.id).await.expect("merge");

    assert_eq!(merged.status, WorkerStatus::Merged);
    assert!(!branch_exists(root.path(), &worker.branch).await);
    assert!(
        branch_exists(root.path(), &reverted.branch).await,
        "a reverted merge keeps its branch"
    );
    assert!(
        branch_exists(root.path(), &held.branch).await,
        "a checkout that is still there keeps its branch"
    );
    assert!(
        branch_exists(root.path(), &unmerged.branch).await,
        "commits outside the lead branch keep the branch"
    );
    team.shutdown().await;
}

/// A worker parked in review at one exact, reviewed tip, ready to merge.
async fn ready_to_merge(root: &std::path::Path, id: &str) -> WorkerRecord {
    let mut worker = worker(root, id);
    worker.status = WorkerStatus::InReview;
    provision_agent_worktree(
        root.to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    worker
}

/// The regression: an earlier merged worker whose checkout an earlier merge
/// could not remove (something held it) is retried by the next merge. The
/// removal clears the note, and the existing branch sweep then deletes the
/// branch the stuck checkout was blocking.
#[tokio::test]
async fn a_later_merge_retries_an_earlier_merged_workers_stuck_checkout() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let outside = tempfile::tempdir().expect("outside");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut early = merged_worker(root.path(), "00000001000000000001");
    let note = format!("{WORKTREE_CLEANUP_ERROR}: could not remove leftover checkout: held");
    early.error = Some(note.clone());
    run_git(root.path(), &["branch", &early.branch, "main"]);
    let worker = ready_to_merge(root.path(), "00000002000000000002").await;
    // A link at the checkout path is refused by the cleanup, so the note
    // survives the open-time retry exactly like a checkout something held
    // on an earlier run. The worker above was provisioned first, so
    // `.worktrees` exists.
    create_directory_link(&early.worktree, outside.path());
    let team =
        open_test_team(root.path(), state.path(), vec![early.clone(), worker.clone()]).await;
    assert_eq!(
        team.worker(&early.id).await.expect("early worker").error,
        Some(note.clone()),
        "the note survives the open-time retry while the checkout is held"
    );
    // Now the checkout is removable: a plain, unregistered leftover.
    // Remove only the link itself (a junction comes off with `remove_dir`,
    // a unix symlink with `remove_file`); the outside folder is untouched.
    if std::fs::remove_dir(&early.worktree).is_err() {
        std::fs::remove_file(&early.worktree).expect("unlink the stuck checkout");
    }
    std::fs::create_dir_all(&early.worktree).expect("stuck checkout");
    std::fs::write(early.worktree.join("fragment.txt"), "leftover\n")
        .expect("leftover file");

    let merged = team.merge(&worker.id).await.expect("merge");

    assert_eq!(merged.status, WorkerStatus::Merged);
    assert!(
        !early.worktree.exists(),
        "the later merge retries and removes the stuck checkout"
    );
    assert_eq!(team.worker(&early.id).await.expect("early worker").error, None);
    assert!(
        !branch_exists(root.path(), &early.branch).await,
        "the sweep deletes the branch the stuck checkout was blocking"
    );
    assert!(!branch_exists(root.path(), &worker.branch).await);
    let persisted = TeamPersistence::new(state.path())
        .load()
        .expect("load team")
        .expect("saved team");
    let early_persisted = persisted
        .workers
        .iter()
        .find(|worker| worker.id == early.id)
        .expect("the early worker is persisted");
    assert_eq!(early_persisted.error, None);
    team.shutdown().await;
}

/// A stuck checkout that still cannot be removed (a link outside
/// `.worktrees`) keeps its exact note, its checkout and its branch through
/// every retry, and the outside folder is never touched.
#[tokio::test]
async fn a_stuck_checkout_that_still_cannot_be_removed_keeps_its_note_and_branch() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let outside = tempfile::tempdir().expect("outside");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut early = merged_worker(root.path(), "00000001000000000001");
    let note = format!("{WORKTREE_CLEANUP_ERROR}: could not remove leftover checkout: held");
    early.error = Some(note.clone());
    run_git(root.path(), &["branch", &early.branch, "main"]);
    let worker = ready_to_merge(root.path(), "00000002000000000002").await;
    std::fs::write(outside.path().join("keep.txt"), "outside\n").expect("outside file");
    create_directory_link(&early.worktree, outside.path());
    let team =
        open_test_team(root.path(), state.path(), vec![early.clone(), worker.clone()]).await;

    let merged = team.merge(&worker.id).await.expect("merge");

    assert_eq!(merged.status, WorkerStatus::Merged);
    assert_eq!(
        team.worker(&early.id).await.expect("early worker").error,
        Some(note)
    );
    assert!(
        std::fs::symlink_metadata(&early.worktree).is_ok(),
        "the stuck checkout is still there"
    );
    assert_eq!(
        std::fs::read_to_string(outside.path().join("keep.txt")).expect("outside file"),
        "outside\n"
    );
    assert!(
        branch_exists(root.path(), &early.branch).await,
        "the stuck checkout keeps its branch"
    );
    team.shutdown().await;
}

/// The retry only touches merged workers whose error is one of the
/// checkout-cleanup notes; any other error leaves the checkout alone.
#[tokio::test]
async fn the_retry_ignores_a_merged_worker_whose_error_is_not_a_checkout_note() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut early = merged_worker(root.path(), "00000001000000000001");
    early.error = Some("something else needs attention".to_string());
    run_git(root.path(), &["branch", &early.branch, "main"]);
    let worker = ready_to_merge(root.path(), "00000002000000000002").await;
    let team =
        open_test_team(root.path(), state.path(), vec![early.clone(), worker.clone()]).await;
    std::fs::create_dir_all(&early.worktree).expect("leftover checkout");
    std::fs::write(early.worktree.join("fragment.txt"), "leftover\n")
        .expect("leftover file");

    let merged = team.merge(&worker.id).await.expect("merge");

    assert_eq!(merged.status, WorkerStatus::Merged);
    assert!(
        early.worktree.exists(),
        "a note that is not a checkout-cleanup note never triggers a retry"
    );
    assert_eq!(
        team.worker(&early.id).await.expect("early worker").error,
        Some("something else needs attention".to_string())
    );
    team.shutdown().await;
}

/// App start retries a checkout a previous run could not remove, clears the
/// note and sweeps the branch the stuck checkout was blocking.
#[tokio::test]
async fn open_retries_a_stuck_checkout_left_by_an_earlier_run() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut early = merged_worker(root.path(), "00000001000000000001");
    early.error = Some(format!(
        "{WORKTREE_CLEANUP_ERROR}: could not remove leftover checkout: held"
    ));
    run_git(root.path(), &["branch", &early.branch, "main"]);
    std::fs::create_dir_all(&early.worktree).expect("leftover checkout");
    std::fs::write(early.worktree.join("fragment.txt"), "leftover\n")
        .expect("leftover file");

    let team = open_test_team(root.path(), state.path(), vec![early.clone()]).await;

    assert!(
        !early.worktree.exists(),
        "the open-time retry removes the leftover checkout"
    );
    assert_eq!(team.worker(&early.id).await.expect("early worker").error, None);
    assert!(
        !branch_exists(root.path(), &early.branch).await,
        "the open-time sweep deletes the branch the stuck checkout was blocking"
    );
    let persisted = TeamPersistence::new(state.path())
        .load()
        .expect("load team")
        .expect("saved team");
    assert_eq!(persisted.workers[0].error, None);
    team.shutdown().await;
}

/// An audit worker is never mergeable — in particular, a still-running
/// (busy) audit must be refused with the audit reason, not the generic
/// "worker must be idle" gate, which would hide what it actually is.
#[tokio::test]
async fn audit_merge_is_refused_even_while_the_audit_is_busy() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut audit = worker(root.path(), "00000001000000000002");
    audit.kind = "audit".to_string();
    audit.audit_target = Some("00000001000000000001".to_string());
    audit.status = WorkerStatus::Working;
    provision_agent_worktree(
        root.path().to_path_buf(),
        audit.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the audit checkout");
    let team = open_test_team(root.path(), state.path(), vec![audit.clone()]).await;
    spawn_live_worker(&team, &audit).await;
    team.live
        .lock()
        .await
        .get(&audit.id)
        .expect("the audit is live")
        .busy
        .store(true, Ordering::SeqCst);
    assert!(team.worker_is_busy(&audit.id).await, "the audit is running");
    let before = team.worker(&audit.id).await.expect("audit record").status;

    let refused = team
        .merge(&audit.id)
        .await
        .expect_err("an audit worker never merges, busy or not");
    assert!(refused.contains("never merged"), "{refused}");
    assert_eq!(
        team.worker(&audit.id).await.expect("audit record").status,
        before
    );
    assert!(team.live.lock().await.contains_key(&audit.id));
    team.shutdown().await;
}

#[test]
fn porcelain_worktree_paths_are_nul_delimited_and_fail_closed() {
    let paths = worktree_list_paths(b"worktree /tmp/main\0worktree /tmp/agent\0\0")
        .expect("decode porcelain paths");
    assert_eq!(
        paths,
        vec![PathBuf::from("/tmp/main"), PathBuf::from("/tmp/agent")]
    );

    #[cfg(not(unix))]
    assert!(worktree_list_paths(b"worktree \xff\0").is_err());

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;

        assert_eq!(
            worktree_list_paths(b"worktree \xff\0").expect("Unix paths are bytes"),
            vec![PathBuf::from(std::ffi::OsString::from_vec(vec![0xff]))]
        );
    }
}

/// The retired Mnemo1 app (deleted 2026-11-11) left `runall-*` worktrees and
/// `wt/runall-*` branches in the same `.worktrees/` directory; Mnemo2's cleanup
/// only ever acts on its own `agent-*` records and refuses anything else, even
/// a forged record. The legacy checkout is built with plain git — no Mnemo2
/// code path may recreate it.
#[tokio::test]
async fn cleanup_never_touches_mnemo1_runall_worktrees() {
    let repo = tempfile::tempdir().expect("repo");
    let state = tempfile::tempdir().expect("state");
    let root = repo.path();
    lifecycle_git(root, &["init", "-b", "main"]);
    lifecycle_git(root, &["config", "user.name", "Test"]);
    lifecycle_git(root, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(root.join("file.txt"), "base").expect("base");
    lifecycle_git(root, &["add", "file.txt"]);
    lifecycle_git(root, &["commit", "-m", "base"]);
    lifecycle_git(root, &["checkout", "-b", "wt/lead"]);
    // The retired app's shape: branch `wt/runall-<item8>`, checkout
    // `.worktrees/runall-<item8>` (gitignored, beside the agent ones).
    let runall_path = root.join(".worktrees").join("runall-abcd1234");
    std::fs::create_dir_all(root.join(".worktrees")).expect(".worktrees");
    lifecycle_git(
        root,
        &[
            "worktree",
            "add",
            "-b",
            "wt/runall-abcd1234",
            runall_path.to_str().expect("runall path"),
        ],
    );
    let runall_branch = "wt/runall-abcd1234".to_string();
    let (agent_path, agent_branch) = provision_agent_worktree(
        root.to_path_buf(),
        "agent001".to_string(),
        "wt/lead".to_string(),
    )
    .await
    .expect("agent worktree");
    let agent = cleanup_worker(
        "agent001",
        &agent_branch,
        &agent_path,
        WorkerStatus::Stopped,
    );
    // A forged record pointing at the runall checkout is refused.
    let forged = cleanup_worker(
        "abcd1234",
        &runall_branch,
        &runall_path,
        WorkerStatus::Stopped,
    );
    TeamPersistence::new(state.path())
        .save(&PersistedTeam {
            workers: vec![agent, forged],
            slots: None,
            usage: ProjectUsage::default(),
        })
        .expect("ledger");

    let report = cleanup_workspace(
        root,
        state.path(),
        &state.path().join("dispatch_routing.jsonl"),
        &[],
    )
    .await
    .expect("cleanup");
    assert_eq!(report.removed, vec![agent_branch.clone()]);
    assert!(!agent_path.exists());
    assert!(runall_path.is_dir(), "the retired app's checkout survives");
    assert!(phase3::git_value(root, &["rev-parse", &runall_branch])
        .await
        .is_ok());
    assert!(
        report
            .skipped
            .iter()
            .any(|reason| reason.contains("invalid worker identity")),
        "{:?}",
        report.skipped
    );
}

#[test]
fn pricing_uses_uncached_input_cached_input_and_output_rates() {
    let pricing = Arc::new(std::sync::RwLock::new(vec![mnemo::config::PricingEntry {
        model: "scripted-a".into(),
        input_per_1m: 2.0,
        output_per_1m: 10.0,
        cached_per_1m: 1.0,
    }]));
    assert_eq!(
        usage_cost_micros(&pricing, Some("scripted-a"), 100, 25, 10),
        Some(275)
    );
    assert_eq!(
        usage_cost_micros(&pricing, Some("test/scripted-a"), 100, 25, 10),
        Some(275)
    );
    assert_eq!(
        usage_cost_micros(&pricing, Some("unpriced"), 100, 25, 10),
        None
    );
    assert_eq!(usage_cost_micros(&pricing, None, 100, 25, 10), None);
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

/// Intent-only evidence — what a light review records: the unanchored pass
/// and the intent alone.
fn light_evidence() -> ReviewEvidence {
    ReviewEvidence {
        unanchored_pass: true,
        intent: "the diff only pins the reviewed behavior".into(),
        execution: String::new(),
        integration: String::new(),
        test_quality: String::new(),
        residual_risk: String::new(),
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

#[test]
fn legacy_workers_decode_as_standard_risk_without_evidence() {
    let worker = in_review_worker(None);
    assert_eq!(worker.review_risk, "standard");
    // A pre-evidence ledger round-trips its review without the new field.
    let value = serde_json::to_value(&worker).expect("worker JSON");
    let restored: WorkerRecord =
        serde_json::from_value(value).expect("legacy-shaped worker decodes");
    assert!(restored
        .review
        .as_ref()
        .expect("review")
        .evidence
        .is_none());
}

#[test]
fn merge_gate_requires_substantive_review_evidence() {
    // A summary plus passing checks alone can no longer merge: the
    // legacy-shaped review (evidence absent) is rejected.
    let unevidenced = in_review_worker(None);
    let error = validate_merge(&unevidenced, "tip0001", &[], &full_lane(), &proving::MergeProof::default())
        .expect_err("a legacy review must not merge without fresh evidence");
    assert!(error.contains("structured evidence"), "{error}");

    // An anchored-only pass is not substantive either.
    let mut unanchored = evidence();
    unanchored.unanchored_pass = false;
    let rejected = validate_merge(&in_review_worker(Some(unanchored)), "tip0001", &[], &full_lane(), &proving::MergeProof::default())
        .expect_err("unanchored evidence must not merge");
    assert!(rejected.contains("unanchored"), "{rejected}");

    // Empty assessments are rejected.
    let mut empty_intent = evidence();
    empty_intent.intent = "  ".into();
    let empty = validate_merge(&in_review_worker(Some(empty_intent)), "tip0001", &[], &full_lane(), &proving::MergeProof::default())
        .expect_err("empty intent must not merge");
    assert!(empty.contains("intent"), "{empty}");

    // Complete evidence passes the gate for standard-risk work.
    validate_merge(&in_review_worker(Some(evidence())), "tip0001", &[], &full_lane(), &proving::MergeProof::default())
        .expect("complete evidence merges");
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

#[test]
fn legacy_workers_decode_as_implementation_kind_without_audit_fields() {
    let mut worker = in_review_worker(Some(evidence()));
    worker.kind = "implementation".into();
    worker.audit_target = None;
    worker.audit_tip = None;
    // A phase-three ledger written before audits has none of the new
    // fields serialized; it must decode as a plain implementation worker.
    let legacy = json!({
        "id": "00000001000000000001",
        "name": "Worker 00000001",
        "brief": "implement the task",
        "model": "test/scripted-a",
        "model_id": "scripted-a",
        "branch": "wt/agent-00000001000000000001",
        "worktree": "",
        "status": "in_review",
        "generation": 0,
        "transcript": { "messages": [] },
        "used_tokens": 0,
        "max_tokens": 0,
        "brief_sent": true,
        "compacting": false,
        "created_at_ms": 1,
        "elapsed_ms": 1,
        "turns": 1,
        "last_activity_ms": 1,
        "checks": [],
        "findings": [],
    });
    let restored: WorkerRecord =
        serde_json::from_value(legacy).expect("pre-audit ledger decodes");
    assert_eq!(restored.kind, "implementation");
    assert!(restored.audit_target.is_none());
    assert!(restored.audit_tip.is_none());
    assert!(restored.reasoning_effort.is_none());
    // A modern audit record keeps its fields through a round-trip.
    let audit = audit_worker(WorkerStatus::Completed, "evidence0001", "tip0001");
    let audit_value = serde_json::to_value(&audit).expect("audit JSON");
    assert!(audit_value.get("kind").and_then(Value::as_str) == Some("audit"));
    let restored_audit: WorkerRecord =
        serde_json::from_value(audit_value).expect("audit worker round-trips");
    assert_eq!(restored_audit.kind, "audit");
    assert_eq!(restored_audit.audit_target.as_deref(), Some("evidence0001"));
    assert_eq!(restored_audit.audit_tip.as_deref(), Some("tip0001"));
}

#[test]
fn high_risk_merge_gate_requires_a_fresh_completed_audit() {
    let records_empty: Vec<WorkerRecord> = Vec::new();

    // High-risk work cannot merge on the lead's evidence alone.
    let mut high = in_review_worker(Some(evidence()));
    high.review_risk = "high".into();
    let missing = validate_merge(&high, "tip0001", &records_empty, &full_lane(), &proving::MergeProof::default())
        .expect_err("high-risk work needs an independent audit");
    assert!(
        missing.contains("high-risk reviews require an independent reviewer"),
        "{missing}"
    );

    // A linked adjudication without the tracked audit is refused.
    let mut untracked_evidence = evidence();
    untracked_evidence.independent_reviewer_id = Some("auditor0001".into());
    untracked_evidence.audit_adjudication = Some("accepted".into());
    let mut untracked_worker = in_review_worker(Some(untracked_evidence));
    untracked_worker.review_risk = "high".into();
    let untracked = validate_merge(&untracked_worker, "tip0001", &records_empty, &full_lane(), &proving::MergeProof::default())
        .expect_err("the linked reviewer must be a tracked worker");
    assert!(untracked.contains("not a tracked worker"), "{untracked}");

    // Linking a tracked implementation worker is refused: only
    // read-only audit workers may be linked.
    let mut implementer = cleanup_worker(
        "auditor0001",
        "wt/agent-auditor0001",
        Path::new("unused"),
        WorkerStatus::Completed,
    );
    implementer.kind = "implementation".into();
    let wrong_kind = validate_merge(&untracked_worker, "tip0001", &[implementer], &full_lane(), &proving::MergeProof::default())
        .expect_err("an implementation worker is not an independent audit");
    assert!(wrong_kind.contains("not a read-only audit worker"), "{wrong_kind}");

    // An audit still working cannot be linked.
    let mut live = audit_worker(WorkerStatus::Working, "evidence0001", "tip0001");
    live.status = WorkerStatus::Working;
    let incomplete = validate_merge(&untracked_worker, "tip0001", &[live], &full_lane(), &proving::MergeProof::default())
        .expect_err("an unfinished audit must not merge");
    assert!(incomplete.contains("not completed"), "{incomplete}");

    // An audit of another worker is refused.
    let foreign = audit_worker(WorkerStatus::Completed, "other0001", "tip0001");
    let mismatched = validate_merge(&untracked_worker, "tip0001", &[foreign], &full_lane(), &proving::MergeProof::default())
        .expect_err("a foreign audit must not link");
    assert!(mismatched.contains("reviews 'other0001'"), "{mismatched}");

    // An audit at an older tip is stale after a fix commit moved it.
    let stale = audit_worker(WorkerStatus::Completed, "evidence0001", "tip0000");
    let stale_error = validate_merge(&untracked_worker, "tip0001", &[stale], &full_lane(), &proving::MergeProof::default())
        .expect_err("a stale audit must block the merge");
    assert!(stale_error.contains("stale"), "{stale_error}");

    // Linkage without a written adjudication is refused even for
    // standard-risk work.
    let mut unadjudicated = evidence();
    unadjudicated.independent_reviewer_id = Some("auditor0001".into());
    unadjudicated.audit_adjudication = None;
    let standard = in_review_worker(Some(unadjudicated));
    let unadjudicated_error = validate_merge(
        &standard,
        "tip0001",
        &[audit_worker(WorkerStatus::Completed, "evidence0001", "tip0001")],
        &full_lane(),
        &proving::MergeProof::default(),
    )
    .expect_err("linking an audit requires an adjudication");
    assert!(
        unadjudicated_error.contains("audit_adjudication"),
        "{unadjudicated_error}"
    );

    // A completed audit at the exact merge tip plus a written
    // adjudication merges.
    let mut adjudicated = evidence();
    adjudicated.independent_reviewer_id = Some("auditor0001".into());
    adjudicated.audit_adjudication = Some("accepted".into());
    let mut reviewed = in_review_worker(Some(adjudicated));
    reviewed.review_risk = "high".into();
    validate_merge(
        &reviewed,
        "tip0001",
        &[audit_worker(WorkerStatus::Completed, "evidence0001", "tip0001")],
        &full_lane(),
        &proving::MergeProof::default(),
    )
    .expect("a fresh completed audit with an adjudication merges");
}

/// A team whose worker branch carries one commit with `changes` relative to
/// the lead branch, so a review of the worker sees exactly that diff.
async fn lane_fixture(
    id: &str,
    changes: &[(&str, String)],
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    TeamRuntime,
    WorkerRecord,
) {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    // A merge refuses main, so the fixture reviews and merges on a real
    // lead branch.
    run_git(root.path(), &["checkout", "-b", "wt/lead"]);
    let record = worker(root.path(), id);
    provision_agent_worktree(
        root.path().to_path_buf(),
        record.id.clone(),
        "wt/lead".to_string(),
    )
    .await
    .expect("provision the worker worktree");
    for (path, contents) in changes {
        let file = record.worktree.join(path);
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).expect("change directory");
        }
        std::fs::write(&file, contents).expect("write the change");
    }
    run_git(&record.worktree, &["add", "."]);
    run_git(&record.worktree, &["commit", "-m", "worker change"]);
    let team = open_test_team(root.path(), state.path(), vec![record.clone()]).await;
    (root, state, team, record)
}

#[tokio::test]
async fn light_change_accepts_intent_only_evidence() {
    // A diff that only touches a *.test.ts file reviews on the unanchored
    // pass and the intent alone, and the answer says the light lane applied.
    let (_root, _state, team, record) = lane_fixture(
        "lightlane0001",
        &[("src/app.test.ts", "it('works', () => {});\n".to_string())],
    )
    .await;

    let reviewed = team
        .handle_lead_host_tool(
            "team_review",
            json!({
                "worker_id": record.id,
                "summary": "test-only change",
                "findings": [],
                "evidence": {
                    "unanchored_pass": true,
                    "intent": "the diff only pins the reviewed behavior"
                }
            }),
        )
        .await;
    assert!(reviewed.success, "{}", reviewed.output);
    assert!(
        reviewed.output.contains("light review"),
        "the answer says which lane applied: {}",
        reviewed.output
    );

    let persisted = team.worker(&record.id).await.expect("the reviewed worker");
    let review = persisted.review.as_ref().expect("the review record");
    assert_eq!(
        review.lane.as_deref(),
        Some("light review: test-only change"),
        "{persisted:?}"
    );
    // The light review persisted the intent alone: the four optional fields
    // stay empty and the record still decodes.
    let evidence = review.evidence.as_ref().expect("the evidence");
    assert_eq!(evidence.execution, "");
    assert_eq!(evidence.residual_risk, "");
    team.shutdown().await;
}

#[tokio::test]
async fn large_change_requires_full_evidence() {
    // A 200-line source change with the same intent-only evidence is
    // refused: the error names the changed-line count and the four fields
    // the full lane still requires.
    let (_root, _state, team, record) = lane_fixture(
        "lightlane0002",
        &[("src/lib.rs", "pub fn changed() {}\n".repeat(200))],
    )
    .await;

    let refused = team
        .handle_lead_host_tool(
            "team_review",
            json!({
                "worker_id": record.id,
                "summary": "large change",
                "findings": [],
                "evidence": {
                    "unanchored_pass": true,
                    "intent": "the diff only pins the reviewed behavior"
                }
            }),
        )
        .await;
    assert!(!refused.success);
    let error = refused.output;
    assert!(error.contains("not light"), "{error}");
    assert!(error.contains("200"), "{error}");
    for field in ["execution", "integration", "test_quality", "residual_risk"] {
        assert!(error.contains(field), "{error}");
    }
    // Nothing was recorded: the worker never entered review.
    let untouched = team.worker(&record.id).await.expect("the worker");
    assert_eq!(untouched.status, WorkerStatus::Completed);
    team.shutdown().await;
}

#[tokio::test]
async fn merge_gate_accepts_a_light_review() {
    // A light review records the unanchored pass and the intent alone, and
    // the merge gate — re-deciding lightness at the same tip — lets it
    // merge without the four optional assessments.
    let (_root, _state, team, record) = lane_fixture(
        "lightlane0003",
        &[("src/app.spec.ts", "it('works', () => {});\n".to_string())],
    )
    .await;

    let reviewed = team
        .review(
            &record.id,
            "test-only change".into(),
            Vec::new(),
            light_evidence(),
        )
        .await
        .expect("the light review records");
    assert_eq!(reviewed.status, WorkerStatus::InReview);
    assert_eq!(
        reviewed
            .review
            .as_ref()
            .and_then(|review| review.lane.clone()),
        Some("light review: test-only change".to_string())
    );

    team.record_check(&record.id, "cargo test".into(), "passed".into(), None)
        .await
        .expect("record the check");
    let merged = team
        .merge(&record.id)
        .await
        .expect("a light review merges");
    assert_eq!(merged.status, WorkerStatus::Merged);
    assert!(merged.merge.is_some());
    team.shutdown().await;
}

#[test]
fn high_risk_dispatch_requires_observable_acceptance_scenarios() {
    let no_section =
        require_acceptance_scenarios("planid01", "# Plan\n\n## Goal\nShip it.\n")
            .expect_err("a plan without the section must block high-risk dispatch");
    assert!(no_section.contains("plan 'planid01' does not declare"), "{no_section}");
    assert!(no_section.contains("add_acceptance_scenarios"), "{no_section}");

    // A heading the board escaped into the context is prose, not the
    // plan's section.
    let escaped = require_acceptance_scenarios(
        "planid01",
        "# Plan\n\n## Context\n\\## Acceptance scenarios\n- A restart reloads every record.\n",
    )
    .expect_err("an escaped heading must not count as the section");
    assert!(escaped.contains("does not declare"), "{escaped}");

    let no_bullet = require_acceptance_scenarios(
        "planid01",
        "# Plan\n\n## Acceptance scenarios\n\n- x\n\nNone yet.\n",
    )
    .expect_err("a section without observable bullets must block high-risk dispatch");
    assert!(no_bullet.contains("no observable bullet"), "{no_bullet}");

    require_acceptance_scenarios(
        "planid01",
        "# Plan\n\n## Acceptance scenarios\n\n- A standard worker cannot merge with only a summary and passing checks.\n\n## Steps\n- done\n",
    )
    .expect("observable bullets validate high-risk dispatch");
}

#[test]
fn high_risk_dispatch_accepts_complete_openspec_delta_scenarios() {
    let complete = "# Plan\n\n## Spec changes\n\n### importer\n\n#### ADDED Requirements\n\n##### Requirement: Rows survive\nThe system SHALL retain rows.\n\n###### Scenario: Contract exercised\n- **WHEN** rows are imported\n- **THEN** every row remains visible\n";
    require_acceptance_scenarios("planid01", complete)
        .expect("a complete OpenSpec scenario satisfies high-risk dispatch");
    // The acceptance is not vacuous: the same delta without its Scenario block
    // is refused, so the Requirement prose alone cannot pass (the sibling case
    // covers a Scenario that lacks THEN).
    let without_scenario = complete.replace("###### Scenario: Contract exercised\n", "");
    let refused = require_acceptance_scenarios("planid01", &without_scenario)
        .expect_err("a Requirement without a Scenario must not pass");
    assert!(refused.contains("requires acceptance scenarios"), "{refused}");
}

#[test]
fn high_risk_dispatch_refuses_spec_changes_without_complete_scenarios() {
    require_acceptance_scenarios(
        "planid01",
        "# Plan\n\n## Spec changes\n\n### importer\n\n#### REMOVED Requirements\n\n##### Requirement: Old behavior\nNo longer needed.\n",
    )
    .expect_err("a Spec changes section without scenarios must not pass");

    require_acceptance_scenarios(
        "planid01",
        "# Plan\n\n## Spec changes\n\n### importer\n\n#### MODIFIED Requirements\n\n##### Requirement: Rows survive\nThe system SHALL retain rows.\n\n###### Scenario: Incomplete\n- **WHEN** rows are imported\n",
    )
    .expect_err("a scenario without THEN must not pass");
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

/// `team_status` answers compactly by default — the answer lands in the
/// lead's own context — and with the whole record on `detail`.
#[tokio::test]
async fn team_status_is_compact_by_default_and_full_on_detail() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let reviewed = reviewed_worker(root.path(), "00000001000000000001");
    let merged = merged_worker(root.path(), "00000001000000000002");
    let team = open_test_team(root.path(), state.path(), vec![reviewed, merged]).await;

    let answer = team_status_answer(&team, json!({})).await;
    assert_eq!(answer["action"], "team_status");
    let entries = answer["result"].as_array().expect("a worker array");
    assert_eq!(entries.len(), 2);
    let entry = &entries[0];
    assert_eq!(entry["id"], "00000001000000000001");
    assert_eq!(entry["status"], "in_review");
    assert_eq!(entry["kind"], "implementation");
    assert_eq!(entry["tier"], "routine");
    assert_eq!(entry["model"], "scripted-a");
    assert_eq!(entry["plan_id"], "plan0001");
    assert_eq!(entry["plan_step"], 2);
    assert_eq!(entry["branch"], agent_branch("00000001000000000001"));
    assert_eq!(entry["error"], "a recorded error");
    assert_eq!(entry["cost_micros"], 1234);
    assert_eq!(entry["last_activity_ms"], 42);
    assert!(entry["pending"].is_null(), "{entry}");
    for oversized in ["brief", "opening_prompt", "inbox", "transcript"] {
        assert!(
            entry.get(oversized).is_none(),
            "the compact entry carries {oversized}: {entry}"
        );
    }
    // Only the open finding, and only its identity.
    let findings = entry["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["id"], "finding1");
    assert_eq!(findings[0]["severity"], "high");
    assert_eq!(findings[0]["title"], "the open one");
    assert_eq!(findings[0]["file"], "src/a.rs");
    assert_eq!(findings[0]["line"], 7);
    assert!(
        findings[0].get("detail").is_none(),
        "the compact finding carries its detail: {}",
        findings[0]
    );
    // Checks keep their verdict and tip prefix, not the output.
    let checks = entry["checks"].as_array().expect("checks");
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["name"], "cargo test");
    assert_eq!(checks[0]["status"], "passed");
    assert_eq!(checks[0]["tip"], "01234567");
    assert!(
        checks[0].get("detail").is_none(),
        "the compact check carries its output: {}",
        checks[0]
    );
    // The review keeps its summary and tip, not the evidence.
    assert_eq!(entry["review"]["summary"], "looks right");
    assert_eq!(entry["review"]["tip"], "01234567");
    assert!(
        entry["review"].get("evidence").is_none(),
        "the compact review carries its evidence: {}",
        entry["review"]
    );
    // A merged worker names its merge commit and carries no review block.
    let merged_entry = &entries[1];
    assert_eq!(merged_entry["status"], "merged");
    assert_eq!(merged_entry["merge"]["commit"], "abcdef0123456789");
    assert!(merged_entry.get("review").is_none(), "{merged_entry}");

    // `detail` returns the record as before, transcripts aside.
    let full = team_status_answer(&team, json!({"detail": true})).await;
    let entries = full["result"].as_array().expect("a worker array");
    assert_eq!(entries.len(), 2);
    let entry = &entries[0];
    assert_eq!(entry["brief"], "the whole brief");
    assert_eq!(entry["opening_prompt"], "the whole opening prompt");
    assert_eq!(entry["checks"][0]["detail"], "the whole check output");
    assert_eq!(entry["findings"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        entry["review"]["evidence"]["residual_risk"],
        "the whole residual risk"
    );
    assert!(
        entry.get("transcript").is_none(),
        "transcripts stay out: {entry}"
    );

    // The worker_id filter works in both forms; an unknown id still fails.
    for detail in [false, true] {
        let answer = team_status_answer(
            &team,
            json!({"worker_id": "00000001000000000002", "detail": detail}),
        )
        .await;
        let entries = answer["result"].as_array().expect("a worker array");
        assert_eq!(entries.len(), 1, "detail {detail}: {answer}");
        assert_eq!(entries[0]["id"], "00000001000000000002");
    }
    let missing = team
        .handle_lead_host_tool("team_status", json!({"worker_id": "nope"}))
        .await;
    assert!(!missing.success, "an unknown worker id fails: {}", missing.output);
    team.shutdown().await;
}

/// Every team tool answers with the same compact worker entry the lead
/// already reads from `team_status`; the whole record stays in `data`.
#[tokio::test]
async fn team_tools_answer_with_the_compact_worker_entry() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    // A cleaned-up worker keeps its branch, so a check resolves the tip
    // without a live checkout.
    let id = "00000001000000000001";
    let mut worker = reviewed_worker(root.path(), id);
    worker.status = WorkerStatus::Cancelled;
    worker.worktree = std::path::PathBuf::new();
    worker.checks.clear();
    run_git(root.path(), &["branch", &agent_branch(id)]);
    let team = open_test_team(root.path(), state.path(), vec![worker]).await;

    let answer = team
        .handle_lead_host_tool(
            "team_check",
            json!({
                "worker_id": id,
                "name": "cargo test --workspace",
                "status": "passed",
                "detail": "the whole check output again",
            }),
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let receipt: Value = serde_json::from_str(&answer.output).expect("JSON receipt");
    assert_eq!(receipt["action"], "team_check");
    let entry = &receipt["result"];
    assert_eq!(entry["id"], id);
    assert_eq!(entry["status"], "cancelled");
    // Status, checks and findings stay; the oversized fields do not.
    let checks = entry["checks"].as_array().expect("checks");
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["name"], "cargo test --workspace");
    assert_eq!(checks[0]["status"], "passed");
    assert_eq!(checks[0]["tip"].as_str().map(str::len), Some(8), "{entry}");
    assert!(
        checks[0].get("detail").is_none(),
        "the compact check carries its output: {}",
        checks[0]
    );
    let findings = entry["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["id"], "finding1");
    for oversized in ["brief", "opening_prompt", "inbox", "transcript"] {
        assert!(
            entry.get(oversized).is_none(),
            "the team tool answer carries {oversized}: {entry}"
        );
    }
    // The whole record stays in `data` for callers that need it.
    let data = answer.data.as_ref().expect("structured data");
    assert_eq!(data["brief"], "the whole brief");
    assert_eq!(data["opening_prompt"], "the whole opening prompt");

    team.shutdown().await;
}

/// A release forgets every helper that led, so a helper that closes after
/// one cannot keep a stale claim alive, and a detached lead remembers no
/// new helper until it attaches again.
#[tokio::test]
async fn a_release_forgets_every_external_bridge() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;

    // Two helpers led; one closing must leave the other in charge.
    assert!(team.attach_external_lead(), "the first attach takes the team");
    team.note_external_bridge("a");
    team.note_external_bridge("b");
    assert_eq!(team.forget_external_bridge("a"), 1, "b still leads");

    // A release forgets every helper, and none is noted while detached.
    assert!(team.detach_external_lead());
    team.note_external_bridge("c");
    assert_eq!(team.forget_external_bridge("b"), 0, "the release forgot b");
    assert_eq!(team.forget_external_bridge("c"), 0, "a detached lead notes no helper");

    // The next attach starts with no remembered helpers.
    assert!(team.attach_external_lead(), "it can lead again");
    assert_eq!(team.forget_external_bridge("a"), 0, "the release had cleared the set");
    team.shutdown().await;
}

/// `team_status` says who leads: the in-app lead, an attached Claude Code
/// session, or one that was released for silence.
#[tokio::test]
async fn team_status_names_the_lead_and_whether_it_is_attached() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;

    // No external lead: Mnemo2's own lead leads.
    let answer = team_status_answer(&team, json!({})).await;
    assert_eq!(
        answer["lead"],
        json!({"kind": "in_app", "attached": false, "since_ms": null, "idle_since_ms": null}),
        "{answer}"
    );

    // An attached Claude Code session leads.
    assert!(team.attach_external_lead(), "the first attach takes the team");
    let answer = team_status_answer(&team, json!({})).await;
    assert_eq!(answer["lead"]["kind"], "external", "{answer}");
    assert_eq!(answer["lead"]["attached"], true, "{answer}");
    assert!(answer["lead"]["since_ms"].as_u64().is_some(), "{answer}");
    assert!(answer["lead"]["idle_since_ms"].is_null(), "{answer}");

    // Released for silence: still the external session, no longer attached.
    assert!(team.detach_external_lead());
    team.mark_external_lead_idle(4242);
    let answer = team_status_answer(&team, json!({})).await;
    assert_eq!(answer["lead"]["kind"], "external", "{answer}");
    assert_eq!(answer["lead"]["attached"], false, "{answer}");
    assert!(answer["lead"]["since_ms"].is_null(), "{answer}");
    assert_eq!(answer["lead"]["idle_since_ms"], 4242, "{answer}");
    team.shutdown().await;
}

/// The Plans tab reads a plan's markdown through the team. An id no board
/// row names is refused before any plan file is touched, so a stray file
/// in `.coding/plans/` can never leak out through the command.
#[tokio::test]
async fn plan_document_returns_the_markdown_and_refuses_unknown_ids() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let plans_dir = root.path().join(".coding/plans");
    std::fs::create_dir_all(&plans_dir).expect("plans dir");
    let board = PlanBoard::new(&plans_dir, root.path().join(".coding/reviews"));
    let plan = board
        .create(mnemo::app::plan_board::PlanDraft {
            title: "Plans tab".into(),
            goal: "Show the whole plan".into(),
            context: "verified: the card hides the context; src-tauri/src/mnemo2/ipc.rs and mnemo2/src/components/PlanTab.svelte carry the fix; verify with cargo test.".into(),
            steps: vec!["**Expose** the document in src-tauri/src/mnemo2/ipc.rs".into()],

            acceptance: vec!["Details shows the context".into()],
            ..Default::default()
        })
        .expect("create the plan");
    let stray = "deadbeef";
    std::fs::write(
        plans_dir.join(format!("{stray}.md")),
        "# Plan: stray\n\n## Context\n\nunreachable\n",
    )
    .expect("stray plan file");
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let team = Arc::new(team);
    team.attach_board(Arc::new(board));

    let document = team.plan_document(&plan.id).expect("the plan document");
    assert!(document.contains("## Context"), "{document}");
    assert!(document.contains("verified: the card hides the context"), "{document}");

    let refused = team
        .plan_document(stray)
        .expect_err("an id no board row names is refused");
    assert!(refused.contains(stray), "{refused}");
    team.shutdown().await;
}

/// The lead's `team_dispatch` schema offers a read-back first turn for
/// large or subtle specs, as a boolean opt-in.
#[tokio::test]
async fn team_dispatch_schema_offers_read_back() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;

    let dispatch = team
        .lead_host_tools()
        .into_iter()
        .find(|tool| tool.name == "team_dispatch")
        .expect("team_dispatch");
    let read_back = &dispatch.parameters["properties"]["read_back"];
    assert_eq!(read_back["type"], json!("boolean"), "{read_back}");
    let description = read_back["description"]
        .as_str()
        .expect("a read_back description");
    assert!(description.contains("No questions."), "{description}");
    assert!(description.contains("waits for the lead's reply"), "{description}");
    team.shutdown().await;
}

#[tokio::test]
async fn team_dispatch_refuses_unmet_openspec_apply_requirements() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let openspec = root.path().join(".coding/openspec");
    let templates = openspec.join("schemas/custom/templates");
    std::fs::create_dir_all(&templates).expect("schema templates");
    for id in ["proposal", "research", "tasks"] {
        std::fs::write(templates.join(format!("{id}.md")), format!("# {id}\n"))
            .expect("template");
    }
    std::fs::write(
        openspec.join("schemas/custom/schema.yaml"),
        "name: custom\nversion: 1\nartifacts:\n  - {id: proposal, generates: proposal.md, template: proposal.md}\n  - {id: research, generates: research.md, template: research.md, instruction: Record evidence.}\n  - {id: tasks, generates: tasks.md, template: tasks.md}\napply: {requires: [research], tracks: tasks.md}\n",
    )
    .expect("schema.yaml");
    std::fs::write(
        openspec.join("config.yaml"),
        "schema: custom\nrules:\n  research: Cite the source.\n",
    )
    .expect("config.yaml");
    let board = PlanBoard::new(
        root.path().join(".coding/plans"),
        root.path().join(".coding/reviews"),
    );
    let plan = board
        .create(mnemo::app::plan_board::PlanDraft {
            title: "Needs research".to_string(),
            goal: "Implement safely".to_string(),
            context: "Symptom: dispatch lacks artifact gates; src-tauri/src/mnemo2/team.rs validates the plan; verify with cargo test.".to_string(),
            steps: vec!["Implement in src-tauri/src/mnemo2/team.rs and run cargo test".to_string()],
            ..Default::default()
        })
        .expect("creation is allowed before apply requirements are met");
    let team = Arc::new(team);
    team.attach_board(Arc::new(board));

    let error = team
        .dispatch_request(DispatchRequest {
            brief: "Implement the plan".to_string(),
            tier: None,
            dispatch_routing: false,
            source: DispatchSource::Ipc,
            sender: MessageSender::User,
            model: None,
            reasoning_effort: None,
            worker_id: None,
            plan: Some(PlanRef {
                plan_id: plan.id.clone(),
                step: 0,
            }),
            review_risk: None,
            read_back: false,
        })
        .await
        .expect_err("apply.requires must refuse dispatch");
    assert!(error.contains("cannot be dispatched"), "{error}");
    assert!(error.contains("artifact 'research'"), "{error}");
    assert!(error.contains("Cite the source."), "{error}");
    assert!(team.records.lock().await.is_empty());
    team.shutdown().await;
}

/// Idempotent re-dispatch compares `read_back` like the brief: the same
/// worker id with a different value is refused rather than silently
/// re-pinned.
#[tokio::test]
async fn redispatch_with_a_different_read_back_is_refused() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut existing = worker(root.path(), "00000001000000000001");
    existing.brief = "BRIEF-91x".to_string();
    let team = open_test_team(root.path(), state.path(), vec![existing.clone()]).await;

    let (reused, fresh, _) = team
        .dispatch_request(DispatchRequest {
            brief: "BRIEF-91x".to_string(),
            tier: None,
            dispatch_routing: false,
        source: DispatchSource::Ipc,
            sender: MessageSender::User,
            model: None,
            reasoning_effort: None,
            worker_id: Some(existing.id.clone()),
            plan: None,
            review_risk: None,
            read_back: false,
        })
        .await
        .expect("the identical re-dispatch reuses the worker");
    assert!(fresh, "the identical re-dispatch is a reuse");
    assert_eq!(reused.id, existing.id);

    let refused = team
        .dispatch_request(DispatchRequest {
            brief: "BRIEF-91x".to_string(),
            tier: None,
            dispatch_routing: false,
        source: DispatchSource::Ipc,
            sender: MessageSender::User,
            model: None,
            reasoning_effort: None,
            worker_id: Some(existing.id.clone()),
            plan: None,
            review_risk: None,
            read_back: true,
        })
        .await
        .expect_err("a different read_back is refused");
    assert!(refused.contains("read_back"), "{refused}");
    team.shutdown().await;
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
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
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
        laya_tier: Some("high".into()),
        confidence: Some(0.8),
        cleared: true,
        lead_tier: Some("high".into()),
        routed_by: "lead".into(),
        ran_tier: Some("high".into()),
        nudged: None,
    });
    provision_agent_worktree(
        root.path().to_path_buf(),
        record.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("worker checkout");
    let team = open_test_team_with_config(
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

/// Every newly recorded finding lands in the workspace findings ledger, and
/// re-recording the same review appends nothing (plan 3c2ec71c step 1).
#[tokio::test]
async fn review_appends_findings_ledger_rows() {
    use crate::mnemo2::dispatch_routing::RoutingMode;
    let fixture = review_fixture(RoutingMode::Off, "ledger000001").await;
    let mut finding = open_finding("finding1");
    finding.category = Some("vacuous-test".to_string());
    finding.enforce = Some("test".to_string());
    fixture
        .team
        .review(
            &fixture.record.id,
            "first pass".into(),
            vec![finding.clone()],
            evidence(),
        )
        .await
        .expect("record the review");
    let path = fixture._root.path().join(".coding/reviews/findings.jsonl");
    let rows = std::fs::read_to_string(&path).expect("findings ledger");
    let rows: Vec<serde_json::Value> = rows
        .lines()
        .map(|line| serde_json::from_str(line).expect("ledger row"))
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["worker_id"], fixture.record.id.as_str());
    assert_eq!(rows[0]["finding_id"], "finding1");
    assert_eq!(rows[0]["category"], "vacuous-test");
    assert_eq!(rows[0]["enforce"], "test");
    assert_eq!(rows[0]["tier"], "high");
    fixture
        .team
        .review(
            &fixture.record.id,
            "second pass".into(),
            vec![finding],
            evidence(),
        )
        .await
        .expect("re-record the same finding");
    let rows = std::fs::read_to_string(&path).expect("findings ledger");
    assert_eq!(rows.lines().count(), 1, "the same review appends nothing");
    fixture.team.shutdown().await;
}

/// A review's answer tells the lead which finding categories are in use, so
/// it can reuse one instead of inventing a slug (plan 3c2ec71c step 1).
#[tokio::test]
async fn team_review_answer_lists_finding_categories() {
    use crate::mnemo2::dispatch_routing::RoutingMode;
    let fixture = review_fixture(RoutingMode::Off, "category000001").await;
    let args = json!({
        "worker_id": fixture.record.id,
        "summary": "checked the diff",
        "findings": [{
            "title": "vacuous assert",
            "detail": "asserts true",
            "file": "src/lib.rs",
            "severity": "low",
            "category": "vacuous-test",
            "enforce": "test"
        }],
        "evidence": serde_json::to_value(evidence()).expect("evidence"),
    });
    let answer = fixture.team.handle_lead_host_tool("team_review", args).await;
    assert!(answer.success, "{answer:?}");
    assert!(
        answer
            .output
            .contains("Finding categories in use: vacuous-test (1)"),
        "{}",
        answer.output
    );
    fixture.team.shutdown().await;
}

/// A review answer says when a category has now come up in its third worker's
/// review, and that review adds exactly one backlog proposal for a guard
/// (plan 3c2ec71c step 2).
#[tokio::test]
async fn third_worker_with_category_proposes_a_guard() {
    use crate::mnemo2::dispatch_routing::{save_routing_settings, RoutingMode, RoutingSettings};
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
    save_routing_settings(
        config.path(),
        &RoutingSettings {
            mode: RoutingMode::Off,
            ..RoutingSettings::default()
        },
    )
    .expect("routing settings");
    let mut records = Vec::new();
    // Distinct in their first 8 chars: that prefix names the branch/worktree.
    for id in ["thrdwkr1", "thrdwkr2", "thrdwkr3", "thrdwkr4"] {
        let record = worker(root.path(), id);
        provision_agent_worktree(
            root.path().to_path_buf(),
            record.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("worker checkout");
        records.push(record);
    }
    let team = open_test_team_with_config(
        root.path(),
        state.path(),
        records.clone(),
        config.path(),
    )
    .await;
    let review = |record: &WorkerRecord| {
        json!({
            "worker_id": record.id,
            "summary": "checked the diff",
            "findings": [{
                "title": "vacuous assert",
                "detail": "asserts true",
                "file": "src/lib.rs",
                "severity": "low",
                "category": "vacuous-test",
                "enforce": "test"
            }],
            "evidence": serde_json::to_value(evidence()).expect("evidence"),
        })
    };
    let backlog = root.path().join(".coding").join("backlog.jsonl");
    let marker = "[finding-category:vacuous-test]";
    for record in &records[..2] {
        let answer = team.handle_lead_host_tool("team_review", review(record)).await;
        assert!(answer.success, "{answer:?}");
        assert!(
            !answer.output.contains("Finding category 'vacuous-test'"),
            "two workers are not a pattern yet: {}",
            answer.output
        );
    }
    assert!(!backlog.exists(), "two workers propose nothing");
    let answer = team.handle_lead_host_tool("team_review", review(&records[2])).await;
    assert!(answer.success, "{answer:?}");
    assert!(
        answer.output.contains(
            "Finding category 'vacuous-test' has now come up in 3 reviews; \
             a backlog item proposes enforcing it."
        ),
        "{}",
        answer.output
    );
    let proposals: Vec<String> = std::fs::read_to_string(&backlog)
        .expect("backlog file")
        .lines()
        .filter(|line| line.contains(marker))
        .map(str::to_string)
        .collect();
    assert_eq!(proposals.len(), 1, "{proposals:?}");
    let answer = team.handle_lead_host_tool("team_review", review(&records[3])).await;
    assert!(answer.success, "{answer:?}");
    assert!(
        answer.output.contains(
            "Finding category 'vacuous-test' has now come up in 4 reviews; \
             a backlog item proposes enforcing it."
        ),
        "{}",
        answer.output
    );
    let after = std::fs::read_to_string(&backlog).expect("backlog file");
    assert_eq!(
        after.lines().filter(|line| line.contains(marker)).count(),
        1,
        "a fourth worker adds no second proposal"
    );
    team.shutdown().await;
}
#[tokio::test]
async fn review_and_fix_rounds_are_counted() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let record = worker(root.path(), "rounds000001");
    provision_agent_worktree(
        root.path().to_path_buf(),
        record.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    let team = open_test_team(root.path(), state.path(), vec![record.clone()]).await;

    let first = team
        .review(
            &record.id,
            "first pass".into(),
            vec![open_finding("finding1")],
            evidence(),
        )
        .await
        .expect("record the first review");
    assert_eq!(first.review_rounds, 1, "{first:?}");
    assert_eq!(first.fix_rounds, 0, "{first:?}");

    let routed = team
        .route_fix(&record.id, "finding1")
        .await
        .expect("route the finding back to the worker");
    assert_eq!(routed.review_rounds, 1, "{routed:?}");
    assert_eq!(routed.fix_rounds, 1, "{routed:?}");

    // The test endpoint cannot serve the fixer turn; freeze the session and
    // review the still-open finding again: that is review round two.
    team.stop_inner(&record.id).await.expect("stop the worker");
    let second = team
        .review(
            &record.id,
            "second pass".into(),
            vec![open_finding("finding1")],
            evidence(),
        )
        .await
        .expect("record the second review");
    assert_eq!(second.review_rounds, 2, "{second:?}");
    assert_eq!(second.fix_rounds, 1, "{second:?}");
    team.shutdown().await;
}

/// An independent audit is counted on the worker it audits, never on the
/// audit worker itself (plan 40eef714 step 4).
#[tokio::test]
async fn audit_dispatch_counts_on_the_target() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let plans_dir = root.path().join(".coding/plans");
    std::fs::create_dir_all(&plans_dir).expect("plans dir");
    let board = PlanBoard::new(&plans_dir, root.path().join(".coding/reviews"));
    let plan = board
        .create(mnemo::app::plan_board::PlanDraft {
            title: "Audited plan".into(),
            goal: "Count the audits".into(),
            context: "verified: src-tauri/src/mnemo2/team.rs records the audit round.".into(),
            steps: vec!["**Count** the audits in src-tauri/src/mnemo2/team.rs".into()],
            acceptance: vec!["The audited worker records the audit".into()],
            ..Default::default()
        })
        .expect("create the plan");
    let mut record = worker(root.path(), "audited00001");
    record.plan_id = Some(plan.id.clone());
    record.plan_step = Some(0);
    provision_agent_worktree(
        root.path().to_path_buf(),
        record.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    let team = open_test_team(root.path(), state.path(), vec![record.clone()]).await;
    let team = Arc::new(team);
    team.attach_board(Arc::new(board));

    let (audit, reused) = team
        .audit_dispatch(&record.id, "auditworker1", None, None, None)
        .await
        .expect("dispatch the audit");
    assert!(!reused, "a fresh audit is not a reuse");
    assert_eq!(audit.kind, "audit", "{audit:?}");
    assert_eq!(audit.audits, 0, "the count lands on the target: {audit:?}");
    let target = team.worker(&record.id).await.expect("the audited worker");
    assert_eq!(target.audits, 1, "{target:?}");
    team.shutdown().await;
}

/// An audit that reported ends its own session (plan 5779641): the
/// slot it held is freed the moment its turn ends, without the lead
/// stopping it, and its report is already recorded when that happens.
#[tokio::test]
async fn finished_audit_releases_its_slot() {
    let (fixture, _notices) = nudge_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings::default(),
        None,
        std::time::Duration::ZERO,
        vec![
            // The audit reports through message_parent, then ends its
            // turn — exactly what audit_prompt() tells it to do.
            tool_call_batch(
                "audit-report",
                "message_parent",
                r#"{"text":"Read-only audit: no findings; the change matches its plan."}"#,
            ),
            vec![
                mnemo::provider::LlmEvent::TextDelta {
                    text: "reported".to_string(),
                },
                mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                },
            ],
        ],
    )
    .await;
    let team = &fixture.team;
    // One slot: the audit itself is the only worker that may hold it.
    team.persistence.slots.store(1, Ordering::SeqCst);
    // The audited implementation worker: an idle record with a live
    // checkout, dispatched on the fixture's board plan.
    let mut target = worker(fixture._root.path(), "target00001");
    target.plan_id = Some(fixture.plan_id.clone());
    target.plan_step = Some(0);
    provision_agent_worktree(
        fixture._root.path().to_path_buf(),
        target.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the target checkout");
    team.records.lock().await.push(target.clone());

    let (audit, reused) = team
        .audit_dispatch(&target.id, "auditworker1", None, None, None)
        .await
        .expect("dispatch the audit into the one slot");
    assert!(!reused, "a fresh audit is not a reuse");
    let audit_id = audit.id.clone();
    let finished = eventually(|| async {
        let record = team.worker(&audit_id).await.ok()?;
        (record.status == WorkerStatus::Completed).then_some(record)
    })
    .await;
    // The report was recorded before the session ended.
    assert!(finished.report_delivered, "{finished:?}");
    assert!(
        team.messages()
            .await
            .iter()
            .any(|message| message.worker_id == audit_id),
        "the audit's report is recorded for the lead"
    );
    // The finished audit no longer counts against the slots. The release runs
    // after the finish is persisted, so poll instead of racing it.
    eventually(|| async { (team.live.lock().await.is_empty()).then_some(()) }).await;
    // The freed slot dispatches a fresh audit with no manual stop
    // (a different id prefix: the finished audit's branch stays).
    team.audit_dispatch(&target.id, "audittwo001", None, None, None)
        .await
        .expect("the released slot dispatches a fresh audit");
    team.shutdown().await;
}

/// An audit that wrote its findings as its final message instead of calling
/// `message_parent` still delivers a report (bug 2026-11-16): the pump takes
/// the turn's final assistant text, records it as the report — the same
/// `TeamMessage` and the same forwarded `message_parent` call — before the
/// turn's `Finished` event, so the lead reads the report notice first and the
/// audit frees its slot in the same pass.
#[tokio::test]
async fn an_audit_ending_with_plain_text_delivers_it_as_its_report() {
    const FINDINGS: &str = "Audit findings: none.";
    let (fixture, _notices) = nudge_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings::default(),
        None,
        std::time::Duration::ZERO,
        vec![vec![
            // The audit writes its findings and ends its turn: it never
            // calls message_parent (the fourthAud1 case).
            mnemo::provider::LlmEvent::TextDelta {
                text: FINDINGS.to_string(),
            },
            mnemo::provider::LlmEvent::Finish {
                reason: mnemo::provider::FinishReason::Stop,
            },
        ]],
    )
    .await;
    let team = &fixture.team;
    // The forwarded event stream: its order is the order of the lead's
    // notices.
    let mut events = team.subscribe();
    // One slot: the audit itself is the only worker that may hold it.
    team.persistence.slots.store(1, Ordering::SeqCst);
    let mut target = worker(fixture._root.path(), "target00001");
    target.plan_id = Some(fixture.plan_id.clone());
    target.plan_step = Some(0);
    provision_agent_worktree(
        fixture._root.path().to_path_buf(),
        target.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the target checkout");
    team.records.lock().await.push(target.clone());

    let (audit, reused) = team
        .audit_dispatch(&target.id, "auditworker1", None, None, None)
        .await
        .expect("dispatch the audit into the one slot");
    assert!(!reused, "a fresh audit is not a reuse");
    let audit_id = audit.id.clone();
    let finished = eventually(|| async {
        let record = team.worker(&audit_id).await.ok()?;
        (record.status == WorkerStatus::Completed && record.report_delivered)
            .then_some(record)
    })
    .await;
    // The plain-text turn delivered a report, exactly as a message_parent
    // call would have.
    assert!(finished.report_delivered, "{finished:?}");
    let reports: Vec<_> = team
        .messages()
        .await
        .into_iter()
        .filter(|message| message.worker_id == audit_id)
        .collect();
    assert_eq!(
        reports.len(),
        1,
        "one report, not an empty or repeated one: {reports:?}"
    );
    assert_eq!(reports[0].text, FINDINGS, "{reports:?}");
    // The report notice precedes the adjudication notice: the pump forwards
    // the report as a `message_parent` call before the turn's `Finished`
    // event.
    let forwarded = forwarded_until_finished(&mut events).await;
    let report_at = forwarded
        .iter()
        .position(|event| {
            matches!(
                event,
                SerializableAgentEvent::HostToolCall { name, .. }
                    if name.as_str() == "message_parent"
            )
        })
        .unwrap_or_else(|| {
            panic!("the report is forwarded as a message_parent call: {forwarded:?}")
        });
    let finished_at = forwarded
        .iter()
        .position(|event| matches!(event, SerializableAgentEvent::Finished { .. }))
        .unwrap_or_else(|| panic!("the turn's finish is forwarded: {forwarded:?}"));
    assert!(
        report_at < finished_at,
        "the report notice precedes the adjudication notice: {forwarded:?}"
    );
    // The reported audit released its session in the same pass.
    eventually(|| async { (team.live.lock().await.is_empty()).then_some(()) }).await;
    // The freed slot dispatches a fresh audit with no manual stop.
    team.audit_dispatch(&target.id, "audittwo001", None, None, None)
        .await
        .expect("the released slot dispatches a fresh audit");
    team.shutdown().await;
}

/// An audit that ends its turn with no text at all is asked for its report
/// (bug 2026-11-16): one automatic host message tells it to send its findings
/// through `message_parent`, and its session stays available to answer
/// instead of being released with nothing delivered.
#[tokio::test]
async fn an_audit_ending_silently_is_asked_for_its_report_once() {
    const ASK: &str = "Your audit report did not reach the lead. Send your complete findings with message_parent now, then end your turn.";
    let (fixture, _notices) = nudge_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings::default(),
        None,
        std::time::Duration::ZERO,
        vec![
            // The audit's first turn ends with no text and no report.
            vec![mnemo::provider::LlmEvent::Finish {
                reason: mnemo::provider::FinishReason::Stop,
            }],
        ],
    )
    .await;
    let team = &fixture.team;
    team.persistence.slots.store(1, Ordering::SeqCst);
    let mut target = worker(fixture._root.path(), "target00001");
    target.plan_id = Some(fixture.plan_id.clone());
    target.plan_step = Some(0);
    provision_agent_worktree(
        fixture._root.path().to_path_buf(),
        target.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the target checkout");
    team.records.lock().await.push(target.clone());

    let (audit, _reused) = team
        .audit_dispatch(&target.id, "auditworker1", None, None, None)
        .await
        .expect("dispatch the audit into the one slot");
    let audit_id = audit.id.clone();
    let asked = eventually(|| async {
        let record = team.worker(&audit_id).await.ok()?;
        (!record.inbox.is_empty()).then_some(record)
    })
    .await;
    // One automatic message, from the host, with the decided words.
    assert_eq!(asked.inbox.len(), 1, "one automatic ask: {asked:?}");
    assert_eq!(asked.inbox[0].sender, MessageSender::Mnemo, "{asked:?}");
    assert_eq!(asked.inbox[0].kind, InboxKind::Prompt, "{asked:?}");
    assert_eq!(asked.inbox[0].text, ASK, "{asked:?}");
    // The silent turn delivered no empty report, and its session was not
    // released: the ask's follow-up turn (the scripted default "done" text)
    // is what carries the report and frees the slot.
    let finished = eventually(|| async {
        let record = team.worker(&audit_id).await.ok()?;
        (record.status == WorkerStatus::Completed && record.report_delivered)
            .then_some(record)
    })
    .await;
    assert!(finished.report_delivered, "{finished:?}");
    let reports: Vec<_> = team
        .messages()
        .await
        .into_iter()
        .filter(|message| message.worker_id == audit_id)
        .collect();
    assert_eq!(
        reports.len(),
        1,
        "the silent turn delivered no report: {reports:?}"
    );
    assert_eq!(
        reports[0].text, "done",
        "the ask's follow-up turn carried the report: {reports:?}"
    );
    let final_record = team.worker(&audit_id).await.expect("the audit record");
    assert_eq!(
        final_record.inbox.len(),
        1,
        "exactly one ask, never a second: {final_record:?}"
    );
    team.shutdown().await;
}

/// A finished audit never comes back (plan 5779641): resume, compact,
/// model change and message are all refused with the same words.
#[tokio::test]
async fn finished_audit_cannot_be_resumed() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut audit = worker(root.path(), "auditworker1");
    audit.kind = "audit".to_string();
    audit.status = WorkerStatus::Completed;
    audit.report_delivered = true;
    let team = open_test_team(root.path(), state.path(), vec![audit]).await;
    let refusal = "audit worker 'auditworker1' already delivered its report; dispatch a new audit with team_audit_dispatch";
    let error = team
        .resume("auditworker1")
        .await
        .expect_err("resume refuses a finished audit");
    assert_eq!(error, refusal);
    let error = team
        .compact("auditworker1")
        .await
        .expect_err("compact refuses a finished audit");
    assert_eq!(error, refusal);
    let error = team
        .change_model("auditworker1", None, None, ChangeSource::User)
        .await
        .expect_err("change_model refuses a finished audit");
    assert_eq!(error, refusal);
    let error = team
        .message(
            "auditworker1",
            "one more look at the diff".to_string(),
            MessageSender::User,
        )
        .await
        .expect_err("message refuses a finished audit");
    assert_eq!(error, refusal);
    team.set_catalog(
        vec![lead_model("scripted-difficult")],
        tiers_dto! {
            difficult: vec!["test/scripted-difficult".into()],
            average: Vec::new(),
            simple: Vec::new(),
        },
        Vec::new(),
    );
    let result = team
        .handle_lead_host_tool(
            "team_resume",
            json!({"worker_id": "auditworker1", "tier": "high"}),
        )
        .await;
    assert!(!result.success);
    assert!(result.output.contains(refusal), "{}", result.output);
    team.shutdown().await;
}

/// The other side of the coin: an audit that failed before it reported
/// keeps today's resume path — the lead can still bring it back.
#[tokio::test]
async fn audit_that_failed_before_reporting_can_still_be_resumed() {
    let (fixture, _notices) = nudge_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings::default(),
        None,
        std::time::Duration::ZERO,
        vec![vec![
            mnemo::provider::LlmEvent::TextDelta {
                text: "done".to_string(),
            },
            mnemo::provider::LlmEvent::Finish {
                reason: mnemo::provider::FinishReason::Stop,
            },
        ]],
    )
    .await;
    let team = &fixture.team;
    let mut audit = worker(fixture._root.path(), "auditworker1");
    audit.kind = "audit".to_string();
    audit.status = WorkerStatus::Failed;
    audit.error = Some("the audit's turn failed before any report".to_string());
    provision_agent_worktree(
        fixture._root.path().to_path_buf(),
        audit.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the audit checkout");
    team.records.lock().await.push(audit.clone());
    let resumed = team
        .resume("auditworker1")
        .await
        .expect("a failed audit can still be resumed");
    assert_eq!(resumed.status, WorkerStatus::Idle, "{resumed:?}");
    team.shutdown().await;
}

/// An audit whose session cannot start is reported as a terminal failure the
/// lead can act on: the record lands Failed with the reason (never a stuck
/// Dispatching), and re-dispatching the same reviewer retries instead of
/// silently doing nothing (team/audit.rs 82%).
#[tokio::test]
async fn an_audit_worker_that_fails_still_reports_a_terminal_state() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let plans_dir = root.path().join(".coding/plans");
    std::fs::create_dir_all(&plans_dir).expect("plans dir");
    let board = PlanBoard::new(&plans_dir, root.path().join(".coding/reviews"));
    let plan = board
        .create(mnemo::app::plan_board::PlanDraft {
            title: "Audited plan".into(),
            goal: "Report the failure".into(),
            context: "verified: src-tauri/src/mnemo2/team/tests.rs drives the audit".into(),
            steps: vec!["**Report** the audit failure in src-tauri/src/mnemo2/team/audit.rs".into()],
            acceptance: vec!["The failed audit is Failed, not Dispatching".into()],
            ..Default::default()
        })
        .expect("create the plan");
    let mut record = worker(root.path(), "audited00001");
    record.plan_id = Some(plan.id.clone());
    record.plan_step = Some(0);
    provision_agent_worktree(
        root.path().to_path_buf(),
        record.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    let team = open_test_team(root.path(), state.path(), vec![record.clone()]).await;
    let team = std::sync::Arc::new(team);
    team.attach_board(std::sync::Arc::new(board));
    // A catalog whose only entry the engine cannot resolve: the audit's
    // session spawn fails after its record is stored.
    team.set_catalog(
        vec![LeadModel {
            endpoint: "broken".into(),
            model: "broken".into(),
            spec: "broken".into(),
            is_default: false,
            reasoning_efforts: Vec::new(),
            default_effort: None,
        }],
        mnemo::headless::TiersDto::default(),
        Vec::new(),
    );

    let error = team
        .audit_dispatch(&record.id, "auditworker1", Some("broken".into()), None, None)
        .await
        .expect_err("a session that cannot start fails the audit");
    assert!(
        error.contains("could not spawn the worker session"),
        "the dispatch error names the failed start: {error}"
    );
    let audit = team.worker("auditworker1").await.expect("the failed audit");
    assert_eq!(audit.kind, "audit", "{audit:?}");
    assert_eq!(audit.status, WorkerStatus::Failed, "{audit:?}");
    assert!(
        audit
            .error
            .as_deref()
            .is_some_and(|text| text.contains("could not spawn the worker session")),
        "the terminal record carries the reason: {:?}",
        audit.error
    );
    // Failed-and-stopped is terminal, so the same reviewer is reusable: the
    // retry reaches the start again instead of tripping over a Dispatching
    // record that never left its start.
    let retried = team
        .audit_dispatch(&record.id, "auditworker1", Some("broken".into()), None, None)
        .await
        .expect_err("the retry re-runs the failed start");
    assert!(
        retried.contains("could not spawn the worker session"),
        "the retry re-runs the failed start rather than refusing or reusing a stuck record: {retried}"
    );
    assert!(!retried.contains("ended without a usable report"), "{retried}");
    assert_eq!(
        team.worker("auditworker1").await.expect("the audit").status,
        WorkerStatus::Failed
    );
    team.shutdown().await;
}

/// Ledgers written before `report_delivered` existed decode without it;
/// a `Completed` audit from such a ledger still counts as finished.
#[tokio::test]
async fn legacy_completed_audit_counts_as_finished() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut audit = worker(root.path(), "auditworker1");
    audit.kind = "audit".to_string();
    audit.status = WorkerStatus::Completed;
    // The on-disk ledger predates the field: serialize and strip it.
    let mut value = serde_json::to_value(&audit).expect("serialize the audit");
    value
        .as_object_mut()
        .expect("the record serializes as an object")
        .remove("report_delivered");
    let legacy: WorkerRecord =
        serde_json::from_value(value).expect("decode the legacy ledger");
    assert!(!legacy.report_delivered, "{legacy:?}");
    assert!(audit_finished(&legacy), "{legacy:?}");
    let team = open_test_team(root.path(), state.path(), vec![legacy]).await;
    let error = team
        .resume("auditworker1")
        .await
        .expect_err("resume refuses a legacy completed audit");
    assert_eq!(
        error,
        "audit worker 'auditworker1' already delivered its report; dispatch a new audit with team_audit_dispatch"
    );
    team.shutdown().await;
}

/// A finished audit waits on nobody, so the session-start summary must not count it. An implementation worker awaiting review and an audit that failed before reporting still wait on the lead.
#[tokio::test]
async fn external_summary_does_not_count_finished_audits() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut finished = worker(root.path(), "auditworker1");
    finished.kind = "audit".to_string();
    finished.status = WorkerStatus::Completed;
    finished.report_delivered = true;
    let mut reviewing = worker(root.path(), "implworker01");
    reviewing.status = WorkerStatus::Completed;
    let mut failed_audit = worker(root.path(), "auditworker2");
    failed_audit.kind = "audit".to_string();
    failed_audit.status = WorkerStatus::Failed;
    let team = open_test_team(root.path(), state.path(), vec![finished, reviewing, failed_audit]).await;
    let summary = team.external_summary().await;
    assert!(summary.contains("2 waiting on you"), "{summary}");
    assert!(summary.contains("3 total"), "{summary}");
    team.shutdown().await;
}

/// A model switch appends the new spec once: `models_used` is the order the
/// worker ran in, without consecutive duplicates (plan 40eef714 step 4).
#[tokio::test]
async fn model_switch_appends_models_used() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    team.set_catalog(
        vec![lead_model("scripted-a"), lead_model("scripted-b")],
        mnemo::headless::TiersDto::default(),
        Vec::new(),
    );

    let dispatched = team
        .dispatch_with_id(
            "implement the counting feature".into(),
            Some("test/scripted-a".into()),
            Some("models00001".into()),
            None,
        )
        .await
        .expect("dispatch the worker on model A");
    assert_eq!(
        dispatched.models_used,
        vec!["test/scripted-a".to_string()],
        "{dispatched:?}"
    );

    let switched = team
        .change_model(
            "models00001",
            Some("test/scripted-b".into()),
            None,
            ChangeSource::User,
        )
        .await
        .expect("switch the worker to model B");
    assert_eq!(
        switched.models_used,
        vec![
            "test/scripted-a".to_string(),
            "test/scripted-b".to_string()
        ],
        "{switched:?}"
    );

    let again = team
        .change_model(
            "models00001",
            Some("test/scripted-b".into()),
            None,
            ChangeSource::User,
        )
        .await
        .expect("switch to model B again");
    assert_eq!(
        again.models_used,
        vec![
            "test/scripted-a".to_string(),
            "test/scripted-b".to_string()
        ],
        "a repeated model adds nothing: {again:?}"
    );
    team.shutdown().await;
}

struct StubDispatchClassifier {
    answer: Option<mnemo::memory::Answer>,
    /// Per-text overrides, first match wins: a classified text that contains
    /// the marker gets that answer instead of `answer`. It lets one stub read
    /// the dispatch text (step plus brief) on one tier and the drift text
    /// (step plus message) on another.
    rules: Vec<(String, Option<mnemo::memory::Answer>)>,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    delay: std::time::Duration,
    /// `Some((first_gated_call, open))`: calls numbered `first_gated_call`
    /// (1-based) and later wait until `open` reads true; earlier calls
    /// answer at once. `None`: no call ever waits.
    gate: Option<(usize, tokio::sync::watch::Receiver<bool>)>,
    /// Every text Laya was asked about, in call order.
    texts: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl StubDispatchClassifier {
    fn new(answer: Option<mnemo::memory::Answer>) -> Self {
        Self {
            answer,
            rules: Vec::new(),
            calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            delay: std::time::Duration::ZERO,
            gate: None,
            texts: std::sync::Arc::default(),
        }
    }

    /// A classifier that answers `answer` when the classified text contains
    /// `marker` and `fallback` otherwise.
    fn by_text(
        marker: &str,
        answer: Option<mnemo::memory::Answer>,
        fallback: Option<mnemo::memory::Answer>,
    ) -> Self {
        Self {
            rules: vec![(marker.to_string(), answer)],
            ..Self::new(fallback)
        }
    }

    /// [`Self::by_text`] whose calls from `first_gated_call` (1-based) on
    /// block until the returned sender sends `true`; earlier calls answer at
    /// once.
    fn gated_by_text(
        marker: &str,
        answer: Option<mnemo::memory::Answer>,
        fallback: Option<mnemo::memory::Answer>,
        first_gated_call: usize,
    ) -> (Self, tokio::sync::watch::Sender<bool>) {
        let (open, gate) = tokio::sync::watch::channel(false);
        (
            Self {
                gate: Some((first_gated_call, gate)),
                ..Self::by_text(marker, answer, fallback)
            },
            open,
        )
    }

    fn slow(answer: Option<mnemo::memory::Answer>, delay: std::time::Duration) -> Self {
        Self { delay, ..Self::new(answer) }
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn texts(&self) -> Vec<String> {
        self.texts.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[async_trait::async_trait]
impl mnemo::memory::Classifier for StubDispatchClassifier {
    async fn classify(
        &self,
        state: &str,
        _question: &mnemo::memory::Question,
    ) -> Option<mnemo::memory::Answer> {
        self.texts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(state.to_string());
        let call = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        if let Some((first_gated_call, gate)) = &self.gate {
            if call >= *first_gated_call {
                let mut gate = gate.clone();
                // A dropped sender also ends the wait: the test is over.
                let _ = gate.wait_for(|open| *open).await;
            }
        }
        tokio::time::sleep(self.delay).await;
        self.rules
            .iter()
            .find(|(marker, _)| state.contains(marker.as_str()))
            .map_or_else(|| self.answer.clone(), |(_, answer)| answer.clone())
    }
}

struct RoutingFixture {
    _root: tempfile::TempDir,
    state: tempfile::TempDir,
    _config: tempfile::TempDir,
    team: std::sync::Arc<TeamRuntime>,
    plan_id: String,
    classifier: std::sync::Arc<StubDispatchClassifier>,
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
}

fn routing_answer(label: &str, confidence: f64) -> Option<mnemo::memory::Answer> {
    Some(mnemo::memory::Answer::Choice {
        label: label.into(),
        confidence,
        probabilities: std::collections::BTreeMap::new(),
    })
}

async fn routing_fixture_with(
    settings: crate::mnemo2::dispatch_routing::RoutingSettings,
    answer: Option<mnemo::memory::Answer>,
    install_classifier: bool,
    delay: std::time::Duration,
) -> RoutingFixture {
    use crate::mnemo2::dispatch_routing::save_routing_settings;
    use mnemo::app::plan_board::{PlanBoard, PlanDraft};

    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
    save_routing_settings(config.path(), &settings).expect("save routing mode");
    let mut team = open_test_team_with_config(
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
    let classifier = std::sync::Arc::new(StubDispatchClassifier::slow(answer, delay));
    if install_classifier {
        let slot: mnemo::memory::classifier::ClassifierSlot =
            std::sync::Arc::new(std::sync::RwLock::new(Some(classifier.clone())));
        team.classifier = Some(slot);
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
            goal: "Exercise Laya dispatch routing through the real worker lifecycle".into(),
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
        classifier,
    }
}

async fn routing_fixture(
    mode: crate::mnemo2::dispatch_routing::RoutingMode,
    answer: Option<mnemo::memory::Answer>,
    install_classifier: bool,
) -> RoutingFixture {
    routing_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        answer,
        install_classifier,
        std::time::Duration::ZERO,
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

/// Wait until the deferred classification of an explicit-choice dispatch
/// has written its `Route` row — the sync point for every assertion
/// about an async dispatch's corpus and record (plan c74b1987).
async fn wait_route_row(fixture: &RoutingFixture) -> DispatchRoutingRow {
    eventually(|| async {
        fixture
            .rows()
            .into_iter()
            .find(|row| matches!(row, DispatchRoutingRow::Route { .. }))
    })
    .await
}

/// Wait until the deferred label has landed on the worker's routing
/// block, then return the block.
async fn wait_laya_label(team: &TeamRuntime, worker_id: &str) -> WorkerRouting {
    eventually(|| async {
        team.worker(worker_id)
            .await
            .expect("worker")
            .routing
            .filter(|routing| routing.confidence.is_some())
    })
    .await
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
async fn report_streak_team(
    responses: Vec<Vec<mnemo::provider::LlmEvent>>,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    TeamRuntime,
    broadcast::Receiver<TeamEvent>,
) {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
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
        classifier: None,
        routing_log_path: Some(state.path().join("dispatch_routing.jsonl")),
        slots: Some(2),
        models: Vec::new(),
        pricing: Vec::new(),
    })
    .await
    .expect("open the team");
    let events = team.subscribe();
    (root, state, config, team, events)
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

/// How many `message_parent` host-tool calls the pump forwarded (plan
/// 9a6cffc1) — one forwarded call is one potential lead notice.
fn forwarded_report_calls(forwarded: &[SerializableAgentEvent]) -> usize {
    forwarded
        .iter()
        .filter(|event| {
            matches!(
                event,
                SerializableAgentEvent::HostToolCall { name, .. }
                    if name.as_str() == "message_parent"
            )
        })
        .count()
}

/// The protocol phrase a forwarded report is answered with (plan 9a6cffc1):
/// the lead's reply arrives later as a new message, never in this turn.
fn says_reply_arrives_later(text: &str) -> bool {
    text.contains("A reply, if any, arrives later")
        && text.contains("[From …]")
        && text.contains("do not assume or invent a reply")
}

/// The protocol phrase a repeated report is refused with (plan 9a6cffc1):
/// it was not sent, and the worker must end its turn with no further calls.
fn refuses_repeat_report(text: &str) -> bool {
    text.contains("not sent to the lead: this report already reached it")
        && text.contains("End your turn now")
        && text.contains("no further tool calls")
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

/// Poll the worker record until `want` holds, then return it (plan
/// 9a6cffc1); the 120 s guard turns "never true" into a failure instead of a
/// hung suite. The record's transcript lands via a detached snapshot task a
/// few ms after the turn ends (the pump's post-turn refresh), so a `want`
/// that needs transcript content polls for it here instead of trusting a
/// single read. A caller that then reads the event stream waits for the
/// event itself ([`forwarded_until_finished`]): the pump forwards a turn's
/// events after the record update this observes.
async fn wait_for_worker_record(
    team: &TeamRuntime,
    worker_id: &str,
    want: impl Fn(&WorkerRecord) -> bool,
) -> WorkerRecord {
    let want = &want;
    eventually(|| {
        async move {
            let record = team.worker(worker_id).await.expect("worker record");
            want(&record).then_some(record)
        }
    })
    .await
}

/// Plan 9a6cffc1: the first report in a turn keeps today's behaviour —
/// recorded in the lead's inbox, forwarded as a TeamEvent (what the
/// runtime turns into the lead's `reports:` notice), and answered with
/// the byte-identical result text.
#[tokio::test]
async fn first_report_is_unchanged() {
    let (_root, _state, _config, team, mut events) = report_streak_team(vec![
        tool_call_batch("c1", "message_parent", r#"{"text":"task complete"}"#),
        tool_call_batch("c2", "message_parent", r#"{"text":"task complete, again"}"#),
    ])
    .await;
    let worker = team
        .dispatch("do the work".to_string(), None)
        .await
        .expect("the worker dispatches");
    let record = wait_for_worker_record(&team, &worker.id, |record| {
        record.status == WorkerStatus::Completed
            && record.pending.is_none()
            && record
                .transcript
                .messages
                .iter()
                .any(|message| {
                    message.name.as_deref() == Some("message_parent")
                        && says_reply_arrives_later(&message.content.as_text())
                })
    })
    .await;
    // The inbox holds the report verbatim.
    let messages = team.messages().await;
    assert_eq!(messages.len(), 1, "exactly one TeamMessage: {messages:?}");
    assert_eq!(messages[0].worker_id, worker.id);
    assert_eq!(messages[0].text, "task complete");
    // The call was forwarded — exactly once — so the lead sees the notice.
    let forwarded = forwarded_until_finished(&mut events).await;
    assert_eq!(
        forwarded_report_calls(&forwarded),
        1,
        "the first report's call was forwarded: {forwarded:?}"
    );
    // And the result the worker saw carries the protocol phrase: the lead's
    // reply arrives later, so the worker continues or ends its turn.
    let reported = record
        .transcript
        .messages
        .iter()
        .find(|message| message.name.as_deref() == Some("message_parent"))
        .cloned()
        .expect("the report's tool result in the transcript");
    assert!(!reported.tool_is_error);
    assert!(
        says_reply_arrives_later(&reported.content.as_text()),
        "the worker is told the reply arrives later: {}",
        reported.content.as_text()
    );
    team.shutdown().await;
}

/// Plan 9a6cffc1: the 2nd `message_parent` call in a row — no other
/// tool call in between — is refused: not recorded as a TeamMessage and
/// not forwarded as a TeamEvent, so the runtime never turns it into a
/// lead notice. The refusal tells the worker to end its turn now, with
/// no further tool calls.
#[tokio::test]
async fn second_report_in_a_row_is_not_forwarded() {
    let (_root, _state, _config, team, mut events) = report_streak_team(vec![
        tool_call_batch("c1", "message_parent", r#"{"text":"task complete"}"#),
        tool_call_batch("c2", "message_parent", r#"{"text":"task complete — please review"}"#),
    ])
    .await;
    let worker = team
        .dispatch("do the work".to_string(), None)
        .await
        .expect("the worker dispatches");
    let record = wait_for_worker_record(&team, &worker.id, |record| {
        let reports: Vec<_> = record
            .transcript
            .messages
            .iter()
            .filter(|message| message.name.as_deref() == Some("message_parent"))
            .collect();
        record.status == WorkerStatus::Completed
            && record.pending.is_none()
            && reports.len() == 2
            && refuses_repeat_report(&reports[1].content.as_text())
    })
    .await;
    // Only the first report reached the inbox.
    let messages = team.messages().await;
    assert_eq!(
        messages.len(),
        1,
        "the repeat is not recorded as a TeamMessage: {messages:?}"
    );
    assert_eq!(messages[0].text, "task complete");
    // And only the first report's call was forwarded — the repeat never
    // becomes a lead notice.
    let forwarded = forwarded_until_finished(&mut events).await;
    assert_eq!(
        forwarded_report_calls(&forwarded),
        1,
        "the repeat is not forwarded as a TeamEvent: {forwarded:?}"
    );
    // The repeat's answer names what to do next: end the turn now, with
    // no further tool calls.
    let reports: Vec<_> = record
        .transcript
        .messages
        .iter()
        .filter(|message| message.name.as_deref() == Some("message_parent"))
        .collect();
    assert_eq!(reports.len(), 2, "both calls are answered: {reports:?}");
    assert!(!reports[1].tool_is_error, "the refusal is not an error");
    assert!(
        refuses_repeat_report(&reports[1].content.as_text()),
        "the repeat's answer says it was not sent and to end the turn: {}",
        reports[1].content.as_text()
    );
    team.shutdown().await;
}

/// Plan 9a6cffc1: an ordinary tool call between two reports breaks the
/// run of back-to-back reports — the second report is forwarded like a
/// first one (the acceptance scenario: report, read a file, report
/// again produces two report notices).
#[tokio::test]
async fn other_tool_call_resets_the_report_streak() {
    let (_root, _state, _config, team, mut events) = report_streak_team(vec![
        tool_call_batch("c1", "message_parent", r#"{"text":"halfway there"}"#),
        tool_call_batch("c2", "read_files", r#"{"files":["README.md"]}"#),
        tool_call_batch("c3", "message_parent", r#"{"text":"task complete"}"#),
    ])
    .await;
    let worker = team
        .dispatch("do the work".to_string(), None)
        .await
        .expect("the worker dispatches");
    let _record = wait_for_worker_record(&team, &worker.id, |record| {
        record.status == WorkerStatus::Completed && record.pending.is_none()
    })
    .await;
    let messages = team.messages().await;
    assert_eq!(
        messages.len(),
        2,
        "both reports are recorded: {messages:?}"
    );
    assert_eq!(messages[0].text, "halfway there");
    assert_eq!(messages[1].text, "task complete");
    let forwarded = forwarded_until_finished(&mut events).await;
    assert_eq!(
        forwarded_report_calls(&forwarded),
        2,
        "both reports' calls are forwarded: {forwarded:?}"
    );
    team.shutdown().await;
}

/// Plan 9a6cffc1: a `memory_*` call between two reports is not progress
/// — the second report still counts as a repeat and is refused.
#[tokio::test]
async fn memory_writes_do_not_reset_the_report_streak() {
    let (_root, _state, _config, team, mut events) = report_streak_team(vec![
        tool_call_batch("c1", "message_parent", r#"{"text":"task complete"}"#),
        tool_call_batch(
            "c2",
            "memory_write",
            r#"{"tier":"semantic","title":"t","content":"c"}"#,
        ),
        tool_call_batch("c3", "message_parent", r#"{"text":"task complete — see memory"}"#),
    ])
    .await;
    let worker = team
        .dispatch("do the work".to_string(), None)
        .await
        .expect("the worker dispatches");
    let _record = wait_for_worker_record(&team, &worker.id, |record| {
        record.status == WorkerStatus::Completed && record.pending.is_none()
    })
    .await;
    let messages = team.messages().await;
    assert_eq!(
        messages.len(),
        1,
        "the memory write did not reset the streak: {messages:?}"
    );
    assert_eq!(messages[0].text, "task complete");
    let forwarded = forwarded_until_finished(&mut events).await;
    assert_eq!(
        forwarded_report_calls(&forwarded),
        1,
        "the post-memory repeat is refused: {forwarded:?}"
    );
    team.shutdown().await;
}

/// Plan 9a6cffc1: the 3rd report in a row is refused and the host ends
/// the worker's turn for it. The interrupt lands in the normal
/// `Finished` path, so the lead gets the ordinary "finished its turn"
/// flow and the worker is left idle for review. Proof the turn was cut
/// short for the worker: the scripted queue is empty from the 3rd call
/// on, so an uninterrupted turn would stream a fallback text "done"
/// turn before finishing — no text delta may appear.
#[tokio::test]
async fn third_report_in_a_row_ends_the_turn() {
    let (_root, _state, _config, team, mut events) = report_streak_team(vec![
        tool_call_batch("c1", "message_parent", r#"{"text":"task complete"}"#),
        tool_call_batch("c2", "message_parent", r#"{"text":"task complete (repeat)"}"#),
        tool_call_batch("c3", "message_parent", r#"{"text":"task complete (again)"}"#),
    ])
    .await;
    let worker = team
        .dispatch("do the work".to_string(), None)
        .await
        .expect("the worker dispatches");
    let record = wait_for_worker_record(&team, &worker.id, |record| {
        // Every call is answered before the transcript snapshot is taken: the
        // refusals are recorded, not dropped by the interrupt.
        let answered = record
            .transcript
            .messages
            .iter()
            .filter(|message| message.name.as_deref() == Some("message_parent"))
            .count();
        record.status == WorkerStatus::Completed && record.pending.is_none() && answered == 3
    })
    .await;
    // The worker ends up idle for review: completed, nothing pending.
    assert_eq!(record.status, WorkerStatus::Completed);
    assert!(record.pending.is_none(), "idle: {record:?}");
    // One report recorded, one report call forwarded — the 2nd and 3rd
    // were refused.
    let messages = team.messages().await;
    assert_eq!(
        messages.len(),
        1,
        "only the first report is recorded: {messages:?}"
    );
    let forwarded = forwarded_until_finished(&mut events).await;
    assert_eq!(
        forwarded_report_calls(&forwarded),
        1,
        "only the first report is forwarded: {forwarded:?}"
    );
    // Every report call is answered. The second refusal carries the protocol
    // phrase the worker reads (end the turn now, no further tool calls); the
    // third call is cut off by the interrupt, so it is never served as a
    // successful report (plan 9a6cffc1).
    let reports: Vec<_> = record
        .transcript
        .messages
        .iter()
        .filter(|message| message.name.as_deref() == Some("message_parent"))
        .collect();
    assert_eq!(reports.len(), 3, "every report call is answered: {reports:?}");
    assert!(
        refuses_repeat_report(&reports[1].content.as_text()),
        "the refusal tells the worker to end its turn: {}",
        reports[1].content.as_text()
    );
    assert!(
        !reports[2].tool_is_error || reports[2].content.as_text().contains("interrupted"),
        "the third report is interrupted, never served: {}",
        reports[2].content.as_text()
    );
    assert!(
        reports[2].tool_is_error || refuses_repeat_report(&reports[2].content.as_text()),
        "the third report is refused or interrupted, never forwarded: {}",
        reports[2].content.as_text()
    );
    // The turn was ended for the worker at the third report: no tool call
    // started after it. A short final text may still stream on a fast runner
    // before the interrupt lands; the promise is that reporting stops.
    let tool_starts: Vec<&str> = forwarded
        .iter()
        .filter_map(|event| match event {
            SerializableAgentEvent::ToolCallStart { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        tool_starts,
        vec!["c1", "c2", "c3"],
        "no tool call after the third report: {forwarded:?}"
    );
    // And it ended through the ordinary Finished path, which the lead
    // turns into the "finished its turn" notice.
    assert!(
        forwarded
            .iter()
            .any(|event| matches!(event, SerializableAgentEvent::Finished { .. })),
        "the ended turn finished normally: {forwarded:?}"
    );
    team.shutdown().await;
}

/// The nudge fixture with a stub classifier that answers `answer` after
/// `delay`.
async fn nudge_fixture_with(
    settings: crate::mnemo2::dispatch_routing::RoutingSettings,
    answer: Option<mnemo::memory::Answer>,
    delay: std::time::Duration,
    responses: Vec<Vec<mnemo::provider::LlmEvent>>,
) -> (RoutingFixture, broadcast::Receiver<BoardSignal>) {
    nudge_fixture_with_classifier(
        settings,
        NUDGE_STEP_TEXT,
        StubDispatchClassifier::slow(answer, delay),
        responses,
    )
    .await
}

/// The nudge tests' live team (design §4.6): the routing settings come
/// from the config dir, all three tiers are in the catalog, and the
/// worker sessions run real turns served by the scripted LLM — so the
/// pump observes real tool results and the strike counter counts real
/// failures. Returns the usual routing fixture plus a board-signal
/// subscription taken before any dispatch, to catch nudge notices.
/// The caller builds the classifier (a gated one, say).
async fn nudge_fixture_with_classifier(
    settings: crate::mnemo2::dispatch_routing::RoutingSettings,
    step_text: &str,
    classifier: StubDispatchClassifier,
    responses: Vec<Vec<mnemo::provider::LlmEvent>>,
) -> (RoutingFixture, broadcast::Receiver<BoardSignal>) {
    use crate::mnemo2::dispatch_routing::save_routing_settings;
    use mnemo::app::plan_board::{PlanBoard, PlanDraft};

    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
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
        classifier: None,
        routing_log_path: Some(state.path().join("dispatch_routing.jsonl")),
        slots: Some(2),
        models: Vec::new(),
        pricing: Vec::new(),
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
    let classifier = std::sync::Arc::new(classifier);
    let slot: mnemo::memory::classifier::ClassifierSlot =
        std::sync::Arc::new(std::sync::RwLock::new(Some(classifier.clone())));
    team.classifier = Some(slot);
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
            classifier,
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
        std::time::Duration::ZERO,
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

/// Wait for the worker's nudge notice on the board signals;
/// unrelated refreshes drain away. The notice itself wakes the wait, and a
/// 120 s bound turns a decision that never lands into a failure, not a hung
/// suite: a loaded machine stretches every pump step.
async fn wait_nudge_notice(
    notices: &mut broadcast::Receiver<BoardSignal>,
    worker_id: &str,
) -> String {
    let key = format!("nudge:{worker_id}");
    let wait = async {
        loop {
            match notices.recv().await {
                Ok(BoardSignal::Notice {
                    key: notice_key,
                    text,
                }) if notice_key == key => return text,
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("the board closed before the nudge notice for {worker_id}")
                }
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), wait)
        .await
        .unwrap_or_else(|_| panic!("the nudge notice for {worker_id} never arrived"))
}

/// Every cost-alert notice on the board-signal stream so far; unrelated
/// refreshes and notices drain away.
fn drain_cost_notices(
    notices: &mut broadcast::Receiver<BoardSignal>,
    worker_id: &str,
) -> Vec<String> {
    let prefix = format!("cost:{worker_id}:");
    let mut found = Vec::new();
    loop {
        match notices.try_recv() {
            Ok(BoardSignal::Notice { key, text }) if key.starts_with(&prefix) => {
                found.push(text);
            }
            Ok(_) => {}
            Err(broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
    found
}

/// The cost alert fires at the threshold, then at each doubling — never
/// twice for the same level, and never when it is off (plan 06f1a204).
#[test]
fn cost_notice_due_fires_at_the_threshold_and_each_doubling() {
    let threshold = 2_000_000;
    assert_eq!(
        cost_notice_due(1_999_999, 0, threshold),
        None,
        "below the threshold"
    );
    assert_eq!(
        cost_notice_due(2_000_000, 0, threshold),
        Some(2_000_000),
        "the threshold itself"
    );
    assert_eq!(
        cost_notice_due(3_000_000, 2_000_000, threshold),
        None,
        "between two levels"
    );
    assert_eq!(
        cost_notice_due(4_000_000, 2_000_000, threshold),
        Some(4_000_000),
        "the first doubling"
    );
    assert_eq!(
        cost_notice_due(9_000_000, 0, threshold),
        Some(8_000_000),
        "the highest doubling passed, not the next one"
    );
    assert_eq!(
        cost_notice_due(u64::MAX, 0, threshold),
        Some(u64::MAX),
        "a saturated cost still terminates"
    );
    assert_eq!(
        cost_notice_due(9_000_000, 0, 0),
        None,
        "0 turns the alert off"
    );
}

/// One worker whose estimated cost passes the alert tells the lead once,
/// and keeps running: the notice never stops or changes it (plan
/// 06f1a204).
#[tokio::test]
async fn a_worker_past_the_threshold_notifies_the_lead_once() {
    let responses = vec![vec![
        mnemo::provider::LlmEvent::Usage {
            prompt_tokens: 3,
            completion_tokens: 0,
            reasoning_tokens: 0,
            cached_tokens: 0,
            ttft_ms: None,
            generation_ms: None,
        },
        mnemo::provider::LlmEvent::TextDelta {
            text: "done".to_string(),
        },
        mnemo::provider::LlmEvent::Finish {
            reason: mnemo::provider::FinishReason::Stop,
        },
    ]];
    let (fixture, mut notices) = nudge_fixture(responses).await;
    // $1 per token on the scripted provider's model: the turn's three
    // prompt tokens cost $3.00, past the default $2.00 alert.
    fixture.team.set_catalog(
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
        vec![mnemo::config::PricingEntry {
            model: "scripted".to_string(),
            input_per_1m: 1_000_000.0,
            output_per_1m: 0.0,
            cached_per_1m: 0.0,
        }],
    );
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    // The pump sends the notice right after the record block of the
    // Usage event, which precedes the Finished event that settled the
    // worker above — so it is on the stream by now.
    let found = drain_cost_notices(&mut notices, "routingworker");
    assert_eq!(
        found.len(),
        1,
        "exactly one cost notice: {found:?}; worker: {settled:?}"
    );
    let notice = &found[0];
    assert!(
        notice.starts_with("worker_id=routingworker "),
        "the notice names the worker: {notice}"
    );
    assert!(
        notice.contains("has cost about $3.00 so far"),
        "the notice names the spend: {notice}"
    );
    assert!(
        notice.contains("1 requests on scripted, tier routine."),
        "the notice names the request count, model and tier: {notice}"
    );
    assert!(
        notice.ends_with(
            "It keeps running. If that looks wrong, read team_status, then team_message to steer it or team_stop to cancel it."
        ),
        "{notice}"
    );
    assert_eq!(
        settled.cost_notified_micros, 2_000_000,
        "the record remembers the level the lead was told about: {settled:?}"
    );
    assert_eq!(settled.cost_micros, Some(3_000_000), "{settled:?}");
    assert!(
        matches!(settled.status, WorkerStatus::Completed),
        "the alert never stopped or changed the worker: {settled:?}"
    );
    assert!(settled.error.is_none(), "{settled:?}");
    fixture.team.shutdown().await;
}

/// A lead message long enough for drift classification (≥ 20 words).
fn drift_message() -> String {
    "This change turned out to touch the shared routing contract after all, \
         so please be extra careful with the integration boundary and run the \
         full regression battery once more before you call the step done."
        .to_string()
}

/// An answer to a read-back in the shape the 2026-11-08 nudges fired on: long
/// enough for the drift check, and it adds no work.
const READ_BACK_ANSWER: &str = "Answers are in the plan's Decisions as the step's read-back answers: your proposals stand on all four questions, so proceed with the step as specified, implement it, run the verification commands and commit on your branch.";

/// The nudge fixture plan's one step: the step text the drift check compares
/// every message against.
const NUDGE_STEP_TEXT: &str = "Implement the requested nudge behavior in src-tauri/src/mnemo2/team.rs and verify it with focused regression tests";

/// A marker only [`drift_message`] carries, so one classifier stub can read
/// the dispatch text (step plus brief) and the drift text (step plus that
/// message) on different tiers.
const SCOPE_MARKER: &str = "This change turned out to touch the shared routing contract";

/// A drift-check test fixture, shadow mode with a live scripted worker, whose
/// classifier runs `classifier`.
async fn drift_fixture_with(
    classifier: StubDispatchClassifier,
) -> (RoutingFixture, broadcast::Receiver<BoardSignal>) {
    drift_fixture_with_step(NUDGE_STEP_TEXT, classifier).await
}

/// [`drift_fixture_with`] over a custom plan step text: a step longer than the
/// classification cap must still leave the whole message in the drift text.
async fn drift_fixture_with_step(
    step_text: &str,
    classifier: StubDispatchClassifier,
) -> (RoutingFixture, broadcast::Receiver<BoardSignal>) {
    nudge_fixture_with_classifier(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        step_text,
        classifier,
        Vec::new(),
    )
    .await
}

/// A plan step longer than [`TEXT_MAX_CHARS`](crate::mnemo2::dispatch_routing::TEXT_MAX_CHARS):
/// the drift text must cut it and keep the whole message.
fn long_step_text() -> String {
    format!("{NUDGE_STEP_TEXT} The spec keeps going well past the classification cap, because real plan steps describe interfaces and acceptance scenarios at length. ").repeat(12)
}

/// A nudge fixture whose Laya reads every text as hard: the step was given the
/// top enabled tier at dispatch, so a message that reads hard too adds no
/// work and must not nudge.
async fn hard_step_nudge_fixture() -> (RoutingFixture, broadcast::Receiver<BoardSignal>) {
    drift_fixture_with(StubDispatchClassifier::new(routing_answer(
        mnemo::agent::route_question::LABEL_HARD,
        0.91,
    )))
    .await
}

/// A nudge fixture whose Laya reads the dispatch text (step plus brief) as
/// routine but the step plus the scope message as hard, so the scope message
/// is above both the routine worker and the routine step it extends.
async fn scope_reading_nudge_fixture() -> (RoutingFixture, broadcast::Receiver<BoardSignal>) {
    drift_fixture_with(StubDispatchClassifier::by_text(
        SCOPE_MARKER,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
    ))
    .await
}

/// Send a lead message that adds real scope, wait for its drift nudge, and
/// return every text Laya was asked about. The nudge is the sync point for the
/// no-drift tests: drift checks take the routing permit one at a time in the
/// order they were spawned, so a check an earlier message started has already
/// asked Laya by the time this nudge lands.
async fn classified_when_scope_nudges(fixture: &RoutingFixture) -> Vec<String> {
    fixture
        .team
        .message("routingworker", drift_message(), MessageSender::ExternalLead)
        .await
        .expect("deliver the scope message");
    let row = eventually(|| async {
        fixture
            .rows()
            .into_iter()
            .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
    })
    .await;
    assert!(
        matches!(
            &row,
            DispatchRoutingRow::Nudge { reason, from_tier, to_tier, .. }
                if reason == "drift" && from_tier == "routine" && to_tier == "high"
        ),
        "the drift nudge row: {row:?}"
    );
    fixture.classifier.texts()
}

/// The session's consecutive-failing-batch cap — `MAX_RETRIES` in
/// src/agent/mod.rs, raised 3 → 5 by plan 865249fd. It is `pub(crate)`
/// in the mnemo crate, so not reachable from src-tauri; mirrored here
/// for the tests that script a worker into the doom-guard failure.
/// Keep in sync with src/agent/mod.rs.
const TEST_MAX_RETRIES: usize = 5;

/// Three failing tool calls in a row nudge the lead once — and only
/// once, even when the streak keeps failing (design §4.6). The nudge
/// fires at Laya's strike limit (3); the worker itself now runs on to
/// the doom-guard cap (TEST_MAX_RETRIES, plan 865249fd) before it
/// lands Failed.
#[tokio::test]
async fn three_failing_tool_calls_nudge_once() {
    let responses = (1..=TEST_MAX_RETRIES)
        .map(|attempt| tool_call_batch(&format!("call-{attempt}"), "not_a_real_tool", &format!("{{\"attempt\":{attempt}}}")))
        .chain([vec![
            mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
            mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
        ]])
        .collect::<Vec<_>>();
    let (fixture, mut notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    // The deferred Route row lands before the nudge and outcome rows.
    wait_route_row(&fixture).await;
    let row = eventually(|| async {
        fixture
            .rows()
            .into_iter()
            .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
    })
    .await;
    assert!(
        matches!(
            &row,
            DispatchRoutingRow::Nudge {
                reason,
                from_tier,
                to_tier,
                detail,
                ..
            } if reason == "strikes"
                && from_tier == "routine"
                && to_tier == "high"
                && detail == "looks stuck (3 failing tool calls in a row)"
        ),
        "the strike nudge row: {row:?}"
    );
    let notice = wait_nudge_notice(&mut notices, "routingworker").await;
    let prefix = "worker_id=routingworker Laya nudge: routingworker looks stuck (3 failing tool calls in a row); consider team_resume with tier high.\nLast tool errors:";
    assert!(notice.starts_with(prefix), "{notice}");
    assert_eq!(
        notice.matches("\n- not_a_real_tool: ").count(),
        3,
        "the failed call's tool name, once per kept failure: {notice}"
    );
    assert!(
        notice.contains("unknown tool 'not_a_real_tool'"),
        "the failed call's actual output: {notice}"
    );
    assert!(
        notice.ends_with(
            "\nRead these first: a tool problem is not fixed by a stronger model."
        ),
        "{notice}"
    );
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    assert_eq!(
        settled.routing.as_ref().expect("routed at dispatch").nudged.as_deref(),
        Some("high"),
        "the nudge is marked on the record: {settled:?}"
    );
    // TEST_MAX_RETRIES consecutive real failures also trip the
    // session's own doom guard, so the worker lands Failed — after the
    // nudge (at the 3rd strike) has already told the lead to resume on
    // a stronger tier. The nudge never stopped or switched anything
    // itself.
    assert!(
        matches!(settled.status, WorkerStatus::Failed),
        "the doom guard, not the nudge, failed the worker: {settled:?}"
    );
    assert_ne!(
        settled.model.as_deref(),
        Some("test/scripted-difficult"),
        "the nudge never switched the model: {settled:?}"
    );
    assert_eq!(
        fixture
            .rows()
            .into_iter()
            .filter(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
            .count(),
        1,
        "exactly one nudge: {:?}",
        fixture.rows()
    );
    // A failure is resumable, not terminal: the doom-guard failure
    // logs the outcome but never nudge_ignored — a team_resume on a
    // stronger tier can still take the nudge. The dispatch's Route row
    // lands in the background (plan c74b1987), so the three rows are
    // asserted as a set, not an order.
    let rows = eventually(|| async {
        let rows = fixture.rows();
        (rows.len() >= 3).then_some(rows)
    })
    .await;
    assert_eq!(rows.len(), 3, "the route, the nudge, and the outcome rows: {rows:?}");
    assert!(
        rows.iter().any(|row| matches!(row, DispatchRoutingRow::Route { .. })),
        "the deferred route row landed: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| matches!(row, DispatchRoutingRow::Nudge { .. })),
        "the strike nudge row: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| matches!(row, DispatchRoutingRow::Outcome { status, .. } if status == "failed")),
        "the failed outcome row: {rows:?}"
    );
    fixture.team.shutdown().await;
}

/// A stale-read redirect is steering, not a strike (plan 5b85ab61 step 4).
/// One drift-class failure arms the gate on README.md; the worker then retries
/// with THREE different `old_string`s, so every retry is a fresh call that the
/// gate intercepts (EDIT INTERCEPTED). Before the fix each interception counted
/// toward the strike streak, so the third one nudged the lead with "looks
/// stuck" — while the worker was doing exactly what the gate told it to.
#[tokio::test]
async fn stale_read_redirects_do_not_nudge_the_lead() {
    let edit = |id: &str, old_string: &str| {
        tool_call_batch(
            id,
            "file_edit",
            &format!(
                "{{\"path\":\"README.md\",\"old_string\":\"{old_string}\",\"new_string\":\"X\"}}"
            ),
        )
    };
    let responses = vec![
        // The read the edit needs to be judged a drift, not a blind write.
        tool_call_batch("call-read", "read_files", "{\"path\":\"README.md\"}"),
        // A drift-class failure: old_string not found. Arms the gate.
        edit("call-drift", "missing-one"),
        // Three intercepted retries with distinct arguments — no exact repeat.
        edit("call-e1", "missing-two"),
        edit("call-e2", "missing-three"),
        edit("call-e3", "missing-four"),
        vec![
            mnemo::provider::LlmEvent::TextDelta {
                text: "done".to_string(),
            },
            mnemo::provider::LlmEvent::Finish {
                reason: mnemo::provider::FinishReason::Stop,
            },
        ],
    ];
    let (fixture, _notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;

    let rows = fixture.rows();
    assert!(
        !rows
            .iter()
            .any(|row| matches!(row, DispatchRoutingRow::Nudge { .. })),
        "intercepted retries must not nudge the lead: {rows:?}"
    );
    assert!(
        !matches!(settled.status, WorkerStatus::Failed),
        "the worker finished normally: {settled:?}"
    );

    // The redirects really happened: the worker's transcript carries the
    // gate's marker, so "no nudge" is not "the gate never ran".
    let transcript = fixture
        .state
        .path()
        .join(TRANSCRIPTS_DIR)
        .join("routingworker.json");
    let saved = eventually(|| async {
        std::fs::read_to_string(&transcript)
            .ok()
            .filter(|text| text.contains(mnemo::EDIT_GATE_MARK))
    })
    .await;
    assert_eq!(
        saved.matches(mnemo::EDIT_GATE_MARK).count(),
        3,
        "all three retries were intercepted (not drift failures): {saved}"
    );
    fixture.team.shutdown().await;
}

/// The failing-tool streak keeps the last three calls, collapses each
/// output's whitespace, cuts it at the character limit without splitting a
/// character, and a successful call clears it.
#[test]
fn note_tool_outcome_keeps_the_last_three_and_clears_on_success() {
    let mut worker = worker(std::path::Path::new("."), "streak0001");
    for (index, tool) in ["file_read", "shell", "git", "plan_read"]
        .iter()
        .enumerate()
    {
        note_tool_outcome(&mut worker, tool, false, &format!("  failed\n\ncall {index}  "));
    }
    let tools: Vec<&str> = worker
        .tool_errors
        .iter()
        .map(|note| note.tool.as_str())
        .collect();
    assert_eq!(tools, ["shell", "git", "plan_read"], "only the last three");
    assert_eq!(worker.tool_errors[0].output, "failed call 1");

    // A multi-byte output is cut by character, never mid-character.
    let long = "é".repeat(TOOL_ERROR_CHARS + 5);
    note_tool_outcome(&mut worker, "shell", false, &long);
    let kept = worker.tool_errors.last().expect("the newest failure");
    assert_eq!(kept.output.chars().count(), TOOL_ERROR_CHARS + 1);
    assert!(kept.output.ends_with('…'), "{kept:?}");
    assert_eq!(
        kept.output.chars().take(TOOL_ERROR_CHARS).collect::<String>(),
        "é".repeat(TOOL_ERROR_CHARS)
    );
    assert_eq!(
        tool_errors_text(&worker),
        format!(
            "\nLast tool errors:\n- git: failed call 2\n- plan_read: failed call 3\n- shell: {}…",
            "é".repeat(TOOL_ERROR_CHARS)
        )
    );

    // A success clears the streak, and an empty streak has no text.
    note_tool_outcome(&mut worker, "file_read", true, "ok");
    assert!(worker.tool_errors.is_empty());
    assert!(tool_errors_text(&worker).is_empty());
}

/// The strike nudge carries the actual failed calls — the tool name and
/// its output for each of the last three failures — and the warning that a
/// stronger model does not fix a tool problem.
#[tokio::test]
async fn the_strike_nudge_shows_the_tool_errors() {
    let responses = (1..=3)
        .map(|attempt| {
            tool_call_batch(
                &format!("call-{attempt}"),
                "not_a_real_tool",
                &format!("{{\"attempt\":{attempt}}}"),
            )
        })
        .collect::<Vec<_>>();
    let (fixture, mut notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let notice = wait_nudge_notice(&mut notices, "routingworker").await;
    let prefix = "worker_id=routingworker Laya nudge: routingworker looks stuck (3 failing tool calls in a row); consider team_resume with tier high.\nLast tool errors:";
    assert!(notice.starts_with(prefix), "{notice}");
    assert_eq!(
        notice.matches("\n- not_a_real_tool: ").count(),
        3,
        "the tool's name on each kept failure: {notice}"
    );
    assert!(
        notice.contains("unknown tool 'not_a_real_tool'"),
        "the tool's own error: {notice}"
    );
    assert!(
        notice.ends_with("\nRead these first: a tool problem is not fixed by a stronger model."),
        "{notice}"
    );
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    assert_eq!(settled.tool_errors.len(), 3, "{settled:?}");
    fixture.team.shutdown().await;
}

/// `team_status` reports each worker's current failing streak, and omits
/// the field for a worker whose last call succeeded.
#[tokio::test]
async fn team_status_reports_tool_errors() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut failing = reviewed_worker(root.path(), "00000001000000000003");
    failing.tool_errors = vec![
        ToolErrorNote {
            tool: "shell".to_string(),
            output: "exit status 1".to_string(),
        },
        ToolErrorNote {
            tool: "git".to_string(),
            output: "no such branch".to_string(),
        },
    ];
    let clean = reviewed_worker(root.path(), "00000001000000000004");
    let team = open_test_team(root.path(), state.path(), vec![failing, clean]).await;
    let answer = team_status_answer(&team, json!({})).await;
    let entries = answer["result"].as_array().expect("a worker array");
    assert_eq!(entries[0]["tool_errors"][0]["tool"], "shell");
    assert_eq!(entries[0]["tool_errors"][1]["output"], "no such branch");
    assert!(
        entries[1].get("tool_errors").is_none(),
        "a clean worker has no tool_errors key: {}",
        entries[1]
    );
    team.shutdown().await;
}

/// A failed worker whose session is alive and idle resumes in place:
/// `team_resume` makes it idle instead of dead-ending on "already
/// running", clears the error, and keeps the failing streak readable.
#[tokio::test]
async fn resume_makes_a_failed_worker_with_a_live_session_idle() {
    // TEST_MAX_RETRIES failing calls trip the session's doom guard
    // (raised 3 → 5); only the last TOOL_ERRORS_KEPT errors are kept.
    let responses = (1..=TEST_MAX_RETRIES)
        .map(|attempt| {
            tool_call_batch(
                &format!("call-{attempt}"),
                "not_a_real_tool",
                &format!("{{\"attempt\":{attempt}}}"),
            )
        })
        .collect::<Vec<_>>();
    let (fixture, _notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let failed = wait_worker_settled(&fixture.team, "routingworker").await;
    assert_eq!(failed.status, WorkerStatus::Failed, "{failed:?}");
    assert!(
        fixture.team.live.lock().await.contains_key("routingworker"),
        "the failed worker's session is still live"
    );
    let resumed = fixture
        .team
        .resume("routingworker")
        .await
        .expect("a failed worker with a live idle session resumes");
    assert_eq!(resumed.status, WorkerStatus::Idle, "{resumed:?}");
    assert!(resumed.error.is_none(), "{resumed:?}");
    assert!(resumed.pending.is_none(), "{resumed:?}");
    assert_eq!(resumed.tool_errors.len(), 3, "the errors stay readable");
    fixture.team.shutdown().await;
}

/// A worker that is actually running still refuses a resume, now pointing
/// the lead at `team_message`.
#[tokio::test]
async fn resume_still_refuses_a_running_worker() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut busy = worker(root.path(), "00000001000000000005");
    busy.status = WorkerStatus::Working;
    provision_agent_worktree(
        root.path().to_path_buf(),
        busy.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the running worker");
    let team = open_test_team(root.path(), state.path(), vec![busy.clone()]).await;
    spawn_live_worker(&team, &busy).await;
    team.live
        .lock()
        .await
        .get(&busy.id)
        .expect("the live worker")
        .busy
        .store(true, Ordering::SeqCst);
    let error = team
        .resume(&busy.id)
        .await
        .expect_err("resume refuses a running worker");
    assert!(error.contains("already running"), "{error}");
    assert!(error.contains("team_message"), "{error}");
    team.shutdown().await;
}

/// A delivered message starts the worker over: the stale failure error is
/// cleared from the record.
#[tokio::test]
async fn a_message_clears_a_failed_workers_error() {
    // TEST_MAX_RETRIES failing calls trip the session's doom guard
    // (raised 3 → 5), which is what lands the worker Failed.
    let responses = (1..=TEST_MAX_RETRIES)
        .map(|attempt| {
            tool_call_batch(
                &format!("call-{attempt}"),
                "not_a_real_tool",
                &format!("{{\"attempt\":{attempt}}}"),
            )
        })
        .collect::<Vec<_>>();
    let (fixture, _notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let failed = wait_worker_settled(&fixture.team, "routingworker").await;
    assert!(failed.error.is_some(), "{failed:?}");
    let messaged = fixture
        .team
        .message(
            "routingworker",
            "that tool does not exist; read the file instead".to_string(),
            MessageSender::Lead,
        )
        .await
        .expect("a failed worker with a live session takes a message");
    assert!(messaged.error.is_none(), "{messaged:?}");
    fixture.team.shutdown().await;
}

/// A failure is resumable, not terminal: the doom-guard failure that
/// rides the strike nudge logs the outcome but never `nudge_ignored` —
/// `team_resume` on a stronger tier can still take the nudge.
#[tokio::test]
async fn failed_worker_does_not_log_nudge_ignored() {
    let responses = (1..=TEST_MAX_RETRIES)
        .map(|attempt| {
            tool_call_batch(
                &format!("call-{attempt}"),
                "not_a_real_tool",
                &format!("{{\"attempt\":{attempt}}}"),
            )
        })
        .collect::<Vec<_>>();
    let (fixture, _notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    // The terminal failure row is the deterministic marker that the
    // pump has fully processed the worker's failure; the nudge row
    // lands with the third tool result, before the Error event.
    let outcome = eventually(|| async {
        fixture.rows().into_iter().find(|row| {
            matches!(row, DispatchRoutingRow::Outcome { status, .. } if status == "failed")
        })
    })
    .await;
    assert!(
        matches!(&outcome, DispatchRoutingRow::Outcome { final_tier, .. } if final_tier == "routine"),
        "the failure outcome: {outcome:?}"
    );
    assert!(
        fixture
            .rows()
            .iter()
            .any(|row| matches!(row, DispatchRoutingRow::Nudge { .. })),
        "the strike nudge fired before the failure: {:?}",
        fixture.rows()
    );
    assert!(
        fixture
            .rows()
            .iter()
            .all(|row| !matches!(row, DispatchRoutingRow::NudgeIgnored { .. })),
        "a failed worker never logs nudge_ignored: {:?}",
        fixture.rows()
    );
    fixture.team.shutdown().await;
}

/// Stopping the failed worker is truly terminal: the ignored nudge logs
/// there, once — a repeated stop writes nothing more.
#[tokio::test]
async fn stopped_after_failure_logs_nudge_ignored_once() {
    let responses = (1..=TEST_MAX_RETRIES)
        .map(|attempt| {
            tool_call_batch(
                &format!("call-{attempt}"),
                "not_a_real_tool",
                &format!("{{\"attempt\":{attempt}}}"),
            )
        })
        .collect::<Vec<_>>();
    let (fixture, _notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    // The strike nudge fires and the doom guard fails the worker.
    let failed = eventually(|| async {
        let worker = fixture
            .team
            .worker("routingworker")
            .await
            .expect("worker");
        (worker.status == WorkerStatus::Failed).then_some(worker)
    })
    .await;
    assert!(
        failed.routing.as_ref().expect("routed at dispatch").nudged.is_some(),
        "the strike nudge was claimed before the failure: {failed:?}"
    );
    assert!(
        fixture
            .rows()
            .iter()
            .all(|row| !matches!(row, DispatchRoutingRow::NudgeIgnored { .. })),
        "the failure itself never logs nudge_ignored: {:?}",
        fixture.rows()
    );
    // The lead stops the failed worker: the ignored nudge lands beside
    // the stopped outcome.
    let stopped = fixture
        .team
        .stop("routingworker")
        .await
        .expect("stop the failed worker");
    assert!(matches!(stopped.status, WorkerStatus::Stopped), "{stopped:?}");
    assert!(
        matches!(
            fixture.rows().as_slice(),
            [..,
             DispatchRoutingRow::Outcome { status, .. },
             DispatchRoutingRow::NudgeIgnored { tier, .. }
            ] if status == "stopped" && tier == "routine"
        ),
        "the stopped outcome plus the ignored nudge: {:?}",
        fixture.rows()
    );
    // Stopping again writes nothing more.
    fixture
        .team
        .stop("routingworker")
        .await
        .expect("stopping again is a no-op");
    assert_eq!(
        fixture
            .rows()
            .iter()
            .filter(|row| matches!(row, DispatchRoutingRow::NudgeIgnored { .. }))
            .count(),
        1,
        "nudge_ignored logs once: {:?}",
        fixture.rows()
    );
    fixture.team.shutdown().await;
}

/// Plan 865249fd: the strike nudge to the lead still fires at the 3rd
/// failing call (Laya's limit stays 3), but the raised doom-guard cap
/// (TEST_MAX_RETRIES) lets the worker keep running — 3 failures then a
/// success finishes the turn normally instead of landing Failed.
#[tokio::test]
async fn a_worker_still_runs_after_the_strike_nudge_until_the_fifth_error() {
    let responses = (1..=3)
        .map(|attempt| {
            tool_call_batch(
                &format!("call-{attempt}"),
                "not_a_real_tool",
                &format!("{{\"attempt\":{attempt}}}"),
            )
        })
        .chain([tool_call_batch(
            "call-ok",
            "read_files",
            "{\"files\":[\"README.md\"]}",
        )])
        .chain([vec![
            mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
            mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
        ]])
        .collect::<Vec<_>>();
    let (fixture, _notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    wait_route_row(&fixture).await;
    // The stuck-worker nudge row logged at the 3rd failure, as before.
    let row = eventually(|| async {
        fixture
            .rows()
            .into_iter()
            .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
    })
    .await;
    assert!(
        matches!(
            &row,
            DispatchRoutingRow::Nudge {
                reason,
                detail,
                ..
            } if reason == "strikes"
                && detail == "looks stuck (3 failing tool calls in a row)"
        ),
        "the strike nudge row: {row:?}"
    );
    // ...but the worker kept running past the nudge and finished
    // normally on the successful 4th batch — not Failed.
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    assert!(
        matches!(settled.status, WorkerStatus::Completed),
        "3 failures no longer fail the worker — it runs on to the \
             success: {settled:?}"
    );
    assert!(
        fixture
            .rows()
            .iter()
            .all(|row| !matches!(row, DispatchRoutingRow::Outcome { status, .. } if status == "failed")),
        "no failed outcome row: {:?}",
        fixture.rows()
    );
    fixture.team.shutdown().await;
}

/// Identical tool calls count as strikes even when they succeed: the
/// repeat is the strike, and the nudge says "going in circles".
#[tokio::test]
async fn identical_calls_count_as_strikes() {
    let batch = tool_call_batch("same-call", "read_files", "{\"files\":[\"README.md\"]}");
    let responses = vec![
        batch.clone(),
        batch.clone(),
        batch.clone(),
        batch,
        vec![
            mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
            mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
        ],
    ];
    let (fixture, _notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let row = eventually(|| async {
        fixture
            .rows()
            .into_iter()
            .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
    })
    .await;
    assert!(
        matches!(
            &row,
            DispatchRoutingRow::Nudge { reason, detail, to_tier, .. }
                if reason == "circles"
                    && detail == "looks stuck (going in circles)"
                    && to_tier == "high"
        ),
        "the circles nudge row: {row:?}"
    );
    fixture.team.shutdown().await;
}

/// A successful, non-repeated call resets the strike counter: two
/// failures, a success, two more failures never reach three.
#[tokio::test]
async fn a_success_resets_the_strikes() {
    let responses = vec![
        tool_call_batch("call-1", "not_a_real_tool", "{\"attempt\":1}"),
        tool_call_batch("call-2", "not_a_real_tool", "{\"attempt\":2}"),
        tool_call_batch("call-3", "read_files", "{\"files\":[\"README.md\"]}"),
        tool_call_batch("call-4", "not_a_real_tool", "{\"attempt\":4}"),
        tool_call_batch("call-5", "not_a_real_tool", "{\"attempt\":5}"),
        vec![
            mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
            mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
        ],
    ];
    let (fixture, mut notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    assert!(
        fixture
            .rows()
            .into_iter()
            .all(|row| !matches!(row, DispatchRoutingRow::Nudge { .. })),
        "the reset streak never nudged: {:?}",
        fixture.rows()
    );
    assert!(
        settled.routing.as_ref().expect("routed at dispatch").nudged.is_none(),
        "the reset streak never claimed a nudge: {settled:?}"
    );
    let mut saw_nudge_notice = false;
    while let Ok(signal) = notices.try_recv() {
        if let BoardSignal::Notice { key, .. } = signal {
            if key.starts_with("nudge:") {
                saw_nudge_notice = true;
            }
        }
    }
    assert!(!saw_nudge_notice, "no nudge notice was queued");
    fixture.team.shutdown().await;
}

/// A worker already on the top enabled tier is never nudged.
#[tokio::test]
async fn no_nudge_on_the_top_tier() {
    let responses = (1..=3)
        .map(|attempt| tool_call_batch(&format!("call-{attempt}"), "not_a_real_tool", &format!("{{\"attempt\":{attempt}}}")))
        .chain([vec![
            mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
            mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
        ]])
        .collect::<Vec<_>>();
    let (fixture, _notices) = nudge_fixture(responses).await;
    let result = fixture.dispatch(Some("high"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    assert_eq!(settled.tier.as_deref(), Some("high"), "{settled:?}");
    assert!(
        fixture
            .rows()
            .into_iter()
            .all(|row| !matches!(row, DispatchRoutingRow::Nudge { .. })),
        "the top tier is never nudged: {:?}",
        fixture.rows()
    );
    assert!(
        settled.routing.as_ref().expect("routed at dispatch").nudged.is_none(),
        "no nudge was claimed on the top tier: {settled:?}"
    );
    fixture.team.shutdown().await;
}

/// A lead message Laya reads, with the worker's step, a tier above both the
/// worker's own and the tier the step was given at dispatch nudges with
/// reason `drift` (design §4.6).
#[tokio::test]
async fn drift_message_nudges_when_laya_reads_it_harder() {
    let (fixture, mut notices) = scope_reading_nudge_fixture().await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    wait_worker_settled(&fixture.team, "routingworker").await;
    let routing = wait_laya_label(&fixture.team, "routingworker").await;
    assert_eq!(
        routing.laya_tier.as_deref(),
        Some("routine"),
        "the dispatch read step plus brief as routine: {routing:?}"
    );
    let record = fixture
        .team
        .message("routingworker", drift_message(), MessageSender::Lead)
        .await
        .expect("deliver the message");
    assert!(record.routing.is_some(), "the dispatched worker is routed");
    let row = eventually(|| async {
        fixture
            .rows()
            .into_iter()
            .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
    })
    .await;
    assert!(
        matches!(
            &row,
            DispatchRoutingRow::Nudge { reason, from_tier, to_tier, .. }
                if reason == "drift" && from_tier == "routine" && to_tier == "high"
        ),
        "the drift nudge row: {row:?}"
    );
    let notice = wait_nudge_notice(&mut notices, "routingworker").await;
    assert_eq!(
        notice,
        "worker_id=routingworker Laya nudge: routingworker this got harder (step plus message reads as hard, 0.91, above the step's routine); consider team_resume with tier high."
    );
    assert_eq!(
        fixture.classifier.calls(),
        2,
        "dispatch and drift each asked Laya once"
    );
    fixture.team.shutdown().await;
}

/// Drift classification is detached: the message returns while Laya's
/// drift answer is still held back, and the nudge lands once Laya answers
/// (design §4.6). A gate, not a clock, holds Laya back, so machine load
/// cannot fail the test.
#[tokio::test]
async fn drift_never_blocks_the_message() {
    // Call 1 is the dispatch's deferred classification (step plus brief,
    // routine) and answers at once; call 2 is the drift check (step plus
    // message, hard) and waits for the gate.
    let (classifier, open_gate) = StubDispatchClassifier::gated_by_text(
        SCOPE_MARKER,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        2,
    );
    let (fixture, _notices) =
        drift_fixture_with(classifier).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    wait_worker_settled(&fixture.team, "routingworker").await;
    // The dispatch's own classification has landed on the record, so the
    // next classifier call is the drift check.
    let routing = wait_laya_label(&fixture.team, "routingworker").await;
    assert_eq!(routing.laya_tier.as_deref(), Some("routine"), "{routing:?}");
    assert_eq!(
        fixture.classifier.calls(),
        1,
        "only the dispatch classified before the message"
    );
    // While the gate is closed Laya cannot answer. A message that waited
    // on drift classification would hang here, or let the drift check
    // time out behind the closed gate so that no nudge lands below.
    tokio::time::timeout(
        std::time::Duration::from_secs(120),
        fixture
            .team
            .message("routingworker", drift_message(), MessageSender::Lead),
    )
    .await
    .expect("the message returned while Laya's drift answer was held back")
    .expect("the message is delivered");
    assert!(
        !fixture
            .rows()
            .iter()
            .any(|row| matches!(row, DispatchRoutingRow::Nudge { .. })),
        "no nudge can land before Laya answers"
    );
    open_gate
        .send(true)
        .expect("the stub classifier still holds the gate");
    let row = eventually(|| async {
        fixture
            .rows()
            .into_iter()
            .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
    })
    .await;
    assert!(
        matches!(&row, DispatchRoutingRow::Nudge { reason, .. } if reason == "drift"),
        "the held-back drift nudge still landed: {row:?}"
    );
    assert_eq!(
        fixture.classifier.calls(),
        2,
        "the dispatch and the drift check each asked Laya once"
    );
    fixture.team.shutdown().await;
}

/// A read-back worker's first lead message answers its questions and adds no
/// work: Laya never reads it, and the worker's one nudge stays available for a
/// later message that really adds scope (design §4.6).
#[tokio::test]
async fn read_back_answer_draws_no_drift_nudge() {
    assert!(
        READ_BACK_ANSWER.split_whitespace().count()
            >= crate::mnemo2::dispatch_routing::MIN_WORDS,
        "long enough for the drift check"
    );
    let (fixture, _notices) = scope_reading_nudge_fixture().await;
    let result = fixture
        .team
        .handle_lead_host_tool(
            "team_dispatch",
            json!({
                "worker_id": "routingworker",
                "plan_id": fixture.plan_id,
                "step": 1,
                "tier": "routine",
                "read_back": true,
                "brief": "Implement the step exactly and run its focused regression tests.",
            }),
        )
        .await;
    assert!(result.success, "{}", result.output);
    wait_worker_settled(&fixture.team, "routingworker").await;
    let routing = wait_laya_label(&fixture.team, "routingworker").await;
    assert_eq!(routing.laya_tier.as_deref(), Some("routine"), "{routing:?}");
    assert_eq!(
        fixture.classifier.calls(),
        1,
        "only the dispatch classified before the answer"
    );
    fixture
        .team
        .message(
            "routingworker",
            READ_BACK_ANSWER.to_string(),
            MessageSender::ExternalLead,
        )
        .await
        .expect("deliver the read-back answer");
    wait_worker_settled(&fixture.team, "routingworker").await;
    let classified = classified_when_scope_nudges(&fixture).await;
    assert!(
        !classified
            .iter()
            .any(|text| text.contains(READ_BACK_ANSWER)),
        "the read-back answer reached the drift check: {classified:#?}"
    );
    assert!(
        classified.iter().any(|text| text.contains(&drift_message())),
        "the scope message after the answer is still read: {classified:#?}"
    );
    assert_eq!(
        fixture.classifier.calls(),
        2,
        "the dispatch and the scope message each asked Laya once"
    );
    fixture.team.shutdown().await;
}

/// A routed fix prompt is Mnemo2 restating review findings: Laya never reads
/// it, and the worker's one nudge stays available (design §4.6).
#[tokio::test]
async fn route_fix_prompt_draws_no_drift_nudge() {
    let (fixture, _notices) = scope_reading_nudge_fixture().await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    wait_worker_settled(&fixture.team, "routingworker").await;
    let routing = wait_laya_label(&fixture.team, "routingworker").await;
    assert_eq!(routing.laya_tier.as_deref(), Some("routine"), "{routing:?}");
    assert_eq!(
        fixture.classifier.calls(),
        1,
        "only the dispatch classified before the fix"
    );
    fixture
        .team
        .review(
            "routingworker",
            "first pass".into(),
            vec![open_finding("finding1")],
            evidence(),
        )
        .await
        .expect("record the review");
    let routed = fixture
        .team
        .route_fix("routingworker", "finding1")
        .await
        .expect("route the finding back to the worker");
    let prompt = routed.inbox.last().expect("the fix prompt reached the inbox");
    assert_eq!(prompt.kind, InboxKind::Fix, "{prompt:?}");
    assert!(
        prompt.text.split_whitespace().count()
            >= crate::mnemo2::dispatch_routing::MIN_WORDS,
        "long enough for the drift check: {}",
        prompt.text
    );
    wait_worker_settled(&fixture.team, "routingworker").await;
    let classified = classified_when_scope_nudges(&fixture).await;
    assert!(
        !classified
            .iter()
            .any(|text| text.contains("Fix review finding")),
        "the fix prompt reached the drift check: {classified:#?}"
    );
    assert!(
        classified.iter().any(|text| text.contains(&drift_message())),
        "the scope message after the fix is still read: {classified:#?}"
    );
    assert_eq!(
        fixture.classifier.calls(),
        2,
        "the dispatch and the scope message each asked Laya once"
    );
    fixture.team.shutdown().await;
}

/// A lead message that narrows the worker's step — it removes work — reads
/// hard on its own, but no harder than the step it narrows was already read at
/// dispatch: it adds no work, so no nudge is claimed (and so no auto
/// escalation follows), and the worker's one nudge stays available.
#[tokio::test]
async fn a_narrowing_message_does_not_nudge() {
    let (fixture, _notices) = hard_step_nudge_fixture().await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    wait_worker_settled(&fixture.team, "routingworker").await;
    let routing = wait_laya_label(&fixture.team, "routingworker").await;
    assert_eq!(
        routing.laya_tier.as_deref(),
        Some("high"),
        "Laya read the step as hard at dispatch: {routing:?}"
    );
    let narrowing = "Run only the last test row and commit both files; skip the other \
         rows in that test file, change nothing else in the module, and do not touch \
         the documentation or the plan.";
    assert!(
        narrowing.split_whitespace().count()
            >= crate::mnemo2::dispatch_routing::MIN_WORDS,
        "long enough for the drift check"
    );
    fixture
        .team
        .message("routingworker", narrowing.to_string(), MessageSender::Lead)
        .await
        .expect("deliver the narrowing message");
    // The dispatch classified (call 1) before the message; the drift check is
    // call 2. Once it has been asked, the decision that follows has no await
    // left that could hide a claim, so a short window is enough to prove the
    // negative against the row and the claim.
    eventually(|| async { (fixture.classifier.calls() >= 2).then_some(()) }).await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        assert!(
            !fixture
                .rows()
                .iter()
                .any(|row| matches!(row, DispatchRoutingRow::Nudge { .. })),
            "a narrowing message nudged: {:#?}",
            fixture.rows()
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let settled = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(
        settled.routing.expect("routed").nudged,
        None,
        "a narrowing message claimed the worker's one nudge"
    );
    fixture.team.shutdown().await;
}

/// A lead message that adds scope still nudges when Laya reads the step plus
/// the message a tier above *both* the worker's tier and the tier the step was
/// given at dispatch — here routine and medium, so the nudge goes to high.
#[tokio::test]
async fn a_message_that_adds_scope_still_nudges() {
    // A plan step longer than the classification cap: the drift text must cut
    // the step and keep the whole message, or the scope reading would be lost.
    let long_step = long_step_text();
    assert!(
        long_step.chars().count() > crate::mnemo2::dispatch_routing::TEXT_MAX_CHARS,
        "the step alone is longer than the cap"
    );
    let (fixture, mut notices) = drift_fixture_with_step(
        &long_step,
        StubDispatchClassifier::by_text(
            SCOPE_MARKER,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
            routing_answer(mnemo::agent::route_question::LABEL_INVOLVED, 0.71),
        ),
    )
    .await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    wait_worker_settled(&fixture.team, "routingworker").await;
    let routing = wait_laya_label(&fixture.team, "routingworker").await;
    assert_eq!(
        routing.laya_tier.as_deref(),
        Some("medium"),
        "the dispatch read step plus brief as involved: {routing:?}"
    );
    fixture
        .team
        .message("routingworker", drift_message(), MessageSender::Lead)
        .await
        .expect("deliver the scope message");
    let row = eventually(|| async {
        fixture
            .rows()
            .into_iter()
            .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
    })
    .await;
    assert!(
        matches!(
            &row,
            DispatchRoutingRow::Nudge { reason, from_tier, to_tier, detail, .. }
                if reason == "drift"
                    && from_tier == "routine"
                    && to_tier == "high"
                    && detail == "this got harder (step plus message reads as hard, 0.91, above the step's medium)"
        ),
        "the drift nudge row names what was compared: {row:?}"
    );
    let notice = wait_nudge_notice(&mut notices, "routingworker").await;
    assert!(
        notice.contains("this got harder (step plus message reads as hard, 0.91, above the step's medium)"),
        "{notice}"
    );
    assert_eq!(
        fixture.classifier.calls(),
        2,
        "dispatch and the scope message each asked Laya once"
    );
    fixture.team.shutdown().await;
}

/// A record with no dispatch label classifies the step alone once, then the
/// step plus the message: the step's own tier is what the nudge must clear, so
/// the step is read exactly once and the message still nudges when it clears
/// both tiers.
#[tokio::test]
async fn a_step_without_a_recorded_laya_tier_is_classified_once() {
    let (fixture, _notices) = drift_fixture_with(StubDispatchClassifier::by_text(
        SCOPE_MARKER,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
    ))
    .await;
    // A brief under MIN_WORDS keeps the dispatch text unclassified, so the
    // record carries no laya_tier when the message arrives.
    let result = fixture
        .team
        .handle_lead_host_tool(
            "team_dispatch",
            json!({
                "worker_id": "routingworker",
                "plan_id": fixture.plan_id,
                "step": 1,
                "tier": "routine",
                "brief": "Do it.",
            }),
        )
        .await;
    assert!(result.success, "{}", result.output);
    wait_worker_settled(&fixture.team, "routingworker").await;
    let routing = fixture
        .team
        .worker("routingworker")
        .await
        .expect("worker")
        .routing
        .expect("routed");
    assert_eq!(routing.laya_tier, None, "no dispatch label: {routing:?}");
    assert_eq!(
        fixture.classifier.calls(),
        0,
        "the short dispatch text was never classified"
    );
    fixture
        .team
        .message("routingworker", drift_message(), MessageSender::Lead)
        .await
        .expect("deliver the message");
    let row = eventually(|| async {
        fixture
            .rows()
            .into_iter()
            .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
    })
    .await;
    assert!(
        matches!(
            &row,
            DispatchRoutingRow::Nudge { reason, from_tier, to_tier, .. }
                if reason == "drift" && from_tier == "routine" && to_tier == "high"
        ),
        "the drift nudge row: {row:?}"
    );
    let texts = fixture.classifier.texts();
    assert_eq!(
        texts.len(),
        2,
        "the step alone once, then the step plus the message: {texts:#?}"
    );
    assert!(
        texts[0].contains(NUDGE_STEP_TEXT) && !texts[0].contains(&drift_message()),
        "the first call read the step alone: {texts:#?}"
    );
    assert!(
        texts[1].contains(NUDGE_STEP_TEXT) && texts[1].contains(&drift_message()),
        "the second call read the step plus the message: {texts:#?}"
    );
    fixture.team.shutdown().await;
}

/// The drift text is the step, a blank line, then the message — capped at the
/// same [`TEXT_MAX_CHARS`] as the dispatch routing text.
#[test]
fn drift_text_is_step_then_message_capped() {
    let step = "Implement the requested nudge behavior in the worker control module";
    let message = "Change nothing else";
    assert_eq!(drift_text(step, message), format!("{step}\n\n{message}"));
    let long = "x".repeat(crate::mnemo2::dispatch_routing::TEXT_MAX_CHARS + 500);
    let capped = drift_text(step, &long);
    assert_eq!(
        capped.chars().count(),
        crate::mnemo2::dispatch_routing::TEXT_MAX_CHARS,
        "the text is capped like the dispatch text"
    );
    assert_eq!(
        capped,
        "x".repeat(crate::mnemo2::dispatch_routing::TEXT_MAX_CHARS),
        "a message at the cap leaves no room for the step, so it is kept alone"
    );
}

/// A plan step longer than the classification cap must not push the message
/// out of the drift text: the message is the new signal and stays whole, the
/// step is cut to the room beside it, and the text stays within the cap.
#[test]
fn a_long_step_keeps_the_whole_message_in_the_drift_text() {
    let step = long_step_text();
    assert!(
        step.chars().count() > crate::mnemo2::dispatch_routing::TEXT_MAX_CHARS,
        "the step alone is longer than the cap"
    );
    let message = "Change nothing else";
    let text = drift_text(&step, message);
    assert!(
        text.ends_with(message),
        "the whole message survives a long step: {text}"
    );
    assert!(
        text.chars().count() <= crate::mnemo2::dispatch_routing::TEXT_MAX_CHARS,
        "the drift text stays within the cap: {}",
        text.chars().count()
    );
}

/// What reaches the drift check, including the order seen on real read-back
/// workers: Mnemo2's plan-changed notices first, then the lead's answer.
#[test]
fn drift_check_skips_generated_messages_and_the_read_back_answer() {
    let root = tempfile::tempdir().expect("workspace");
    let entry = |sender, kind| InboxEntry {
        sender,
        kind,
        text: "earlier".to_string(),
        at_ms: 1,
    };
    let plain = worker(root.path(), "plainworker1");
    assert!(message_can_show_drift(&plain, MessageSender::ExternalLead));
    assert!(message_can_show_drift(&plain, MessageSender::Lead));
    assert!(message_can_show_drift(&plain, MessageSender::User));
    assert!(
        !message_can_show_drift(&plain, MessageSender::Mnemo),
        "Mnemo2's own text is never read"
    );
    let mut read_back = worker(root.path(), "readback0001");
    read_back.read_back = true;
    for sender in [
        MessageSender::ExternalLead,
        MessageSender::Lead,
        MessageSender::User,
    ] {
        assert!(
            !message_can_show_drift(&read_back, sender),
            "the first reply is the read-back answer: {sender:?}"
        );
    }
    read_back.inbox.push(entry(MessageSender::Mnemo, InboxKind::Steer));
    read_back.inbox.push(entry(MessageSender::Mnemo, InboxKind::Prompt));
    assert!(
        !message_can_show_drift(&read_back, MessageSender::ExternalLead),
        "plan-changed notices before the answer do not count as the answer"
    );
    read_back
        .inbox
        .push(entry(MessageSender::ExternalLead, InboxKind::Steer));
    assert!(
        message_can_show_drift(&read_back, MessageSender::ExternalLead),
        "a lead reply delivered as a steer was the answer, so the next message is read"
    );
    assert!(message_can_show_drift(&read_back, MessageSender::User));
    assert!(!message_can_show_drift(&read_back, MessageSender::Mnemo));
}

/// The deterministic review nudge: a second review round, after the
/// worker's own turn, that still records a high finding nudges the lead to
/// the next tier up, in every mode except off (design §4.6). A lead-only
/// review round never nudges.
#[tokio::test]
async fn second_high_finding_review_nudges() {
    use crate::mnemo2::dispatch_routing::{save_routing_settings, RoutingSettings, RoutingMode};
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
    save_routing_settings(
        config.path(),
        &RoutingSettings {
            mode: RoutingMode::Shadow,
            ..RoutingSettings::default()
        },
    )
    .expect("save routing settings");
    let mut record = worker(root.path(), "nudgereview001");
    record.tier = Some("routine".into());
    // A failing streak on the record must never leak into a review nudge:
    // the review, not a tool, is what the lead is being asked to act on.
    record.tool_errors = vec![ToolErrorNote {
        tool: "shell".to_string(),
        output: "exit status 1".to_string(),
    }];
    record.routing = Some(WorkerRouting {
        laya_tier: Some("routine".into()),
        confidence: Some(0.62),
        cleared: true,
        lead_tier: Some("routine".into()),
        routed_by: "lead".into(),
        ran_tier: Some("routine".into()),
        nudged: None,
    });
    provision_agent_worktree(
        root.path().to_path_buf(),
        record.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    let team = open_test_team_with_config(
        root.path(),
        state.path(),
        vec![record.clone()],
        config.path(),
    )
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
    let mut notices = team.subscribe_board();

    let first = team
        .review(&record.id, "first pass".into(), vec![open_finding("finding1")], evidence())
        .await
        .expect("record the first review");
    assert_eq!(first.review_rounds, 1, "{first:?}");
    assert!(
        first.routing.as_ref().expect("routed").nudged.is_none(),
        "one high finding in round one is not a pattern: {first:?}"
    );
    team.route_fix(&record.id, "finding1")
        .await
        .expect("route the finding back to the worker");
    team.stop_inner(&record.id)
        .await
        .expect("stop the fixer session");
    // The fixer's completed turn: a round with no worker turn in between is
    // the lead's own review_fix work, and must never escalate.
    team.update_worker(&record.id, |worker| worker.turns += 1)
        .await;
    let second = team
        .review(&record.id, "second pass".into(), vec![open_finding("finding1")], evidence())
        .await
        .expect("record the second review");
    assert_eq!(second.review_rounds, 2, "{second:?}");
    assert_eq!(
        second.routing.as_ref().expect("routed").nudged.as_deref(),
        Some("high"),
        "the second high review round nudged: {second:?}"
    );
    let review_notice = wait_nudge_notice(&mut notices, &record.id).await;
    assert!(
        !review_notice.contains("Last tool errors"),
        "a review nudge never shows tool errors: {review_notice}"
    );
    assert!(
        !review_notice.contains("Read these first"),
        "{review_notice}"
    );
    let rows = std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<DispatchRoutingRow>(line).expect("routing row"))
        .collect::<Vec<_>>();
    assert!(
        matches!(
            rows.as_slice(),
            [DispatchRoutingRow::Nudge { reason, from_tier, to_tier, detail, .. }]
                if reason == "review"
                    && from_tier == "routine"
                    && to_tier == "high"
                    && detail == "keeps a high finding after 2 review rounds"
        ),
        "the review nudge row: {rows:?}"
    );
    team.shutdown().await;
}

/// A nudged worker that finishes on the tier it was nudged from logs
/// `nudge_ignored` (design §4.7).
#[tokio::test]
async fn ignored_nudge_is_logged_at_merge() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000003000000000003");
    worker.status = WorkerStatus::InReview;
    worker.plan_id = Some("plan0001".into());
    worker.plan_step = Some(0);
    worker.tier = Some("routine".into());
    worker.model = Some("test/scripted-average".into());
    worker.routing = Some(WorkerRouting {
        laya_tier: Some("routine".into()),
        confidence: Some(0.62),
        cleared: true,
        lead_tier: Some("routine".into()),
        routed_by: "lead".into(),
        ran_tier: Some("routine".into()),
        // Laya nudged difficult while the worker sat on average, and
        // no reroute ever took it.
        nudged: Some("high".into()),
    });
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    let merged = team.merge(&worker.id).await.expect("merge the worker");
    assert!(matches!(merged.status, WorkerStatus::Merged), "{merged:?}");
    let rows: Vec<DispatchRoutingRow> =
        std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))
            .expect("the routing log")
            .lines()
            .map(|line| serde_json::from_str(line).expect("routing row"))
            .collect();
    assert!(
        matches!(
            rows.as_slice(),
            [DispatchRoutingRow::Outcome { status, final_tier, .. },
             DispatchRoutingRow::NudgeIgnored { tier, .. }]
                if status == "merged" && final_tier == "routine" && tier == "routine"
        ),
        "the merged outcome plus the ignored nudge: {rows:?}"
    );
    team.shutdown().await;
}

/// `nudges = false` disables all three kinds: strikes never fire, a
/// hard-read message never reaches Laya, and a second high review
/// round never nudges (design §4.6).
#[tokio::test]
async fn nudges_off_disables_all_three() {
    let settings = crate::mnemo2::dispatch_routing::RoutingSettings {
        mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        nudges: false,
        ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
    };
    // Strikes and drift, on a live scripted worker.
    let responses = (1..=3)
        .map(|attempt| tool_call_batch(&format!("call-{attempt}"), "not_a_real_tool", &format!("{{\"attempt\":{attempt}}}")))
        .chain([vec![
            mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
            mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
        ]])
        .collect::<Vec<_>>();
    let (fixture, _notices) = nudge_fixture_with(
        settings.clone(),
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
        std::time::Duration::ZERO,
        responses,
    )
    .await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    assert!(
        fixture
            .rows()
            .into_iter()
            .all(|row| !matches!(row, DispatchRoutingRow::Nudge { .. })),
        "strikes never nudged: {:?}",
        fixture.rows()
    );
    assert!(
        settled.routing.as_ref().expect("routed at dispatch").nudged.is_none(),
        "no strike nudge was claimed: {settled:?}"
    );
    let calls_after_turn = fixture.classifier.calls();
    fixture
        .team
        .message("routingworker", drift_message(), MessageSender::Lead)
        .await
        .expect("deliver the message");
    wait_worker_settled(&fixture.team, "routingworker").await;
    assert_eq!(
        fixture.classifier.calls(),
        calls_after_turn,
        "drift never asked Laya with nudges off"
    );
    assert!(
        fixture
            .rows()
            .into_iter()
            .all(|row| !matches!(row, DispatchRoutingRow::Nudge { .. })),
        "nothing nudged with nudges off: {:?}",
        fixture.rows()
    );
    fixture.team.shutdown().await;

    // The review nudge, on a record-based team with the same settings.
    use crate::mnemo2::dispatch_routing::save_routing_settings;
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
    save_routing_settings(config.path(), &settings).expect("save routing settings");
    let mut record = worker(root.path(), "nudgesoff0001");
    record.tier = Some("routine".into());
    record.routing = Some(WorkerRouting {
        laya_tier: Some("routine".into()),
        confidence: Some(0.62),
        cleared: true,
        lead_tier: Some("routine".into()),
        routed_by: "lead".into(),
        ran_tier: Some("routine".into()),
        nudged: None,
    });
    provision_agent_worktree(
        root.path().to_path_buf(),
        record.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    let team = open_test_team_with_config(
        root.path(),
        state.path(),
        vec![record.clone()],
        config.path(),
    )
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
    team.review(&record.id, "first pass".into(), vec![open_finding("finding1")], evidence())
        .await
        .expect("record the first review");
    team.route_fix(&record.id, "finding1")
        .await
        .expect("route the finding back to the worker");
    team.stop_inner(&record.id)
        .await
        .expect("stop the fixer session");
    let second = team
        .review(&record.id, "second pass".into(), vec![open_finding("finding1")], evidence())
        .await
        .expect("record the second review");
    assert_eq!(second.review_rounds, 2, "{second:?}");
    assert!(
        second.routing.as_ref().expect("routed").nudged.is_none(),
        "the review never nudged: {second:?}"
    );
    let rows = std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))
        .unwrap_or_default();
    assert!(
        rows.lines().all(|line| !line.contains("\"nudge\"")),
        "nothing was written with nudges off: {rows}"
    );
    team.shutdown().await;
}

/// Review R1: a routing-settings save must reach a team that is already
/// open. The Laya page's Save and the eval's Apply share
/// `apply_routing_settings`, which writes the table and then reloads the
/// live team — no restart, no unrelated model-settings save.
#[tokio::test]
async fn saved_routing_mode_reaches_the_open_team() {
    use crate::mnemo2::dispatch_routing::{load_routing_settings, RoutingMode, RoutingSettings};

    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let config = tempfile::tempdir().expect("config");
    let team =
        open_test_team_with_config(root.path(), state.path(), Vec::new(), config.path()).await;
    assert_eq!(
        team.routing_mode(),
        RoutingMode::Off,
        "no [routing] table yet: off"
    );

    let shadow = RoutingSettings { mode: RoutingMode::Shadow, ..RoutingSettings::default() };
    crate::mnemo2::laya_settings::apply_routing_settings(config.path(), &shadow, Some(&team))
        .expect("save through the command's core");

    assert_eq!(
        team.routing_mode(),
        RoutingMode::Shadow,
        "the open team reloads the saved mode without a restart"
    );
    assert_eq!(
        load_routing_settings(config.path()).mode,
        RoutingMode::Shadow,
        "and the table is on disk for the next open"
    );
    team.shutdown().await;
}

#[tokio::test]
async fn off_mode_never_asks_laya() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Off,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
        true,
    )
    .await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    assert_eq!(fixture.classifier.calls(), 0);
    assert!(!fixture.log_path().exists());
    assert!(fixture
        .team
        .worker("routingworker")
        .await
        .expect("worker")
        .routing
        .is_none());
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn shadow_logs_layas_pick_and_runs_the_lead_tier() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    // The explicit choice never waits on the classification: the label
    // is deferred, not offline.
    assert!(result.output.contains(
        "Laya: classifying in the background; the label will land on the routing record."
    ));
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.tier.as_deref(), Some("routine"));
    let routing = wait_laya_label(&fixture.team, "routingworker").await;
    assert_eq!(routing.laya_tier.as_deref(), Some("routine"));
    assert_eq!(routing.lead_tier.as_deref(), Some("routine"));
    assert_eq!(routing.routed_by, "lead");
    assert_eq!(routing.confidence, Some(0.62));
    assert!(routing.cleared);
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(matches!(
        &rows[0],
        crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
            tier: Some(tier),
            ran_tier: Some(ran),
            ..
        } if tier == "routine" && ran == "routine"
    ));
    let status = team_status_answer(&fixture.team, json!({})).await;
    assert_eq!(status["result"][0]["routing"]["laya_tier"], "routine");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn shadow_override_is_logged_when_laya_cleared_elsewhere() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.71),
        true,
    )
    .await;
    assert!(fixture.dispatch(Some("routine"), None).await.success);
    let rows = eventually(|| async {
        let rows = fixture.rows();
        (rows.len() == 2).then_some(rows)
    })
    .await;
    assert_eq!(fixture.classifier.calls(), 1);
    assert!(matches!(
        &rows[1],
        crate::mnemo2::dispatch_routing::DispatchRoutingRow::LeadOverride {
            laya_tier: Some(laya),
            lead_tier,
            ..
        } if laya == "high" && lead_tier == "routine"
    ));
    // `routed_by` resolves at dispatch time (plan c74b1987): the record
    // keeps "lead" even though the corpus logged the override.
    assert_eq!(
        wait_laya_label(&fixture.team, "routingworker").await.routed_by,
        "lead"
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn suggest_auto_uses_a_cleared_laya_tier() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Suggest,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.71),
        true,
    )
    .await;
    let result = fixture.dispatch(Some("auto"), None).await;
    assert!(result.success, "{}", result.output);
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.tier.as_deref(), Some("high"));
    assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
    assert_eq!(worker.routing.expect("routing").routed_by, "laya");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn suggest_auto_refuses_when_unsure() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Suggest,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.39),
        true,
    )
    .await;
    let result = fixture.dispatch(Some("auto"), None).await;
    assert!(!result.success);
    assert_eq!(result.output, "Laya is unsure (0.39); pass a tier");
    assert!(matches!(
        fixture.rows().as_slice(),
        [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
            skip: None,
            ran_tier: None,
            ..
        }]
    ));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn suggest_auto_refuses_when_laya_is_offline() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Suggest,
        None,
        false,
    )
    .await;
    let result = fixture.dispatch(Some("auto"), None).await;
    assert!(!result.success);
    assert_eq!(result.output, "Laya is not running; pass a tier");
    assert!(matches!(
        fixture.rows().as_slice(),
        [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
            skip: Some(reason),
            ..
        }] if reason == "offline"
    ));
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn auto_mode_falls_back_when_unsure() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Auto,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.39),
        true,
    )
    .await;
    let result = fixture.dispatch(None, None).await;
    assert!(result.success, "{}", result.output);
    assert!(result.output.contains("Laya: unsure (0.39)."));
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.tier.as_deref(), Some("routine"));
    assert_eq!(worker.routing.expect("routing").routed_by, "lead");
    assert!(matches!(
        fixture.rows().as_slice(),
        [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
            skip: None,
            ran_tier: Some(ran),
            ..
        }] if ran == "routine"
    ));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn explicit_model_wins_in_auto_mode() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Auto,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.71),
        true,
    )
    .await;
    let result = fixture.dispatch(None, Some("test/scripted-simple")).await;
    assert!(result.success, "{}", result.output);
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.model.as_deref(), Some("test/scripted-simple"));
    assert_eq!(worker.tier.as_deref(), Some("trivial"));
    // `routed_by` resolves at dispatch time (plan c74b1987): the override
    // is corpus-only, the record keeps "lead".
    assert_eq!(
        wait_laya_label(&fixture.team, "routingworker").await.routed_by,
        "lead"
    );
    eventually(|| async {
        let rows = fixture.rows();
        (rows.len() == 2).then_some(rows)
    })
    .await;
    fixture.team.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn slow_laya_times_out_as_offline() {
    let fixture = routing_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
        true,
        std::time::Duration::from_secs(5),
    )
    .await;
    let started = tokio::time::Instant::now();
    let result = fixture.dispatch(None, None).await;
    let elapsed = started.elapsed();
    assert!(result.success, "{}", result.output);
    assert!(elapsed >= std::time::Duration::from_secs(3), "{elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
    assert!(result.output.contains("Laya: offline."));
    assert!(matches!(
        fixture.rows().as_slice(),
        [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
            skip: Some(reason),
            ..
        }] if reason == "offline"
    ));
    fixture.team.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn explicit_choice_dispatch_never_waits_for_the_classification() {
    let fixture = routing_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
        std::time::Duration::from_secs(60),
    )
    .await;
    let started = tokio::time::Instant::now();
    let result = fixture.dispatch(Some("routine"), None).await;
    let elapsed = started.elapsed();
    assert!(result.success, "{}", result.output);
    // The worker starts while the never-resolving classifier is still
    // pending: no 3-second wait — virtual time has not moved at all.
    assert!(elapsed < std::time::Duration::from_secs(3), "{elapsed:?}");
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    let routing = worker.routing.expect("routing");
    assert_eq!(routing.routed_by, "lead");
    assert_eq!(routing.laya_tier, None);
    assert_eq!(routing.confidence, None);
    assert!(!routing.cleared);
    // The background classification still runs — under the same
    // 3-second timeout, so its Route row lands as an offline skip once
    // the never-resolving classifier times out.
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    assert!(matches!(
        fixture.rows().as_slice(),
        [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
            skip: Some(reason),
            ..
        }] if reason == "offline"
    ));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn deferred_label_lands_on_the_record_and_the_ledger() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    // The deferred label lands on the routing record...
    let routing = wait_laya_label(&fixture.team, "routingworker").await;
    assert_eq!(routing.laya_tier.as_deref(), Some("routine"));
    assert_eq!(routing.confidence, Some(0.62));
    assert!(routing.cleared);
    assert_eq!(routing.routed_by, "lead");
    // ...and the ledger effort row records Laya's say next to the
    // lead's routed_by.
    fixture
        .team
        .stop("routingworker")
        .await
        .expect("stop the worker");
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    let review = crate::mnemo2::ledger::plan_review(
        &[worker],
        &fixture.plan_id,
        "Ship the routing plan",
    );
    let report = match review {
        mnemo::app::team_ledger::PlanReview::Ready { report } => report,
        other => panic!("the stopped worker closes the plan: {other:?}"),
    };
    assert!(report.contains("routine 0.62"), "{report}");
    assert!(report.contains("| lead |"), "{report}");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn deferred_classification_honors_the_permit() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    // The permit is held elsewhere: the dispatch still returns at once,
    // and the background classification waits for the same permit
    // before it asks Laya.
    let _permit = fixture.team.routing_permit.acquire().await.expect("permit");
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    assert_eq!(fixture.classifier.calls(), 0);
    drop(_permit);
    wait_route_row(&fixture).await;
    assert_eq!(fixture.classifier.calls(), 1);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn redispatch_does_not_classify_twice() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    assert!(fixture.dispatch(Some("routine"), None).await.success);
    let reused = fixture.dispatch(Some("routine"), None).await;
    assert!(reused.success, "{}", reused.output);
    assert!(reused.output.contains("\"reused\":true"));
    // Only the first dispatch classifies — in the background; the reuse
    // drops its deferred classification entirely.
    wait_route_row(&fixture).await;
    assert_eq!(fixture.classifier.calls(), 1);
    assert_eq!(fixture.rows().len(), 1);
    assert_eq!(
        wait_laya_label(&fixture.team, "routingworker")
            .await
            .confidence,
        Some(0.62)
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn user_model_change_logs_a_user_reroute() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    assert!(fixture.dispatch(Some("routine"), None).await.success);
    // The deferred Route row lands before the reroute rows below.
    wait_route_row(&fixture).await;
    // A pending nudge travels with the reroute row and leaves the record.
    fixture
        .team
        .update_worker("routingworker", |worker| {
            if let Some(routing) = worker.routing.as_mut() {
                routing.nudged = Some("high".into());
            }
        })
        .await;
    fixture
        .team
        .change_model(
            "routingworker",
            Some("test/scripted-difficult".into()),
            None,
            ChangeSource::User,
        )
        .await
        .expect("the user moves the worker onto difficult");
    let rows = fixture.rows();
    assert_eq!(rows.len(), 2, "{rows:?}");
    match &rows[1] {
        DispatchRoutingRow::UserReroute {
            worker_id,
            from_tier,
            to_tier,
            from_model,
            to_model,
            nudged,
            ..
        } => {
            assert_eq!(worker_id, "routingworker");
            assert_eq!(from_tier, "routine");
            assert_eq!(to_tier, "high");
            assert_eq!(from_model.as_deref(), Some("test/scripted-average"));
            assert_eq!(to_model.as_deref(), Some("test/scripted-difficult"));
            assert!(*nudged, "the pending nudge rides the row");
        }
        other => panic!("a user reroute row is logged: {other:?}"),
    }
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.reroutes.len(), 1);
    assert!(
        worker
            .routing
            .as_ref()
            .is_some_and(|routing| routing.nudged.is_none()),
        "the nudge leaves the record: {worker:?}"
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn lead_resume_onto_another_tier_logs_a_lead_reroute() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    assert!(fixture.dispatch(Some("routine"), None).await.success);
    // The deferred Route row lands before the reroute rows below.
    wait_route_row(&fixture).await;
    let resumed = fixture
        .team
        .handle_lead_host_tool(
            "team_resume",
            json!({"worker_id": "routingworker", "tier": "high"}),
        )
        .await;
    assert!(resumed.success, "{}", resumed.output);
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.tier.as_deref(), Some("high"), "{worker:?}");
    let rows = fixture.rows();
    assert_eq!(rows.len(), 2, "{rows:?}");
    match &rows[1] {
        DispatchRoutingRow::LeadReroute {
            worker_id,
            from_tier,
            to_tier,
            nudged,
            ..
        } => {
            assert_eq!(worker_id, "routingworker");
            assert_eq!(from_tier, "routine");
            assert_eq!(to_tier, "high");
            assert!(!*nudged);
        }
        other => panic!("a lead reroute row is logged: {other:?}"),
    }
    assert_eq!(worker.reroutes.len(), 1);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn same_tier_switch_logs_without_counting_as_override() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    fixture.team.set_catalog(
        vec![
            lead_model("scripted-difficult"),
            lead_model("scripted-average"),
            lead_model("scripted-average2"),
            lead_model("scripted-simple"),
        ],
        tiers_dto! {
            difficult: vec!["test/scripted-difficult".into()],
            average: vec![
                "test/scripted-average".into(),
                "test/scripted-average2".into(),
            ],
            simple: vec!["test/scripted-simple".into()],
        },
        Vec::new(),
    );
    assert!(fixture.dispatch(Some("routine"), None).await.success);
    // The deferred Route row lands before the reroute rows below.
    wait_route_row(&fixture).await;
    fixture
        .team
        .change_model(
            "routingworker",
            Some("test/scripted-average2".into()),
            None,
            ChangeSource::User,
        )
        .await
        .expect("the user picks another model inside the average tier");
    let rows = fixture.rows();
    match &rows[1] {
        DispatchRoutingRow::UserReroute { from_tier, to_tier, .. } => {
            assert_eq!(from_tier, "routine");
            assert_eq!(
                to_tier, "routine",
                "a same-tier switch logs equal tiers"
            );
        }
        other => panic!("a reroute row is still logged: {other:?}"),
    }
    // Equal tiers never count as an override: there is no effective
    // reroute, so with two fix rounds the merged label follows the
    // no-reroute rule (the tier above, weak) instead of the reroute
    // rule (average, strong).
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    let (label, weak) = outcome_label(&worker.reroutes, "merged", "routine", 2, 0)
        .expect("a label still derives");
    assert_eq!(label, "medium");
    assert!(weak);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn merge_appends_an_outcome_with_the_derived_label() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000002000000000002");
    worker.status = WorkerStatus::InReview;
    worker.plan_id = Some("plan0001".into());
    worker.plan_step = Some(0);
    worker.tier = Some("routine".into());
    worker.model = Some("test/scripted-average".into());
    worker.routing = Some(WorkerRouting {
        laya_tier: Some("routine".into()),
        confidence: Some(0.62),
        cleared: true,
        lead_tier: Some("routine".into()),
        routed_by: "lead".into(),
        ran_tier: Some("routine".into()),
        nudged: None,
    });
    // The worker was rerouted up to difficult before its review closed.
    worker.reroutes = vec![DispatchRoutingRow::LeadReroute {
        ts: 1,
        worker_id: worker.id.clone(),
        plan_id: "plan0001".into(),
        step: 1,
        from_tier: "routine".into(),
        to_tier: "high".into(),
        from_model: Some("test/scripted-average".into()),
        to_model: Some("test/scripted-difficult".into()),
        status: "idle".into(),
        review_rounds: 0,
        fix_rounds: 0,
        nudged: false,
    }];
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    let merged = team.merge(&worker.id).await.expect("merge the worker");
    assert!(matches!(merged.status, WorkerStatus::Merged), "{merged:?}");
    let rows: Vec<DispatchRoutingRow> =
        std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))
            .expect("the routing log")
            .lines()
            .map(|line| serde_json::from_str(line).expect("routing row"))
            .collect();
    // The reroute up to difficult, merged with no fix rounds and no high
    // findings, derives the strong difficult label (design §4.8 rule 2).
    assert!(
        matches!(
            rows.as_slice(),
            [DispatchRoutingRow::Outcome {
                worker_id,
                plan_id,
                status,
                final_tier,
                label: Some(label),
                review_rounds,
                fix_rounds,
                ..
            }]
                if worker_id == "00000002000000000002"
                    && plan_id == "plan0001"
                    && status == "merged"
                    && final_tier == "high"
                    && label == "high"
                    && *review_rounds == 0
                    && *fix_rounds == 0
        ),
        "the merged outcome row: {rows:?}"
    );
    team.shutdown().await;
}

/// A revert appends a `reverted` row that pairs with the merge's `outcome`
/// row, which carries the merge commit (plan dac2028d).
#[tokio::test]
async fn revert_merge_appends_a_reverted_row() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000002000000000003");
    worker.status = WorkerStatus::InReview;
    worker.plan_id = Some("plan0001".into());
    worker.plan_step = Some(0);
    worker.tier = Some("routine".into());
    worker.model = Some("test/scripted-average".into());
    // A reroute keeps the terminal outcome row logged in the default mode.
    worker.reroutes = vec![DispatchRoutingRow::LeadReroute {
        ts: 1,
        worker_id: worker.id.clone(),
        plan_id: "plan0001".into(),
        step: 1,
        from_tier: "routine".into(),
        to_tier: "high".into(),
        from_model: Some("test/scripted-average".into()),
        to_model: Some("test/scripted-difficult".into()),
        status: "idle".into(),
        review_rounds: 0,
        fix_rounds: 0,
        nudged: false,
    }];
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    let merged = team.merge(&worker.id).await.expect("merge the worker");
    let merge_commit = merged
        .merge
        .as_ref()
        .expect("merge record")
        .commit
        .clone();
    let reverted = team
        .revert_merge(&worker.id)
        .await
        .expect("revert the merge");
    let revert_commit = reverted
        .merge
        .as_ref()
        .and_then(|merge| merge.revert_commit.clone())
        .expect("the revert commit is recorded");
    let rows: Vec<DispatchRoutingRow> =
        std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))
            .expect("the routing log")
            .lines()
            .map(|line| serde_json::from_str(line).expect("routing row"))
            .collect();
    assert!(
        matches!(
            rows.as_slice(),
            [
                DispatchRoutingRow::Outcome {
                    merge_commit: Some(row_merge),
                    step: 1,
                    ..
                },
                DispatchRoutingRow::Reverted {
                    worker_id,
                    plan_id,
                    step,
                    revert_commit: row_revert,
                    ..
                }
            ] if worker_id == &worker.id
                && plan_id == "plan0001"
                && *step == 1
                && row_merge == &merge_commit
                && row_revert == &revert_commit
        ),
        "the merge outcome then its revert: {rows:?}"
    );
    team.shutdown().await;
}

/// A project that keeps `.coding/laya` carries its decisions in git: the
/// merge refreshes the bundle with the outcome row it just appended.
#[tokio::test]
async fn a_merge_refreshes_the_project_learnings() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    std::fs::create_dir_all(root.path().join(".coding/laya")).expect("the learnings folder");
    std::fs::create_dir_all(root.path().join(".coding/plans")).expect("the plans folder");
    std::fs::write(root.path().join(".coding/plans/plan0001.md"), "# Plan\n").expect("plan file");
    let mut worker = worker(root.path(), "00000002000000000002");
    worker.status = WorkerStatus::InReview;
    worker.plan_id = Some("plan0001".into());
    worker.plan_step = Some(0);
    worker.tier = Some("routine".into());
    worker.model = Some("test/scripted-average".into());
    worker.routing = Some(WorkerRouting {
        laya_tier: Some("routine".into()),
        confidence: Some(0.62),
        cleared: true,
        lead_tier: Some("routine".into()),
        routed_by: "lead".into(),
        ran_tier: Some("routine".into()),
        nudged: None,
    });
    worker.reroutes = vec![DispatchRoutingRow::LeadReroute {
        ts: 1,
        worker_id: worker.id.clone(),
        plan_id: "plan0001".into(),
        step: 1,
        from_tier: "routine".into(),
        to_tier: "high".into(),
        from_model: Some("test/scripted-average".into()),
        to_model: Some("test/scripted-difficult".into()),
        status: "idle".into(),
        review_rounds: 0,
        fix_rounds: 0,
        nudged: false,
    }];
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    let merged = team.merge(&worker.id).await.expect("merge the worker");
    assert!(matches!(merged.status, WorkerStatus::Merged), "{merged:?}");
    // The export is best effort and off the merge path; `eventually` polls it
    // under the file's 120 s guard, so a loaded machine cannot flake the wait.
    let bundle_path = root.path().join(".coding/laya/dispatch_routing.jsonl");
    eventually(|| {
        let bundle_path = &bundle_path;
        async move {
            let bundle = std::fs::read_to_string(bundle_path).unwrap_or_default();
            let exported: Vec<DispatchRoutingRow> = bundle
                .lines()
                .map(|line| serde_json::from_str(line).expect("a bundle row"))
                .collect();
            exported
                .iter()
                .any(|row| {
                    matches!(
                        row,
                        DispatchRoutingRow::Outcome {
                            worker_id,
                            plan_id,
                            status,
                            label: Some(label),
                            ..
                        }
                            if worker_id == "00000002000000000002"
                                && plan_id == "plan0001"
                                && status == "merged"
                                && label == "high"
                    )
                })
                .then_some(bundle)
        }
    })
    .await;
    team.shutdown().await;
}

/// A project without `.coding/laya` exports nothing: its decisions stay on
/// this machine.
#[tokio::test]
async fn a_merge_without_the_folder_writes_no_learnings() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000002000000000002");
    worker.status = WorkerStatus::InReview;
    worker.plan_id = Some("plan0001".into());
    worker.plan_step = Some(0);
    worker.tier = Some("routine".into());
    worker.model = Some("test/scripted-average".into());
    worker.routing = Some(WorkerRouting {
        laya_tier: Some("routine".into()),
        confidence: Some(0.62),
        cleared: true,
        lead_tier: Some("routine".into()),
        routed_by: "lead".into(),
        ran_tier: Some("routine".into()),
        nudged: None,
    });
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    let merged = team.merge(&worker.id).await.expect("merge the worker");
    assert!(matches!(merged.status, WorkerStatus::Merged), "{merged:?}");
    // shutdown() folds the merge's saves and the team's detached work, so a
    // stray export would have landed before the assertion.
    team.shutdown().await;
    assert!(
        !root.path().join(".coding/laya").exists(),
        "a project without the folder exports nothing"
    );
}

/// A conflicting merge halts cleanly: the diagnostic names the conflicted
/// file, the lead's branch is left exactly as it was (the merge is aborted),
/// and the worker's branch keeps its commit for the manual resolution.
#[tokio::test]
async fn a_merge_conflict_halts_with_the_conflicted_files_named() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    std::fs::create_dir_all(root.path().join(".coding/plans")).expect("the plans folder");
    std::fs::write(root.path().join(".coding/plans/plan0001.md"), "# Plan\n").expect("plan file");
    std::fs::write(root.path().join("shared.txt"), "base\n").expect("the shared file");
    run_git(root.path(), &["add", "shared.txt"]);
    run_git(root.path(), &["commit", "-m", "the shared file"]);
    let mut worker = worker(root.path(), "00000002000000000009");
    worker.status = WorkerStatus::InReview;
    worker.plan_id = Some("plan0001".into());
    worker.plan_step = Some(0);
    worker.tier = Some("routine".into());
    worker.model = Some("test/scripted-average".into());
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    std::fs::write(worker.worktree.join("shared.txt"), "worker side\n").expect("worker change");
    run_git(&worker.worktree, &["add", "shared.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    // The lead's own commit moves the same file the other way.
    std::fs::write(root.path().join("shared.txt"), "lead side\n").expect("lead change");
    run_git(root.path(), &["add", "shared.txt"]);
    run_git(root.path(), &["commit", "-m", "lead change"]);
    let worker_tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: worker_tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip: worker_tip.clone(),
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;

    let error = team
        .merge(&worker.id)
        .await
        .expect_err("a conflicting merge halts");
    assert!(
        error.to_lowercase().contains("conflict"),
        "the diagnostic says the merge conflicted: {error}"
    );
    assert!(
        error.contains("shared.txt"),
        "the diagnostic names the conflicted file: {error}"
    );
    let stored = team.worker(&worker.id).await.expect("the worker record");
    assert_eq!(stored.status, WorkerStatus::Conflict, "{stored:?}");
    assert!(
        stored
            .error
            .as_deref()
            .is_some_and(|text| text.contains("shared.txt")),
        "the record carries the conflicted file: {:?}",
        stored.error
    );
    // The lead's tree is exactly as it was: no half-applied merge and no
    // conflict markers; the lead's own side is the file's content.
    assert!(
        phase3::git(root.path(), &["status", "--porcelain"])
            .await
            .expect("git status")
            .stdout
            .is_empty(),
        "the aborted merge leaves the lead tree clean"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("shared.txt"))
            .expect("the lead file")
            .replace("\r\n", "\n"),
        "lead side\n"
    );
    // The worker's branch keeps the commit the lead must resolve by hand.
    let branch_tip = phase3::git_value(&worker.worktree, &["rev-parse", &worker.branch])
        .await
        .expect("the worker branch tip");
    assert_eq!(
        branch_tip.trim(),
        worker_tip,
        "the worker branch is untouched"
    );
    team.shutdown().await;
}

#[tokio::test]
async fn failed_worker_outcome_has_no_label() {
    // Routing on, so the worker carries a decision and its terminal
    // failure is logged (with routing off nothing is written at all).
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    // A forced spec the engine cannot resolve to an endpoint: the
    // dispatch records the worker, its session fails to spawn, and the
    // worker lands Failed (the same path as a real host failure).
    fixture.team.set_catalog(
        vec![LeadModel {
            endpoint: "broken".into(),
            model: "broken".into(),
            spec: "broken".into(),
            is_default: false,
            reasoning_efforts: Vec::new(),
            default_effort: None,
        }],
        mnemo::headless::TiersDto::default(),
        Vec::new(),
    );
    let result = fixture.dispatch(Some("routine"), Some("broken")).await;
    assert!(!result.success, "{result:?}");
    let worker = fixture
        .team
        .worker("routingworker")
        .await
        .expect("the failed worker is tracked");
    assert!(
        matches!(worker.status, WorkerStatus::Failed),
        "{worker:?}"
    );
    // Failed-and-stopped is terminal (design §4.7): the dispatch's
    // deferred route row is followed by one outcome row, and no label —
    // the worker never merged.
    wait_route_row(&fixture).await;
    let rows = eventually(|| async {
        let rows = fixture.rows();
        matches!(rows.last(), Some(DispatchRoutingRow::Outcome { .. })).then_some(rows)
    })
    .await;
    assert!(
        matches!(
            rows.last(),
            Some(DispatchRoutingRow::Outcome {
                worker_id,
                status,
                label: None,
                ..
            })
                if worker_id == "routingworker" && status == "failed"
        ),
        "one unlabeled outcome row: {rows:?}"
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn reused_dispatch_line_keeps_the_dispatch_time_tier() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
        true,
    )
    .await;
    // Laya clears difficult, the lead passes average: an override that
    // runs average — deferred, so the dispatch answers before the label.
    let first = fixture.dispatch(Some("routine"), None).await;
    assert!(first.success, "{}", first.output);
    assert!(
        first.output.contains(
            "Laya: classifying in the background; the label will land on the routing record."
        ),
        "{}",
        first.output
    );
    // The label lands: Laya cleared difficult while the lead chose
    // average — an override in the corpus, `lead` on the record.
    let routing = wait_laya_label(&fixture.team, "routingworker").await;
    assert_eq!(routing.laya_tier.as_deref(), Some("high"));
    assert_eq!(routing.routed_by, "lead");
    // The worker's tier changes afterwards, on the same model: the
    // record's mutable tier now reads 'difficult' while the dispatch ran
    // average. (A switch that also moved the model is refused by the
    // reuse guard, correctly — only the tier moved here.)
    fixture
        .team
        .record_tier("routingworker", "high")
        .await;
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.tier.as_deref(), Some("high"), "{worker:?}");
    // An idempotent re-dispatch reports the dispatch-time ran tier, not
    // the tier the worker was rerouted onto (audit finding M1).
    let reused = fixture.dispatch(Some("routine"), None).await;
    assert!(reused.success, "{}", reused.output);
    assert!(
        reused.output.contains("Laya would pick high (0.91)."),
        "the reused dispatch keeps the dispatch-time tier: {}",
        reused.output
    );
    assert!(
        !reused.output.contains("you ran difficult (requested average)"),
        "{}",
        reused.output
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn off_mode_model_change_logs_the_user_reroute() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Off,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        false,
    )
    .await;
    assert!(fixture.dispatch(Some("routine"), None).await.success);
    // No hand reroute yet: off mode keeps the log absent.
    assert!(!fixture.log_path().exists());
    fixture
        .team
        .change_model(
            "routingworker",
            Some("test/scripted-difficult".into()),
            None,
            ChangeSource::User,
        )
        .await
        .expect("the user moves the worker");
    // A hand-moved model is a learning even with routing off (decided
    // 2026-11-04): exactly one user reroute row lands in the log, and
    // the record's tier is the destination tier — final_tier and
    // team_status agree instead of showing null.
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    match &rows[0] {
        DispatchRoutingRow::UserReroute {
            worker_id,
            from_tier,
            to_tier,
            from_model,
            to_model,
            ..
        } => {
            assert_eq!(worker_id, "routingworker");
            assert_eq!(from_tier, "routine");
            assert_eq!(to_tier, "high");
            assert_eq!(from_model.as_deref(), Some("test/scripted-average"));
            assert_eq!(to_model.as_deref(), Some("test/scripted-difficult"));
        }
        other => panic!("a user reroute row is logged: {other:?}"),
    }
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.reroutes.len(), 1, "{worker:?}");
    assert_eq!(worker.tier.as_deref(), Some("high"), "{worker:?}");
    assert_eq!(final_tier(&worker), "high");
    let status = team_status_answer(&fixture.team, json!({})).await;
    assert_eq!(status["result"][0]["tier"], "high");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn off_mode_unrerouted_merge_writes_no_outcome_row() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000002000000000003");
    worker.status = WorkerStatus::InReview;
    worker.plan_id = Some("plan0001".into());
    worker.plan_step = Some(0);
    worker.tier = Some("routine".into());
    worker.model = Some("test/scripted-average".into());
    // No dispatch decision and no hand reroute: this worker ran with
    // routing off and was never moved by a hand, so it stays off the
    // calibration log.
    worker.routing = None;
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    let merged = team.merge(&worker.id).await.expect("merge the worker");
    assert!(matches!(merged.status, WorkerStatus::Merged), "{merged:?}");
    assert!(
        !state.path().join("dispatch_routing.jsonl").exists(),
        "off mode writes no outcome row for a worker with no reroute"
    );
    team.shutdown().await;
}

#[tokio::test]
async fn off_mode_rerouted_merge_writes_the_outcome_row() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000002000000000004");
    worker.status = WorkerStatus::InReview;
    worker.plan_id = Some("plan0001".into());
    worker.plan_step = Some(0);
    worker.tier = Some("routine".into());
    worker.model = Some("test/scripted-average".into());
    // No dispatch decision: this worker ran with routing off — but the
    // user moved it to difficult by hand, and a hand reroute is a
    // learning in every mode (decided 2026-11-04), so its terminal
    // outcome row is calibration data.
    worker.routing = None;
    worker.reroutes = vec![DispatchRoutingRow::UserReroute {
        ts: 1,
        worker_id: worker.id.clone(),
        plan_id: "plan0001".into(),
        step: 1,
        from_tier: "routine".into(),
        to_tier: "high".into(),
        from_model: Some("test/scripted-average".into()),
        to_model: Some("test/scripted-difficult".into()),
        status: "idle".into(),
        review_rounds: 0,
        fix_rounds: 0,
        nudged: false,
    }];
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    worker.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip: tip.clone(),
    }];
    worker.review = Some(ReviewRecord {
        summary: "reviewed".into(),
        tip,
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    let merged = team.merge(&worker.id).await.expect("merge the worker");
    assert!(matches!(merged.status, WorkerStatus::Merged), "{merged:?}");
    let rows: Vec<DispatchRoutingRow> =
        std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))
            .expect("the routing log")
            .lines()
            .map(|line| serde_json::from_str(line).expect("routing row"))
            .collect();
    // The hand reroute makes the off-mode worker calibration data: its
    // merged outcome row is written, labelled difficult by the reroute
    // rule (design §4.8 rule 2).
    assert!(
        matches!(
            rows.as_slice(),
            [DispatchRoutingRow::Outcome {
                worker_id,
                status,
                final_tier,
                label: Some(label),
                ..
            }]
                if worker_id == "00000002000000000004"
                    && status == "merged"
                    && final_tier == "high"
                    && label == "high"
        ),
        "the rerouted worker's outcome row: {rows:?}"
    );
    team.shutdown().await;
}

#[tokio::test]
async fn routed_worker_still_logs_after_routing_is_turned_off() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    assert!(fixture.dispatch(Some("routine"), None).await.success);
    // The deferred Route row lands before the reroute row below.
    wait_route_row(&fixture).await;
    // Routing is switched off after the worker was routed: the worker's
    // own decision still makes it calibration data.
    *fixture.team.routing.write().unwrap_or_else(|e| e.into_inner()) =
        crate::mnemo2::dispatch_routing::RoutingSettings::default();
    fixture
        .team
        .change_model(
            "routingworker",
            Some("test/scripted-difficult".into()),
            None,
            ChangeSource::User,
        )
        .await
        .expect("the user moves the routed worker");
    let rows = fixture.rows();
    assert!(
        matches!(
            rows.as_slice(),
            [_, DispatchRoutingRow::UserReroute { worker_id, .. }]
                if worker_id == "routingworker"
        ),
        "a routed worker still logs its reroute: {rows:?}"
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn audit_dispatch_is_never_classified() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Off,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
        true,
    )
    .await;
    assert!(fixture.dispatch(Some("routine"), None).await.success);
    fixture
        .team
        .stop("routingworker")
        .await
        .expect("stop the audit target");
    // Routing off and the worker was dispatched without a decision: the
    // stop writes nothing at all.
    assert!(
        fixture.rows().is_empty(),
        "off mode writes no stop outcome row"
    );
    *fixture.team.routing.write().unwrap_or_else(|e| e.into_inner()) =
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        };
    let result = fixture
        .team
        .handle_lead_host_tool(
            "team_audit_dispatch",
            json!({
                "worker_id": "routingworker",
                "reviewer_id": "routingaudit",
                "plan_id": fixture.plan_id,
                "step": 1,
                "brief": "Audit the implementation independently against the complete step specification.",
            }),
        )
        .await;
    assert!(result.success, "{}", result.output);
    assert_eq!(fixture.classifier.calls(), 0);
    // The audit dispatch classifies nothing and logs nothing: not even a
    // shadow-mode row appears for it.
    assert!(
        !fixture.log_path().exists(),
        "an audit dispatch adds no routing row"
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn schema_offers_auto_only_in_suggest_and_auto() {
    for (mode, offers_auto) in [
        (crate::mnemo2::dispatch_routing::RoutingMode::Off, false),
        (crate::mnemo2::dispatch_routing::RoutingMode::Shadow, false),
        (crate::mnemo2::dispatch_routing::RoutingMode::Suggest, true),
        (crate::mnemo2::dispatch_routing::RoutingMode::Auto, true),
    ] {
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(root.path());
        let team = open_test_team(root.path(), state.path(), Vec::new()).await;
        team.set_catalog(
            vec![lead_model("scripted-model")],
            tiers_dto! {
                simple: vec!["test/scripted-model".into()],
                average: vec!["test/scripted-model".into()],
                difficult: vec!["test/scripted-model".into()],
            },
            Vec::new(),
        );
        *team.routing.write().unwrap_or_else(|e| e.into_inner()) =
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            };
        let tools = team.lead_host_tools();
        let dispatch = tools.iter().find(|tool| tool.name == "team_dispatch").expect("dispatch");
        let tiers = dispatch.parameters["properties"]["tier"]["enum"]
            .as_array()
            .expect("tier enum");
        assert_eq!(tiers.contains(&json!("auto")), offers_auto, "{mode:?}");
        team.shutdown().await;
    }
}

#[tokio::test]
async fn tier_is_optional_only_in_auto_mode() {
    for (mode, required) in [
        (crate::mnemo2::dispatch_routing::RoutingMode::Off, true),
        (crate::mnemo2::dispatch_routing::RoutingMode::Shadow, true),
        (crate::mnemo2::dispatch_routing::RoutingMode::Suggest, true),
        (crate::mnemo2::dispatch_routing::RoutingMode::Auto, false),
    ] {
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(root.path());
        let team = open_test_team(root.path(), state.path(), Vec::new()).await;
        team.set_catalog(
            vec![lead_model("scripted-model")],
            tiers_dto! {
                simple: vec!["test/scripted-model".into()],
                average: vec!["test/scripted-model".into()],
                difficult: vec!["test/scripted-model".into()],
            },
            Vec::new(),
        );
        *team.routing.write().unwrap_or_else(|e| e.into_inner()) =
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            };
        let tools = team.lead_host_tools();
        let dispatch = tools.iter().find(|tool| tool.name == "team_dispatch").expect("dispatch");
        let required_fields = dispatch.parameters["required"]
            .as_array()
            .expect("required fields");
        assert_eq!(required_fields.contains(&json!("tier")), required, "{mode:?}");
        team.shutdown().await;
    }
}

/// The lead's `team_review` schema offers a finding category and its
/// enforcement home, both optional (plan 3c2ec71c step 1).
#[tokio::test]
async fn team_review_schema_offers_finding_category_and_enforce() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let review = team
        .lead_host_tools()
        .into_iter()
        .find(|tool| tool.name == "team_review")
        .expect("team_review");
    let finding = &review.parameters["properties"]["findings"]["items"];
    let properties = &finding["properties"];
    let category = &properties["category"];
    assert_eq!(category["type"], json!("string"), "{category}");
    assert!(
        category["description"]
            .as_str()
            .is_some_and(|text| text.contains("kebab-case")),
        "{category}"
    );
    let enforce = &properties["enforce"];
    assert_eq!(
        enforce["enum"],
        json!(["code", "build", "test", "review"]),
        "{enforce}"
    );
    let required = finding["required"].as_array().expect("required fields");
    assert!(!required.contains(&json!("category")), "category stays optional");
    assert!(!required.contains(&json!("enforce")), "enforce stays optional");
    team.shutdown().await;
}

/// `team_dispatch` offers `review_risk`: a lead that follows the schema can
/// only request the high-risk audit gate if the parameter is declared.
#[tokio::test]
async fn team_dispatch_schema_offers_review_risk() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let tools = team.lead_host_tools();
    let dispatch = tools.iter().find(|tool| tool.name == "team_dispatch").expect("dispatch");
    let review_risk = &dispatch.parameters["properties"]["review_risk"];
    assert_eq!(review_risk["type"], json!("string"), "{review_risk}");
    assert_eq!(review_risk["enum"], json!(["standard", "high"]), "{review_risk}");
    assert!(
        review_risk["description"].as_str().is_some_and(|text| !text.is_empty()),
        "{review_risk}"
    );
    let required = dispatch.parameters["required"].as_array().expect("required fields");
    assert!(!required.contains(&json!("review_risk")), "review_risk stays optional");
    team.shutdown().await;
}

/// Every argument the `team_dispatch` handler reads must be declared in its
/// schema, or a lead that follows the schema can never send it.
#[tokio::test]
async fn team_dispatch_schema_declares_every_argument_its_handler_reads() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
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
}

#[tokio::test]
async fn suggest_auto_refuses_when_laya_returns_no_answer() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Suggest,
        None,
        true,
    )
    .await;
    let result = fixture.dispatch(Some("auto"), None).await;
    assert!(!result.success);
    assert_eq!(result.output, "Laya is not running; pass a tier");
    assert_eq!(fixture.classifier.calls(), 1);
    assert!(matches!(
        fixture.rows().as_slice(),
        [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
            skip: Some(reason),
            ..
        }] if reason == "offline"
    ));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn classification_happens_outside_merge_lock() {
    let fixture = std::sync::Arc::new(
        routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await,
    );
    let merge_guard = fixture.team.merge_lock.lock().await;
    let dispatch_team = std::sync::Arc::clone(&fixture.team);
    let plan_id = fixture.plan_id.clone();
    let dispatch = tokio::spawn(async move {
        dispatch_team
            .dispatch_on_plan(
                "Implement the requested routing behavior and verify it with focused regression tests".into(),
                None,
                None,
                Some("routingworker".into()),
                None,
                false,
                &plan_id,
                1,
            )
            .await
    });
    // The classifier answering runs off the merge lock; the 120 s guard is
    // the same one `eventually` uses, so a loaded machine cannot turn the
    // ordering assertion into a flake.
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        while fixture.classifier.calls() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("classification runs while merge_lock is held elsewhere");
    assert!(!dispatch.is_finished(), "dispatch still waits for merge_lock");
    drop(merge_guard);
    let result = dispatch.await.expect("dispatch task");
    let (worker, _) = result.expect("the non-explicit IPC dispatch succeeds");
    assert_eq!(worker.id, "routingworker");
    fixture.team.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn permit_wait_counts_toward_laya_timeout() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Auto,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
        true,
    )
    .await;
    let _permit = fixture.team.routing_permit.acquire().await.expect("permit");
    let request = DispatchRequest {
        brief: "Use the complete step specification to choose this worker's model tier".into(),
        tier: None,
        dispatch_routing: true,
        source: DispatchSource::Ipc,
            sender: MessageSender::User,
        model: None,
        reasoning_effort: None,
        worker_id: Some("permitwait".into()),
        plan: Some(PlanRef {
            plan_id: fixture.plan_id.clone(),
            step: 0,
        }),
        review_risk: None,
        read_back: false,
    };
    let routed = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        fixture.team.route_implementation_dispatch(
            &request,
            "Implement the requested routing behavior in src-tauri/src/mnemo2/team.rs and verify it with focused regression tests",
            &request.brief,
        ),
    )
    .await
    .expect("the permit wait is inside Laya's 3 s timeout")
    .expect("routing decision");
    assert_eq!(routed.tier.as_deref(), Some("routine"));
    assert_eq!(fixture.classifier.calls(), 0);
    assert!(matches!(
        routed.rows.as_slice(),
        [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
            skip: Some(reason),
            ..
        }] if reason == "offline"
    ));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn shadow_without_tiers_keeps_the_default_model() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
        true,
    )
    .await;
    fixture.team.set_catalog(
        vec![lead_model("scripted-model")],
        mnemo::headless::TiersDto::default(),
        Vec::new(),
    );
    let result = fixture.dispatch(None, None).await;
    assert!(result.success, "{}", result.output);
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.model, None);
    assert_eq!(worker.tier, None);
    assert_eq!(fixture.classifier.calls(), 0);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn team_status_omits_routing_when_none() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Off,
        None,
        false,
    )
    .await;
    assert!(fixture.dispatch(Some("routine"), None).await.success);
    let compact = team_status_answer(&fixture.team, json!({})).await;
    assert!(compact["result"][0].get("routing").is_none());
    let detailed = team_status_answer(&fixture.team, json!({"detail": true})).await;
    assert!(detailed["result"][0].get("routing").is_none());
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn auto_fallback_without_that_tier_folds_down() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Auto,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.39),
        true,
    )
    .await;
    fixture.team.set_catalog(
        vec![lead_model("scripted-model")],
        tiers_dto! {
            simple: vec!["test/scripted-model".into()],
            average: Vec::new(),
            difficult: vec!["test/scripted-model".into()],
        },
        Vec::new(),
    );
    let result = fixture.dispatch(None, None).await;
    assert!(result.success, "{}", result.output);
    assert!(result.output.contains("routine has no model; ran on trivial"));
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.model.as_deref(), Some("test/scripted-model"));
    assert_eq!(worker.tier.as_deref(), Some("trivial"));
    let routing = worker.routing.expect("routing");
    assert_eq!(routing.routed_by, "lead");
    assert_eq!(routing.lead_tier.as_deref(), Some("routine"));
    assert_eq!(routing.ran_tier.as_deref(), Some("trivial"));
    assert_eq!(fixture.classifier.calls(), 1);
    assert!(matches!(
        fixture.rows().as_slice(),
        [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
            skip: None,
            lead_tier: Some(lead_tier),
            ran_tier: Some(ran_tier),
            ..
        }] if lead_tier == "routine" && ran_tier == "trivial"
    ));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn racing_duplicate_dispatch_logs_one_route_row() {
    let fixture = routing_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
        std::time::Duration::from_millis(50),
    )
    .await;
    let (first, second) = tokio::join!(
        fixture.dispatch(Some("routine"), None),
        fixture.dispatch(Some("routine"), None)
    );
    assert!(first.success, "{}", first.output);
    assert!(second.success, "{}", second.output);
    // Only the provisioning dispatch classifies — in the background;
    // the idempotent reuse drops its deferred classification.
    wait_route_row(&fixture).await;
    assert_eq!(fixture.classifier.calls(), 1);
    assert_eq!(fixture.rows().len(), 1, "exactly one Route row is committed");
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn no_free_slot_writes_no_route_row() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    fixture
        .team
        .persistence
        .slots
        .store(0, Ordering::SeqCst);
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(!result.success);
    assert_eq!(result.output, "all 0 worker slots are busy");
    // The deferred classification is dropped: no worker was provisioned,
    // so nothing classifies and no row is written.
    assert_eq!(fixture.classifier.calls(), 0);
    assert!(!fixture.log_path().exists());
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn provisioning_failure_writes_no_route_row() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    let git = fixture._root.path().join(".git");
    let parked = fixture._root.path().join(".git-parked");
    std::fs::rename(&git, &parked).expect("park git metadata");
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(!result.success);
    assert!(result.output.contains("not a usable Git checkout"));
    // The deferred classification is dropped: provisioning failed, so
    // nothing classifies and no row is written.
    assert_eq!(fixture.classifier.calls(), 0);
    assert!(!fixture.log_path().exists());
    std::fs::rename(parked, git).expect("restore git metadata");
    fixture.team.shutdown().await;
}


#[test]
fn dispatch_routing_line_truth_table() {
    let routing = WorkerRouting {
        laya_tier: Some("high".into()),
        confidence: Some(0.71),
        cleared: true,
        lead_tier: Some("routine".into()),
        routed_by: "lead_override".into(),
        ran_tier: Some("routine".into()),
        nudged: None,
    };
    assert_eq!(
        dispatch_routing_line(RoutingMode::Shadow, Some(&routing), false).as_deref(),
        Some("Laya: high (0.71) — you chose routine; logged as an override.")
    );
    // The dispatch-time ran tier decides the override line (audit finding
    // M1): a reroute after dispatch never rewrites what this reports.
    let routing = WorkerRouting {
        ran_tier: Some("high".into()),
        ..routing
    };
    assert_eq!(
        dispatch_routing_line(RoutingMode::Shadow, Some(&routing), false).as_deref(),
        Some(
            "Laya: high (0.71) — you ran high (requested routine); logged as an override."
        )
    );
    let routing = WorkerRouting {
        laya_tier: Some("routine".into()),
        confidence: Some(0.62),
        lead_tier: Some("routine".into()),
        routed_by: "lead".into(),
        ..routing
    };
    assert_eq!(
        dispatch_routing_line(RoutingMode::Shadow, Some(&routing), false).as_deref(),
        Some("Laya would pick routine (0.62).")
    );
    assert_eq!(
        dispatch_routing_line(RoutingMode::Suggest, Some(&routing), false).as_deref(),
        Some("Laya: routine (0.62) — matches your tier.")
    );
    assert_eq!(dispatch_routing_line(RoutingMode::Off, Some(&routing), false), None);
    let routing = WorkerRouting {
        routed_by: "laya".into(),
        lead_tier: None,
        ..routing
    };
    assert_eq!(
        dispatch_routing_line(RoutingMode::Auto, Some(&routing), false).as_deref(),
        Some("Laya: routed to routine (0.62).")
    );
    let routing = WorkerRouting {
        confidence: Some(0.39),
        cleared: false,
        routed_by: "lead".into(),
        lead_tier: Some("routine".into()),
        ..routing
    };
    assert_eq!(
        dispatch_routing_line(RoutingMode::Auto, Some(&routing), false).as_deref(),
        Some("Laya: unsure (0.39).")
    );
    let routing = WorkerRouting {
        laya_tier: None,
        confidence: None,
        ..routing
    };
    assert_eq!(
        dispatch_routing_line(RoutingMode::Shadow, Some(&routing), false).as_deref(),
        Some("Laya: offline.")
    );
    // A deferred classification (plan c74b1987) is pending, not offline —
    // and Off never prints a routing line, pending or not.
    assert_eq!(
        dispatch_routing_line(RoutingMode::Shadow, Some(&routing), true).as_deref(),
        Some(
            "Laya: classifying in the background; the label will land on the routing record."
        )
    );
    assert_eq!(dispatch_routing_line(RoutingMode::Off, Some(&routing), true), None);
}

#[tokio::test]
async fn suggest_non_auto_without_tiers_uses_default_model() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Suggest,
        None,
        false,
    )
    .await;
    fixture.team.set_catalog(
        vec![lead_model("scripted-model")],
        mnemo::headless::TiersDto::default(),
        Vec::new(),
    );
    let result = fixture.dispatch(None, None).await;
    assert!(result.success, "{}", result.output);
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.model, None);
    assert_eq!(worker.tier, None);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn gated_answer_has_no_skip_reason() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Auto,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.39),
        true,
    )
    .await;
    assert!(fixture.dispatch(None, None).await.success);
    assert!(matches!(
        fixture.rows().as_slice(),
        [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
            skip: None,
            cleared: false,
            confidence,
            ..
        }] if (*confidence - 0.39).abs() < f64::EPSILON
    ));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn off_mode_schema_uses_the_ladder_without_auto() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    team.set_catalog(
        vec![lead_model("scripted-model")],
        tiers_dto! {
            simple: vec!["test/scripted-model".into()],
            average: vec!["test/scripted-model".into()],
            difficult: vec!["test/scripted-model".into()],
        },
        Vec::new(),
    );
    let tools = team.lead_host_tools();
    let dispatch = tools.iter().find(|tool| tool.name == "team_dispatch").expect("dispatch");
    let tier = &dispatch.parameters["properties"]["tier"];
    assert_eq!(
        tier["enum"],
        json!(["trivial", "routine", "medium", "high", "escalate"])
    );
    let description = tier["description"].as_str().expect("tier description");
    assert!(description.contains("trivial (Trivial)"));
    assert!(description.contains("routine (Routine)"));
    assert!(description.contains("medium (Medium)"));
    assert!(description.contains("no model; folds down to routine"));
    assert!(description.contains("high (High)"));
    assert!(description.contains("escalation only, never a first pick"));
    assert!(!description.contains("\nauto -"));
    assert_eq!(
        dispatch.parameters["properties"]["model"]["enum"],
        json!(["test/scripted-model"])
    );
    assert!(dispatch.parameters["required"]
        .as_array()
        .is_some_and(|required| required.contains(&json!("tier"))));
    team.shutdown().await;
}


#[tokio::test]
async fn ipc_dispatch_on_plan_logs_a_shadow_route_row() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    let (_, reused) = fixture
        .team
        .dispatch_on_plan(
            "Implement the IPC-dispatched step and run its regression tests".into(),
            Some("test/scripted-average".into()),
            None,
            Some("ipcworker".into()),
            None,
            false,
            &fixture.plan_id,
            1,
        )
        .await
        .expect("IPC dispatch");
    assert!(!reused);
    // The explicit model choice defers the classification: the label
    // and its Route row land in the background.
    let routing = wait_laya_label(&fixture.team, "ipcworker").await;
    assert_eq!(fixture.classifier.calls(), 1);
    assert_eq!(fixture.rows().len(), 1);
    assert_eq!(routing.laya_tier.as_deref(), Some("routine"));
    assert_eq!(routing.lead_tier.as_deref(), Some("routine"));
    assert_eq!(routing.routed_by, "lead");
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn dispatch_uses_every_ladder_tier_and_refuses_legacy_ids() {
    for (tier, model, ran_tier, fold_note) in [
        ("trivial", "test/scripted-simple", "trivial", None),
        ("routine", "test/scripted-average", "routine", None),
        (
            "medium",
            "test/scripted-average",
            "routine",
            Some("medium has no model; ran on routine"),
        ),
        ("high", "test/scripted-difficult", "high", None),
    ] {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            None,
            false,
        )
        .await;
        let result = fixture.dispatch(Some(tier), None).await;
        assert!(result.success, "tier {tier}: {}", result.output);
        if let Some(note) = fold_note {
            assert!(result.output.contains(note), "{}", result.output);
        }
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.model.as_deref(), Some(model), "tier {tier}");
        assert_eq!(worker.tier.as_deref(), Some(ran_tier), "tier {tier}");
        fixture.team.shutdown().await;
    }

    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Off,
        None,
        false,
    )
    .await;
    for old_id in ["simple", "average", "difficult"] {
        let result = fixture.dispatch(Some(old_id), None).await;
        assert!(!result.success, "legacy tier {old_id} was accepted");
        assert!(result.output.contains(old_id), "{}", result.output);
        assert!(
            result
                .output
                .contains("trivial, routine, medium, high, escalate"),
            "{}",
            result.output
        );
    }
    let result = fixture.dispatch(Some("escalate"), None).await;
    assert!(!result.success, "tier escalate was accepted as a first pick");
    assert!(
        result.output.contains("escalation only, never a first pick"),
        "{}",
        result.output
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn lead_dispatch_refuses_escalate_in_every_routing_mode() {
    for mode in [
        crate::mnemo2::dispatch_routing::RoutingMode::Off,
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        crate::mnemo2::dispatch_routing::RoutingMode::Suggest,
        crate::mnemo2::dispatch_routing::RoutingMode::Auto,
    ] {
        let fixture = routing_fixture(mode, None, false).await;
        let result = fixture.dispatch(Some("escalate"), None).await;
        assert!(
            !result.success,
            "routing mode {mode:?}: escalate was accepted as a first pick"
        );
        assert!(
            result.output.contains("escalation only, never a first pick"),
            "routing mode {mode:?}: {}",
            result.output
        );
        assert!(
            fixture.team.worker("routingworker").await.is_err(),
            "routing mode {mode:?}: the refused dispatch provisioned a worker"
        );
        fixture.team.shutdown().await;
    }
}

#[test]
fn legacy_team_tier_ids_convert_once_with_a_preserved_backup() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let mut legacy = worker(root.path(), "legacyworker1");
    legacy.tier = Some("simple".into());
    legacy.routing = Some(WorkerRouting {
        laya_tier: Some("average".into()),
        confidence: Some(0.9),
        cleared: true,
        lead_tier: Some("simple".into()),
        routed_by: "lead_override".into(),
        ran_tier: Some("difficult".into()),
        nudged: Some("average".into()),
    });
    legacy.reroutes = vec![DispatchRoutingRow::UserReroute {
        ts: 1,
        worker_id: legacy.id.clone(),
        plan_id: "plan0001".into(),
        step: 1,
        from_tier: "simple".into(),
        to_tier: "difficult".into(),
        from_model: None,
        to_model: None,
        status: "idle".into(),
        review_rounds: 0,
        fix_rounds: 0,
        nudged: false,
    }];
    let persisted = PersistedTeam {
        workers: vec![legacy],
        ..PersistedTeam::default()
    };
    let original = serde_json::to_vec_pretty(&persisted).expect("legacy JSON");
    let path = state.path().join(TEAM_STATE_FILE);
    std::fs::write(&path, &original).expect("write legacy team");
    let persistence = TeamPersistence::new(state.path());

    let converted = persistence
        .load()
        .expect("load legacy team")
        .expect("legacy team exists");
    let converted_worker = &converted.workers[0];
    assert_eq!(converted_worker.tier.as_deref(), Some("trivial"));
    let routing = converted_worker.routing.as_ref().expect("routing");
    assert_eq!(routing.laya_tier.as_deref(), Some("routine"));
    assert_eq!(routing.lead_tier.as_deref(), Some("trivial"));
    assert_eq!(routing.ran_tier.as_deref(), Some("high"));
    assert_eq!(routing.nudged.as_deref(), Some("routine"));
    assert!(matches!(
        &converted_worker.reroutes[0],
        DispatchRoutingRow::UserReroute { from_tier, to_tier, .. }
            if from_tier == "trivial" && to_tier == "high"
    ));
    let backup = state.path().join(TEAM_PRE_TIERS_BACKUP);
    assert_eq!(std::fs::read(&backup).expect("pre-tier backup"), original);

    // A second legacy load converts the live file but never replaces the
    // first backup's original bytes.
    std::fs::write(&path, &original).expect("write legacy team again");
    persistence.load().expect("second conversion").expect("team");
    assert_eq!(std::fs::read(&backup).expect("backup remains"), original);
}

#[tokio::test]
async fn audit_defaults_to_high_and_unreported_audits_switch_tiers() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Off,
        None,
        false,
    )
    .await;
    let team = &fixture.team;
    let mut target = worker(fixture._root.path(), "audittarget1");
    target.plan_id = Some(fixture.plan_id.clone());
    target.plan_step = Some(1);
    provision_agent_worktree(
        fixture._root.path().to_path_buf(),
        target.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision audit target");
    team.records.lock().await.push(target.clone());

    let (audit, reused) = team
        .audit_dispatch(&target.id, "auditdefault1", None, None, None)
        .await
        .expect("default-tier audit");
    assert!(!reused);
    assert_eq!(audit.tier.as_deref(), Some("high"));
    assert_eq!(audit.model.as_deref(), Some("test/scripted-difficult"));
    let immediate = worker_status_view(&audit, false);
    assert_eq!(immediate["tier"], json!("high"));
    assert_eq!(immediate["model"], json!("test/scripted-difficult"));

    let switched = team
        .change_model(
            &audit.id,
            Some("test/scripted-average".into()),
            None,
            ChangeSource::User,
        )
        .await
        .expect("unreported audit model switch");
    assert_eq!(switched.tier.as_deref(), Some("routine"));
    assert_eq!(switched.model.as_deref(), Some("test/scripted-average"));

    let resumed = team
        .handle_lead_host_tool(
            "team_resume",
            json!({"worker_id": audit.id, "tier": "high"}),
        )
        .await;
    assert!(resumed.success, "{}", resumed.output);
    let switched = team.worker(&audit.id).await.expect("switched audit");
    assert_eq!(switched.tier.as_deref(), Some("high"));
    assert_eq!(switched.model.as_deref(), Some("test/scripted-difficult"));
    assert!(!switched.report_delivered);
    assert!(switched.reroutes.len() >= 2, "audit switches stay in its ledger");
    assert!(fixture.rows().is_empty(), "audit switches are not training labels");
    team.shutdown().await;
}

#[tokio::test]
async fn tier_plus_cross_tier_model_logs_the_ran_tier() {
    for (requested, ran, laya_label, expected_effort) in [
        ("trivial", "high", mnemo::agent::route_question::LABEL_TRIVIAL, "high"),
        ("high", "trivial", mnemo::agent::route_question::LABEL_HARD, "low"),
    ] {
        let fixture = routing_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
            routing_answer(laya_label, 0.91),
            true,
            std::time::Duration::ZERO,
        )
        .await;
        let mut tiers = tiers_dto! {
            difficult: vec!["test/scripted-high".into()],
            average: vec!["test/scripted-routine".into()],
            simple: vec!["test/scripted-trivial".into()],
        };
        tiers.tiers[0].effort = Some("low".into());
        tiers.tiers[3].effort = Some("high".into());
        fixture.team.set_catalog(
            ["high", "routine", "trivial"]
                .into_iter()
                .map(|tier| LeadModel {
                    reasoning_efforts: vec!["low".into(), "high".into()],
                    ..lead_model(&format!("scripted-{tier}"))
                })
                .collect(),
            tiers,
            Vec::new(),
        );
        let model = format!("test/scripted-{ran}");
        let result = fixture.dispatch(Some(requested), Some(&model)).await;
        assert!(result.success, "{requested} -> {ran}: {}", result.output);
        // The explicit choice defers the classification: the dispatch
        // answers before the label lands.
        assert!(result.output.contains(
            "Laya: classifying in the background; the label will land on the routing record."
        ));
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some(ran));
        assert_eq!(worker.model.as_deref(), Some(model.as_str()));
        assert_eq!(worker.reasoning_effort.as_deref(), Some(expected_effort));
        let routing = wait_laya_label(&fixture.team, "routingworker").await;
        assert_eq!(routing.lead_tier.as_deref(), Some(requested));
        assert_eq!(routing.laya_tier.as_deref(), Some(requested));
        // `routed_by` resolves at dispatch time (plan c74b1987): the
        // override is corpus-only, the record keeps "lead".
        assert_eq!(routing.routed_by, "lead");
        let rows = eventually(|| async {
            let rows = fixture.rows();
            (rows.len() == 2).then_some(rows)
        })
        .await;
        assert!(matches!(
            &rows[0],
            crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
                lead_tier: Some(lead),
                ran_tier: Some(actual),
                ..
            } if lead == requested && actual == ran
        ));
        assert!(matches!(
            &rows[1],
            crate::mnemo2::dispatch_routing::DispatchRoutingRow::LeadOverride {
                lead_tier,
                requested_tier,
                ..
            } if lead_tier == ran && requested_tier.as_deref() == Some(requested)
        ));
        fixture.team.shutdown().await;
    }
}

#[tokio::test]
async fn auto_below_gate_with_a_different_fallback_reports_unsure() {
    let fixture = routing_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            fallback_tier: "high".into(),
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.39),
        true,
        std::time::Duration::ZERO,
    )
    .await;
    let result = fixture.dispatch(None, None).await;
    assert!(result.success, "{}", result.output);
    assert!(result.output.contains("Laya: unsure (0.39)."));
    assert!(!result.output.contains("routed to difficult"));
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.tier.as_deref(), Some("high"));
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn ipc_auto_id_dispatch_row_carries_the_real_worker_id() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        true,
    )
    .await;
    let (worker, reused) = fixture
        .team
        .dispatch_on_plan(
            "Implement the auto-id IPC step and verify its routing log".into(),
            Some("test/scripted-average".into()),
            None,
            None,
            None,
            false,
            &fixture.plan_id,
            1,
        )
        .await
        .expect("auto-id IPC dispatch");
    assert!(!reused);
    // The explicit model choice defers the classification: the Route
    // row lands in the background, stamped with the real worker id.
    let rows = eventually(|| async {
        let rows = fixture.rows();
        (rows.len() == 1).then_some(rows)
    })
    .await;
    assert_eq!(fixture.classifier.calls(), 1);
    assert!(matches!(
        &rows[0],
        crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route { worker_id, .. }
            if worker_id == &worker.id
    ));
    assert!(!worker.id.is_empty());


    fixture.team.shutdown().await;
}


#[tokio::test]
async fn ipc_shadow_dispatch_without_model_classifies_and_uses_the_default() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.71),
        true,
    )
    .await;
    let (worker, reused) = fixture
        .team
        .dispatch_on_plan(
            "Implement the IPC default-model step and verify its routing metadata".into(),
            None,
            None,
            Some("ipcdefault".into()),
            None,
            false,
            &fixture.plan_id,
            1,
        )
        .await
        .expect("IPC default-model dispatch");
    assert!(!reused);
    assert_eq!(worker.model, None);
    assert_eq!(worker.tier, None);
    assert_eq!(fixture.classifier.calls(), 1);
    assert_eq!(fixture.rows().len(), 1);
    let routing = worker.routing.expect("routing");
    assert_eq!(routing.laya_tier.as_deref(), Some("high"));
    assert_eq!(routing.routed_by, "lead");

    let lead_tool = fixture.dispatch(None, None).await;
    assert!(!lead_tool.success);
    assert!(lead_tool.output.contains("choose a `tier` for this worker"));
    fixture.team.shutdown().await;
}

#[test]
fn route_fix_prompt_contains_every_open_finding_detail() {
    let root = tempfile::tempdir().expect("workspace");
    let mut record = worker(root.path(), "fixprompt001");
    let routed = open_finding("finding1");
    let mut other = open_finding("finding2");
    other.severity = "medium".into();
    other.title = "the second unchecked path".into();
    other.detail = "EVERY OTHER OPEN FINDING DETAIL".into();
    other.file = "src/other.rs".into();
    record.findings = vec![routed.clone(), other];
    let mut closed = open_finding("finding3");
    closed.status = "fixed".into();
    closed.detail = "CLOSED DETAIL MUST NOT BE SENT".into();
    record.findings.push(closed);
    let brief = route_fix_brief(&record, &routed);
    assert!(brief.contains(&routed.detail), "{brief}");
    assert!(brief.contains("EVERY OTHER OPEN FINDING DETAIL"), "{brief}");
    assert!(brief.contains("src/other.rs"), "{brief}");
    assert!(!brief.contains("CLOSED DETAIL MUST NOT BE SENT"), "{brief}");
}

#[tokio::test]
async fn failed_downshift_restores_prior_tier_and_logs_both_outcomes() {
    let fixture = review_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        "downshift001",
    )
    .await;
    let routed = open_finding("finding1");
    fixture
        .team
        .review(&fixture.record.id, "first".into(), vec![routed.clone()], evidence())
        .await
        .expect("first review");
    let down = fixture
        .team
        .route_fix_with_tier(&fixture.record.id, "finding1", Some("routine"))
        .await
        .expect("explicit downshift is allowed even for a high finding");
    assert_eq!(down.tier.as_deref(), Some("routine"));
    assert_eq!(down.model.as_deref(), Some("test/scripted-average"));
    fixture.team.stop_inner(&fixture.record.id).await.expect("stop fixer");
    let restored = fixture
        .team
        .review(&fixture.record.id, "still open".into(), vec![routed.clone()], evidence())
        .await
        .expect("failed downshift review");
    assert_eq!(restored.tier.as_deref(), Some("high"));
    assert_eq!(restored.model.as_deref(), Some("test/scripted-difficult"));
    let raw = std::fs::read_to_string(fixture.state.path().join("dispatch_routing.jsonl"))
        .expect("routing log");
    assert!(raw.lines().any(|line| {
        serde_json::from_str::<Value>(line).is_ok_and(|row| {
            row["source"] == "fix_downshift" && row["finding_closed"] == false
        })
    }), "{raw}");

    fixture
        .team
        .route_fix_with_tier(&fixture.record.id, "finding1", Some("routine"))
        .await
        .expect("second deliberate downshift");
    fixture.team.stop_inner(&fixture.record.id).await.expect("stop second fixer");
    let mut closed = routed;
    closed.status = "fixed".into();
    closed.evidence = Some("fixed and checked".into());
    let stayed = fixture
        .team
        .review(&fixture.record.id, "closed".into(), vec![closed], evidence())
        .await
        .expect("closed downshift review");
    assert_eq!(stayed.tier.as_deref(), Some("routine"));
    let raw = std::fs::read_to_string(fixture.state.path().join("dispatch_routing.jsonl"))
        .expect("routing log");
    assert!(raw.lines().any(|line| {
        serde_json::from_str::<Value>(line).is_ok_and(|row| {
            row["source"] == "fix_downshift" && row["finding_closed"] == true
        })
    }), "{raw}");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn auto_fix_classification_never_lowers_a_high_severity_finding() {
    let mut fixture = review_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Auto,
        "protected001",
    )
    .await;
    let classifier = std::sync::Arc::new(StubDispatchClassifier::slow(
        routing_answer(mnemo::agent::route_question::LABEL_TRIVIAL, 0.95),
        std::time::Duration::ZERO,
    ));
    fixture.team.classifier = Some(std::sync::Arc::new(std::sync::RwLock::new(Some(
        classifier.clone(),
    ))));
    fixture
        .team
        .review(
            &fixture.record.id,
            "first".into(),
            vec![open_finding("finding1")],
            evidence(),
        )
        .await
        .expect("first review");
    let unchanged = fixture
        .team
        .route_fix_with_tier(&fixture.record.id, "finding1", Some("auto"))
        .await
        .expect("classified but protected fix");
    assert_eq!(unchanged.tier.as_deref(), Some("high"));
    assert_eq!(unchanged.model.as_deref(), Some("test/scripted-difficult"));
    assert_eq!(classifier.calls(), 1);
    assert!(fixture.rows().iter().any(|row| matches!(
        row,
        DispatchRoutingRow::Route { skip, .. }
            if skip.as_deref() == Some("fix_downshift_protected")
    )));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn high_audit_finding_after_fix_nudges_to_escalate() {
    let fixture = review_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        "auditnudge001",
    )
    .await;
    fixture
        .team
        .review(
            &fixture.record.id,
            "first".into(),
            vec![open_finding("finding1")],
            evidence(),
        )
        .await
        .expect("first review");
    fixture
        .team
        .route_fix(&fixture.record.id, "finding1")
        .await
        .expect("route fix");
    fixture.team.stop_inner(&fixture.record.id).await.expect("stop fixer");
    let tip = fixture.team.worker_tip(&fixture.record).await.expect("tip");
    let audit = audit_worker(WorkerStatus::Completed, &fixture.record.id, &tip);
    fixture.team.records.lock().await.push(audit);
    fixture.team.persist().await.expect("save audit");
    let mut audit_evidence = evidence();
    audit_evidence.independent_reviewer_id = Some("auditor0001".into());
    audit_evidence.audit_adjudication = Some("accepted the high finding".into());
    let reviewed = fixture
        .team
        .review(
            &fixture.record.id,
            "audit still open".into(),
            vec![open_finding("finding1")],
            audit_evidence,
        )
        .await
        .expect("audited review");
    assert_eq!(
        reviewed.routing.as_ref().and_then(|routing| routing.nudged.as_deref()),
        Some("escalate")
    );
    assert!(fixture.rows().iter().any(|row| matches!(
        row,
        DispatchRoutingRow::Nudge { to_tier, .. } if to_tier == "escalate"
    )));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn auto_mode_switches_an_idle_nudged_worker_and_notifies_the_lead() {
    let (fixture, mut notices) = nudge_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.8),
        std::time::Duration::ZERO,
        vec![vec![
            mnemo::provider::LlmEvent::TextDelta { text: "done".into() },
            mnemo::provider::LlmEvent::Finish {
                reason: mnemo::provider::FinishReason::Stop,
            },
        ]],
    )
    .await;
    let dispatched = fixture.dispatch(Some("routine"), None).await;
    assert!(dispatched.success, "{}", dispatched.output);
    wait_worker_settled(&fixture.team, "routingworker").await;
    fixture
        .team
        .update_worker("routingworker", |worker| {
            if let Some(routing) = worker.routing.as_mut() {
                routing.nudged = Some("high".into());
            }
        })
        .await;
    fixture.team.persist().await.expect("save pending nudge");
    // Auto mode applies a pending nudge on the first idle event, so the pump
    // may claim it while the ledger save yields; either pass performs the same
    // switch, so assert the outcome rather than which caller ran it.
    let _ = fixture
        .team
        .auto_escalate_worker("routingworker")
        .await
        .expect("auto escalation");
    let switched = eventually(|| async {
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        (worker.model.as_deref() == Some("test/scripted-difficult")).then_some(worker)
    })
    .await;
    assert_eq!(switched.model.as_deref(), Some("test/scripted-difficult"));
    assert_eq!(switched.tier.as_deref(), Some("high"));
    assert!(switched.routing.expect("routing").nudged.is_none());
    let _ = eventually(|| async {
        let raw = std::fs::read_to_string(fixture.log_path()).expect("routing log");
        raw.lines()
            .any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|row| {
                    row["event"] == "lead_reroute" && row["source"] == "escalation"
                })
            })
            .then_some(raw)
    })
    .await;
    let mut notice = None;
    for _ in 0..800 {
        while let Ok(signal) = notices.try_recv() {
            if let BoardSignal::Notice { key, text } = signal {
                if key == "escalation:auto:routingworker" {
                    notice = Some(text);
                }
            }
        }
        if notice.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let notice = notice.expect("auto escalation notice");
    assert!(notice.contains("session and transcript were kept"), "{notice}");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn auto_strike_streak_escalates_when_the_worker_becomes_idle() {
    let responses = (1..=3)
        .map(|attempt| {
            tool_call_batch(
                &format!("auto-call-{attempt}"),
                "not_a_real_tool",
                &format!("{{\"attempt\":{attempt}}}"),
            )
        })
        .chain([vec![
            mnemo::provider::LlmEvent::TextDelta { text: "done".into() },
            mnemo::provider::LlmEvent::Finish {
                reason: mnemo::provider::FinishReason::Stop,
            },
        ]])
        .collect::<Vec<_>>();
    let (fixture, _notices) = nudge_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.8),
        std::time::Duration::ZERO,
        responses,
    )
    .await;
    let dispatched = fixture.dispatch(Some("routine"), None).await;
    assert!(dispatched.success, "{}", dispatched.output);
    let switched = eventually(|| async {
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        (worker.model.as_deref() == Some("test/scripted-difficult")).then_some(worker)
    })
    .await;
    assert_eq!(switched.tier.as_deref(), Some("high"));
    assert!(switched.routing.expect("routing").nudged.is_none());
    // The row is appended after the ledger save, so poll for it: the
    // in-memory switch can be visible before the file write lands.
    eventually(|| async {
        let raw = std::fs::read_to_string(fixture.log_path()).ok()?;
        raw.lines()
            .any(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|row| {
                    row["source"] == "escalation" && row["nudged"] == true
                })
            })
            .then_some(())
    })
    .await;
    fixture.team.shutdown().await;
}

/// The Ollama Cloud glm weekly limit as the provider streams it: a 429 whose
/// body says the account's usage is spent (plan e5d93df3 decision 8).
const GLM_WEEKLY_LIMIT: &str = "stream request: HTTP 429 from https://ollama.com/v1/chat/completions — {\"error\":\"you (x) have reached your weekly usage limit, add usage credits\"}";

/// The scripted turn that fails a worker on the glm weekly limit: the stream
/// errors before any output, so the session fails the turn at once (a 429
/// with no alternate endpoint is never retried).
fn glm_weekly_limit_turn() -> Vec<mnemo::provider::LlmEvent> {
    vec![mnemo::provider::LlmEvent::Error {
        error: GLM_WEEKLY_LIMIT.to_string(),
    }]
}

/// `Mnemo marked <spec> unavailable until <HH:MM>; ...`, with the local time
/// read from the team's own mark, formatted independently of the code under
/// test. Also checks the mark lasts six hours.
fn usage_limit_marked_sentence(team: &TeamRuntime, spec: &str, tail: &str) -> String {
    let now = unix_ms();
    let until = team
        .usage_limits
        .until(spec, now)
        .unwrap_or_else(|| panic!("{spec} is marked unavailable"));
    let six_hours = 6 * 60 * 60 * 1000;
    assert!(
        until > now + six_hours - 120_000 && until <= now + six_hours,
        "the mark lasts six hours: until {until}, now {now}"
    );
    let local = chrono::DateTime::from_timestamp_millis(until as i64)
        .expect("a valid instant")
        .with_timezone(&chrono::Local)
        .format("%H:%M");
    format!("Mnemo marked {spec} unavailable until {local}; {tail}")
}

#[tokio::test]
async fn a_usage_limit_marks_the_model_and_folds_the_tier() {
    // Shadow mode: Mnemo marks the model, but only auto mode resumes.
    let (fixture, mut notices) = nudge_fixture(vec![glm_weekly_limit_turn()]).await;
    let (tier, model) = fixture.team.resolve_tier_choice("high").expect("high resolves");
    assert_eq!(
        (tier.as_str(), model.spec.as_str()),
        ("high", "test/scripted-difficult")
    );
    let dispatched = fixture.dispatch(Some("high"), None).await;
    assert!(dispatched.success, "{}", dispatched.output);
    let failed = eventually(|| async {
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        (worker.status == WorkerStatus::Failed).then_some(worker)
    })
    .await;
    let error = failed.error.clone().expect("the failure is recorded");
    assert!(error.contains("weekly usage limit"), "{error}");
    // The next dispatch on high folds past the limited model.
    let (tier, model) = fixture.team.resolve_tier_choice("high").expect("high still resolves");
    assert_eq!(
        (tier.as_str(), model.spec.as_str()),
        ("routine", "test/scripted-average")
    );
    let guidance = fixture.team.tier_guidance().expect("tier guidance");
    assert!(
        guidance.contains("high (") && guidance.contains("no model; folds down to routine"),
        "{guidance}"
    );
    // The failure notice says what Mnemo marked and ends with the call.
    let notice = fixture
        .team
        .usage_limit_notice(&failed, &error)
        .expect("a usage-limit failure notice");
    let marked = usage_limit_marked_sentence(
        &fixture.team,
        "test/scripted-difficult",
        "the high tier now runs on test/scripted-average.",
    );
    assert_eq!(
        notice,
        format!(
            "{marked}\nMove it there, then team_message it to continue: team_resume worker_id=routingworker tier=high"
        )
    );
    // Any other failure keeps the generic lines.
    assert!(fixture
        .team
        .usage_limit_notice(&failed, "provider error: HTTP 500 from gateway")
        .is_none());
    // Outside auto mode nothing resumes the worker.
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Failed);
    assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
    while let Ok(signal) = notices.try_recv() {
        if let BoardSignal::Notice { key, text } = signal {
            assert!(!key.starts_with("usage-limit:"), "no resume notice: {text}");
        }
    }
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn auto_mode_resumes_a_usage_limited_worker_on_the_fold_target() {
    let (fixture, mut notices) = nudge_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.8),
        std::time::Duration::ZERO,
        vec![glm_weekly_limit_turn()],
    )
    .await;
    let dispatched = fixture.dispatch(Some("high"), None).await;
    assert!(dispatched.success, "{}", dispatched.output);
    let message = "Your previous model test/scripted-difficult hit its usage limit; you are now on test/scripted-average. Run git status and git diff --stat to see where you were, then continue your task.";
    let resumed = eventually(|| async {
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        worker
            .inbox
            .iter()
            .any(|entry| entry.sender == MessageSender::Mnemo && entry.text == message)
            .then_some(worker)
    })
    .await;
    assert_eq!(resumed.model.as_deref(), Some("test/scripted-average"));
    assert_eq!(resumed.tier.as_deref(), Some("routine"));
    assert_ne!(resumed.status, WorkerStatus::Failed);
    assert!(
        !resumed.transcript.messages.is_empty(),
        "the failed turn's transcript was kept"
    );
    assert_eq!(
        resumed.models_used,
        vec![
            "test/scripted-difficult".to_string(),
            "test/scripted-average".to_string()
        ]
    );
    // The lead hears what Mnemo marked and that it resumed the worker.
    let marked = usage_limit_marked_sentence(
        &fixture.team,
        "test/scripted-difficult",
        "the high tier now runs on test/scripted-average.",
    );
    let mut notice = None;
    for _ in 0..800 {
        while let Ok(signal) = notices.try_recv() {
            if let BoardSignal::Notice { key, text } = signal {
                if key.starts_with("usage-limit:routingworker:") {
                    notice = Some(text);
                }
            }
        }
        if notice.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        notice.expect("the usage-limit notice"),
        format!("{marked} Mnemo resumed routingworker on test/scripted-average with its transcript.")
    );
    // Outside auto mode the same failure's notice ends with the resume call
    // instead.
    crate::mnemo2::dispatch_routing::save_routing_settings(
        fixture._config.path(),
        &crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
    )
    .expect("save shadow mode");
    fixture.team.reload_routing_settings();
    let mut failed = resumed.clone();
    failed.status = WorkerStatus::Failed;
    failed.model = Some("test/scripted-difficult".into());
    failed.tier = Some("high".into());
    let notice = fixture
        .team
        .usage_limit_notice(&failed, &format!("provider error: {GLM_WEEKLY_LIMIT}"))
        .expect("a usage-limit failure notice");
    assert!(
        notice.ends_with("team_resume worker_id=routingworker tier=high"),
        "{notice}"
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn unavailable_models_return_after_their_window() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        None,
        false,
    )
    .await;
    fixture
        .team
        .usage_limits
        .mark_model_unavailable("test/scripted-difficult", unix_ms() + 60_000);
    let (tier, model) = fixture.team.resolve_tier_choice("high").expect("high folds");
    assert_eq!(
        (tier.as_str(), model.spec.as_str()),
        ("routine", "test/scripted-average")
    );
    // A window that has passed leaves the model available again.
    fixture
        .team
        .usage_limits
        .mark_model_unavailable("test/scripted-difficult", unix_ms().saturating_sub(1));
    let (tier, model) = fixture.team.resolve_tier_choice("high").expect("high resolves");
    assert_eq!(
        (tier.as_str(), model.spec.as_str()),
        ("high", "test/scripted-difficult")
    );
    assert!(fixture
        .team
        .current_models()
        .iter()
        .any(|model| model.spec == "test/scripted-difficult"));
    fixture.team.shutdown().await;
}

/// The local `HH:MM` of an epoch-milliseconds instant, formatted
/// independently of the code under test.
fn local_hh_mm_for_test(epoch_ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(epoch_ms as i64)
        .expect("a valid instant")
        .with_timezone(&chrono::Local)
        .format("%H:%M")
        .to_string()
}

#[tokio::test]
async fn auto_escalation_skips_an_unavailable_model() {
    let responses = (1..=3)
        .map(|attempt| {
            tool_call_batch(
                &format!("limited-call-{attempt}"),
                "not_a_real_tool",
                &format!("{{\"attempt\":{attempt}}}"),
            )
        })
        .chain([vec![
            mnemo::provider::LlmEvent::TextDelta { text: "done".into() },
            mnemo::provider::LlmEvent::Finish {
                reason: mnemo::provider::FinishReason::Stop,
            },
        ]])
        .collect::<Vec<_>>();
    let (fixture, _notices) = nudge_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.8),
        std::time::Duration::ZERO,
        responses,
    )
    .await;
    // High's only model is out of its usage limit.
    fixture
        .team
        .usage_limits
        .mark_model_unavailable("test/scripted-difficult", unix_ms() + 600_000);
    let dispatched = fixture.dispatch(Some("routine"), None).await;
    assert!(dispatched.success, "{}", dispatched.output);
    eventually(|| async {
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        (worker.status == WorkerStatus::Completed).then_some(())
    })
    .await;
    // The strike nudge offers no tier whose model is out: with medium empty
    // and high limited, nothing above routine is a candidate.
    assert!(
        !fixture.team.direct_nudge_tiers(Some("test/scripted-average")).high,
        "high is no nudge candidate while its model is out"
    );
    assert!(
        fixture
            .rows()
            .iter()
            .all(|row| !matches!(row, DispatchRoutingRow::Nudge { .. })),
        "the strikes nudged nobody onto the limited model: {:?}",
        fixture.rows()
    );
    // Settle any escalation still owed, then check the worker stayed put.
    let _ = fixture.team.auto_escalate_worker("routingworker").await;
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.model.as_deref(), Some("test/scripted-average"));
    assert!(worker.routing.as_ref().expect("routing").nudged.is_none());
    // A nudge already pending for high folds past the limited model instead
    // of switching onto it.
    fixture
        .team
        .update_worker("routingworker", |worker| {
            if let Some(routing) = worker.routing.as_mut() {
                routing.nudged = Some("high".into());
            }
        })
        .await;
    let _ = fixture
        .team
        .auto_escalate_worker("routingworker")
        .await
        .expect("auto escalation");
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_ne!(worker.model.as_deref(), Some("test/scripted-difficult"));
    assert_eq!(worker.model.as_deref(), Some("test/scripted-average"));
    fixture.team.shutdown().await;
}

/// The worker a usage-limited failure left Failed (shadow mode, so nothing
/// resumed it), with its failed generation.
async fn usage_limited_failed_worker() -> (RoutingFixture, broadcast::Receiver<BoardSignal>, u64) {
    let (fixture, notices) = nudge_fixture(vec![glm_weekly_limit_turn()]).await;
    let dispatched = fixture.dispatch(Some("high"), None).await;
    assert!(dispatched.success, "{}", dispatched.output);
    let failed = eventually(|| async {
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        (worker.status == WorkerStatus::Failed).then_some(worker)
    })
    .await;
    let generation = failed.generation;
    (fixture, notices, generation)
}

/// No usage-limit resume reached the worker: no Mnemo message, no notice.
fn assert_no_usage_limit_resume(
    worker: &WorkerRecord,
    notices: &mut broadcast::Receiver<BoardSignal>,
) {
    assert!(
        worker
            .inbox
            .iter()
            .all(|entry| entry.sender != MessageSender::Mnemo),
        "Mnemo never told the worker it moved: {:?}",
        worker.inbox
    );
    while let Ok(signal) = notices.try_recv() {
        if let BoardSignal::Notice { key, text } = signal {
            assert!(!key.starts_with("usage-limit:"), "no resume notice: {text}");
        }
    }
}

#[tokio::test]
async fn auto_resume_yields_to_a_lead_resume_or_stop() {
    let (fixture, mut notices, generation) = usage_limited_failed_worker().await;
    // The lead's stop first: the automatic resume for the failed generation
    // then finds a worker that left that generation's Failed state and leaves
    // it alone. The stale-generation check is the invariant, so ordering the
    // two calls needs no spawned race against a held merge lock.
    fixture
        .team
        .stop_inner("routingworker")
        .await
        .expect("the lead stops the worker");
    fixture
        .team
        .resume_usage_limited("routingworker", generation, "test/scripted-difficult")
        .await;
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Stopped);
    assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
    assert_no_usage_limit_resume(&worker, &mut notices);
    // Failed again at the same generation, the lead's own resume moves the
    // worker to a new generation first; the stale automatic resume then does
    // nothing.
    fixture
        .team
        .update_worker("routingworker", |worker| worker.status = WorkerStatus::Failed)
        .await;
    let led = fixture
        .team
        .resume_on_tier_locked(
            "routingworker",
            Some("routine"),
            Some("test/scripted-average".into()),
            None,
            ChangeSource::Lead,
        )
        .await
        .expect("the lead resumes the worker");
    fixture
        .team
        .resume_usage_limited("routingworker", generation, "test/scripted-difficult")
        .await;
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_ne!(led.generation, generation);
    assert_eq!(worker.generation, led.generation, "no second resume followed");
    assert_no_usage_limit_resume(&worker, &mut notices);
    // Failed once more, now at the lead's generation: the stale automatic
    // resume still carries the old generation, so the generation check alone
    // (not the worker's status) must make it lose.
    fixture
        .team
        .update_worker("routingworker", |worker| worker.status = WorkerStatus::Failed)
        .await;
    fixture
        .team
        .resume_usage_limited("routingworker", generation, "test/scripted-difficult")
        .await;
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Failed, "the stale resume did nothing");
    assert_eq!(worker.generation, led.generation);
    assert_no_usage_limit_resume(&worker, &mut notices);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn auto_resume_does_nothing_after_shutdown() {
    let (fixture, mut notices, generation) = usage_limited_failed_worker().await;
    fixture.team.shutdown().await;
    // The detached task acting late finds Mnemo closed.
    fixture
        .team
        .resume_usage_limited("routingworker", generation, "test/scripted-difficult")
        .await;
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Failed);
    assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
    assert_eq!(worker.generation, generation);
    assert_no_usage_limit_resume(&worker, &mut notices);
    // And the resume path itself refuses while closing.
    let refused = fixture
        .team
        .resume("routingworker")
        .await
        .expect_err("no resume after shutdown");
    assert!(refused.contains("closing"), "{refused}");
}

// The current-thread runtime is load-bearing: the spawned resume runs only
// while this test awaits, and runs on to its next pending lock each time.
#[tokio::test(flavor = "current_thread")]
async fn resume_refuses_an_idle_live_worker_once_closing() {
    // A failed worker whose session is still alive and idle: the resume fast
    // path recovers it in place.
    let (fixture, _notices, _generation) = usage_limited_failed_worker().await;
    // The fixture saw Failed in memory, but the pump marks the record before
    // its save lands (that write runs on the blocking pool). Persisting here
    // waits out every earlier save under the save lock and writes the
    // failed record itself, so the ledger on disk reads Failed from now on.
    fixture.team.persist().await.expect("persist the failed worker");
    let persisted_status = || {
        TeamPersistence::new(fixture.state.path())
            .load()
            .expect("load the ledger")
            .expect("a saved ledger")
            .workers
            .into_iter()
            .find(|worker| worker.id == "routingworker")
            .map(|worker| (worker.status, worker.error.is_some()))
            .expect("the saved worker")
    };
    let before = persisted_status();
    assert_eq!(before, (WorkerStatus::Failed, true));
    // Shutdown marks the runtime closed while the resume is past its entry
    // check and waits on the live map.
    let live = fixture.team.live.lock().await;
    assert!(live.contains_key("routingworker"), "the session is still live");
    assert!(
        fixture.team.merge_lock.try_lock().is_ok(),
        "nothing else holds the merge lock"
    );
    let resume = tokio::spawn({
        let team = fixture.team.clone();
        async move { team.resume("routingworker").await }
    });
    // Wait until the resume holds the merge lock: its first step.
    while fixture.team.merge_lock.try_lock().is_ok() {
        assert!(!resume.is_finished(), "the resume ended before its entry check");
        tokio::task::yield_now().await;
    }
    // Between the merge lock and the live map the resume awaits only the
    // records lock (reading the worker). That lock is fair: once this test
    // gets it, the resume has read the record, passed the closed check while
    // Mnemo was still open, and parked on the live map this test holds.
    drop(fixture.team.records.lock().await);
    assert!(!resume.is_finished(), "the resume waits on the live map");
    fixture.team.persistence.closed.store(true, Ordering::SeqCst);
    drop(live);
    let refused = resume
        .await
        .expect("the resume task")
        .expect_err("no resume once closing");
    assert_eq!(refused, "Mnemo2 is closing; the worker cannot be resumed now");
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Failed);
    assert_eq!(persisted_status(), before);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn naming_an_unavailable_model_says_why() {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
        None,
        false,
    )
    .await;
    fixture
        .team
        .usage_limits
        .mark_model_unavailable("test/scripted-difficult", unix_ms() + 600_000);
    let until = fixture
        .team
        .usage_limits
        .until("test/scripted-difficult", unix_ms())
        .expect("marked");
    let expected = format!(
        "'test/scripted-difficult' is unavailable until {} after a usage limit; choose another model or dispatch by tier.",
        local_hh_mm_for_test(until)
    );
    assert_eq!(
        fixture
            .team
            .lead_model_choice(None, Some("test/scripted-difficult".into())),
        Err(expected.clone())
    );
    assert_eq!(
        fixture
            .team
            .lead_model_choice(Some("high"), Some("test/scripted-difficult".into())),
        Err(expected.clone())
    );
    assert_eq!(
        fixture
            .team
            .validate_model(&Some("test/scripted-difficult".into()), &None),
        Err(expected.clone())
    );
    let dispatched = fixture.dispatch(None, Some("test/scripted-difficult")).await;
    assert!(!dispatched.success);
    assert!(dispatched.output.contains(&expected), "{}", dispatched.output);
    // Another model is still refused for what it is.
    let unknown = fixture
        .team
        .validate_model(&Some("test/not-configured".into()), &None)
        .expect_err("an unknown model");
    assert!(unknown.contains("is not a configured model"), "{unknown}");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn worker_host_tools_offer_plan_read() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let tools = team.worker_host_tools();
    let plan_read = tools
        .iter()
        .find(|tool| tool.name == "plan_read")
        .expect("plan_read is offered");
    assert!(matches!(plan_read.safety, SafetyLevel::AutoRun));
    assert_eq!(plan_read.timeout_ms, Some(10_000));
    assert_eq!(
        plan_read.parameters["properties"]["capability"]["type"],
        "string"
    );
    assert!(plan_read.parameters.get("required").is_none());
    team.shutdown().await;
}

/// A tagged notice describes one turn of one worker: a notice whose worker
/// moved on, or no longer exists, is dropped at delivery. An untagged
/// notice (a report, a plan change) always stays.
#[tokio::test]
async fn current_notices_drop_a_moved_on_worker() {
    use crate::mnemo2::notice_tag::{NoticeState, TurnTag};
    use crate::mnemo2::runtime::TEAM_NOTICE_PREFIX;

    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut completed = worker(root.path(), "00000001000000000001");
    completed.status = WorkerStatus::Completed;
    completed.turns = 2;
    let mut working = worker(root.path(), "00000001000000000002");
    working.status = WorkerStatus::Working;
    let team = open_test_team(
        root.path(),
        state.path(),
        vec![completed.clone(), working.clone()],
    )
    .await;

    let tagged = |worker: &WorkerRecord, state| {
        format!(
            "{TEAM_NOTICE_PREFIX} worker_id={}{}\nthe detail",
            worker.id,
            TurnTag::of(worker, 1, state).suffix()
        )
    };
    let current_finished = tagged(&completed, NoticeState::Finished);
    let stale_finished = tagged(&working, NoticeState::Finished);
    let unknown = tagged(
        &worker(root.path(), "00000001000000000009"),
        NoticeState::Finished,
    );
    let untagged = format!("{TEAM_NOTICE_PREFIX}\nplan changed");
    let plain = "worker alpha finished its turn".to_string();

    let kept = team
        .current_notices(vec![
            current_finished.clone(),
            stale_finished,
            unknown,
            untagged.clone(),
            plain.clone(),
        ])
        .await;
    assert_eq!(kept, vec![current_finished, untagged, plain]);
    team.shutdown().await;
}

/// A stale notice drained from the queue must not end the wait: the lead
/// keeps waiting for a notice that still describes its worker.
#[tokio::test]
async fn waiting_skips_stale_notices() {
    use crate::mnemo2::notice_tag::{NoticeState, TurnTag};
    use crate::mnemo2::runtime::TEAM_NOTICE_PREFIX;

    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut working = worker(root.path(), "00000001000000000002");
    working.status = WorkerStatus::Working;
    let team = open_test_team(root.path(), state.path(), vec![working.clone()]).await;
    assert!(team.attach_external_lead(), "the external lead attaches");
    let stale = format!(
        "{TEAM_NOTICE_PREFIX} worker_id={}{}\nstale detail",
        working.id,
        TurnTag::of(&working, 1, NoticeState::Finished).suffix()
    );
    assert!(team.push_external_notice(stale), "the notice is queued");

    let outcome = team.wait_external(std::time::Duration::from_millis(150)).await;
    assert_eq!(outcome.status, ExternalWaitStatus::Timeout, "{outcome:?}");
    assert!(outcome.notices.is_empty(), "{:?}", outcome.notices);
    team.shutdown().await;
}


#[tokio::test]
async fn plan_read_returns_the_current_plan() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(root.path());
    let plans_dir = root.path().join(".coding/plans");
    let board = PlanBoard::new(&plans_dir, root.path().join(".coding/reviews"));
    let plan = board
        .create(mnemo::app::plan_board::PlanDraft {
            title: "Plan reading".into(),
            goal: "Let a worker re-read its plan".into(),
            context: "A worker re-reads src-tauri/src/mnemo2/team.rs after dispatch and verifies with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team.".into(),
            steps: vec![
                "Implement plan_read in src-tauri/src/mnemo2/team.rs and verify with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team".into(),
                "Handle notices in src-tauri/src/mnemo2/team.rs and verify with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team".into(),
            ],
            ..Default::default()
        })
        .expect("create plan");
    board
        .update(
            &plan.id,
            mnemo::app::plan_board::PlanEdit {
                decision: Some("Use the shared capability reader".into()),
                ..Default::default()
            },
        )
        .expect("record the decision");
    let board = Arc::new(board);
    let messages = Arc::new(Mutex::new(Vec::new()));
    let stamp = Some((plan.id.clone(), 1usize));
    let result = worker_host_tool_result(
        &messages,
        "planreader",
        "plan_read",
        &json!({}),
        Some(&board),
        stamp.as_ref(),
    )
    .await;
    assert!(result.success, "{}", result.output);
    assert!(
        result.output.contains("Use the shared capability reader"),
        "{}",
        result.output
    );
    assert!(
        result.output.contains("Re-read this plan at any time"),
        "{}",
        result.output
    );
    assert!(result.output.contains("## Your step (2)"), "{}", result.output);

    let no_plan = worker_host_tool_result(
        &messages,
        "planreader",
        "plan_read",
        &json!({}),
        Some(&board),
        None,
    )
    .await;
    assert!(!no_plan.success);
    assert!(no_plan.output.contains("no plan"), "{}", no_plan.output);
}

#[tokio::test]
async fn plan_read_reads_a_capability_spec() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(root.path());
    let spec_dir = root
        .path()
        .join(".coding/openspec/specs/tier-ladder");
    std::fs::create_dir_all(&spec_dir).expect("spec dir");
    std::fs::write(spec_dir.join("spec.md"), "# Tier ladder\n").expect("spec file");
    let board = Arc::new(PlanBoard::new(
        root.path().join(".coding/plans"),
        root.path().join(".coding/reviews"),
    ));
    let messages = Arc::new(Mutex::new(Vec::new()));
    let current = worker_host_tool_result(
        &messages,
        "planreader",
        "plan_read",
        &json!({"capability": "tier-ladder"}),
        Some(&board),
        None,
    )
    .await;
    assert!(current.success, "{}", current.output);
    assert_eq!(current.output, "# Tier ladder\n");

    // An unknown name is an error naming the real capabilities, never a
    // success that reads as "nothing to see".
    let missing = worker_host_tool_result(
        &messages,
        "planreader",
        "plan_read",
        &json!({"capability": "not-a-capability"}),
        Some(&board),
        None,
    )
    .await;
    assert!(!missing.success, "{}", missing.output);
    assert_eq!(
        missing.output,
        "There is no OpenSpec capability named 'not-a-capability'. Known capabilities: tier-ladder. To re-read your plan, call plan_read with no arguments."
    );

    let invalid = worker_host_tool_result(
        &messages,
        "planreader",
        "plan_read",
        &json!({"capability": "../x"}),
        Some(&board),
        None,
    )
    .await;
    assert!(!invalid.success);
    assert!(invalid.output.contains("invalid capability"), "{}", invalid.output);
}

/// Regression: an unknown capability name must fail with the list of real
/// capabilities and directions to call plan_read without a capability.
/// Bug root cause: PlanBoard::capability_spec returns success("No current
/// spec for '<x>' yet.") even when '<x>' is not a known capability, so
/// workers loop indefinitely on invented names (2026-11-16, oneRun01).
#[tokio::test]
async fn plan_read_with_an_unknown_capability_names_the_real_ones() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(root.path());

    // Create a known capability so we have real names to list.
    std::fs::create_dir_all(root.path().join(".coding/openspec/specs/tier-ladder"))
        .expect("create tier-ladder dir");
    std::fs::write(
        root.path().join(".coding/openspec/specs/tier-ladder/spec.md"),
        "# Tier ladder\n",
    )
    .expect("spec file");

    let board = PlanBoard::new(
        root.path().join(".coding/plans"),
        root.path().join(".coding/reviews"),
    );
    let board = Arc::new(board);
    let messages = Arc::new(Mutex::new(Vec::new()));

    // Calling with an unknown capability MUST return failure, listing the
    // real capabilities and telling the worker to call plan_read without args.
    let unknown = worker_host_tool_result(
        &messages,
        "planreader",
        "plan_read",
        &json!({"capability": "worker-checks-current-plan"}),
        Some(&board),
        None,
    )
    .await;

    // THIS FAILS ON TODAY'S CODE: it returns success == true with
    // "No current spec for 'worker-checks-current-plan' yet."
    assert!(
        !unknown.success,
        "expected failure for unknown capability, got success: {}",
        unknown.output
    );
    assert!(
        unknown.output.contains("Known capabilities: tier-ladder"),
        "expected 'Known capabilities: tier-ladder', got: {}",
        unknown.output
    );
    assert!(
        unknown.output.contains("call plan_read with no arguments"),
        "expected direction to call plan_read without args, got: {}",
        unknown.output
    );
}

/// A real capability folder whose spec.md does not exist yet stays a success
/// answer, and it too points the worker back at its plan.
#[tokio::test]
async fn plan_read_known_capability_without_a_spec_points_back_at_the_plan() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(root.path());
    std::fs::create_dir_all(root.path().join(".coding/openspec/specs/empty-capability"))
        .expect("capability dir");
    let board = Arc::new(PlanBoard::new(
        root.path().join(".coding/plans"),
        root.path().join(".coding/reviews"),
    ));
    let messages = Arc::new(Mutex::new(Vec::new()));
    let current = worker_host_tool_result(
        &messages,
        "planreader",
        "plan_read",
        &json!({"capability": "empty-capability"}),
        Some(&board),
        None,
    )
    .await;
    assert!(current.success, "{}", current.output);
    assert_eq!(
        current.output,
        "No current spec for 'empty-capability' yet. To re-read your plan, call plan_read with no arguments."
    );

    // No capability folders at all: the error says "none" rather than an
    // empty list.
    let bare_root = tempfile::tempdir().expect("bare workspace");
    init_git(bare_root.path());
    let bare_board = Arc::new(PlanBoard::new(
        bare_root.path().join(".coding/plans"),
        bare_root.path().join(".coding/reviews"),
    ));
    let none = worker_host_tool_result(
        &messages,
        "planreader",
        "plan_read",
        &json!({"capability": "invented"}),
        Some(&bare_board),
        None,
    )
    .await;
    assert!(!none.success, "{}", none.output);
    assert_eq!(
        none.output,
        "There is no OpenSpec capability named 'invented'. Known capabilities: none. To re-read your plan, call plan_read with no arguments."
    );
}

#[tokio::test]
async fn plan_edit_notifies_only_working_workers() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let board = PlanBoard::new(
        root.path().join(".coding/plans"),
        root.path().join(".coding/reviews"),
    );
    let plan = board
        .create(mnemo::app::plan_board::PlanDraft {
            title: "Plan change notices".into(),
            goal: "Tell only the workers still working".into(),
            context: "One worker is editing src-tauri/src/mnemo2/team.rs while another waits for review; the working one verifies with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team.".into(),
            steps: vec![
                "Send notices in src-tauri/src/mnemo2/team.rs and verify with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team".into(),
                "Review the notice in src-tauri/src/mnemo2/team.rs and verify with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team".into(),
            ],
            ..Default::default()
        })
        .expect("create plan");
    let working_id = "00000001000000000001";
    let completed_id = "00000002000000000002";
    let mut working = worker(root.path(), working_id);
    working.status = WorkerStatus::Working;
    working.plan_id = Some(plan.id.clone());
    working.plan_step = Some(0);
    let mut completed = worker(root.path(), completed_id);
    completed.status = WorkerStatus::Completed;
    completed.plan_id = Some(plan.id.clone());
    completed.plan_step = Some(1);
    provision_agent_worktree(
        root.path().to_path_buf(),
        working.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the working worker");
    let team = open_test_team(root.path(), state.path(), vec![working.clone(), completed.clone()]).await;
    team.update_worker(working_id, |record| {
        record.status = WorkerStatus::Working;
    })
    .await;
    team.update_worker(completed_id, |record| {
        record.status = WorkerStatus::Completed;
    })
    .await;
    spawn_live_worker(&team, &working).await;
    let team = Arc::new(team);
    let board = Arc::new(board);
    team.attach_board(board.clone());
    board
        .update(
            &plan.id,
            mnemo::app::plan_board::PlanEdit {
                decision: Some("A decision recorded after dispatch".into()),
                ..Default::default()
            },
        )
        .expect("record the decision");
    let expected = format!(
        "Plan {} changed: new decision. Call plan_read to re-read it before you continue.",
        plan.id
    );
    let notice = eventually(|| async {
        let worker = team.worker(working_id).await.expect("working worker");
        worker.inbox.first().cloned()
    })
    .await;
    assert_eq!(notice.text, expected);
    assert_eq!(notice.sender, MessageSender::Mnemo);
    assert_eq!(
        team.worker(completed_id)
            .await
            .expect("completed worker")
            .inbox,
        Vec::new()
    );

    board
        .update(
            &plan.id,
            mnemo::app::plan_board::PlanEdit {
                progress_note: Some("Only a progress note".into()),
                ..Default::default()
            },
        )
        .expect("record the progress note");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        team.worker(working_id).await.expect("working worker").inbox.len(),
        1
    );
    team.shutdown().await;
}

/// A refresh reads the worker tip outside the ledger lock, so the lead can
/// commit and review inside that window: the review then postdates the
/// probe and covers the current tip. Clearing it made the merge fail with
/// "the current worker tip has not been reviewed" (plan 0d8a1112, macOS CI
/// run 42071163294).
#[test]
fn a_refresh_that_read_the_tip_before_the_review_keeps_that_review() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(root.path());
    let mut worker = reviewed_worker(root.path(), "00000001000000000001");
    {
        let review = worker.review.as_mut().expect("review");
        review.tip = "reviewed-tip".to_string();
        review.reviewed_at_ms = 200;
    }
    worker.checks[0].tip = "reviewed-tip".to_string();

    // The probe ran at 100 ms, the lead's commit and review landed at 200.
    clear_review_for_a_newer_tip(&mut worker, Some("older-tip"), 100);
    assert!(
        worker.review.is_some(),
        "a review recorded after the tip probe is not stale"
    );
    assert_eq!(worker.checks.len(), 1, "its check survives with it");

    // A probe that ran after the review, but on the reviewed commit.
    clear_review_for_a_newer_tip(&mut worker, Some("reviewed-tip"), 300);
    assert!(worker.review.is_some(), "the reviewed tip is never stale");

    // A probe that ran after the review and saw a newer commit is a real
    // verdict: the review no longer covers the worker's tip.
    clear_review_for_a_newer_tip(&mut worker, Some("newer-tip"), 300);
    assert!(worker.review.is_none(), "an older review is cleared");
    assert!(worker.checks.is_empty(), "and so are its checks");
}

/// `session_search` is offered to the lead only and answers from the real
/// per-worker transcript files under the state directory.
#[tokio::test]
async fn session_search_is_a_lead_tool_and_answers() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;

    assert!(
        team.lead_host_tools()
            .iter()
            .any(|tool| tool.name == "session_search"),
        "the lead is offered session_search"
    );
    assert!(
        !team
            .worker_host_tools()
            .iter()
            .any(|tool| tool.name == "session_search"),
        "a worker is not offered session_search"
    );

    std::fs::create_dir_all(state.path().join("transcripts")).expect("transcripts dir");
    std::fs::write(
        state.path().join("transcripts").join("agent-abc.json"),
        json!({
            "messages": [
                {"role": "system", "content": "You are a coding agent."},
                {"role": "user", "content": "the flux capacitor test flaked twice"}
            ]
        })
        .to_string(),
    )
    .expect("write the transcript");

    let found = team
        .handle_lead_host_tool("session_search", json!({"query": "flux capacitor"}))
        .await;
    assert!(found.success, "{}", found.output);
    assert!(found.output.starts_with("1 matches"), "{}", found.output);
    assert!(found.output.contains("agent-abc #1 user:"), "{}", found.output);
    assert!(found.output.contains("flaked"), "{}", found.output);

    let one = team
        .handle_lead_host_tool("session_search", json!({"worker": "agent-abc", "seq": 1}))
        .await;
    assert!(one.success, "{}", one.output);
    assert!(one.output.starts_with("agent-abc #1 user"), "{}", one.output);
    assert!(one.output.contains("flaked"), "{}", one.output);

    team.shutdown().await;
}

/// An open high finding on the file the test worker checkout seeds, so a
/// `review_fix` can edit exactly the finding's source file.
fn readme_finding(id: &str) -> Finding {
    Finding {
        file: "README.md".to_string(),
        line: 1,
        ..open_finding(id)
    }
}

/// A review fixture whose worker checkout holds `content` as a committed,
/// clean `README.md`, with the review of that tip already recorded — the
/// state `review_fix` needs before it may edit.
async fn review_fix_fixture(id: &str, content: &str) -> ReviewFixture {
    let fixture = review_fixture(RoutingMode::Off, id).await;
    let path = fixture.record.worktree.join("README.md");
    std::fs::write(&path, content).expect("seed README");
    run_git(&fixture.record.worktree, &["add", "README.md"]);
    run_git(&fixture.record.worktree, &["commit", "-m", "seed README"]);
    fixture
        .team
        .review(
            &fixture.record.id,
            "first pass".into(),
            vec![readme_finding("finding1")],
            evidence(),
        )
        .await
        .expect("review of the seeded tip");
    fixture
}

/// A record-based team with one routine-tier worker and no live session, for
/// the repeated-finding escalation: nothing but the test itself can bump the
/// worker's turn count.
async fn repeated_finding_fixture(mode: RoutingMode, id: &str) -> ReviewFixture {
    use crate::mnemo2::dispatch_routing::{save_routing_settings, RoutingSettings};
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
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
        laya_tier: Some("routine".to_string()),
        confidence: Some(0.62),
        cleared: true,
        lead_tier: Some("routine".to_string()),
        routed_by: "lead".to_string(),
        ran_tier: Some("routine".to_string()),
        nudged: None,
    });
    provision_agent_worktree(
        root.path().to_path_buf(),
        record.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    let team =
        open_test_team_with_config(root.path(), state.path(), vec![record.clone()], config.path())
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
    }
}

/// A lead `review_fix` round is the lead's own edit, not a failed worker
/// round: with no worker turn between the two reviews, a finding that is
/// still open must not escalate, and Auto mode must leave the worker's tier
/// and model alone (bug report 2026-11-15 on worker lightDocs01).
#[tokio::test]
async fn lead_review_fix_rounds_do_not_escalate() {
    let fixture = repeated_finding_fixture(RoutingMode::Auto, "reviewfix001").await;
    let team = &fixture.team;
    let first = team
        .review(
            &fixture.record.id,
            "first pass".into(),
            vec![readme_finding("finding1"), open_finding("finding2")],
            evidence(),
        )
        .await
        .expect("first review");
    assert_eq!(first.review_rounds, 1, "{first:?}");
    let fixed = team
        .review_fix(&fixture.record.id, "finding1", "README.md", "seed", "fixed")
        .await
        .expect("the lead fixes the wording finding itself");
    assert_eq!(fixed.fix_rounds, 1, "{fixed:?}");
    assert_eq!(fixed.turns, 0, "review_fix never runs a worker turn");
    let second = team
        .review(
            &fixture.record.id,
            "second pass".into(),
            vec![open_finding("finding2")],
            evidence(),
        )
        .await
        .expect("second review");
    assert_eq!(second.review_rounds, 2, "{second:?}");
    assert!(
        second
            .routing
            .as_ref()
            .expect("routed worker")
            .nudged
            .is_none(),
        "a lead-only review round never nudges: {second:?}"
    );
    assert_eq!(second.tier.as_deref(), Some("routine"), "{second:?}");
    assert_eq!(
        second.model.as_deref(),
        Some("test/scripted-simple"),
        "{second:?}"
    );
    assert!(
        !fixture
            .rows()
            .iter()
            .any(|row| matches!(row, DispatchRoutingRow::Nudge { .. })),
        "no nudge row: {:?}",
        fixture.rows()
    );
    assert!(
        !fixture
            .rows()
            .iter()
            .any(|row| matches!(row, DispatchRoutingRow::LeadReroute { .. })),
        "no auto switch: {:?}",
        fixture.rows()
    );
    team.shutdown().await;
}

/// Regression (plan f89fd63d step 1): `review_fix` matched `old_string`
/// byte-exactly, so an LF old_string missed in a CRLF file. It now matches
/// through the worker edit tool's matcher and writes the replacement in the
/// file's own ending style.
#[tokio::test]
async fn review_fix_matches_lf_old_string_in_crlf_file() {
    let fixture = review_fix_fixture("crlffix00001", "a\r\nb\r\nc\r\n").await;
    let fixed = fixture
        .team
        .review_fix(&fixture.record.id, "finding1", "README.md", "a\nb", "x\ny")
        .await
        .expect("an LF old_string matches the CRLF file");
    assert_eq!(fixed.fix_rounds, 1, "{fixed:?}");
    assert_eq!(
        std::fs::read_to_string(fixture.record.worktree.join("README.md")).expect("README"),
        "x\r\ny\r\nc\r\n"
    );
    fixture.team.shutdown().await;
}

/// The replacement is re-emitted in the file's own endings: lines the
/// new_string adds stay CRLF in a CRLF file.
#[tokio::test]
async fn review_fix_keeps_crlf_endings_in_new_lines() {
    let fixture = review_fix_fixture("crlfkeep0001", "a\r\nb\r\nc\r\n").await;
    fixture
        .team
        .review_fix(
            &fixture.record.id,
            "finding1",
            "README.md",
            "a\nb",
            "x\ny\nz",
        )
        .await
        .expect("the CRLF file takes the LF replacement");
    let text = std::fs::read_to_string(fixture.record.worktree.join("README.md")).expect("README");
    assert_eq!(text, "x\r\ny\r\nz\r\nc\r\n");
    assert!(
        text.match_indices('\n')
            .all(|(i, _)| i > 0 && text.as_bytes()[i - 1] == b'\r'),
        "no bare LF may survive: {text:?}"
    );
    fixture.team.shutdown().await;
}

/// An ambiguous anchor is still refused, with the historical message and no
/// write.
#[tokio::test]
async fn review_fix_still_refuses_ambiguous_old_string() {
    let fixture = review_fix_fixture("crlfambig001", "a\r\nb\r\na\r\nb\r\nc\r\n").await;
    let err = fixture
        .team
        .review_fix(&fixture.record.id, "finding1", "README.md", "a\nb", "x")
        .await
        .expect_err("two occurrences must be refused");
    assert_eq!(err, "review_fix old_string must occur exactly once");
    assert_eq!(
        std::fs::read_to_string(fixture.record.worktree.join("README.md")).expect("README"),
        "a\r\nb\r\na\r\nb\r\nc\r\n"
    );
    fixture.team.shutdown().await;
}

/// An LF file keeps its historical behaviour: the LF replacement lands
/// verbatim and the fix round is recorded.
#[tokio::test]
async fn review_fix_lf_file_unchanged_behavior() {
    let fixture = review_fix_fixture("crlflf000001", "a\nb\nc\n").await;
    let fixed = fixture
        .team
        .review_fix(&fixture.record.id, "finding1", "README.md", "a\nb", "x\ny")
        .await
        .expect("the LF file edits as before");
    assert_eq!(fixed.fix_rounds, 1, "{fixed:?}");
    assert_eq!(
        std::fs::read_to_string(fixture.record.worktree.join("README.md")).expect("README"),
        "x\ny\nc\n"
    );
    fixture.team.shutdown().await;
}

/// A miss keeps the historical message and appends the matcher's near-miss
/// detail — without the worker-facing fresh-read nudge, which steers a worker
/// turn, not the lead.
#[tokio::test]
async fn review_fix_reports_near_miss_without_the_read_nudge() {
    let fixture =
        review_fix_fixture("crlfmiss0001", "alpha\r\nbeta\r\ngamma\r\ndelta\r\n").await;
    let err = fixture
        .team
        .review_fix(
            &fixture.record.id,
            "finding1",
            "README.md",
            "alpha\nbeta\ngamma\ndelto",
            "x",
        )
        .await
        .expect_err("an absent anchor must be refused");
    assert!(
        err.starts_with("review_fix old_string must occur exactly once — near-miss"),
        "{err}"
    );
    assert!(!err.contains("Re-read the file"), "{err}");
    assert_eq!(
        std::fs::read_to_string(fixture.record.worktree.join("README.md")).expect("README"),
        "alpha\r\nbeta\r\ngamma\r\ndelta\r\n"
    );
    fixture.team.shutdown().await;
}

/// The repeated-finding escalation still fires when the worker really did
/// take a turn between the two reviews and left the high finding open.
#[tokio::test]
async fn finding_open_after_a_worker_turn_still_escalates() {
    let fixture = repeated_finding_fixture(RoutingMode::Shadow, "reviewturn01").await;
    let team = &fixture.team;
    team.review(
        &fixture.record.id,
        "first pass".into(),
        vec![open_finding("finding1")],
        evidence(),
    )
    .await
    .expect("first review");
    // A finished worker turn, exactly as the pump records one.
    team.update_worker(&fixture.record.id, |worker| worker.turns += 1)
        .await;
    let second = team
        .review(
            &fixture.record.id,
            "second pass".into(),
            vec![open_finding("finding1")],
            evidence(),
        )
        .await
        .expect("second review");
    assert_eq!(second.review_rounds, 2, "{second:?}");
    assert_eq!(second.turns, 1, "{second:?}");
    assert_eq!(
        second
            .routing
            .as_ref()
            .and_then(|routing| routing.nudged.as_deref()),
        Some("high"),
        "{second:?}"
    );
    assert!(
        fixture.rows().iter().any(|row| matches!(
            row,
            DispatchRoutingRow::Nudge { reason, to_tier, .. }
                if reason == "review" && to_tier == "high"
        )),
        "a review nudge row: {:?}",
        fixture.rows()
    );
    team.shutdown().await;
}

/// A record persisted before the review turn count existed decodes with the
/// unknown value, and the repeat rule never fires on that unknown — even
/// when the worker has since taken a turn.
#[tokio::test]
async fn legacy_review_rounds_without_a_turn_count_never_escalate() {
    let fixture = repeated_finding_fixture(RoutingMode::Auto, "reviewlegacy1").await;
    let team = &fixture.team;
    team.review(
        &fixture.record.id,
        "first pass".into(),
        vec![open_finding("finding1")],
        evidence(),
    )
    .await
    .expect("first review");
    let stored = team.worker(&fixture.record.id).await.expect("stored worker");
    let mut legacy = serde_json::to_value(&stored).expect("the record as json");
    assert!(
        legacy
            .as_object_mut()
            .expect("record object")
            .remove("review_turns")
            .is_some(),
        "a recorded review carries its turn count"
    );
    let decoded: WorkerRecord =
        serde_json::from_value(legacy).expect("a record written before the field decodes");
    assert_eq!(decoded.review_rounds, 1, "{decoded:?}");
    assert_eq!(decoded.review_turns, None, "a missing turn count is unknown");
    // Back to the legacy shape, with a worker turn since: unknown must never
    // escalate on the repeat rule.
    team.update_worker(&fixture.record.id, |worker| {
        worker.review_turns = None;
        worker.turns += 1;
    })
    .await;
    let second = team
        .review(
            &fixture.record.id,
            "second pass".into(),
            vec![open_finding("finding1")],
            evidence(),
        )
        .await
        .expect("second review");
    assert_eq!(second.review_rounds, 2, "{second:?}");
    assert!(
        second
            .routing
            .as_ref()
            .expect("routed worker")
            .nudged
            .is_none(),
        "an unknown turn count never escalates: {second:?}"
    );
    assert_eq!(second.tier.as_deref(), Some("routine"), "{second:?}");
    assert_eq!(
        second.model.as_deref(),
        Some("test/scripted-simple"),
        "{second:?}"
    );
    team.shutdown().await;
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

async fn make_worker_reviewable(team: &TeamRuntime, worker: &WorkerRecord) {
    let file = format!("merged-{}.txt", worker.id);
    std::fs::write(worker.worktree.join(&file), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", &file]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&worker.worktree).await.expect("worker tip");
    team.update_worker(&worker.id, |current| {
        current.status = WorkerStatus::InReview;
        current.checks = vec![WorkerCheck {
            name: "cargo test --workspace".into(),
            status: "passed".into(),
            detail: None,
            tip: tip.clone(),
        }];
        current.review = Some(ReviewRecord {
            summary: "reviewed".into(),
            tip: tip.clone(),
            reviewed_at_ms: 1,
            evidence: Some(evidence()),
            lane: None,
        });
    })
    .await;
}

#[tokio::test]
async fn two_live_workers_get_different_pool_checkouts() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;

    let first = provision_pool_worker(&team, "poola0001").await;
    let second = provision_pool_worker(&team, "poolb0001").await;
    let third = provision_pool_worker(&team, "poolc0001").await;

    for (worker, name) in [(&first, "pool-1"), (&second, "pool-2"), (&third, "pool-3")] {
        assert_eq!(worker.worktree.file_name().and_then(|name| name.to_str()), Some(name));
        assert!(worker.worktree.join(".git").is_file());
    }
    team.shutdown().await;
}

#[tokio::test]
async fn concurrent_dispatches_never_share_a_pool() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;

    let (first, second) = tokio::join!(
        provision_pool_worker(&team, "conca0001"),
        provision_pool_worker(&team, "concb0001"),
    );

    assert_ne!(first.worktree, second.worktree);
    assert!(first.worktree.join(".git").is_file());
    assert!(second.worktree.join(".git").is_file());
    team.shutdown().await;
}


#[tokio::test]
async fn a_merged_workers_pool_is_reused_by_the_next_dispatch() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    std::fs::write(root.path().join(".git/info/exclude"), "target/\nnode_modules/\n")
        .expect("ignore build caches");
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let first = provision_pool_worker(&team, "mergea0001").await;
    let pool = first.worktree.clone();
    std::fs::create_dir_all(pool.join("target")).expect("target cache");
    std::fs::write(pool.join("target/warm.txt"), "warm\n").expect("warm cache");
    std::fs::create_dir_all(pool.join(".coding/tmp")).expect("leftover dir");
    std::fs::write(pool.join(".coding/tmp/stale.txt"), "stale\n").expect("ignored leftover");
    make_worker_reviewable(&team, &first).await;

    let merged = team.merge(&first.id).await.expect("merge pool worker");
    assert!(merged.worktree.as_os_str().is_empty());
    assert!(pool.exists());
    let detached = phase3::git(&pool, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .expect("detached pool HEAD");
    assert!(detached.status.success());
    assert_eq!(String::from_utf8_lossy(&detached.stdout).trim(), "HEAD");
    assert_eq!(
        std::fs::read_to_string(pool.join("target/warm.txt")).expect("cache survives"),
        "warm\n"
    );
    let branches = phase3::git(root.path(), &["branch", "--list", &first.branch])
        .await
        .expect("list worker branch");
    assert!(branches.status.success());
    assert!(String::from_utf8_lossy(&branches.stdout).trim().is_empty());

    let mut saved = TeamPersistence::new(state.path())
        .load()
        .expect("load merged ledger")
        .expect("saved ledger");
    assert!(
        saved
            .workers
            .iter()
            .find(|worker| worker.id == first.id)
            .expect("merged record on disk")
            .worktree
            .as_os_str()
            .is_empty(),
        "clearing the pool path is persisted before the next operation"
    );
    team.shutdown().await;

    // Simulate the crash window fixed by startup repair: the checkout is
    // detached but the old ledger still says this Merged record holds it.
    saved
        .workers
        .iter_mut()
        .find(|worker| worker.id == first.id)
        .expect("merged record")
        .worktree = pool.clone();
    TeamPersistence::new(state.path())
        .save(&saved)
        .expect("save stale pool record");
    let team = open_test_team(root.path(), state.path(), saved.workers.clone()).await;
    assert!(
        team.worker(&first.id)
            .await
            .expect("reloaded merged worker")
            .worktree
            .as_os_str()
            .is_empty(),
        "startup repairs the detached pool record"
    );
    let repaired = TeamPersistence::new(state.path())
        .load()
        .expect("load repaired ledger")
        .expect("repaired ledger");
    assert!(
        repaired.workers[0].worktree.as_os_str().is_empty(),
        "startup repair is persisted"
    );

    let second = provision_pool_worker(&team, "mergeb0001").await;
    assert_eq!(second.worktree, pool);
    assert_eq!(second.branch, agent_branch(&second.id));
    assert_eq!(
        std::fs::read_to_string(pool.join("target/warm.txt")).expect("cache remains warm"),
        "warm\n"
    );
    assert!(!pool.join(".coding/tmp/stale.txt").exists());
    assert_eq!(
        mnemo::app::worktrees::current_branch(&pool).expect("reused pool branch"),
        second.branch
    );
    team.shutdown().await;
}

/// The regression for a Landed worker's screenshots: the checkout is released
/// on merge, the next dispatch reuses and cleans the pool folder, and the
/// preview must still open the screenshot from Mnemo's own archive.
#[tokio::test]
async fn a_merged_workers_screenshot_still_opens() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    std::fs::write(
        root.path().join(".git/info/exclude"),
        "target/\nnode_modules/\n",
    )
    .expect("ignore build caches");
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let first = provision_pool_worker(&team, "shotsa0001").await;
    let pool = first.worktree.clone();
    // The offscreen browser writes its PNG inside the worker's checkout.
    let relative = ".coding/browser/screenshots/shot-1.png";
    let screenshot = pool.join(relative);
    std::fs::create_dir_all(screenshot.parent().expect("screenshot folder"))
        .expect("screenshot folder");
    std::fs::write(&screenshot, b"\x89PNG\r\n\x1a\nreal worker screenshot")
        .expect("worker screenshot");
    make_worker_reviewable(&team, &first).await;

    let merged = team.merge(&first.id).await.expect("merge pool worker");
    assert_eq!(
        merged.error, None,
        "archiving keeps the release from refusing over the screenshot"
    );
    assert!(merged.worktree.as_os_str().is_empty());
    assert!(
        !screenshot.exists(),
        "the archived screenshot leaves the checkout"
    );
    let archive = crate::mnemo2::workbench::screenshot_archive_dir(state.path(), &merged.id);
    assert!(archive.is_some(), "the worker id names an archive folder");
    let opened = crate::mnemo2::workbench::worker_screenshot(
        root.path(),
        &merged,
        relative,
        archive.as_deref(),
    )
    .await
    .expect("a merged worker's screenshot opens from the archive");
    assert!(opened.starts_with("data:image/png;base64,"));

    // The next dispatch reuses the pool; its clean wipes whatever the first
    // worker left there, and the archived copy must still open.
    let second = provision_pool_worker(&team, "shotsb0001").await;
    assert_eq!(second.worktree, pool);
    let reopened = crate::mnemo2::workbench::worker_screenshot(
        root.path(),
        &merged,
        relative,
        archive.as_deref(),
    )
    .await
    .expect("the screenshot survives the pool reuse");
    assert!(reopened.starts_with("data:image/png;base64,"));
    team.shutdown().await;

    // A restarted Mnemo2 reads the same archive from disk.
    let saved = TeamPersistence::new(state.path())
        .load()
        .expect("load the merged ledger")
        .expect("saved merged ledger");
    let team = open_test_team(root.path(), state.path(), saved.workers).await;
    let restarted = team.worker(&first.id).await.expect("merged worker");
    let after_restart = crate::mnemo2::workbench::worker_screenshot(
        root.path(),
        &restarted,
        relative,
        archive.as_deref(),
    )
    .await
    .expect("the screenshot survives a restart");
    assert!(after_restart.starts_with("data:image/png;base64,"));
    team.shutdown().await;
}

#[tokio::test]
async fn deleting_a_worker_removes_its_screenshot_archive() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    std::fs::write(
        root.path().join(".git/info/exclude"),
        "target/\nnode_modules/\n",
    )
    .expect("ignore build caches");
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let worker = provision_pool_worker(&team, "shotdel001").await;
    team.update_worker(&worker.id, |current| current.status = WorkerStatus::Failed)
        .await;
    let archive = crate::mnemo2::workbench::screenshot_archive_dir(state.path(), &worker.id)
        .expect("the worker id names an archive folder");
    std::fs::create_dir_all(&archive).expect("archive folder");
    std::fs::write(archive.join("shot.png"), b"\x89PNG\r\n\x1a\npng")
        .expect("archived screenshot");

    team.delete_workers(std::slice::from_ref(&worker.id), true)
        .await
        .expect("delete the worker");

    assert!(
        !archive.exists(),
        "deleting a worker deletes its archived screenshots"
    );
    team.shutdown().await;
}

#[tokio::test]
async fn deleting_a_failed_worker_discards_and_frees_its_pool() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    std::fs::write(root.path().join(".git/info/exclude"), "target/\n")
        .expect("ignore build cache");
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let failed = provision_pool_worker(&team, "deletea001").await;
    team.update_worker(&failed.id, |worker| worker.status = WorkerStatus::Failed)
        .await;
    std::fs::write(failed.worktree.join("README.md"), "dirty\n").expect("dirty checkout");
    std::fs::write(failed.worktree.join("untracked.txt"), "discard\n")
        .expect("untracked change");
    std::fs::create_dir_all(failed.worktree.join("target")).expect("target cache");
    std::fs::write(failed.worktree.join("target/warm.txt"), "warm\n")
        .expect("warm cache");

    let preview = team
        .deletion_preview(std::slice::from_ref(&failed.id))
        .await
        .expect("pool deletion preview");
    assert!(preview[0].pool);
    assert!(preview[0].checkout);
    assert!(preview[0].uncommitted);
    team.delete_workers(std::slice::from_ref(&failed.id), true)
        .await
        .expect("delete failed worker");
    assert!(failed.worktree.exists());
    assert_eq!(
        std::fs::read_to_string(failed.worktree.join("README.md"))
            .expect("reset tracked file")
            .trim(),
        "seed"
    );
    assert!(!failed.worktree.join("untracked.txt").exists());
    assert!(failed.worktree.join("target/warm.txt").exists());

    let next = provision_pool_worker(&team, "deleteb001").await;
    assert_eq!(next.worktree, failed.worktree);
    team.shutdown().await;
}


#[tokio::test]
async fn legacy_agent_checkouts_still_merge_and_delete() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mergeable = worker(root.path(), "legacya0001");
    let failed = worker(root.path(), "legacyb0001");
    for worker in [&mergeable, &failed] {
        run_git(
            root.path(),
            &[
                "worktree",
                "add",
                "-b",
                &worker.branch,
                worker.worktree.to_str().expect("checkout path"),
                "wt/mnemo",
            ],
        );
    }
    let team = open_test_team(
        root.path(),
        state.path(),
        vec![mergeable.clone(), failed.clone()],
    )
    .await;
    make_worker_reviewable(&team, &mergeable).await;
    team.update_worker(&failed.id, |worker| worker.status = WorkerStatus::Failed)
        .await;

    team.merge(&mergeable.id).await.expect("merge legacy worker");
    team.delete_workers(std::slice::from_ref(&failed.id), false)
        .await
        .expect("delete legacy worker");

    assert!(!mergeable.worktree.exists());
    assert!(!failed.worktree.exists());
    team.shutdown().await;
}


#[tokio::test]
async fn a_dirty_free_pool_is_never_reused() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let dirty = root.path().join(".worktrees/pool-1");
    run_git(
        root.path(),
        &[
            "worktree",
            "add",
            "--detach",
            dirty.to_str().expect("dirty pool path"),
            "main",
        ],
    );
    std::fs::write(dirty.join("uncommitted.txt"), "keep\n").expect("dirty pool change");
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;

    let worker = provision_pool_worker(&team, "dirtya0001").await;

    assert_eq!(worker.worktree.file_name().and_then(|name| name.to_str()), Some("pool-2"));
    assert_eq!(
        std::fs::read_to_string(dirty.join("uncommitted.txt")).expect("dirty pool is untouched"),
        "keep\n"
    );
    team.shutdown().await;
}

#[tokio::test]
async fn a_pool_held_by_another_record_is_blocked_in_preview_and_deletion() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let first = provision_pool_worker(&team, "shareda01").await;
    team.update_worker(&first.id, |worker| worker.status = WorkerStatus::Failed)
        .await;
    let mut second = first.clone();
    second.id = "sharedb01".to_string();
    second.name = second.id.clone();
    second.branch = agent_branch(&second.id);
    team.records.lock().await.push(second);

    let preview = team
        .deletion_preview(std::slice::from_ref(&first.id))
        .await
        .expect("pool deletion preview");
    let blocked = preview[0].blocked.as_deref().expect("preview is blocked");
    assert!(blocked.contains("another worker record holds"), "{blocked}");

    let outcome = team
        .delete_workers(std::slice::from_ref(&first.id), true)
        .await
        .expect("the batch reports the guard failure");
    let error = outcome.results[0].error.as_deref().expect("deletion refused");
    assert!(error.contains("another worker record holds"), "{error}");
    assert!(team.worker(&first.id).await.is_ok());
    assert!(branch_exists(root.path(), &first.branch).await);
    assert_eq!(
        mnemo::app::worktrees::current_branch(&first.worktree).expect("unchanged pool branch"),
        first.branch
    );
    team.shutdown().await;
}


fn assert_saved_worktree_empty(state: &std::path::Path, worker_id: &str) {
    let saved = TeamPersistence::new(state)
        .load()
        .expect("load saved team")
        .expect("saved team");
    let worker = saved
        .workers
        .iter()
        .find(|worker| worker.id == worker_id)
        .expect("saved worker");
    assert!(worker.worktree.as_os_str().is_empty(), "saved worktree for {worker_id}");
}

#[tokio::test]
async fn retry_after_a_lost_detach_save_persists_and_reuses_the_pool() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut stale = worker(root.path(), "retrysave01");
    let pool = root.path().join(".worktrees/pool-1");
    run_git(
        root.path(),
        &[
            "worktree",
            "add",
            "-b",
            &stale.branch,
            pool.to_str().expect("pool path"),
            "main",
        ],
    );
    release_pool_checkout(root.path().to_path_buf(), pool.clone(), stale.branch.clone())
        .await
        .expect("detach before the lost save");
    stale.worktree = pool.clone();
    stale.status = WorkerStatus::Merged;
    stale.error = Some(format!("{WORKTREE_CLEANUP_ERROR}: simulated lost save"));

    let team = open_test_team(root.path(), state.path(), vec![stale.clone()]).await;

    assert!(team.worker(&stale.id).await.expect("retried worker").worktree.as_os_str().is_empty());
    assert_saved_worktree_empty(state.path(), &stale.id);
    let next = provision_pool_worker(&team, "retrynext01").await;
    assert_eq!(next.worktree, pool);
    team.shutdown().await;
}


#[tokio::test]
async fn merging_recovery_after_a_lost_detach_save_persists_and_reuses_the_pool() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut stale = worker(root.path(), "recovsave01");
    let pool = root.path().join(".worktrees/pool-1");
    run_git(
        root.path(),
        &[
            "worktree",
            "add",
            "-b",
            &stale.branch,
            pool.to_str().expect("pool path"),
            "wt/mnemo",
        ],
    );
    std::fs::write(pool.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&pool, &["add", "merged.txt"]);
    run_git(&pool, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&pool).await.expect("worker tip");
    run_git(
        root.path(),
        &["merge", "--no-ff", &stale.branch, "-m", "merge worker"],
    );
    release_pool_checkout(root.path().to_path_buf(), pool.clone(), stale.branch.clone())
        .await
        .expect("detach before the lost save");
    stale.worktree = pool.clone();
    stale.status = WorkerStatus::Merging;
    stale.review = Some(ReviewRecord {
        summary: "reviewed before recovery".into(),
        tip: tip.clone(),
        reviewed_at_ms: 1,
        evidence: Some(evidence()),
        lane: None,
    });
    stale.checks = vec![WorkerCheck {
        name: "cargo test --workspace".into(),
        status: "passed".into(),
        detail: None,
        tip,
    }];

    let team = open_test_team(root.path(), state.path(), vec![stale.clone()]).await;

    let recovered = team.worker(&stale.id).await.expect("recovered worker");
    assert_eq!(recovered.status, WorkerStatus::Merged);
    assert!(recovered.worktree.as_os_str().is_empty());
    assert_saved_worktree_empty(state.path(), &stale.id);
    let next = provision_pool_worker(&team, "recovnext01").await;
    assert_eq!(next.worktree, pool);
    team.shutdown().await;
}


#[tokio::test]
async fn workspace_cleanup_after_a_lost_detach_save_persists_and_reuses_the_pool() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut stale = worker(root.path(), "cleansave01");
    let pool = root.path().join(".worktrees/pool-1");
    run_git(
        root.path(),
        &[
            "worktree",
            "add",
            "-b",
            &stale.branch,
            pool.to_str().expect("pool path"),
            "main",
        ],
    );
    release_pool_checkout(root.path().to_path_buf(), pool.clone(), stale.branch.clone())
        .await
        .expect("detach before the lost save");
    stale.worktree = pool.clone();
    stale.status = WorkerStatus::Stopped;
    let persistence = TeamPersistence::new(state.path());
    persistence
        .save(&PersistedTeam {
            workers: vec![stale.clone()],
            slots: Some(2),
            usage: ProjectUsage::default(),
        })
        .expect("save stale cleanup record");

    let report = cleanup_workspace(
        root.path(),
        state.path(),
        &state.path().join("dispatch_routing.jsonl"),
        &[],
    )
    .await
    .expect("retry workspace cleanup");

    assert_eq!(report.removed, vec![stale.branch.clone()]);
    assert_saved_worktree_empty(state.path(), &stale.id);
    let saved = persistence.load().expect("load cleaned team").expect("cleaned team");
    let team = open_test_team(root.path(), state.path(), saved.workers).await;
    let next = provision_pool_worker(&team, "cleannext01").await;
    assert_eq!(next.worktree, pool);
    team.shutdown().await;
}


#[tokio::test]
async fn a_dirty_detached_pool_keeps_its_merged_record() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let pool = root.path().join(".worktrees/pool-1");
    run_git(
        root.path(),
        &[
            "worktree",
            "add",
            "--detach",
            pool.to_str().expect("pool path"),
            "main",
        ],
    );
    std::fs::write(pool.join("dirty.txt"), "keep\n").expect("dirty detached pool");
    let mut stale = worker(root.path(), "dirtyrepair1");
    stale.worktree = pool.clone();
    stale.status = WorkerStatus::Merged;

    let team = open_test_team(root.path(), state.path(), vec![stale.clone()]).await;

    assert_eq!(team.worker(&stale.id).await.expect("dirty worker").worktree, pool);
    let saved = TeamPersistence::new(state.path())
        .load()
        .expect("load dirty team")
        .expect("dirty team");
    assert_eq!(saved.workers[0].worktree, pool);
    team.shutdown().await;
}

#[tokio::test]
async fn a_missing_held_pool_still_reserves_its_index() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    std::fs::create_dir_all(root.path().join(".worktrees/pool-1")).expect("pool-1 folder");
    let mut held = worker(root.path(), "heldpool01");
    held.worktree = root.path().join(".worktrees/pool-2");
    held.status = WorkerStatus::Failed;
    assert!(!held.worktree.exists());
    let team = open_test_team(root.path(), state.path(), vec![held.clone()]).await;

    let next = provision_pool_worker(&team, "nextpool01").await;

    assert_eq!(next.worktree, root.path().join(".worktrees/pool-3"));
    assert!(!held.worktree.exists(), "the held missing pool is not recreated");
    team.shutdown().await;
}


async fn assert_detached_pool_can_be_deleted(dirty: bool) {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let worker_id = if dirty { "detachdirty1" } else { "detachclean1" };
    let failed = provision_pool_worker(&team, worker_id).await;
    team.update_worker(&failed.id, |worker| worker.status = WorkerStatus::Failed)
        .await;
    let pool = failed.worktree.clone();
    release_pool_checkout(root.path().to_path_buf(), pool.clone(), failed.branch.clone())
        .await
        .expect("detach before the lost deletion save");
    if dirty {
        std::fs::write(pool.join("dirty.txt"), "discard\n").expect("dirty detached pool");
    }

    let preview = team
        .deletion_preview(std::slice::from_ref(&failed.id))
        .await
        .expect("detached pool preview");
    assert!(preview[0].pool);
    assert!(preview[0].blocked.is_none(), "{:?}", preview[0].blocked);
    assert_eq!(preview[0].uncommitted, dirty);
    let outcome = team
        .delete_workers(std::slice::from_ref(&failed.id), true)
        .await
        .expect("delete detached pool worker");
    assert!(outcome.results[0].error.is_none(), "{:?}", outcome.results[0].error);
    assert!(team.worker(&failed.id).await.is_err());
    assert!(!branch_exists(root.path(), &failed.branch).await);
    assert!(pool.exists());
    assert!(!pool.join("dirty.txt").exists());
    let saved = TeamPersistence::new(state.path())
        .load()
        .expect("load after deletion")
        .expect("saved team");
    assert!(saved.workers.iter().all(|worker| worker.id != failed.id));

    let next_id = if dirty { "detachednext2" } else { "detachednext1" };
    let next = provision_pool_worker(&team, next_id).await;
    assert_eq!(next.worktree, pool);
    team.shutdown().await;
}

#[tokio::test]
async fn detached_failed_worker_pools_can_be_deleted_clean_or_dirty_and_reused() {
    assert_detached_pool_can_be_deleted(false).await;
    assert_detached_pool_can_be_deleted(true).await;
}


#[tokio::test]
async fn retry_save_failure_is_best_effort_for_the_merge_caller() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let mut stale = worker(root.path(), "retrysave02");
    let pool = root.path().join(".worktrees/pool-1");
    run_git(
        root.path(),
        &[
            "worktree",
            "add",
            "-b",
            &stale.branch,
            pool.to_str().expect("pool path"),
            "main",
        ],
    );
    release_pool_checkout(root.path().to_path_buf(), pool.clone(), stale.branch.clone())
        .await
        .expect("detach the retry candidate");
    stale.worktree = pool.clone();
    stale.status = WorkerStatus::Merged;
    stale.error = Some(format!("{WORKTREE_CLEANUP_ERROR}: retry save failure"));
    let mut just_merged = worker(root.path(), "justmerge01");
    just_merged.status = WorkerStatus::Merged;
    team.records.lock().await.push(stale.clone());
    team.records.lock().await.push(just_merged.clone());
    team.persist().await.expect("save before the injected failure");

    let transcript = state
        .path()
        .join(TRANSCRIPTS_DIR)
        .join(format!("{}.json", stale.id));
    std::fs::create_dir(&transcript).expect("make the transcript rename fail");

    // Unit contract for the cleanup retry used after a merge: this other
    // worker's save failure cannot become an error after the just-merged
    // worker's own required save.
    team.retry_leftover_cleanups().await;

    let retried = team.worker(&stale.id).await.expect("retried worker");
    assert!(retried.worktree.as_os_str().is_empty());
    assert!(retried.error.is_none());
    let merged = team
        .worker(&just_merged.id)
        .await
        .expect("the merge caller still has its merged record");
    assert_eq!(merged.status, WorkerStatus::Merged);
    std::fs::remove_dir(&transcript).expect("unblock the transcript path");
    let saved = TeamPersistence::new(state.path())
        .load()
        .expect("load the old ledger")
        .expect("old ledger");
    let saved_stale = saved
        .workers
        .iter()
        .find(|worker| worker.id == stale.id)
        .expect("stale worker on disk");
    assert_eq!(saved_stale.worktree, pool, "the injected save really failed");
    team.shutdown().await;
}


#[tokio::test]
async fn an_unregistered_pool_is_left_alone_and_never_touches_the_lead_edit() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let pool = root.path().join(".worktrees/pool-1");
    std::fs::create_dir_all(&pool).expect("plain unregistered pool");
    std::fs::write(pool.join("marker.txt"), "keep\n").expect("pool marker");
    let mut failed = worker(root.path(), "unregpool01");
    failed.worktree = pool.clone();
    failed.status = WorkerStatus::Failed;
    run_git(root.path(), &["branch", &failed.branch]);
    std::fs::write(root.path().join("README.md"), "uncommitted lead edit\n")
        .expect("lead edit");
    let team = open_test_team(root.path(), state.path(), vec![failed.clone()]).await;

    let preview = team
        .deletion_preview(std::slice::from_ref(&failed.id))
        .await
        .expect("unregistered pool preview");
    assert!(preview[0].blocked.is_none());
    assert!(preview[0].pool && preview[0].checkout);
    let release = release_pool_checkout(
        root.path().to_path_buf(),
        pool.clone(),
        failed.branch.clone(),
    )
    .await
    .expect_err("unregistered release refuses");
    assert!(release.contains("registered"), "{release}");
    let discard = discard_and_release_pool_checkout(
        root.path().to_path_buf(),
        pool.clone(),
        failed.branch.clone(),
    )
    .await
    .expect_err("unregistered discard refuses");
    assert!(discard.contains("registered"), "{discard}");
    assert_eq!(
        std::fs::read_to_string(root.path().join("README.md")).expect("lead edit survives"),
        "uncommitted lead edit\n"
    );

    let outcome = team
        .delete_workers(std::slice::from_ref(&failed.id), true)
        .await
        .expect("delete unregistered pool record");
    assert!(outcome.results[0].error.is_none());
    assert!(team.worker(&failed.id).await.is_err());
    assert!(!branch_exists(root.path(), &failed.branch).await);
    assert_eq!(
        std::fs::read_to_string(pool.join("marker.txt")).expect("unregistered folder remains"),
        "keep\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("README.md")).expect("lead edit remains"),
        "uncommitted lead edit\n"
    );
    team.shutdown().await;
}


#[tokio::test]
async fn a_detached_pool_behind_its_branch_refuses_to_merge() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let worker = provision_pool_worker(&team, "mergeguard1").await;
    make_worker_reviewable(&team, &worker).await;
    let reviewed_tip = phase3::tip(&worker.worktree).await.expect("reviewed tip A");
    std::fs::write(worker.worktree.join("branch-b.txt"), "B\n").expect("branch B change");
    run_git(&worker.worktree, &["add", "branch-b.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "branch advances to B"]);
    let branch_tip = phase3::tip(&worker.worktree).await.expect("branch tip B");
    assert_ne!(reviewed_tip, branch_tip);
    run_git(
        &worker.worktree,
        &["switch", "--detach", &reviewed_tip],
    );
    let lead_tip = phase3::tip(root.path()).await.expect("lead tip before refusal");

    let error = team.merge(&worker.id).await.expect_err("detached A cannot merge B");

    assert_eq!(
        error,
        "the worker checkout is not on its branch; refusing to merge"
    );
    assert_eq!(
        phase3::tip(root.path()).await.expect("lead tip after refusal"),
        lead_tip
    );
    assert_eq!(
        team.worker(&worker.id).await.expect("worker after refusal").status,
        WorkerStatus::InReview
    );
    assert_eq!(
        phase3::git_value(root.path(), &["rev-parse", &worker.branch])
            .await
            .expect("branch tip after refusal"),
        branch_tip
    );
    team.shutdown().await;
}


#[tokio::test]
async fn merge_tip_pins_the_reviewed_commit_after_the_branch_advances() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let checkout = root.path().join(".worktrees/tip-worker");
    let branch = "wt/agent-immutable01";
    run_git(
        root.path(),
        &[
            "worktree",
            "add",
            "-b",
            branch,
            checkout.to_str().expect("worker checkout"),
            "wt/mnemo",
        ],
    );
    std::fs::write(checkout.join("a.txt"), "reviewed A\n").expect("reviewed change");
    run_git(&checkout, &["add", "a.txt"]);
    run_git(&checkout, &["commit", "-m", "reviewed A"]);
    let reviewed = phase3::tip(&checkout).await.expect("reviewed tip");
    std::fs::write(checkout.join("b.txt"), "later B\n").expect("later change");
    run_git(&checkout, &["add", "b.txt"]);
    run_git(&checkout, &["commit", "-m", "later B"]);
    let later = phase3::tip(&checkout).await.expect("later branch tip");

    let output = merge_tip(root.path(), &reviewed, "merge exact reviewed tip")
        .await
        .expect("run exact-tip merge");
    assert!(output.status.success(), "{}", phase3::git_error(&["merge"], &output));

    assert_eq!(
        phase3::git_value(root.path(), &["rev-parse", "HEAD^2"])
            .await
            .expect("merge second parent"),
        reviewed
    );
    assert_eq!(
        phase3::git_value(root.path(), &["rev-parse", branch])
            .await
            .expect("advanced branch remains"),
        later
    );
    assert!(!root.path().join("b.txt").exists(), "later B is not merged");
}


#[tokio::test]
async fn unregistered_pool_is_rejected_before_worker_cleanliness_or_tip_probes() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "guardorder1");
    worker.worktree = root.path().join(".worktrees/pool-1");
    worker.status = WorkerStatus::InReview;
    std::fs::create_dir_all(&worker.worktree).expect("plain pool folder");
    // If merge probes this folder before checking registration, Git fails on
    // this malformed gitfile instead of returning the registration refusal.
    std::fs::write(worker.worktree.join(".git"), "not a gitfile\n").expect("invalid gitfile");
    run_git(root.path(), &["branch", &worker.branch]);
    let lead_tip = phase3::tip(root.path()).await.expect("lead tip");
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;

    let error = team.merge(&worker.id).await.expect_err("unregistered pool refused");

    assert!(error.contains("not a registered worktree"), "{error}");
    assert!(!error.contains("gitfile"), "worker Git was probed first: {error}");
    assert_eq!(phase3::tip(root.path()).await.expect("unchanged lead"), lead_tip);
    assert_eq!(
        team.worker(&worker.id).await.expect("unchanged worker").status,
        WorkerStatus::InReview
    );
    team.shutdown().await;
}

// --- The two proofs of plan 970d8d66: the red check and the mutation check ---

/// A proof runner that answers with one scripted outcome, so the recording and
/// the notice are exercised without a real test build. The call counters
/// cover the trigger paths: how many times each job really ran.
struct ScriptedProofs {
    outcome: proof::RedOutcome,
    mutants: Vec<proof::Mutant>,
    /// The error a mutation run answers with, when it is scripted to fail.
    mutate_error: Option<String>,
    /// Whether that failing run first leaves an untracked file in the checkout.
    mutate_leaves_dirt: bool,
    prove_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    mutate_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl ScriptedProofs {
    fn new(outcome: proof::RedOutcome) -> Self {
        Self {
            outcome,
            mutants: Vec::new(),
            mutate_error: None,
            mutate_leaves_dirt: false,
            prove_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutate_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    /// A runner that also reports the given uncaught mutants.
    fn with_mutants(mutants: Vec<proof::Mutant>) -> Self {
        Self {
            mutants,
            ..Self::new(proof::RedOutcome::Red {
                output: "test regression_proves_red ... FAILED".to_string(),
            })
        }
    }

    /// A runner whose mutation run fails with `error`, the way a run that could
    /// not run does (a missing tool, a command that failed).
    fn with_mutate_error(mut self, error: String) -> Self {
        self.mutate_error = Some(error);
        self
    }

    /// A runner whose mutation run leaves an untracked file in the checkout and
    /// then fails: the checkout itself is off its tip.
    fn with_dirty_mutate_error(mut self, error: String) -> Self {
        self.mutate_error = Some(error);
        self.mutate_leaves_dirt = true;
        self
    }
}

#[async_trait::async_trait]
impl proving::ProofRunner for ScriptedProofs {
    async fn prove(&self, _request: proving::ProveRequest) -> Result<proof::RedOutcome, String> {
        self.prove_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.outcome.clone())
    }

    async fn mutate(&self, request: proving::MutateRequest) -> Result<Vec<proof::Mutant>, String> {
        self.mutate_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = &self.mutate_error {
            if self.mutate_leaves_dirt {
                std::fs::write(request.checkout.join("left-by-the-run.txt"), "dirt\n")
                    .expect("a file the run left behind");
            }
            return Err(error.clone());
        }
        Ok(self.mutants.clone())
    }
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
    init_git(root.path());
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
    let team = Arc::new(open_test_team(root.path(), state.path(), Vec::new()).await);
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

/// While a proof runs, every entry point that would move the worker's checkout
/// refuses with one message naming the proof, and the merge gate refuses even
/// when it is reached directly.
#[tokio::test]
async fn merge_refuses_while_proving() {
    let (_root, _state, team, worker_id) = proof_fixture("proveBusy01").await;
    assert!(team.proof_ctx().proving.hold_for_test(&worker_id));
    let expected = proving::proving_error(&worker_id);
    assert!(
        expected.contains("is proving"),
        "the refusal names the proof: {expected}"
    );
    assert_eq!(
        team.message(&worker_id, "hello".to_string(), MessageSender::Lead)
            .await
            .expect_err("a message is refused while the proof runs"),
        expected
    );
    assert_eq!(
        team.merge_as(&worker_id, true)
            .await
            .expect_err("a merge is refused while the proof runs"),
        expected
    );
    assert_eq!(
        team.resume(&worker_id)
            .await
            .expect_err("a resume is refused while the proof runs"),
        expected
    );
    assert_eq!(
        team.route_fix(&worker_id, &proof_finding(&worker_id))
            .await
            .expect_err("a routed fix is refused while the proof runs"),
        expected
    );
    let worker = team.worker(&worker_id).await.expect("worker");
    let running = proving::MergeProof {
        running: true,
        ..Default::default()
    };
    let error = validate_merge(&worker, "tip0001", &[], &full_lane(), &running)
        .expect_err("the gate refuses a running proof");
    assert_eq!(error, expected);
    team.shutdown().await;
}

/// A resolved finding a routed fix would carry: the route is refused before the
/// finding matters.
fn proof_finding(worker_id: &str) -> String {
    format!("{worker_id}-finding")
}

/// A bug-fix diff that adds the plan's regression test cannot merge until the
/// tip carries the passed red check or the lead resolved the proof finding.
#[tokio::test]
async fn merge_requires_red_proof_for_bug_fix_adding_the_test() {
    let worker = in_review_worker(Some(evidence()));
    let required = proving::MergeProof {
        regression_required: true,
        ..Default::default()
    };
    let error = validate_merge(&worker, "tip0001", &[], &full_lane(), &required)
        .expect_err("an unproven regression test blocks the merge");
    assert_eq!(
        error,
        "the regression test has not been proven red at this tip; wait for the proof or run team_prove_regression"
    );
    let proven = proving::MergeProof {
        regression_required: true,
        regression_proven: true,
        ..Default::default()
    };
    validate_merge(&worker, "tip0001", &[], &full_lane(), &proven)
        .expect("a red check at the tip merges");
    let waived = proving::MergeProof {
        regression_required: true,
        regression_waived: true,
        ..Default::default()
    };
    validate_merge(&worker, "tip0001", &[], &full_lane(), &waived)
        .expect("a resolved proof finding waives the red check");
}

/// A red outcome records the passed check at the proved tip and tells the lead.
#[tokio::test]
async fn red_outcome_records_a_passed_check_and_notice() {
    let (_root, _state, team, worker_id) = proof_fixture("proveRed01").await;
    let proofs = ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED\nfailures:\n    regression_proves_red".to_string(),
    });
    team.set_proof_runner_for_test(Arc::new(proofs));
    let mut notices = team.subscribe_board();
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    team.prove_regression_tool(&worker_id)
        .await
        .expect("start the red proof");
    let notice = next_notice(&mut notices, "regression proof for").await;
    assert!(notice.contains("red (fails without the fix)"), "{notice}");
    let check = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            worker
                .checks
                .into_iter()
                .find(|check| check.name == proving::RED_CHECK)
        })
    })
    .await;
    assert_eq!(check.status, "passed");
    assert_eq!(check.tip, tip);
    let detail = check.detail.unwrap_or_default();
    assert!(detail.contains("regression_proves_red"), "{detail}");
    let proven = team.worker(&worker_id).await.expect("worker");
    let inputs = team.proof_ctx().merge_inputs(&proven, &tip).await;
    assert!(inputs.regression_required, "{inputs:?}");
    assert!(inputs.regression_proven, "{inputs:?}");
    team.shutdown().await;
}

/// A regression test that still passes without the fix opens the high finding
/// naming the file, and the gate then refuses the merge.
#[tokio::test]
async fn not_red_outcome_opens_a_high_finding() {
    let (_root, _state, team, worker_id) = proof_fixture("proveNotRed01").await;
    let proofs = ScriptedProofs::new(proof::RedOutcome::NotRed {
        output: "test regression_proves_red ... ok".to_string(),
    });
    team.set_proof_runner_for_test(Arc::new(proofs));
    let mut notices = team.subscribe_board();
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    team.prove_regression_tool(&worker_id)
        .await
        .expect("start the red proof");
    let notice = next_notice(&mut notices, "regression proof for").await;
    assert!(
        notice.contains("NOT red, finding regression-not-red opened"),
        "{notice}"
    );
    let finding = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            worker
                .findings
                .into_iter()
                .find(|finding| finding.id == proving::NOT_RED_ID)
        })
    })
    .await;
    assert_eq!(finding.severity, "high");
    assert_eq!(finding.status, "open");
    assert_eq!(finding.title, "The regression test passes without the fix");
    assert_eq!(finding.file, "fix.rs");
    assert!(
        finding.detail.contains("the test does not reproduce the defect"),
        "{}",
        finding.detail
    );
    let inputs = team.proof_ctx().merge_inputs(&worker, &tip).await;
    assert!(inputs.regression_required, "{inputs:?}");
    assert!(!inputs.regression_proven, "{inputs:?}");
    team.shutdown().await;
}

/// The mutation tool is refused with the configuration hint when the project
/// configured no `[mutation]` table, and both proof tools are exposed.
#[tokio::test]
async fn mutation_tool_refuses_without_config() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let specs = team.lead_host_tools();
    for name in ["team_prove_regression", "team_mutation_check"] {
        assert!(
            specs.iter().any(|spec| spec.name == name),
            "{name} is exposed to the lead"
        );
    }
    assert_eq!(
        team.mutation_check_tool("mutationCfg01")
            .await
            .expect_err("no [mutation] table configured"),
        "configure [mutation] in .coding/checks.toml"
    );
    team.shutdown().await;
}

// --- The review fixes: claimRace, secondJobDropped, deleteDuringProof,
// parkedTrigger, steerTimeoutTrigger, proofPerTip, restartWhileProving,
// auditKindFilter ---

/// A claim for a worker whose turn just started is refused: no proof may run
/// underneath a turn that edits the same checkout (finding claimRace). The
/// refused claim leaves nothing behind — no claim, no marker.
#[tokio::test]
async fn claim_refuses_a_busy_worker() {
    let (_root, _state, team, worker_id) = proof_fixture("proveBusyRace1").await;
    team.update_worker(&worker_id, |current| {
        current.status = WorkerStatus::Working;
    })
    .await;
    let error = team
        .proof_ctx()
        .spawn(&worker_id, &[proving::ProofJob::Regression])
        .await
        .expect_err("a turn that just started is refused");
    assert!(error.contains("is busy"), "{error}");
    assert!(
        !team.proof_ctx().proving.is_active(&worker_id),
        "the refused claim is released"
    );
    assert!(
        !team.workspace_root.join(".coding/mnemo2/proving").join(format!("{worker_id}.json")).exists(),
        "the refused claim writes no marker"
    );
    team.shutdown().await;
}

/// After a claim, the message entry point refuses under the merge lock: the
/// claim and the turn start are serialized on it, so the guard cannot miss a
/// claim that happened between the lock and the check (finding claimRace).
#[tokio::test]
async fn message_after_claim_is_refused_under_lock() {
    let (_root, _state, team, worker_id) = proof_fixture("proveClaimLock1").await;
    assert!(team.proof_ctx().proving.hold_for_test(&worker_id));
    assert_eq!(
        team.message(&worker_id, "hello".to_string(), MessageSender::Lead)
            .await
            .expect_err("a message is refused while the proof runs"),
        proving::proving_error(&worker_id)
    );
    team.shutdown().await;
}

/// One claim runs both jobs a high-risk turn owes, in order: regression first,
/// then mutation — the second job is never dropped by the first claim (finding
/// secondJobDropped). Each job records its own result.
#[tokio::test]
async fn turn_end_runs_both_owed_proofs() {
    let (_root, _state, team, worker_id) = proof_fixture("proveBothJobs1").await;
    team.update_worker(&worker_id, |current| {
        current.review_risk = "high".to_string();
    })
    .await;
    let proofs = ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED".to_string(),
    });
    let prove_calls = proofs.prove_calls.clone();
    let mutate_calls = proofs.mutate_calls.clone();
    team.set_proof_runner_for_test(Arc::new(proofs));
    proving::spawn_turn_proofs(&team.proof_ctx(), worker_id.clone()).await;
    eventually(|| async {
        (prove_calls.load(Ordering::SeqCst) == 1 && mutate_calls.load(Ordering::SeqCst) == 1)
            .then_some(())
    })
    .await;
    eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            let red = worker
                .checks
                .iter()
                .any(|check| check.name == proving::RED_CHECK && check.status == "passed");
            let clean = worker.checks.iter().any(|check| {
                check.name == proving::MUTATION_CLEAN_CHECK && check.status == "passed"
            });
            (red && clean).then_some(())
        })
    })
    .await;
    // One claim, released when both jobs finished: the last record lands
    // before the guard drops, so the release is awaited, not assumed.
    eventually(|| async {
        (!team.proof_ctx().proving.is_active(&worker_id)).then_some(())
    })
    .await;
    team.shutdown().await;
}

/// Deleting a worker whose proof runs is refused with the proof's refusal
/// text: the deletion would trash the checkout the proof is restoring (finding
/// deleteDuringProof).
#[tokio::test]
async fn delete_refuses_while_proving() {
    let (_root, _state, team, worker_id) = proof_fixture("proveDelete1").await;
    assert!(team.proof_ctx().proving.hold_for_test(&worker_id));
    let outcome = team
        .delete_workers(std::slice::from_ref(&worker_id), true)
        .await
        .expect("the deletion flow runs and reports per worker");
    assert_eq!(outcome.results.len(), 1, "{:?}", outcome.results);
    assert_eq!(
        outcome.results[0].error.as_deref(),
        Some(proving::proving_error(&worker_id).as_str()),
        "the refused deletion names the proof"
    );
    team.worker(&worker_id)
        .await
        .expect("the proved worker is not deleted");
    team.shutdown().await;
}

/// Only an implementation worker can be proven: an audit worker's checkout
/// is the reviewer's, and its findings are the deliverable (finding
/// auditKindFilter).
#[tokio::test]
async fn proof_tools_refuse_audit_workers() {
    let (_root, _state, team, worker_id) = proof_fixture("proveAuditKind1").await;
    team.update_worker(&worker_id, |current| {
        current.kind = "audit".to_string();
    })
    .await;
    assert_eq!(
        team.prove_regression_tool(&worker_id)
            .await
            .expect_err("an audit worker is not proven"),
        "only implementation workers are proven"
    );
    assert_eq!(
        team.mutation_check_tool(&worker_id)
            .await
            .expect_err("an audit worker is not mutated"),
        "only implementation workers are proven"
    );
    team.shutdown().await;
}

/// A proof finding names its tip, so a worker that moves its tip is proven
/// again: the open finding is updated in place, and a Red result closes it as
/// fixed with the tip it was proven at (finding proofPerTip).
#[tokio::test]
async fn reproof_at_new_tip_runs_and_closes_old_finding() {
    let (_root, _state, team, worker_id) = proof_fixture("proveTipMove1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let first_tip = phase3::tip(&worker.worktree).await.expect("first tip");
    let proofs = ScriptedProofs::new(proof::RedOutcome::NotRed {
        output: "test regression_proves_red ... ok".to_string(),
    });
    team.set_proof_runner_for_test(Arc::new(proofs));
    team.prove_regression_tool(&worker_id)
        .await
        .expect("start the first proof");
    let finding = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            worker
                .findings
                .into_iter()
                .find(|finding| finding.id == proving::NOT_RED_ID && finding.status == "open")
        })
    })
    .await;
    assert_eq!(
        finding.detail.lines().next(),
        Some(format!("tip {first_tip}").as_str()),
        "the finding names the tip it was proven at: {}",
        finding.detail
    );
    // The worker commits again: the moved tip has no proof result, so the
    // re-proof is due and updates the same finding in place.
    std::fs::write(
        worker.worktree.join("fix.rs"),
        "fn regression_proves_red() {}\nfn more() {}\n",
    )
    .expect("the second worker change");
    run_git(&worker.worktree, &["add", "fix.rs"]);
    run_git(&worker.worktree, &["commit", "-m", "the second change"]);
    let second_tip = phase3::tip(&worker.worktree).await.expect("second tip");
    assert_ne!(first_tip, second_tip);
    team.set_proof_runner_for_test(Arc::new(ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED".to_string(),
    })));
    team.prove_regression_tool(&worker_id)
        .await
        .expect("start the re-proof");
    let (closed, check_tip) = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            let closed = worker.findings.iter().find(|finding| {
                finding.id == proving::NOT_RED_ID && finding.status == "fixed"
            })?;
            let tip = worker
                .checks
                .iter()
                .find(|check| check.name == proving::RED_CHECK && check.status == "passed")?
                .tip
                .clone();
            Some((closed.clone(), tip))
        })
    })
    .await;
    assert_eq!(
        closed.evidence.as_deref(),
        Some(format!("proven red at tip {second_tip}").as_str()),
        "the closed finding carries the proof"
    );
    assert_eq!(check_tip, second_tip, "the red check is stamped at the new tip");
    team.shutdown().await;
}

/// A finding closed `fixed` never waives the gate: fixed must be shown by the
/// red check at the tip being merged. Only a wontfix — a written reason —
/// waives (finding proofPerTip).
#[tokio::test]
async fn fixed_finding_does_not_waive_the_gate() {
    let (_root, _state, team, worker_id) = proof_fixture("proveFixedGate1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    let detail = format!("tip {tip}\nthe test does not reproduce the defect");
    team.update_worker(&worker_id, |current| {
        current.findings.push(Finding {
            id: proving::NOT_RED_ID.to_string(),
            severity: "high".to_string(),
            title: "The regression test passes without the fix".to_string(),
            detail: detail.clone(),
            file: "fix.rs".to_string(),
            line: 0,
            status: "fixed".to_string(),
            fix_commit: Some(tip.clone()),
            evidence: Some(format!("proven red at tip {tip}")),
            justification: None,
            category: None,
            enforce: None,
        });
    })
    .await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let fixed = team.proof_ctx().merge_inputs(&worker, &tip).await;
    assert!(fixed.regression_required, "{fixed:?}");
    assert!(!fixed.regression_proven, "{fixed:?}");
    assert!(!fixed.regression_waived, "a fixed finding never waives: {fixed:?}");
    let review = in_review_worker(Some(evidence()));
    let error = validate_merge(&review, "tip0001", &[], &full_lane(), &fixed)
        .expect_err("a fixed finding must not pass the gate");
    assert!(
        error.contains("not been proven red"),
        "the gate names the missing proof: {error}"
    );
    // The same finding resolved wontfix — a written reason — is the only
    // waiver.
    team.update_worker(&worker_id, |current| {
        if let Some(finding) = current
            .findings
            .iter_mut()
            .find(|finding| finding.id == proving::NOT_RED_ID)
        {
            finding.status = "wontfix".to_string();
            finding.justification =
                Some("the harness cannot run this test red".to_string());
        }
    })
    .await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let wontfix = team.proof_ctx().merge_inputs(&worker, &tip).await;
    assert!(wontfix.regression_waived, "{wontfix:?}");
    validate_merge(&review, "tip0001", &[], &full_lane(), &wontfix)
        .expect("a wontfix with a written reason waives the gate");
    team.shutdown().await;
}

/// A hard kill mid-proof leaves a claim marker; at open the same restore the
/// proof itself uses repairs the checkout back to the marker's tip. A marker
/// whose checkout moved past its tip is never touched (finding
/// restartWhileProving).
#[tokio::test]
async fn startup_repairs_an_interrupted_proof() {
    let (root, _state, team, worker_id) = proof_fixture("proveRepair1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    // An interrupted proof: the reverse-applied source never made it back.
    std::fs::write(
        worker.worktree.join("fix.rs"),
        "the reverse-applied remnant\n",
    )
    .expect("the dirty remnant");
    std::fs::write(worker.worktree.join("stray.txt"), "stray\n").expect("stray file");
    let marker = root
        .path()
        .join(".coding/mnemo2/proving")
        .join(format!("{worker_id}.json"));
    std::fs::create_dir_all(marker.parent().expect("marker dir")).expect("marker dir");
    std::fs::write(
        &marker,
        serde_json::json!({"tip": tip, "checkout": worker.worktree.to_string_lossy()})
            .to_string(),
    )
    .expect("the claim marker");
    let workers = vec![team.worker(&worker_id).await.expect("worker")];
    proving::repair_interrupted_proofs(root.path(), &workers).await;
    let status = phase3::git_value(&worker.worktree, &["status", "--porcelain", "-uall"])
        .await
        .expect("read the checkout status");
    assert_eq!(status, "", "the interrupted proof is repaired to its tip");
    assert!(!marker.exists(), "the processed marker is deleted");
    // A marker whose checkout moved past its tip is never touched: the HEAD
    // is some other commit's work, not an interrupted proof of this tip.
    run_git(&worker.worktree, &["checkout", "--", "fix.rs"]);
    run_git(
        &worker.worktree,
        &["commit", "--allow-empty", "-m", "past the marker"],
    );
    let moved_tip = phase3::tip(&worker.worktree).await.expect("moved tip");
    std::fs::write(
        &marker,
        serde_json::json!({"tip": tip, "checkout": worker.worktree.to_string_lossy()})
            .to_string(),
    )
    .expect("the stale marker");
    std::fs::write(worker.worktree.join("stray.txt"), "stray\n").expect("stray file");
    proving::repair_interrupted_proofs(root.path(), &workers).await;
    let status = phase3::git_value(&worker.worktree, &["status", "--porcelain", "-uall"])
        .await
        .expect("read the checkout status");
    assert!(
        status.contains("stray.txt"),
        "a checkout past the marker's tip ({moved_tip}) is never touched"
    );
    team.shutdown().await;
}

/// The proof fixture over the scripted engine: the same bug-fixing plan, proof
/// configuration and provisioned worker as [`proof_fixture`], but the LLM is
/// scripted, so a worker's real turn can be driven into the pump's settling
/// paths (findings parkedTrigger and steerTimeoutTrigger).
///
/// The team's own session spawn sets no run limits and keeps its steer flag
/// inside the pump, so the tests wire the session and the real pump themselves
/// through [`manual_pump_worker`].
async fn scripted_proof_fixture(
    id: &str,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<TeamRuntime>,
    String,
) {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
    std::fs::create_dir_all(root.path().join(".coding")).expect("coding dir");
    std::fs::write(
        root.path().join(".coding/checks.toml"),
        "[regression]\ncommand = \"cargo test -- {name}\"\nran = \"{name} ... \"\n\n[mutation]\ncommand = \"cargo mutants --in-diff {diff} --output {out}\"\nmissed = \"{out}/missed.txt\"\n",
    )
    .expect("checks.toml");
    std::fs::write(
        config.path().join("config.toml"),
        "[general]\ndefault_provider = \"test\"\ndefault_model = \"scripted-a\"\n",
    )
    .expect("config.toml");
    std::fs::write(
        config.path().join("endpoints.toml"),
        "[[endpoint]]\nname = \"test\"\nkind = \"local\"\nbase_url = \"http://127.0.0.1:9/v1/\"\nmodels = [\"scripted-a\"]\n",
    )
    .expect("endpoints.toml");
    TeamPersistence::new(state.path())
        .save(&PersistedTeam {
            workers: Vec::new(),
            slots: Some(2),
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
    .provider(Arc::new(ScriptedLlm::new(Vec::new())))
    .start()
    .await
    .expect("start the scripted engine");
    let team = Arc::new(
        TeamRuntime::open(TeamRuntimeOptions {
            engine: Arc::new(engine),
            workspace_root: root.path().to_path_buf(),
            state_dir: state.path().to_path_buf(),
            config_dir: config.path().to_path_buf(),
            classifier: None,
            routing_log_path: Some(state.path().join("dispatch_routing.jsonl")),
            slots: Some(2),
            models: Vec::new(),
            pricing: Vec::new(),
        })
        .await
        .expect("open the scripted team"),
    );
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
    team.attach_board(Arc::new(board));
    let worker = provision_pool_worker(&team, id).await;
    std::fs::write(
        worker.worktree.join("fix.rs"),
        "fn regression_proves_red() {}\n",
    )
    .expect("worker change");
    run_git(&worker.worktree, &["add", "fix.rs"]);
    run_git(&worker.worktree, &["commit", "-m", "add the regression test"]);
    team.update_worker(&worker.id, |current| {
        current.plan_id = Some(plan.id.clone());
        current.plan_step = Some(1);
        current.status = WorkerStatus::Completed;
    })
    .await;
    (root, state, config, team, worker.id)
}

/// Spawn one worker session directly on the scripted engine — with `limits`,
/// which the team's own spawn path never sets — wire the REAL pump over it,
/// with the pump's own steer flag preset, then prompt it. The handles are the
/// team's own, exactly as `start_worker` wires them. The session stays with
/// the team's live map: the engine's session handle has no `Clone`, so the
/// pump and the live map share one `SharedWorkerSession`.
async fn manual_pump_worker(
    team: &Arc<TeamRuntime>,
    worker: &WorkerRecord,
    limits: Option<mnemo::headless::SessionLimits>,
    steer_pending: bool,
) {
    let generation = team.generation.fetch_add(1, Ordering::SeqCst) + 1;
    team.update_worker(&worker.id, |current| {
        current.generation = generation;
    })
    .await;
    let session = team
        .engine()
        .expect("the team's engine")
        .spawn(mnemo::headless::SpawnOptions {
            name: Some(worker.name.clone()),
            model: None,
            reasoning_effort: None,
            worktree: Some(worker.worktree.clone()),
            check_commands: Vec::new(),
            permissions: Some(mnemo::agent::policy::PermissionPolicy::OverridePermissions),
            policy: None,
            resume: None,
            limits,
            host_tools: Vec::new(),
            external_policy: None,
            guardrails: None,
            trace_identity: Some(TeamRuntime::worker_trace_identity(worker)),
            pinned_task: None,
            skip_turn_routing: true,
        })
        .await
        .expect("spawn the scripted session");
    let session: SharedWorkerSession = Arc::new(LocalWorkerSession::new(session));
    let busy = Arc::new(AtomicBool::new(false));
    let receiver = session.events();
    let strikes = Arc::new(Mutex::new(route_question::Strikes::new(NUDGE_STRIKE_LIMIT)));
    let steer = Arc::new(AtomicBool::new(steer_pending));
    let pump = tokio::spawn(pump_worker(
        worker.id.clone(),
        generation,
        session.clone(),
        receiver,
        team.events.clone(),
        busy.clone(),
        team.messages.clone(),
        team.records.clone(),
        team.usage.clone(),
        team.save_lock.clone(),
        team.pricing.clone(),
        team.merge_lock.clone(),
        Arc::new(Vec::new()),
        team.persistence.clone(),
        team.routing_log_path.clone(),
        team.routing.clone(),
        team.signals.clone(),
        strikes.clone(),
        steer.clone(),
        team.models.clone(),
        team.tiers.clone(),
        team.live.clone(),
        team.fail_next_close.clone(),
        team.board(),
        team.proof_ctx(),
        team.usage_limits(),
    ));
    session
        .send(mnemo::headless::SessionCommand::Prompt {
            text: "do the work".to_string(),
            images: Vec::new(),
        })
        .await
        .expect("prompt the session");
    team.live.lock().await.insert(
        worker.id.clone(),
        LiveWorker {
            session,
            pump,
            cleanup_retry_only: false,
            busy,
            strikes,
            steer_pending: steer,
        },
    );
}

/// A turn that parks on a run limit did not finish its work: no proof runs,
/// even though the plan, the diff and the missing red check would owe one
/// (finding parkedTrigger).
#[tokio::test]
async fn parked_turn_end_triggers_no_proof() {
    let (_root, _state, _config, team, worker_id) =
        scripted_proof_fixture("proveParkedEnd1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let proofs = ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED".to_string(),
    });
    let prove_calls = proofs.prove_calls.clone();
    team.set_proof_runner_for_test(Arc::new(proofs));
    manual_pump_worker(
        &team,
        &worker,
        Some(mnemo::headless::SessionLimits {
            max_turns: Some(0),
            ..Default::default()
        }),
        false,
    )
    .await;
    // The park settles with the limit error; the turn never reads Completed.
    eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            worker
                .error
                .as_deref()
                .is_some_and(|error| error.contains("limit before finishing"))
                .then_some(())
        })
    })
    .await;
    // Past the steer follow-up grace, so a wrongly parked trigger had its
    // chance.
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(
        prove_calls.load(Ordering::SeqCst),
        0,
        "a parked turn never triggered its proof"
    );
    assert!(
        !team.proof_ctx().proving.is_active(&worker_id),
        "no claim was taken"
    );
    let worker = team.worker(&worker_id).await.expect("worker");
    assert!(
        !worker.checks.iter().any(|check| check.name == proving::RED_CHECK),
        "the parked turn recorded no red check"
    );
    team.shutdown().await;
}

/// A steered turn end the follow-up deadline settles as Completed owes its
/// proof like any other turn end — the deadline branch continues and never
/// reaches the natural trigger below it (finding steerTimeoutTrigger).
#[tokio::test]
async fn steer_timeout_completion_triggers_proof() {
    let (_root, _state, _config, team, worker_id) =
        scripted_proof_fixture("proveSteerGrace1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    let proofs = ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED".to_string(),
    });
    let prove_calls = proofs.prove_calls.clone();
    team.set_proof_runner_for_test(Arc::new(proofs));
    manual_pump_worker(&team, &worker, None, true).await;
    // The held finish settles through the deadline, which fires the trigger.
    eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            worker
                .checks
                .iter()
                .find(|check| {
                    check.name == proving::RED_CHECK
                        && check.status == "passed"
                        && check.tip == tip
                })
                .map(|_| ())
        })
    })
    .await;
    assert_eq!(prove_calls.load(Ordering::SeqCst), 1, "the proof ran once");
    let worker = team.worker(&worker_id).await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed, "{worker:?}");
    team.shutdown().await;
}

// --- The delta review fixes: staleWaiver, mutantIds, cleanupDuringProof,
// engineTurnUnderClaim, reviewDropsProofFindings, spdxHeader ---

/// A wontfix waives the gate only for the tip its finding names: the same
/// wontfix at an earlier tip does not cover a later one (finding staleWaiver).
#[tokio::test]
async fn waiver_is_scoped_to_its_tip() {
    let (_root, _state, team, worker_id) = proof_fixture("proveWaiverTip1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    let detail =
        "tip 0000000000000000000000000000000000000000\nthe harness cannot run this red".to_string();
    team.update_worker(&worker_id, |current| {
        current.findings.push(Finding {
            id: proving::INCONCLUSIVE_ID.to_string(),
            severity: "low".to_string(),
            title: "The regression test could not be proven red".to_string(),
            detail: detail.clone(),
            file: "fix.rs".to_string(),
            line: 0,
            status: "wontfix".to_string(),
            fix_commit: None,
            evidence: None,
            justification: Some("the harness cannot run this red".to_string()),
            category: None,
            enforce: None,
        });
    })
    .await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let stale = team.proof_ctx().merge_inputs(&worker, &tip).await;
    assert!(!stale.regression_waived, "a wontfix for an earlier tip does not waive: {stale:?}");
    // The same wontfix, written for the tip being merged, waives.
    team.update_worker(&worker_id, |current| {
        if let Some(finding) = current
            .findings
            .iter_mut()
            .find(|finding| finding.id == proving::INCONCLUSIVE_ID)
        {
            finding.detail = format!("tip {tip}\nthe harness cannot run this red");
        }
    })
    .await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let current = team.proof_ctx().merge_inputs(&worker, &tip).await;
    assert!(current.regression_waived, "a wontfix for this tip waives: {current:?}");
    team.shutdown().await;
}

/// A NotRed proof at a new tip re-opens the proof finding the lead closed at
/// the earlier tip: the closure described that tip, and the re-opened
/// finding's detail names the new one (finding staleWaiver).
#[tokio::test]
async fn not_red_at_new_tip_reopens_closed_finding() {
    let (_root, _state, team, worker_id) = proof_fixture("proveReopen1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let first_tip = phase3::tip(&worker.worktree).await.expect("first tip");
    let proofs = ScriptedProofs::new(proof::RedOutcome::NotRed {
        output: "test regression_proves_red ... ok".to_string(),
    });
    team.set_proof_runner_for_test(Arc::new(proofs));
    team.prove_regression_tool(&worker_id)
        .await
        .expect("start the first proof");
    eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            worker
                .findings
                .iter()
                .find(|finding| finding.id == proving::NOT_RED_ID && finding.status == "open")
                .map(|_| ())
        })
    })
    .await;
    // The lead resolves it wontfix — for the first tip.
    team.update_worker(&worker_id, |current| {
        if let Some(finding) = current
            .findings
            .iter_mut()
            .find(|finding| finding.id == proving::NOT_RED_ID)
        {
            finding.status = "wontfix".to_string();
            finding.justification = Some("the harness cannot run this red".to_string());
        }
    })
    .await;
    std::fs::write(
        worker.worktree.join("fix.rs"),
        "fn regression_proves_red() {}\nfn more() {}\n",
    )
    .expect("the second worker change");
    run_git(&worker.worktree, &["add", "fix.rs"]);
    run_git(&worker.worktree, &["commit", "-m", "the second change"]);
    let second_tip = phase3::tip(&worker.worktree).await.expect("second tip");
    assert_ne!(first_tip, second_tip);
    team.set_proof_runner_for_test(Arc::new(ScriptedProofs::new(
        proof::RedOutcome::NotRed {
            output: "test regression_proves_red ... ok".to_string(),
        },
    )));
    team.prove_regression_tool(&worker_id)
        .await
        .expect("start the re-proof");
    let reopened = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            let matches: Vec<_> = worker
                .findings
                .iter()
                .filter(|finding| finding.id == proving::NOT_RED_ID)
                .collect();
            (matches.len() == 1
                && matches[0].status == "open"
                && matches[0].detail.lines().next() == Some(format!("tip {second_tip}").as_str()))
                .then_some(matches[0].clone())
        })
    })
    .await;
    assert!(
        reopened.justification.is_none() && reopened.evidence.is_none() && reopened.fix_commit.is_none(),
        "the re-open clears the earlier tip's resolution: {reopened:?}"
    );
    team.shutdown().await;
}

/// A mutant finding's id is its content, not its position: the same uncaught
/// change keeps one finding across runs, and a different change never reuses
/// it (finding mutantIds).
#[test]
fn mutant_ids_are_stable_by_content() {
    let same = proving::mutant_id("src/fix.rs", "x == 1");
    assert_eq!(same, proving::mutant_id("src/fix.rs", "x == 1"));
    assert_ne!(same, proving::mutant_id("src/fix.rs", "x == 2"));
    assert_ne!(same, proving::mutant_id("src/other.rs", "x == 1"));
    let suffix = same.strip_prefix("mutant-").expect("the id carries its prefix");
    assert_eq!(suffix.len(), 8, "{same}");
    assert!(
        suffix.chars().all(|digit| digit.is_ascii_hexdigit() && !digit.is_ascii_uppercase()),
        "{same}"
    );
}

/// A later mutation run opens the newly uncaught mutants and closes the ones
/// it no longer reports; a mutant it reports again keeps its finding (finding
/// mutantIds).
#[tokio::test]
async fn later_run_reports_new_mutant_and_closes_gone_one() {
    let (_root, _state, team, worker_id) = proof_fixture("proveMutantIds1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    let mutant = |line: u32, text: &str| proof::Mutant {
        file: "src/fix.rs".to_string(),
        line,
        text: text.to_string(),
    };
    team.set_proof_runner_for_test(Arc::new(ScriptedProofs::with_mutants(vec![
        mutant(1, "x == 1"),
        mutant(2, "y == 2"),
    ])));
    team.mutation_check_tool(&worker_id)
        .await
        .expect("start the first mutation run");
    eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            let open: Vec<_> = worker
                .findings
                .iter()
                .filter(|finding| finding.id.starts_with("mutant-") && finding.status == "open")
                .collect();
            (open.len() == 2).then_some(())
        })
    })
    .await;
    // The first run's job still holds its claim while it records: wait for
    // the release, so the second run's claim is not refused.
    eventually(|| async {
        (!team.proof_ctx().proving.is_active(&worker_id)).then_some(())
    })
    .await;
    team.set_proof_runner_for_test(Arc::new(ScriptedProofs::with_mutants(vec![
        mutant(2, "y == 2"),
        mutant(3, "z == 3"),
    ])));
    team.mutation_check_tool(&worker_id)
        .await
        .expect("start the second mutation run");
    let worker = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            let gone = worker.findings.iter().find(|finding| {
                finding.title == "No test catches: x == 1" && finding.status == "fixed"
            })?;
            let kept = worker.findings.iter().find(|finding| {
                finding.title == "No test catches: y == 2" && finding.status == "open"
            })?;
            let fresh = worker.findings.iter().find(|finding| {
                finding.title == "No test catches: z == 3" && finding.status == "open"
            })?;
            Some((gone.clone(), kept.clone(), fresh.clone()))
        })
    })
    .await;
    assert_eq!(
        worker.0.evidence.as_deref(),
        Some(format!("not reported at tip {tip}").as_str()),
        "the closed mutant names the tip it stopped being reported at"
    );
    assert!(
        worker.2.detail.lines().next() == Some(format!("tip {tip}").as_str()),
        "the new mutant's finding names its tip: {}",
        worker.2.detail
    );
    team.shutdown().await;
}

/// Cleanup skips a worker whose proof is running and says so with the proof's
/// refusal text; the checkout survives (finding cleanupDuringProof).
#[tokio::test]
async fn cleanup_skips_a_proving_worker() {
    let (_root, _state, team, worker_id) = proof_fixture("proveCleanup1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    // cleanup_workspace loads the ledger from disk, so the fixture's
    // Completed status must be persisted for the worker to reach the
    // cleanup eligibility checks.
    team.persist().await.expect("persist the ledger");
    assert!(team.proof_ctx().proving.hold_for_test(&worker_id));
    let report = team.cleanup().await.expect("cleanup runs");
    assert!(
        report
            .skipped
            .iter()
            .any(|entry| entry.contains(&proving::proving_error(&worker_id))),
        "the skipped worker is reported with the proving text: {:?}",
        report.skipped
    );
    assert!(
        worker.worktree.join("fix.rs").exists(),
        "the proved checkout is not removed"
    );
    team.shutdown().await;
}

/// The claim's second look: a job whose worker became busy under the claim
/// ends with the skip notice and never runs its proof (finding
/// engineTurnUnderClaim).
#[tokio::test]
async fn job_skips_when_worker_became_busy() {
    let (_root, _state, _config, team, worker_id) =
        scripted_proof_fixture("proveBusyMidJob1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let proofs = ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED".to_string(),
    });
    let prove_calls = proofs.prove_calls.clone();
    team.set_proof_runner_for_test(Arc::new(proofs));
    // The scripted turn ends Completed, which triggers its owed proof: wait
    // for that one to finish and release its claim before the test holds
    // the claim and flips the busy flag.
    manual_pump_worker(&team, &worker, None, false).await;
    eventually(|| async {
        (prove_calls.load(Ordering::SeqCst) == 1).then_some(())
    })
    .await;
    eventually(|| async {
        (!team.proof_ctx().proving.is_active(&worker_id)).then_some(())
    })
    .await;
    assert!(team.proof_ctx().proving.hold_for_test(&worker_id));
    team.live
        .lock()
        .await
        .get(&worker_id)
        .expect("the live session")
        .busy
        .store(true, Ordering::SeqCst);
    let notice = team.proof_ctx().run_regression(&worker_id).await;
    assert!(
        notice.contains("skipped: the worker started a turn"),
        "the skip notice names what happened: {notice}"
    );
    assert_eq!(
        prove_calls.load(Ordering::SeqCst),
        1,
        "the busy job never ran its proof"
    );
    team.live
        .lock()
        .await
        .get(&worker_id)
        .expect("the live session")
        .busy
        .store(false, Ordering::SeqCst);
    team.shutdown().await;
}

/// A review whose findings list does not mention an open proof finding keeps
/// it: Mnemo2 generated it, and only the proof or an explicit resolution
/// closes it (finding reviewDropsProofFindings).
#[tokio::test]
async fn review_keeps_unmentioned_proof_findings() {
    let (_root, _state, team, worker_id) = proof_fixture("proveReviewKeep1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    team.update_worker(&worker_id, |current| {
        current.findings.push(Finding {
            id: proving::NOT_RED_ID.to_string(),
            severity: "high".to_string(),
            title: "The regression test passes without the fix".to_string(),
            detail: format!("tip {tip}\nthe test does not reproduce the defect"),
            file: "fix.rs".to_string(),
            line: 0,
            status: "open".to_string(),
            fix_commit: None,
            evidence: None,
            justification: None,
            category: None,
            enforce: None,
        });
    })
    .await;
    team.review(
        &worker_id,
        "the lead's fresh review".into(),
        vec![open_finding("lead-finding")],
        evidence(),
    )
    .await
    .expect("the review records");
    let reviewed = team.worker(&worker_id).await.expect("worker");
    assert!(
        reviewed
            .findings
            .iter()
            .any(|finding| finding.id == "lead-finding"),
        "the lead's finding is recorded: {:?}",
        reviewed.findings
    );
    let kept = reviewed
        .findings
        .iter()
        .find(|finding| finding.id == proving::NOT_RED_ID)
        .expect("the unmentioned proof finding survives the review");
    assert_eq!(kept.status, "open", "the proof finding stays open");
    team.shutdown().await;
}

// --- The mutation-lifecycle delta fixes: mutantCloseOnEmpty, mutantCapClose,
// mutantMoreStale, mutantWontfixReopen ---

/// One scripted mutation round: run it and wait for its claim to drop, so the
/// next round's claim is never refused.
async fn run_mutation_round(
    team: &Arc<TeamRuntime>,
    worker_id: &str,
    mutants: Vec<proof::Mutant>,
) {
    team.set_proof_runner_for_test(Arc::new(ScriptedProofs::with_mutants(mutants)));
    team.mutation_check_tool(worker_id)
        .await
        .expect("start the mutation run");
    // `spawn` claims before it returns, so the release is what to wait for.
    eventually(|| async {
        (!team.proof_ctx().proving.is_active(worker_id)).then_some(())
    })
    .await;
}

/// A mutant the scripted run reports.
fn scripted_mutant(line: u32, text: &str) -> proof::Mutant {
    proof::Mutant {
        file: "src/fix.rs".to_string(),
        line,
        text: text.to_string(),
    }
}

/// A run that catches everything closes the previous run's mutant findings —
/// they are no longer reported — and records the clean check (findings
/// mutantCloseOnEmpty and mutantMoreStale).
#[tokio::test]
async fn empty_mutation_run_closes_previous_mutants() {
    let (_root, _state, team, worker_id) = proof_fixture("proveMutantEmpty1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    run_mutation_round(
        &team,
        &worker_id,
        vec![scripted_mutant(1, "x == 1"), scripted_mutant(2, "y == 2")],
    )
    .await;
    run_mutation_round(&team, &worker_id, Vec::new()).await;
    let worker = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            let closed = worker.findings.iter().filter(|finding| {
                finding.id.starts_with("mutant-") && finding.status == "fixed"
            });
            let clean = worker
                .checks
                .iter()
                .any(|check| check.name == proving::MUTATION_CLEAN_CHECK && check.status == "passed");
            (closed.count() == 2 && clean).then_some(worker)
        })
    })
    .await;
    for finding in worker
        .findings
        .iter()
        .filter(|finding| finding.id.starts_with("mutant-"))
    {
        assert_eq!(
            finding.evidence.as_deref(),
            Some(format!("not reported at tip {tip}").as_str()),
            "the closed mutant names the tip that caught it: {finding:?}"
        );
    }
    assert!(
        worker
            .checks
            .iter()
            .any(|check| check.name == proving::MUTATION_CLEAN_CHECK && check.status == "passed"),
        "the clean check is recorded"
    );
    team.shutdown().await;
}

/// A mutant still uncaught past the 20-finding cap is not closed: the reported
/// set is every mutant of the run, not the capped list (finding mutantCapClose).
#[tokio::test]
async fn mutant_past_cap_is_not_closed() {
    let (_root, _state, team, worker_id) = proof_fixture("proveMutantCap1").await;
    // Run 1: three mutants, A first, so its finding exists and is open.
    run_mutation_round(
        &team,
        &worker_id,
        vec![
            scripted_mutant(1, "a == 1"),
            scripted_mutant(2, "b == 2"),
            scripted_mutant(3, "c == 3"),
        ],
    )
    .await;
    let first = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            worker
                .findings
                .iter()
                .find(|finding| finding.title == "No test catches: a == 1")
                .filter(|finding| finding.status == "open")
                .cloned()
        })
    })
    .await;
    // Run 2: 21 mutants with A LAST, so A is past the cap and gets no finding
    // of its own this run.
    let mut mutants: Vec<proof::Mutant> = (10..30)
        .map(|line| scripted_mutant(line, &format!("m{line} == {line}")))
        .collect();
    mutants.truncate(20);
    mutants.push(scripted_mutant(1, "a == 1"));
    assert_eq!(mutants.len(), 21);
    run_mutation_round(&team, &worker_id, mutants).await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let after = worker
        .findings
        .iter()
        .find(|finding| finding.id == first.id)
        .expect("A's finding survives the second run");
    assert_eq!(
        after.status, "open",
        "a mutant past the cap is still uncaught: {after:?}"
    );
    assert!(
        worker
            .findings
            .iter()
            .any(|finding| finding.id == "mutant-more" && finding.status == "open"),
        "the overflowing run keeps its overflow finding: {:?}",
        worker.findings
    );
    team.shutdown().await;
}

/// The overflow marker closes when a run no longer overflows (finding
/// mutantMoreStale).
#[tokio::test]
async fn mutant_more_closes_when_overflow_ends() {
    let (_root, _state, team, worker_id) = proof_fixture("proveMutantMore1").await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    let overflow: Vec<proof::Mutant> = (100..125)
        .map(|line| scripted_mutant(line, &format!("o{line} == {line}")))
        .collect();
    assert_eq!(overflow.len(), 25);
    run_mutation_round(&team, &worker_id, overflow).await;
    let marker = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            worker
                .findings
                .iter()
                .find(|finding| finding.id == "mutant-more")
                .filter(|finding| finding.status == "open")
                .cloned()
        })
    })
    .await;
    assert!(
        marker.title.contains("5 more uncaught changes"),
        "{marker:?}"
    );
    // 15 mutants: no overflow any more.
    let fits: Vec<proof::Mutant> = (100..115)
        .map(|line| scripted_mutant(line, &format!("o{line} == {line}")))
        .collect();
    run_mutation_round(&team, &worker_id, fits).await;
    let closed = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            worker
                .findings
                .iter()
                .find(|finding| finding.id == "mutant-more")
                .filter(|finding| finding.status == "fixed")
                .cloned()
        })
    })
    .await;
    assert_eq!(
        closed.evidence.as_deref(),
        Some(format!("not reported at tip {tip}").as_str()),
        "{closed:?}"
    );
    team.shutdown().await;
}

/// A mutant finding the lead resolved wontfix is never reopened by a later
/// run: the justification is about that code change, which its id names
/// (finding mutantWontfixReopen).
#[tokio::test]
async fn wontfix_mutant_survives_rerun() {
    let (_root, _state, team, worker_id) = proof_fixture("proveMutantWontfix1").await;
    run_mutation_round(&team, &worker_id, vec![scripted_mutant(1, "a == 1")]).await;
    let open = eventually(|| async {
        team.worker(&worker_id).await.ok().and_then(|worker| {
            worker
                .findings
                .iter()
                .find(|finding| {
                    finding.title == "No test catches: a == 1" && finding.status == "open"
                })
                .cloned()
        })
    })
    .await;
    team.update_worker(&worker_id, |current| {
        if let Some(finding) = current
            .findings
            .iter_mut()
            .find(|finding| finding.id == open.id)
        {
            finding.status = "wontfix".to_string();
            finding.justification = Some("the branch is unreachable under test".to_string());
        }
    })
    .await;
    // The same mutant reported again.
    run_mutation_round(&team, &worker_id, vec![scripted_mutant(1, "a == 1")]).await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let after = worker
        .findings
        .iter()
        .find(|finding| finding.id == open.id)
        .expect("the finding survives");
    assert_eq!(after.status, "wontfix", "{after:?}");
    assert_eq!(
        after.justification.as_deref(),
        Some("the branch is unreachable under test"),
        "the lead's justification is untouched"
    );
    team.shutdown().await;
}
// --- The quiet mutation check: a run that cannot run is a notice, and a turn
// that owes nothing new starts no run (decision 2026-11-19) ---

/// The error a run against a machine without the mutation tool leaves: no
/// missed-mutant file, and the shell's own missing-command line.
const MISSING_MUTATION_TOOL: &str = "the mutation run wrote no missed-mutant file at \
     C:\\tmp\\missed.txt: the system cannot find the file specified\n\
     error: no such command: `mutants`";

/// A worker in `proof_fixture` that owes the mutation run: its review risk is
/// high, which is what triggers the automatic run.
async fn high_risk(team: &TeamRuntime, worker_id: &str) {
    team.update_worker(worker_id, |current| {
        current.review_risk = "high".to_string();
    })
    .await;
}

/// Every notice text already queued for the test.
fn notice_texts(
    receiver: &mut tokio::sync::broadcast::Receiver<BoardSignal>,
) -> Vec<String> {
    let mut texts = Vec::new();
    while let Ok(signal) = receiver.try_recv() {
        if let BoardSignal::Notice { text, .. } = signal {
            texts.push(text);
        }
    }
    texts
}

/// The first queued notice whose text contains `needle`. Every proof sends its
/// notice before it releases the claim, so a caller that waited for the claim
/// to end finds it here.
fn notice_with(
    receiver: &mut tokio::sync::broadcast::Receiver<BoardSignal>,
    needle: &str,
) -> Option<String> {
    notice_texts(receiver)
        .into_iter()
        .find(|text| text.contains(needle))
}

/// A missing mutation tool is a notice, not a worker error: the run could not
/// run, which says nothing about the worker (decision 2026-11-19). The
/// automatic run names it once per session; the lead's own request is always
/// answered, even about a tool already reported.
#[tokio::test]
async fn missing_mutation_tool_is_a_notice_not_a_worker_error() {
    let (_root, _state, team, worker_id) = proof_fixture("proveMutantMissing1").await;
    high_risk(&team, &worker_id).await;
    let proofs = ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED".to_string(),
    })
    .with_mutate_error(MISSING_MUTATION_TOOL.to_string());
    let mutate_calls = proofs.mutate_calls.clone();
    team.set_proof_runner_for_test(Arc::new(proofs));
    let mut notices = team.subscribe_board();
    proving::spawn_turn_proofs(&team.proof_ctx(), worker_id.clone()).await;
    eventually(|| async { (!team.proof_ctx().proving.is_active(&worker_id)).then_some(()) }).await;
    assert_eq!(mutate_calls.load(Ordering::SeqCst), 1);
    let notice = notice_with(&mut notices, "not installed")
        .expect("the lead is told the tool is missing");
    assert!(notice.contains("cargo install cargo-mutants"), "{notice}");
    assert!(
        notice.contains("no such command"),
        "the notice names the line that said so: {notice}"
    );
    let worker = team.worker(&worker_id).await.expect("worker");
    assert!(
        worker.error.is_none(),
        "a missing tool is not a worker error: {:?}",
        worker.error
    );
    assert!(
        worker.findings.is_empty(),
        "a run that could not run opens no finding: {:?}",
        worker.findings
    );

    // A new tip is worth a second automatic run, but the session already named
    // the missing tool: no second notice.
    let worker = team.worker(&worker_id).await.expect("worker");
    std::fs::write(worker.worktree.join("later.rs"), "fn later() {}\n").expect("source change");
    run_git(&worker.worktree, &["add", "later.rs"]);
    run_git(
        &worker.worktree,
        &["commit", "-m", "a later source change"],
    );
    proving::spawn_turn_proofs(&team.proof_ctx(), worker_id.clone()).await;
    eventually(|| async { (!team.proof_ctx().proving.is_active(&worker_id)).then_some(()) }).await;
    assert_eq!(
        mutate_calls.load(Ordering::SeqCst),
        2,
        "the new tip really reaches the runner"
    );
    let seen = notice_texts(&mut notices);
    assert!(
        seen.iter().all(|text| !text.contains("not installed")),
        "the automatic run repeats no missing-tool notice: {seen:?}"
    );

    // The lead's own request is answered even about a tool already reported.
    team.mutation_check_tool(&worker_id)
        .await
        .expect("the lead's own mutation run starts");
    eventually(|| async { (!team.proof_ctx().proving.is_active(&worker_id)).then_some(()) }).await;
    let notice = notice_with(&mut notices, "not installed")
        .expect("the lead's request is answered");
    assert!(notice.contains("cargo install cargo-mutants"), "{notice}");
    assert_eq!(mutate_calls.load(Ordering::SeqCst), 3);
    team.shutdown().await;
}

/// A mutation run that fails while leaving the checkout clean is a notice: the
/// worker is not at fault for a command that could not run (decision
/// 2026-11-19).
#[tokio::test]
async fn failed_mutation_run_with_clean_checkout_is_a_notice() {
    let (_root, _state, team, worker_id) = proof_fixture("proveMutantFail1").await;
    high_risk(&team, &worker_id).await;
    let proofs = ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED".to_string(),
    })
    .with_mutate_error(
        "the mutation run wrote no missed-mutant file at C:\\tmp\\missed.txt: \
         the process exited with code 2"
            .to_string(),
    );
    team.set_proof_runner_for_test(Arc::new(proofs));
    let mut notices = team.subscribe_board();
    proving::spawn_turn_proofs(&team.proof_ctx(), worker_id.clone()).await;
    eventually(|| async { (!team.proof_ctx().proving.is_active(&worker_id)).then_some(()) }).await;
    let notice = notice_with(&mut notices, "could not run").expect("the failed run is a notice");
    assert!(
        notice.contains("the mutation run wrote no missed-mutant file"),
        "{notice}"
    );
    let worker = team.worker(&worker_id).await.expect("worker");
    assert!(
        worker.error.is_none(),
        "a failed run with a clean checkout is not a worker error: {:?}",
        worker.error
    );
    team.shutdown().await;
}

/// A run that leaves the checkout dirty is still the worker's error: the
/// checkout itself is off its tip, which is what `fail` was written for.
#[tokio::test]
async fn mutation_run_leaving_a_dirty_checkout_still_fails_the_worker() {
    let (_root, _state, team, worker_id) = proof_fixture("proveMutantDirty1").await;
    high_risk(&team, &worker_id).await;
    let proofs = ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED".to_string(),
    })
    .with_dirty_mutate_error("the mutation run changed the checkout".to_string());
    team.set_proof_runner_for_test(Arc::new(proofs));
    proving::spawn_turn_proofs(&team.proof_ctx(), worker_id.clone()).await;
    let worker = eventually(|| async {
        team.worker(&worker_id)
            .await
            .ok()
            .and_then(|worker| worker.error.is_some().then_some(worker))
    })
    .await;
    assert_eq!(
        worker.error.as_deref(),
        Some("the mutation run changed the checkout")
    );
    team.shutdown().await;
}

/// A second turn end at the same tip starts no second mutation run: the session
/// already mutated that tip (decision 2026-11-19).
#[tokio::test]
async fn automatic_mutation_skips_an_unchanged_tip() {
    let (_root, _state, team, worker_id) = proof_fixture("proveMutantSameTip1").await;
    high_risk(&team, &worker_id).await;
    let proofs = ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED".to_string(),
    });
    let mutate_calls = proofs.mutate_calls.clone();
    team.set_proof_runner_for_test(Arc::new(proofs));
    proving::spawn_turn_proofs(&team.proof_ctx(), worker_id.clone()).await;
    eventually(|| async { (mutate_calls.load(Ordering::SeqCst) == 1).then_some(()) }).await;
    eventually(|| async { (!team.proof_ctx().proving.is_active(&worker_id)).then_some(()) }).await;

    proving::spawn_turn_proofs(&team.proof_ctx(), worker_id.clone()).await;
    // A second run would reach the runner well inside this window; the tip it
    // would mutate is the one the session already did, so none may start.
    for _ in 0..160 {
        if mutate_calls.load(Ordering::SeqCst) != 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        mutate_calls.load(Ordering::SeqCst),
        1,
        "the tip was already mutated in this session"
    );
    let worker = team.worker(&worker_id).await.expect("worker");
    assert!(worker.error.is_none(), "{:?}", worker.error);
    team.shutdown().await;
}

/// A change of only test files starts no automatic mutation run: there is no
/// new code for the tool to change. The lead's own request still runs
/// (decision 2026-11-19).
#[tokio::test]
async fn automatic_mutation_skips_a_test_only_change() {
    let (_root, _state, team, worker_id) =
        proof_fixture_with_change("proveMutantTests1", "tests/x.rs").await;
    high_risk(&team, &worker_id).await;
    let proofs = ScriptedProofs::new(proof::RedOutcome::Red {
        output: "test regression_proves_red ... FAILED".to_string(),
    });
    let mutate_calls = proofs.mutate_calls.clone();
    team.set_proof_runner_for_test(Arc::new(proofs));
    proving::spawn_turn_proofs(&team.proof_ctx(), worker_id.clone()).await;
    eventually(|| async { (!team.proof_ctx().proving.is_active(&worker_id)).then_some(()) }).await;
    assert_eq!(
        mutate_calls.load(Ordering::SeqCst),
        0,
        "a test-only change is not mutated"
    );
    team.mutation_check_tool(&worker_id)
        .await
        .expect("the lead asked for the run");
    eventually(|| async { (mutate_calls.load(Ordering::SeqCst) == 1).then_some(()) }).await;
    team.shutdown().await;
}

/// The instances summary's counts-only accessor agrees with the snapshot
/// counts it replaced, and it counts without cloning transcripts.
#[tokio::test]
async fn activity_counts_match_the_snapshot_counts() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    {
        let mut records = team.records.lock().await;
        for (index, status) in [
            WorkerStatus::Working,
            WorkerStatus::Dispatching,
            WorkerStatus::Fixing,
            WorkerStatus::Merging,
            WorkerStatus::NeedsYou,
            WorkerStatus::Conflict,
            WorkerStatus::Idle,
            WorkerStatus::Completed,
        ]
        .into_iter()
        .enumerate()
        {
            let mut record = worker(root.path(), &format!("actcount{index:04}"));
            record.status = status;
            records.push(record);
        }
        // Two finished audits (their reports delivered) never wait; one audit
        // that failed before reporting still needs its resume.
        for (index, status, delivered) in [
            (0, WorkerStatus::Completed, true),
            (1, WorkerStatus::Completed, true),
            (2, WorkerStatus::Failed, false),
        ] {
            let mut record = worker(root.path(), &format!("actaudit{index:04}"));
            record.kind = "audit".to_string();
            record.status = status;
            record.report_delivered = delivered;
            records.push(record);
        }
    }

    let counts = team.activity_counts().await;
    let snapshot = team.snapshot().await;
    let from_snapshot = (
        snapshot
            .workers
            .iter()
            .filter(|worker| worker.status.is_running())
            .count(),
        snapshot
            .workers
            .iter()
            .filter(|worker| worker.waiting_on_user())
            .count(),
    );
    assert_eq!(counts, from_snapshot, "the accessor and the snapshot agree");
    assert_eq!(
        counts,
        (4, 4),
        "working, dispatching, fixing and merging run; needs-you, conflict, completed and the \
         unreported audit wait, while the two delivered audits do not"
    );
    team.shutdown().await;
}

/// A finished audit is never reviewed or merged, so it stays `Completed`
/// forever: it must not count as waiting on the person (the Mission Control
/// instances list reported eight waiting workers with nothing waiting on the
/// user — all of them completed audits).
#[tokio::test]
async fn completed_audits_do_not_count_as_waiting() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    {
        let mut records = team.records.lock().await;
        let mut implementation = worker(root.path(), "waitimpl01");
        implementation.status = WorkerStatus::Completed;
        records.push(implementation);
        for index in 0..2 {
            let mut audit = worker(root.path(), &format!("waitaudit{index:02}"));
            audit.kind = "audit".to_string();
            audit.status = WorkerStatus::Completed;
            audit.report_delivered = true;
            records.push(audit);
        }
    }

    let (running, waiting) = team.activity_counts().await;
    assert_eq!(running, 0, "nothing is running");
    assert_eq!(
        waiting, 1,
        "only the implementation awaiting review waits; the two finished audits do not"
    );
    let snapshot = team.snapshot().await;
    assert_eq!(
        snapshot
            .workers
            .iter()
            .filter(|worker| worker.waiting_on_user())
            .count(),
        waiting,
        "the snapshot counts the same"
    );
    // An audit that failed before delivering its report still needs a resume.
    {
        let mut records = team.records.lock().await;
        let mut failed = worker(root.path(), "waitfaile01");
        failed.kind = "audit".to_string();
        failed.status = WorkerStatus::Failed;
        records.push(failed);
    }
    assert_eq!(
        team.activity_counts().await.1,
        2,
        "an unreported failed audit waits for its resume"
    );
    team.shutdown().await;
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
    answer: Option<mnemo::memory::Answer>,
    install_classifier: bool,
    claude_model: &str,
    high_models: Vec<String>,
) -> RoutingFixture {
    agent_fixture_with_settings(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        answer,
        install_classifier,
        claude_model,
        high_models,
    )
    .await
}

/// The agent fixture with explicit routing settings, for the Auto fallback.
async fn agent_fixture_with_settings(
    settings: crate::mnemo2::dispatch_routing::RoutingSettings,
    answer: Option<mnemo::memory::Answer>,
    install_classifier: bool,
    claude_model: &str,
    high_models: Vec<String>,
) -> RoutingFixture {
    let fixture = routing_fixture_with(
        settings,
        answer,
        install_classifier,
        std::time::Duration::ZERO,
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

#[tokio::test]
async fn agent_tier_dispatch_prepares_the_checkout_without_a_session() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let brief = "Add the per-tier claude_agent handling";
    let (record, reused, _pending) = fixture
        .team
        .dispatch_request(agent_dispatch_request(&fixture.plan_id, brief, "agenttier01"))
        .await
        .expect("the agent dispatch prepares the step");

    // Provisioning ran as today: a real worktree on the agent branch.
    assert!(!reused);
    assert!(std::path::Path::new(&record.worktree).is_dir());
    assert_eq!(record.branch, agent_branch("agenttier01"));
    // The record claims the agent model and the settled pre-fold tier.
    assert_eq!(record.claude_agent.as_deref(), Some("opus"));
    assert_eq!(record.tier.as_deref(), Some("high"));
    assert_eq!(record.status, WorkerStatus::Working);
    // No Mnemo session was started for the agent worker.
    assert!(
        fixture.team.live.lock().await.get("agenttier01").is_none(),
        "an agent worker has no Mnemo session"
    );

    // The block the lead hands its own Agent: the model, the prepared
    // checkout, and the full self-contained prompt.
    let block = claude_agent_block(&record).expect("the dispatch answer's claude_agent block");
    let prompt = block["prompt"].as_str().expect("the prompt text");
    assert_eq!(block["model"].as_str(), Some("opus"));
    assert_eq!(
        block["worktree"].as_str().map(str::to_string),
        Some(record.worktree.display().to_string())
    );
    assert_eq!(
        block["branch"].as_str().map(str::to_string),
        Some(record.branch.clone())
    );
    assert!(!prompt.contains(record.worktree.to_str().expect("a utf-8 worktree path")), "the prompt names no folder: {prompt}");
    assert!(prompt.contains(&record.branch), "the prompt names the branch: {prompt}");
    assert!(prompt.contains("Never push"), "{prompt}");
    assert!(prompt.contains("git stash"), "{prompt}");
    assert!(prompt.contains(".coding/checks.toml"), "{prompt}");
    assert!(
        prompt.contains(
            "Implement the requested routing behavior in src-tauri/src/mnemo2/team.rs"
        ),
        "the prompt carries the step text: {prompt}"
    );
    assert!(prompt.contains(brief), "the prompt carries the brief: {prompt}");

    // The block rides both halves of the dispatch answer, and team_status
    // shows the worker as a Claude Code agent.
    let answer = dispatch_result(
        Ok((record.clone(), false, false)),
        "team_dispatch",
        RoutingMode::Off,
        None,
        false,
        Vec::new(),
    );
    let result: Value =
        serde_json::from_str(&answer.output).expect("the dispatch answer JSON");
    assert_eq!(
        result["result"]["claude_agent"]["model"].as_str(),
        Some("opus"),
        "{result}"
    );
    assert_eq!(
        answer.data.as_ref().unwrap()["claude_agent"]["prompt"].as_str(),
        block["prompt"].as_str(),
        "data carries the same block"
    );
    let view = worker_status_view(&record, false);
    assert_eq!(view["model"].as_str(), Some("claude-code/opus"), "{view}");

    // An idempotent re-dispatch returns the same agent block.
    let (again, reused, _) = fixture
        .team
        .dispatch_request(agent_dispatch_request(&fixture.plan_id, brief, "agenttier01"))
        .await
        .expect("the re-dispatch reuses the worker");
    assert!(reused);
    assert_eq!(again.claude_agent.as_deref(), Some("opus"));
    let again_block = claude_agent_block(&again).expect("the reused agent block");
    assert_eq!(
        again_block["prompt"].as_str(),
        block["prompt"].as_str(),
        "the reuse returns the same prompt"
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn agent_tier_without_models_is_still_an_agent_tier() {
    let fixture = agent_fixture(RoutingMode::Off, None, false, "sonnet", vec![]).await;
    assert!(fixture.team.attach_external_lead());
    let (record, _, _) = fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "hand the empty tier to the agent",
            "agenttier02",
        ))
        .await
        .expect("the empty agent tier still goes to the agent");
    // The pre-fold settled tier claims the agent before fold-down moves the
    // dispatch onto a lower tier's model.
    assert_eq!(record.claude_agent.as_deref(), Some("sonnet"));
    assert_eq!(record.tier.as_deref(), Some("high"));
    assert!(fixture.team.live.lock().await.get("agenttier02").is_none());
    // The routed model still names the fold target; the status view shows
    // the Claude Code agent.
    assert_eq!(record.model.as_deref(), Some("test/scripted-average"));
    assert_eq!(
        worker_status_view(&record, false)["model"].as_str(),
        Some("claude-code/sonnet")
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn agent_tier_with_an_explicit_model_still_starts_a_mnemo_worker() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let mut request = agent_dispatch_request(
        &fixture.plan_id,
        "the lead explicitly chose this Mnemo model",
        "agenttier11",
    );
    request.model = Some("test/scripted-difficult".into());
    let (record, _, _) = fixture
        .team
        .dispatch_request(request)
        .await
        .expect("the explicit-model dispatch");
    assert!(record.claude_agent.is_none());
    assert_eq!(record.model.as_deref(), Some("test/scripted-difficult"));
    assert!(fixture.team.live.lock().await.get("agenttier11").is_some());
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn agent_tier_is_ignored_without_an_external_lead() {
    // No external lead attached: the in-app lead's dispatch on the agent
    // tier starts a normal Mnemo worker on the tier's models.
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    let mut request = agent_dispatch_request(&fixture.plan_id, "in-app brief", "agenttier03");
    request.sender = MessageSender::Lead;
    let (record, _, _) = fixture
        .team
        .dispatch_request(request)
        .await
        .expect("the in-app dispatch starts a normal worker");
    assert!(
        record.claude_agent.is_none(),
        "without an external lead the tier resolves exactly as today"
    );
    assert_eq!(record.model.as_deref(), Some("test/scripted-difficult"));
    assert!(
        fixture.team.live.lock().await.get("agenttier03").is_some(),
        "a normal Mnemo session started"
    );

    // An attached external lead does not claim the in-app lead's dispatch:
    // the sender, not the attach state alone, decides.
    fixture.team.shutdown().await;
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let mut request =
        agent_dispatch_request(&fixture.plan_id, "in-app brief with the lead attached", "agenttier04");
    request.sender = MessageSender::Lead;
    let (record, _, _) = fixture
        .team
        .dispatch_request(request)
        .await
        .expect("the in-app dispatch with the lead attached");
    assert!(record.claude_agent.is_none());
    assert!(fixture.team.live.lock().await.get("agenttier04").is_some());

    // IPC dispatches (the Control Room form) never take the agent path,
    // even when Laya clears the agent tier while a lead is attached.
    fixture.team.shutdown().await;
    let fixture = agent_fixture(
        RoutingMode::Auto,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.93),
        true,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let (record, _) = fixture
        .team
        .dispatch_on_plan(
            "the control-room brief with enough implementation detail for Laya to classify this step".into(),
            None,
            None,
            Some("agenttier05".into()),
            None,
            false,
            &fixture.plan_id,
            1,
        )
        .await
        .expect("the IPC dispatch");
    assert!(
        record.claude_agent.is_none(),
        "IPC dispatches never take the agent path"
    );
    assert_eq!(
        record.model.as_deref(),
        Some("test/scripted-difficult"),
        "Laya cleared high and the worker runs on its model"
    );
    assert!(fixture.team.live.lock().await.get("agenttier05").is_some());
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn laya_auto_into_an_agent_tier_hands_it_to_the_lead() {
    let fixture = agent_fixture(
        RoutingMode::Auto,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.93),
        true,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let request = DispatchRequest {
        brief: "auto-routed brief with enough implementation detail for Laya to classify this step".into(),
        tier: None,
        model: None,
        reasoning_effort: None,
        worker_id: Some("layaagnt01".into()),
        review_risk: Some("standard".into()),
        source: DispatchSource::LeadTool,
        sender: MessageSender::ExternalLead,
        dispatch_routing: true,
        plan: Some(PlanRef {
            plan_id: fixture.plan_id.clone(),
            step: 0,
        }),
        read_back: false,
    };
    let (record, _, _) = fixture
        .team
        .dispatch_request(request)
        .await
        .expect("the auto dispatch");
    assert_eq!(
        record.claude_agent.as_deref(),
        Some("opus"),
        "Laya's cleared tier hands the step to the lead's agent: {record:?}"
    );
    assert_eq!(record.tier.as_deref(), Some("high"));
    assert!(fixture.team.live.lock().await.get("layaagnt01").is_none());
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn auto_fallback_into_an_agent_tier_hands_it_to_the_lead() {
    let fixture = agent_fixture_with_settings(
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: RoutingMode::Auto,
            fallback_tier: "high".into(),
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        None,
        false,
        "fable",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let mut request = agent_dispatch_request(
        &fixture.plan_id,
        "Auto has no cleared Laya decision, so its fallback tier settles the dispatch",
        "agenttier12",
    );
    request.tier = None;
    let (record, _, _) = fixture
        .team
        .dispatch_request(request)
        .await
        .expect("the Auto fallback dispatch");
    assert_eq!(record.claude_agent.as_deref(), Some("fable"));
    assert_eq!(record.tier.as_deref(), Some("high"));
    assert!(fixture.team.live.lock().await.get("agenttier12").is_none());
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn team_agent_done_finishes_the_worker_and_notifies_the_lead() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    // The merge lands on the lead branch, not main.
    run_git(fixture._root.path(), &["checkout", "-b", "wt/mnemo"]);
    assert!(fixture.team.attach_external_lead());
    let (record, _, _) = fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "implement the agent-tier handling",
            "agenttier06",
        ))
        .await
        .expect("the agent dispatch");
    let worktree = std::path::PathBuf::from(&record.worktree);

    // The lead's own agent commits in the prepared worktree.
    std::fs::write(worktree.join("agent-work.txt"), "done\n").expect("write in the worktree");
    run_git(&worktree, &["add", "."]);
    run_git(&worktree, &["commit", "-m", "the agent's work"]);

    // With no live entry, the session-free agent must still be closed by
    // team_agent_done before checks, review or merge can start.
    let unfinished =
        "agenttier06 runs as a Claude Code agent that has not finished: wait for the agent to end; Mnemo then finishes the worker";
    let error = fixture
        .team
        .record_check(
            "agenttier06",
            "cargo test --workspace".into(),
            "passed".into(),
            None,
        )
        .await
        .expect_err("an unfinished agent worker cannot be checked");
    assert_eq!(error, unfinished);
    let error = fixture
        .team
        .review(
            "agenttier06",
            "this review is premature".into(),
            Vec::new(),
            evidence(),
        )
        .await
        .expect_err("an unfinished agent worker cannot be reviewed");
    assert_eq!(error, unfinished);
    let error = fixture
        .team
        .merge("agenttier06")
        .await
        .expect_err("an unfinished agent worker cannot be merged");
    assert_eq!(error, unfinished);

    // team_agent_done records the report, completes the worker and bumps
    // the turn as the pump's Finished handling does.
    let report = "Committed the change; cargo test --workspace and clippy pass.";
    let done = fixture
        .team
        .agent_done("agenttier06", report.to_string(), false)
        .await
        .expect("finish the agent worker");
    assert_eq!(done.status, WorkerStatus::Completed);
    assert_eq!(done.turns, 1);
    assert_eq!(done.report.as_deref(), Some(report));

    // The finished notice reaches the external lead's queue, and survives
    // current_notices exactly as a session's tagged notice does.
    let notices = fixture
        .team
        .current_notices(fixture.team.drain_external_notices())
        .await;
    let notice = notices
        .iter()
        .find(|notice| notice.contains("agenttier06"))
        .expect("the finished notice reached the external lead");
    assert!(notice.contains("finished its turn"), "{notice}");
    assert!(notice.contains("Review it now"), "{notice}");
    assert!(
        notice.ends_with(
            "Use team_status with this exact worker_id. Fix findings through your own agent (SendMessage to it); team_stop clears the worker. Never infer lifecycle from Git, files, timestamps, or team.json."
        ),
        "{notice}"
    );

    // team_check, team_review and team_merge then work as for any worker.
    fixture
        .team
        .record_check(
            "agenttier06",
            "cargo test --workspace".into(),
            "passed".into(),
            None,
        )
        .await
        .expect("record the check");
    fixture
        .team
        .review("agenttier06", "the agent's work is good".into(), Vec::new(), evidence())
        .await
        .expect("review the agent's work");
    let merged = fixture
        .team
        .merge("agenttier06")
        .await
        .expect("merge the agent worker");
    assert_eq!(merged.status, WorkerStatus::Merged);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn team_agent_done_failed_marks_failed() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "implement the agent-tier handling",
            "agenttier07",
        ))
        .await
        .expect("the agent dispatch");
    // Reopen recovery can leave an agent worker Interrupted; the lead can
    // still close it with team_agent_done.
    fixture
        .team
        .update_worker("agenttier07", |worker| {
            worker.status = WorkerStatus::Interrupted;
        })
        .await;
    let report = "the agent hit a failing build it could not fix";
    let failed = fixture
        .team
        .agent_done("agenttier07", report.to_string(), true)
        .await
        .expect("mark the agent worker failed");
    assert_eq!(failed.status, WorkerStatus::Failed);
    assert_eq!(failed.turns, 1);
    assert_eq!(failed.report.as_deref(), Some(report));

    // The failure notice is failure-shaped: it names the failure, quotes the
    // report, and never tells the lead to review now.
    let notices = fixture
        .team
        .current_notices(fixture.team.drain_external_notices())
        .await;
    let notice = notices
        .iter()
        .find(|notice| notice.contains("agenttier07"))
        .expect("the failed notice reached the external lead");
    assert!(notice.contains("could not finish its turn"), "{notice}");
    assert!(notice.contains(report), "{notice}");
    assert!(!notice.contains("Review it now"), "{notice}");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn team_agent_done_refuses_a_mnemo_worker() {
    // A worker with a Mnemo session is never an agent worker.
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    let mut request = agent_dispatch_request(&fixture.plan_id, "a normal Mnemo worker", "agenttier08");
    request.sender = MessageSender::Lead;
    fixture
        .team
        .dispatch_request(request)
        .await
        .expect("a normal worker dispatch");
    let error = fixture
        .team
        .agent_done("agenttier08", "report".to_string(), false)
        .await
        .expect_err("a Mnemo worker is not an agent worker");
    assert!(
        error.contains("does not run as a Claude Code agent"),
        "{error}"
    );

    // And an agent worker outside Working/Interrupted is refused with its state.
    fixture.team.shutdown().await;
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "implement the agent-tier handling",
            "agenttier09",
        ))
        .await
        .expect("the agent dispatch");
    fixture
        .team
        .agent_done("agenttier09", "done".to_string(), false)
        .await
        .expect("finish the agent worker");
    let error = fixture
        .team
        .agent_done("agenttier09", "again".to_string(), false)
        .await
        .expect_err("an already-completed worker is refused");
    assert!(error.contains("completed"), "{error}");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn session_tools_refuse_an_agent_worker() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "implement the agent-tier handling",
            "agenttier10",
        ))
        .await
        .expect("the agent dispatch");

    // Every tool that would drive a Mnemo session refuses, pointing at the
    // lead's own agent instead (team_message from Claude Code is recorded
    // and answered with the SendMessage instruction: plan ca7f2177 step 2).
    let guidance = "agenttier10 runs as a Claude Code agent: Mnemo can't resume or compact it. Continue it with team_message (which gives you the SendMessage instruction) or start a new Agent.";
    for (refusal, expected) in [
        (
            fixture
                .team
                .message("agenttier10", "status?".into(), MessageSender::Lead)
                .await
                .expect_err("the in-app lead's team_message refuses"),
            "agenttier10 runs as a Claude Code agent: continue it with your own Agent (SendMessage to it); Mnemo finishes the worker when the agent ends.",
        ),
        (
            fixture
                .team
                .resume("agenttier10")
                .await
                .expect_err("team_resume refuses"),
            guidance,
        ),
        (
            fixture
                .team
                .change_model("agenttier10", Some("test/scripted-average".into()), None, ChangeSource::Lead)
                .await
                .expect_err("team_resume with a model refuses"),
            "agenttier10 runs as a Claude Code agent: continue it with your own Agent (SendMessage to it); Mnemo finishes the worker when the agent ends.",
        ),
        (
            fixture
                .team
                .compact("agenttier10")
                .await
                .expect_err("team_compact refuses"),
            guidance,
        ),
        (
            fixture
                .team
                .route_fix_with_tier("agenttier10", "finding1", None)
                .await
                .expect_err("team_route_fix refuses while the agent runs"),
            "agenttier10 runs as a Claude Code agent that has not finished: wait for the agent to end; Mnemo then finishes the worker",
        ),
    ] {
        assert_eq!(refusal, expected);
    }

    fixture
        .team
        .agent_done("agenttier10", "finished".into(), false)
        .await
        .expect("finish the agent worker");
    let refusal = fixture
        .team
        .message("agenttier10", "fix the finding".into(), MessageSender::Lead)
        .await
        .expect_err("a finished agent worker is fixed through the lead's agent");
    assert_eq!(
        refusal,
        "agenttier10 runs as a Claude Code agent: fix it with your own Agent (SendMessage to it), then run team_check and team_review on the new tip."
    );

    // team_stop still works: the lead cancels the record itself.
    let stopped = fixture
        .team
        .stop("agenttier10")
        .await
        .expect("team_stop still works on an agent worker");
    assert_eq!(stopped.status, WorkerStatus::Stopped);
    let refusal = fixture
        .team
        .resume("agenttier10")
        .await
        .expect_err("an ended agent worker cannot be resumed");
    assert_eq!(
        refusal,
        "agenttier10 runs as a Claude Code agent and has ended: dispatch the step again with a new worker_id."
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn tier_guidance_names_the_claude_agent() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    let guidance = fixture.team.tier_guidance().expect("tier guidance");
    let line = guidance
        .lines()
        .find(|line| line.starts_with("high "))
        .expect("the high line");
    assert!(
        line.ends_with("; runs as a Claude Code agent (opus) when Claude Code leads"),
        "{line}"
    );

    // An agent tier with no models still appears, naming the fold target as
    // today, followed by the same suffix.
    fixture.team.shutdown().await;
    let fixture = agent_fixture(RoutingMode::Off, None, false, "haiku", vec![]).await;
    let guidance = fixture.team.tier_guidance().expect("tier guidance");
    let line = guidance
        .lines()
        .find(|line| line.starts_with("high "))
        .expect("the high line");
    assert!(line.contains("no model; folds down to routine"), "{line}");
    assert!(
        line.ends_with("; runs as a Claude Code agent (haiku) when Claude Code leads"),
        "{line}"
    );
    fixture.team.shutdown().await;
}

/// The agent fixture with the high tier's Claude Code effort set too.
async fn agent_fixture_with_effort(
    claude_model: &str,
    effort: &str,
    high_models: Vec<String>,
) -> RoutingFixture {
    let fixture = agent_fixture(RoutingMode::Off, None, false, claude_model, high_models).await;
    let mut dto = mnemo::headless::TiersDto::from(fixture.team.tier_ladder());
    dto.tiers[3].claude_agent_effort = Some(effort.into());
    fixture.team.set_tiers(dto);
    fixture
}

#[tokio::test]
async fn agent_dispatch_carries_the_tier_effort() {
    let fixture = agent_fixture_with_effort("opus", "xhigh", vec!["test/scripted-difficult".into()])
        .await;
    assert!(fixture.team.attach_external_lead());
    let request = agent_dispatch_request(
        &fixture.plan_id,
        "run the step at the tier's effort",
        "agenttier14",
    );
    let (record, _, _) = fixture
        .team
        .dispatch_request(request)
        .await
        .expect("the agent dispatch");
    let block = claude_agent_block(&record).expect("the agent block");
    assert_eq!(block["effort"], "xhigh", "{block}");

    // An idempotent re-dispatch returns the same block.
    let request = agent_dispatch_request(
        &fixture.plan_id,
        "run the step at the tier's effort",
        "agenttier14",
    );
    let (retry, reused, _) = fixture
        .team
        .dispatch_request(request)
        .await
        .expect("the same-id retry");
    assert!(reused);
    assert_eq!(block, claude_agent_block(&retry).expect("the retry block"));

    // A tier without an effort carries null.
    fixture.team.shutdown().await;
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let request = agent_dispatch_request(
        &fixture.plan_id,
        "run the step without an effort",
        "agenttier15",
    );
    let (record, _, _) = fixture
        .team
        .dispatch_request(request)
        .await
        .expect("the agent dispatch");
    let block = claude_agent_block(&record).expect("the agent block");
    assert!(block["effort"].is_null(), "{block}");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn tier_guidance_names_the_agent_effort() {
    let fixture = agent_fixture_with_effort("opus", "xhigh", vec!["test/scripted-difficult".into()])
        .await;
    let guidance = fixture.team.tier_guidance().expect("tier guidance");
    let line = guidance
        .lines()
        .find(|line| line.starts_with("high "))
        .expect("the high line");
    assert!(
        line.ends_with("; runs as a Claude Code agent (opus, xhigh effort) when Claude Code leads"),
        "{line}"
    );

    // Without an effort the suffix stays exactly as it was.
    fixture.team.shutdown().await;
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    let guidance = fixture.team.tier_guidance().expect("tier guidance");
    let line = guidance
        .lines()
        .find(|line| line.starts_with("high "))
        .expect("the high line");
    assert!(
        line.ends_with("; runs as a Claude Code agent (opus) when Claude Code leads"),
        "{line}"
    );
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn agent_dispatch_read_back_uses_the_updated_record_and_reuses_the_same_block() {
    let fixture = agent_fixture(
        RoutingMode::Auto,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let mut request = agent_dispatch_request(
        &fixture.plan_id,
        "read the step back before implementing it",
        "agenttier13",
    );
    request.read_back = true;
    let (record, _, _) = fixture
        .team
        .dispatch_request(request)
        .await
        .expect("the read-back agent dispatch");
    let first = claude_agent_block(&record).expect("the first agent block");
    assert!(record.read_back, "the returned record keeps read_back: {record:?}");
    assert!(record.routing.is_some(), "the returned record keeps routing");
    // The launch token comes first, then the READ_BACK kickoff.
    assert!(
        first["prompt"].as_str().is_some_and(|prompt| prompt
            .starts_with("Mnemo launch token: mnemo-launch-")
            && prompt
                .split_once("\n\n")
                .is_some_and(|(_, rest)| rest.starts_with(super::record::AGENT_READ_BACK_KICKOFF))),
        "the prompt carries the launch token, then the READ_BACK kickoff"
    );

    let mut retry_request = agent_dispatch_request(
        &fixture.plan_id,
        "read the step back before implementing it",
        "agenttier13",
    );
    retry_request.read_back = true;
    let (retry, reused, _) = fixture
        .team
        .dispatch_request(retry_request)
        .await
        .expect("the same-id retry");
    assert!(reused);
    assert_eq!(first, claude_agent_block(&retry).expect("the retry block"));

    let answer = dispatch_result(
        Ok((record, false, false)),
        "team_dispatch",
        RoutingMode::Auto,
        None,
        false,
        Vec::new(),
    );
    let data = answer.data.expect("dispatch data");
    assert_eq!(data["worker"]["read_back"], true);
    assert!(data["worker"]["routing"].is_object());
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn agent_workers_count_against_dispatch_slots() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    fixture.team.set_slots(1).await.expect("one worker slot");
    assert!(fixture.team.attach_external_lead());
    fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "the first session-free agent occupies the only slot",
            "slotOne0001",
        ))
        .await
        .expect("the first agent dispatch");

    let error = fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "the second agent must wait for a free slot",
            "slotTwo0001",
        ))
        .await
        .expect_err("the working agent occupies the only slot");
    assert_eq!(error, "all 1 worker slots are busy");

    fixture
        .team
        .agent_done("slotOne0001", "finished".into(), false)
        .await
        .expect("free the agent slot");
    let (second, _, _) = fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "the second agent runs after team_agent_done",
            "slotTwo0001",
        ))
        .await
        .expect("the slot is available after team_agent_done");
    assert_eq!(second.status, WorkerStatus::Working);
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn agent_workers_count_when_reducing_slots() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    for (id, brief) in [
        ("slotThree01", "the first agent counts as an active worker"),
        ("slotFour001", "the second agent also counts as an active worker"),
    ] {
        fixture
            .team
            .dispatch_request(agent_dispatch_request(&fixture.plan_id, brief, id))
            .await
            .expect("an agent dispatch within the original slot cap");
        // Its agent is launched, so the next agent dispatch may go ahead.
        fixture
            .team
            .update_worker(id, |worker| worker.claude_agent_id = Some(format!("agent-{id}")))
            .await;
    }

    let error = fixture
        .team
        .set_slots(1)
        .await
        .expect_err("two active agents prevent reducing the cap to one");
    assert_eq!(error, "stop 1 worker(s) before reducing slots to 1");
    fixture
        .team
        .agent_done("slotThree01", "finished".into(), false)
        .await
        .expect("finish one agent");
    fixture
        .team
        .set_slots(1)
        .await
        .expect("one active agent fits the reduced cap");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn agent_merge_and_outcome_use_the_claude_code_model() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    run_git(fixture._root.path(), &["checkout", "-b", "wt/mnemo"]);
    assert!(fixture.team.attach_external_lead());
    let (record, _, _) = fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "attribute the merged work to the Claude Code agent model",
            "agenttier14",
        ))
        .await
        .expect("the agent dispatch");
    let worktree = std::path::PathBuf::from(&record.worktree);
    std::fs::write(worktree.join("attribution.txt"), "done\n").expect("agent work");
    run_git(&worktree, &["add", "."]);
    run_git(&worktree, &["commit", "-m", "agent attribution"]);
    fixture
        .team
        .agent_done("agenttier14", "finished".into(), false)
        .await
        .expect("finish the agent");
    fixture
        .team
        .record_check(
            "agenttier14",
            "cargo test --workspace".into(),
            "passed".into(),
            None,
        )
        .await
        .expect("record the check");
    fixture
        .team
        .review("agenttier14", "reviewed".into(), Vec::new(), evidence())
        .await
        .expect("review the agent");
    let merged = fixture.team.merge("agenttier14").await.expect("merge the agent");

    assert_eq!(merged.models_used, vec!["claude-code/opus".to_string()]);
    let merge = merged.merge.as_ref().expect("the merge record");
    assert_eq!(merge.worker_model.as_deref(), Some("claude-code/opus"));
    let progress = merge_outcome_line(1, &merged);
    assert!(progress.contains("claude-code/opus"), "{progress}");
    let mut without_merge = merged.clone();
    without_merge.merge = None;
    let progress = merge_outcome_line(1, &without_merge);
    assert!(progress.contains("claude-code/opus"), "{progress}");

    // A merged agent worker is done: no surface may offer to continue it.
    let refusal = fixture
        .team
        .message("agenttier14", "continue please".into(), MessageSender::ExternalLead)
        .await
        .expect_err("a merged agent worker has nothing left to continue");
    assert_eq!(
        refusal,
        "agenttier14 ran as a Claude Code agent and is merged: there is nothing left to continue."
    );
    fixture.team.shutdown().await;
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
fn lead_commit(root: &std::path::Path, file: &str, message: &str) -> String {
    std::fs::write(root.join(file), format!("{message}\n")).expect("lead file");
    run_git(root, &["add", file]);
    run_git(root, &["commit", "-m", message]);
    git_stdout(root, &["rev-parse", "HEAD"])
}

/// The worker's transcript as one JSON string, for what a session received.
async fn transcript_text(team: &TeamRuntime, worker_id: &str) -> String {
    let worker = team.worker(worker_id).await.expect("worker record");
    serde_json::to_string(&worker.transcript.messages).expect("transcript json")
}

const FAST_FORWARD_NOTE: &str =
    "[From Mnemo2] The lead branch moved: your checkout was fast-forwarded to";

#[tokio::test]
async fn dispatch_records_and_names_the_base_commit() {
    let (fixture, _notices) = nudge_fixture(Vec::new()).await;
    let root = fixture._root.path();
    let lead_tip = git_stdout(root, &["rev-parse", "HEAD"]);
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let record = fixture.team.worker("routingworker").await.expect("record");
    assert_eq!(record.base_commit.as_deref(), Some(lead_tip.as_str()));
    let prompt = record.opening_prompt.as_deref().expect("opening prompt");
    let line = format!(
        "You start at {} (seed), the tip of main when you were dispatched.",
        &lead_tip[..8]
    );
    assert!(prompt.ends_with(&line), "{prompt}");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn dispatch_after_a_lead_commit_gets_the_new_tip() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    let root = fixture._root.path();
    assert!(fixture.team.attach_external_lead());
    let first_tip = git_stdout(root, &["rev-parse", "HEAD"]);
    let (first, _, _) = fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "first fresh worker",
            "alphabase1",
        ))
        .await
        .expect("first dispatch");
    assert_eq!(first.base_commit.as_deref(), Some(first_tip.as_str()));
    // The first agent is launched before the next agent dispatch.
    fixture
        .team
        .update_worker("alphabase1", |worker| worker.claude_agent_id = Some("a1".into()))
        .await;
    let second_tip = lead_commit(root, "lead.txt", "lead moves on");
    let (second, _, _) = fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "second fresh worker",
            "betabase02",
        ))
        .await
        .expect("second dispatch");
    assert_eq!(second.base_commit.as_deref(), Some(second_tip.as_str()));
    assert_eq!(git_stdout(&second.worktree, &["rev-parse", "HEAD"]), second_tip);
    let prompt = second.opening_prompt.as_deref().expect("opening prompt");
    assert!(
        prompt.ends_with(&format!(
            "You start at {} (lead moves on), the tip of main when you were dispatched.",
            &second_tip[..8]
        )),
        "{prompt}"
    );
    let first_again = fixture.team.worker("alphabase1").await.expect("first record");
    assert_eq!(first_again.base_commit.as_deref(), Some(first_tip.as_str()));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn idle_worker_without_commits_follows_the_lead() {
    let (fixture, _notices) = nudge_fixture(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    let lead_tip = lead_commit(root, "lead.txt", "lead moves on");
    assert_ne!(settled.base_commit.as_deref(), Some(lead_tip.as_str()));

    fixture
        .team
        .message("routingworker", "carry on".to_string(), MessageSender::Lead)
        .await
        .expect("message the idle worker");
    assert_eq!(git_stdout(&settled.worktree, &["rev-parse", "HEAD"]), lead_tip);
    let record = fixture.team.worker("routingworker").await.expect("record");
    assert_eq!(record.base_commit.as_deref(), Some(lead_tip.as_str()));
    let expected = format!("{FAST_FORWARD_NOTE} {} (lead moves on).", &lead_tip[..8]);
    eventually(|| async {
        transcript_text(&fixture.team, "routingworker")
            .await
            .contains(&expected)
            .then_some(())
    })
    .await;
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn worker_with_commits_is_flagged_stale_not_rewritten() {
    let (fixture, _notices) = nudge_fixture(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    std::fs::write(settled.worktree.join("work.txt"), "work\n").expect("worker file");
    run_git(&settled.worktree, &["add", "work.txt"]);
    run_git(&settled.worktree, &["commit", "-m", "worker commit"]);
    let worker_tip = git_stdout(&settled.worktree, &["rev-parse", "HEAD"]);
    lead_commit(root, "lead.txt", "lead moves on");

    fixture
        .team
        .message("routingworker", "carry on".to_string(), MessageSender::Lead)
        .await
        .expect("message the worker");
    assert_eq!(git_stdout(&settled.worktree, &["rev-parse", "HEAD"]), worker_tip);
    assert!(!transcript_text(&fixture.team, "routingworker")
        .await
        .contains(FAST_FORWARD_NOTE));

    let status = fixture
        .team
        .handle_lead_host_tool("team_status", json!({"worker_id": "routingworker"}))
        .await;
    let status: Value = serde_json::from_str(&status.output).expect("status json");
    assert_eq!(status["result"][0]["stale_base"], 1, "{status}");

    let check = fixture
        .team
        .handle_lead_host_tool(
            "team_check",
            json!({"worker_id": "routingworker", "name": "cargo test", "status": "passed"}),
        )
        .await;
    assert!(check.success, "{}", check.output);
    assert!(
        check.output.contains(
            "stale base: the lead branch has 1 commit(s) this branch does not; the checks ran without them. Rebase or merge deliberately if they matter."
        ),
        "{}",
        check.output
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn dirty_worker_is_not_fast_forwarded() {
    let (fixture, _notices) = nudge_fixture(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    let base = git_stdout(&settled.worktree, &["rev-parse", "HEAD"]);
    std::fs::write(settled.worktree.join("README.md"), "edited by the worker\n")
        .expect("uncommitted change");
    lead_commit(root, "lead.txt", "lead moves on");

    fixture
        .team
        .message("routingworker", "carry on".to_string(), MessageSender::Lead)
        .await
        .expect("message the dirty worker");
    assert_eq!(git_stdout(&settled.worktree, &["rev-parse", "HEAD"]), base);
    let record = fixture.team.worker("routingworker").await.expect("record");
    assert_eq!(record.base_commit.as_deref(), Some(base.as_str()));
    assert!(!transcript_text(&fixture.team, "routingworker")
        .await
        .contains(FAST_FORWARD_NOTE));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn dispatch_warns_about_uncommitted_coding_files() {
    let (fixture, _notices) = nudge_fixture(Vec::new()).await;
    let root = fixture._root.path();
    // Track `.coding/` for this test: the fixture ignores it.
    std::fs::write(root.join(".gitignore"), ".worktrees/\n").expect("gitignore");
    run_git(root, &["add", ".gitignore"]);
    run_git(root, &["commit", "-m", "track .coding"]);
    std::fs::create_dir_all(root.join(".coding/plans")).expect("plans dir");
    std::fs::write(root.join(".coding/plans/x.md"), "dirty plan\n").expect("plan file");

    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let answer: Value = serde_json::from_str(result.output.lines().next().unwrap()).expect("dispatch json");
    assert_eq!(answer["result"]["warnings"], json!([]), "plan files alone: {answer}");

    std::fs::write(root.join(".coding/notes.md"), "scratch\n").expect("notes file");
    // The same dispatch again is an idempotent reuse and still warns.
    let again = fixture.dispatch(Some("routine"), None).await;
    assert!(again.success, "{}", again.output);
    let answer: Value = serde_json::from_str(again.output.lines().next().unwrap()).expect("dispatch json");
    assert_eq!(
        answer["result"]["warnings"][0],
        "The lead checkout has 1 uncommitted file(s) under .coding/ that this worker's checkout will not contain: .coding/notes.md. Commit them first if the worker needs them.",
        "{answer}"
    );
    assert_eq!(again.data.as_ref().unwrap()["warnings"], answer["result"]["warnings"]);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn agent_done_persist_failure_rolls_back_and_can_retry() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "a failed completion write must leave the agent retryable",
            "agenttier15",
        ))
        .await
        .expect("the agent dispatch");

    // A fresh transcript Arc makes the persistence seam attempt the write;
    // the directory where that transcript belongs makes the rename fail.
    let transcript = fixture
        .state
        .path()
        .join(TRANSCRIPTS_DIR)
        .join("agenttier15.json");
    let mut snapshot = fixture
        .team
        .worker("agenttier15")
        .await
        .expect("the working snapshot");
    // Record the original transcript Arc as written. The ordinary concurrent
    // saver then skips the transcript directory and races only the ledger,
    // while the snapshot override's fresh Arc still forces the failure.
    std::fs::write(
        &transcript,
        serde_json::to_vec(&*snapshot.transcript).expect("encode the empty transcript"),
    )
    .expect("seed the transcript");
    fixture.team.persist().await.expect("record the transcript write");
    std::fs::remove_file(&transcript).expect("replace the transcript with a directory");
    std::fs::create_dir(&transcript).expect("inject the transcript rename failure");
    snapshot.transcript = std::sync::Arc::new(Transcript::default());

    let save_guard = fixture.team.save_lock.lock().await;
    let saver_team = fixture.team.clone();
    let saver = tokio::spawn(async move { saver_team.persist().await });
    tokio::task::yield_now().await;
    let done_team = fixture.team.clone();
    let done = tokio::spawn(async move {
        done_team
            .agent_done_with_snapshot(
                "agenttier15",
                "this completion must not become durable".into(),
                false,
                Some(snapshot),
            )
            .await
    });
    // Before the fix the shared record becomes Completed while the first
    // saver is queued. With the fix it stays Working until the save lock is
    // available, so the timeout is what lets the test proceed.
    let _ = tokio::time::timeout(std::time::Duration::from_millis(100), async {
        loop {
            let worker = fixture
                .team
                .worker("agenttier15")
                .await
                .expect("the worker while completion races a save");
            if worker.status == WorkerStatus::Completed {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    drop(save_guard);
    let error = done
        .await
        .expect("join the completion")
        .expect_err("the injected transcript write fails");
    saver
        .await
        .expect("join the concurrent saver")
        .expect("the concurrent ledger save");
    assert!(error.contains("could not replace the transcript"), "{error}");

    let current = fixture
        .team
        .worker("agenttier15")
        .await
        .expect("the in-memory record after the failed write");
    assert_eq!(current.status, WorkerStatus::Working);
    assert_eq!(current.turns, 0);
    assert!(current.report.is_none());
    assert!(fixture.team.drain_external_notices().is_empty());
    std::fs::remove_dir(&transcript).expect("clear the injected failure");
    let saved = TeamPersistence::new(fixture.state.path())
        .load()
        .expect("reload the durable ledger")
        .expect("a saved team");
    let saved_worker = saved
        .workers
        .iter()
        .find(|worker| worker.id == "agenttier15")
        .expect("the durable agent record");
    assert_eq!(saved_worker.status, WorkerStatus::Working);

    let done = fixture
        .team
        .agent_done("agenttier15", "the clean retry completes".into(), false)
        .await
        .expect("the clean retry");
    assert_eq!(done.status, WorkerStatus::Completed);
    assert!(fixture
        .team
        .drain_external_notices()
        .iter()
        .any(|notice| notice.contains("agenttier15") && notice.contains("finished its turn")));
    let saved = TeamPersistence::new(fixture.state.path())
        .load()
        .expect("reload after the retry")
        .expect("a saved team");
    let saved_worker = saved
        .workers
        .iter()
        .find(|worker| worker.id == "agenttier15")
        .expect("the persisted completed agent");
    assert_eq!(saved_worker.status, WorkerStatus::Completed);
    assert_eq!(saved_worker.report.as_deref(), Some("the clean retry completes"));
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn agent_workers_count_against_resume_slots() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    fixture.team.set_slots(1).await.expect("one worker slot");
    assert!(fixture.team.attach_external_lead());
    let mut normal = agent_dispatch_request(
        &fixture.plan_id,
        "a stopped Mnemo worker will later need the only slot",
        "resumeB01",
    );
    normal.sender = MessageSender::Lead;
    fixture
        .team
        .dispatch_request(normal)
        .await
        .expect("dispatch the Mnemo worker");
    fixture.team.stop("resumeB01").await.expect("stop the worker");
    fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "the agent now owns the only worker slot",
            "agentRsum01",
        ))
        .await
        .expect("dispatch the agent");

    let error = fixture
        .team
        .resume("resumeB01")
        .await
        .expect_err("resume must not run alongside the active agent");
    assert_eq!(error, "all 1 worker slots are busy");
    fixture
        .team
        .agent_done("agentRsum01", "finished".into(), false)
        .await
        .expect("release the agent slot");
    fixture
        .team
        .resume("resumeB01")
        .await
        .expect("resume succeeds once the agent is done");
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn agent_workers_count_against_audit_slots() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    fixture.team.set_slots(1).await.expect("one worker slot");
    assert!(fixture.team.attach_external_lead());
    fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "the active agent occupies the audit's only possible slot",
            "agentAud001",
        ))
        .await
        .expect("dispatch the agent");

    let mut target = worker(fixture._root.path(), "auditTarget");
    target.plan_id = Some(fixture.plan_id.clone());
    target.plan_step = Some(0);
    provision_agent_worktree(
        fixture._root.path().to_path_buf(),
        target.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the audit target");
    fixture.team.records.lock().await.push(target.clone());

    let error = fixture
        .team
        .audit_dispatch(&target.id, "auditSlot01", None, None, None)
        .await
        .expect_err("audit dispatch must not run alongside the active agent");
    assert_eq!(error, "all 1 worker slots are busy");
    fixture
        .team
        .agent_done("agentAud001", "finished".into(), false)
        .await
        .expect("release the agent slot");
    let (_, reused) = fixture
        .team
        .audit_dispatch(&target.id, "auditSlot01", None, None, None)
        .await
        .expect("audit dispatch succeeds once the agent is done");
    assert!(!reused);
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn agent_prompt_names_only_tools_a_claude_agent_has() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let (record, _, _) = fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "use only the tools available to a Claude Code agent",
            "promptNorm1",
        ))
        .await
        .expect("the agent dispatch");
    let block = claude_agent_block(&record).expect("the agent block");
    let prompt = block["prompt"].as_str().expect("the agent prompt");
    assert!(!prompt.contains("message_parent"), "{prompt}");
    assert!(!prompt.contains("plan_read"), "{prompt}");
    assert!(!prompt.contains("(pinned)"), "{prompt}");
    assert!(!prompt.contains("plan_show"), "agents use no Mnemo tools: {prompt}");
    assert!(prompt.contains("end your turn"), "{prompt}");
    assert!(
        !prompt.contains(record.worktree.to_str().expect("a utf-8 worktree")),
        "the agent runs in its own checkout, so the prompt names no folder: {prompt}"
    );

    // The first agent is launched before the next agent dispatch.
    fixture
        .team
        .update_worker("promptNorm1", |worker| worker.claude_agent_id = Some("a1".into()))
        .await;
    let mut read_back = agent_dispatch_request(
        &fixture.plan_id,
        "read the task back without Mnemo worker tools",
        "promptRead1",
    );
    read_back.read_back = true;
    let (record, _, _) = fixture
        .team
        .dispatch_request(read_back)
        .await
        .expect("the read-back agent dispatch");
    let block = claude_agent_block(&record).expect("the read-back agent block");
    let prompt = block["prompt"].as_str().expect("the read-back prompt");
    assert!(prompt.contains("No questions."), "{prompt}");
    assert!(!prompt.contains("message_parent"), "{prompt}");
    assert!(!prompt.contains("plan_read"), "{prompt}");
    fixture.team.shutdown().await;
}


#[tokio::test]
async fn team_agent_done_rollback_keeps_a_concurrent_routing_update() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "a concurrent routing classification must survive rollback",
            "agentRb0001",
        ))
        .await
        .expect("the agent dispatch");
    let transcript = fixture
        .state
        .path()
        .join(TRANSCRIPTS_DIR)
        .join("agentRb0001.json");
    std::fs::create_dir(&transcript).expect("inject the transcript rename failure");
    let mut snapshot = fixture
        .team
        .worker("agentRb0001")
        .await
        .expect("the working snapshot");
    snapshot.transcript = std::sync::Arc::new(Transcript::default());

    let save_guard = fixture.team.save_lock.lock().await;
    let done_team = fixture.team.clone();
    let done = tokio::spawn(async move {
        done_team
            .agent_done_with_snapshot(
                "agentRb0001",
                "the failed completion must not erase routing".into(),
                false,
                Some(snapshot),
            )
            .await
    });
    // agent_done captures its rollback snapshot before waiting for this lock.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let routing = super::record::WorkerRouting {
        laya_tier: Some("high".into()),
        confidence: Some(0.91),
        cleared: true,
        lead_tier: Some("high".into()),
        routed_by: "laya".into(),
        ran_tier: Some("high".into()),
        nudged: None,
    };
    fixture
        .team
        .update_worker("agentRb0001", |worker| {
            worker.routing = Some(routing.clone());
        })
        .await;
    drop(save_guard);
    let error = done
        .await
        .expect("join the failed completion")
        .expect_err("the injected save fails");
    assert!(error.contains("could not replace the transcript"), "{error}");

    let current = fixture
        .team
        .worker("agentRb0001")
        .await
        .expect("the rolled-back worker");
    assert_eq!(current.status, WorkerStatus::Working);
    assert_eq!(current.turns, 0);
    assert!(current.report.is_none());
    assert_eq!(current.routing.as_ref(), Some(&routing));
    fixture.team.shutdown().await;
}

/// A team whose `.coding/checks.toml` lists `commands` and whose one pool
/// worker sits idle on a committed change. Returns the workspace, the state
/// dir, the config dir, the team and the worker id.
async fn check_run_fixture(
    id: &str,
    commands: &[&str],
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<TeamRuntime>,
    String,
) {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
    // Mnemo2 never merges into main: the lead works on its own branch.
    run_git(root.path(), &["switch", "-c", "wt/mnemo"]);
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
        open_test_team_with_config(root.path(), state.path(), Vec::new(), config.path()).await,
    );
    let worker = provision_pool_worker(&team, id).await;
    std::fs::write(worker.worktree.join("change.txt"), "change\n").expect("worker change");
    run_git(&worker.worktree, &["add", "change.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    team.update_worker(&worker.id, |current| {
        current.status = WorkerStatus::Completed;
    })
    .await;
    (root, state, config, team, worker.id)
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

/// Mnemo's check run records one check per command on the tip it started at,
/// names the exit code and run time in the detail, and the notice reports
/// each command and the next move.
#[tokio::test]
async fn team_run_checks_records_every_command_on_the_tip() {
    let (_root, _state, _config, team, worker_id) = check_run_fixture(
        "runChecks01",
        &["git --version", "git rev-parse --verify refs/heads/nope", "git status"],
    )
    .await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    let mut notices = team.subscribe_board();
    let started = team
        .run_checks_tool(Some(&worker_id))
        .await
        .expect("the run starts");
    assert!(started.contains("a notice follows"), "{started}");
    let notice = drain_notice_within(
        &mut notices,
        "Mnemo ran the checks for",
        std::time::Duration::from_secs(120),
    )
    .await
    .expect("the run ends with a notice");
    assert!(notice.starts_with(&format!("worker_id={worker_id}\n")), "{notice}");
    assert!(
        notice.contains(&format!(
            "Mnemo ran the checks for {worker_id} at {}: 2 passed, 1 failed.",
            &tip[..8]
        )),
        "{notice}"
    );
    assert!(notice.contains("PASS git --version (exit 0"), "{notice}");
    assert!(
        notice.contains("FAIL git rev-parse --verify refs/heads/nope (exit "),
        "{notice}"
    );
    assert!(notice.ends_with("Route the failures with team_route_fix."), "{notice}");
    let worker = team.worker(&worker_id).await.expect("worker");
    assert_eq!(worker.checks.len(), 3, "{:?}", worker.checks);
    for (name, status) in [
        ("git --version", "passed"),
        ("git rev-parse --verify refs/heads/nope", "failed"),
        ("git status", "passed"),
    ] {
        let check = worker
            .checks
            .iter()
            .find(|check| check.name == name)
            .unwrap_or_else(|| panic!("a check named {name}: {:?}", worker.checks));
        assert_eq!(check.status, status, "{name}");
        assert_eq!(check.tip, tip, "{name}");
        let detail = check.detail.clone().unwrap_or_default();
        assert!(detail.starts_with("run by Mnemo: exit "), "{detail}");
    }
    team.shutdown().await;
}

/// A tip that moves while the run waits for a slot makes the run record
/// nothing and say so.
#[tokio::test]
async fn team_run_checks_discards_results_when_the_tip_moves() {
    let (_root, _state, config, team, worker_id) =
        check_run_fixture("runChecks02", &["git --version"]).await;
    let slots = hold_all_slots(config.path());
    let mut notices = team.subscribe_board();
    team.run_checks_tool(Some(&worker_id))
        .await
        .expect("the run starts");
    let worker = team.worker(&worker_id).await.expect("worker");
    run_git(
        &worker.worktree,
        &["commit", "--allow-empty", "-m", "the tip moves under the run"],
    );
    drop(slots);
    let notice = drain_notice_within(
        &mut notices,
        "while they ran",
        std::time::Duration::from_secs(120),
    )
    .await
    .expect("the run says the tip moved");
    assert!(notice.contains("nothing was recorded"), "{notice}");
    let worker = team.worker(&worker_id).await.expect("worker");
    assert!(worker.checks.is_empty(), "{:?}", worker.checks);
    team.shutdown().await;
}

/// A review with no open findings at a tip without checks starts Mnemo's own
/// run and says so; team_merge waits for it and succeeds after its notice.
#[tokio::test]
async fn a_clean_review_starts_the_missing_checks() {
    let (_root, _state, config, team, worker_id) =
        check_run_fixture("runChecks03", &["git --version", "git status"]).await;
    let slots = hold_all_slots(config.path());
    let mut notices = team.subscribe_board();
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&worker.worktree).await.expect("tip");
    let answer = team
        .handle_lead_host_tool(
            "team_review",
            json!({
                "worker_id": worker_id,
                "summary": "checked the diff",
                "findings": [],
                "evidence": serde_json::to_value(evidence()).expect("evidence"),
            }),
        )
        .await;
    assert!(answer.success, "{answer:?}");
    assert!(
        answer.output.contains(&format!(
            "Mnemo is running the missing checks at {}; merge after its notice.",
            &tip[..8]
        )),
        "{}",
        answer.output
    );
    let refused = team
        .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
        .await;
    assert!(!refused.success, "{refused:?}");
    assert!(
        refused.output.contains(&format!(
            "Mnemo is running the checks for {worker_id}; wait for its notice."
        )),
        "{}",
        refused.output
    );
    drop(slots);
    let notice = drain_notice_within(
        &mut notices,
        "2 passed, 0 failed",
        std::time::Duration::from_secs(120),
    )
    .await
    .expect("the run ends with a notice");
    assert!(notice.contains("Merge it with team_merge."), "{notice}");
    let merged = team
        .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
        .await;
    assert!(merged.success, "{merged:?}");
    team.shutdown().await;
}

/// While a run is in progress the entry points that would move or judge the
/// checkout refuse with one message.
#[tokio::test]
async fn merge_waits_for_a_running_check_run() {
    let (_root, _state, _config, team, worker_id) =
        check_run_fixture("runChecks04", &["git --version"]).await;
    assert!(team.check_runs.hold_for_test(&worker_id));
    let expected = format!("Mnemo is running the checks for {worker_id}; wait for its notice.");
    assert_eq!(
        team.merge_as(&worker_id, true)
            .await
            .expect_err("a merge is refused while the checks run"),
        expected
    );
    assert_eq!(
        team.message(&worker_id, "hello".to_string(), MessageSender::Lead)
            .await
            .expect_err("a message is refused while the checks run"),
        expected
    );
    assert_eq!(
        team.resume(&worker_id)
            .await
            .expect_err("a resume is refused while the checks run"),
        expected
    );
    assert_eq!(
        team.route_fix(&worker_id, "any-finding")
            .await
            .expect_err("a routed fix is refused while the checks run"),
        expected
    );
    assert_eq!(
        team.review_fix(&worker_id, "any-finding", "change.txt", "change", "changed")
            .await
            .expect_err("review_fix is refused while the checks run"),
        expected
    );
    assert_eq!(
        team.run_checks_tool(Some(&worker_id))
            .await
            .expect_err("a second run is refused"),
        expected
    );
    // A re-dispatch of the same worker id starts a turn in its checkout, so it
    // is refused too.
    team.update_worker(&worker_id, |current| {
        current.status = WorkerStatus::Failed;
        current.brief_sent = false;
    })
    .await;
    let brief = team.worker(&worker_id).await.expect("worker").brief;
    assert_eq!(
        team.dispatch_request(DispatchRequest {
            brief,
            tier: None,
            dispatch_routing: false,
            source: DispatchSource::Ipc,
            sender: MessageSender::User,
            model: None,
            reasoning_effort: None,
            worker_id: Some(worker_id.clone()),
            plan: None,
            review_risk: None,
            read_back: false,
        })
        .await
        .expect_err("a re-dispatch is refused while the checks run"),
        expected
    );
    team.shutdown().await;
}

/// Without a worker the run goes to the lead checkout: the notice names the
/// lead branch and its tip, and nothing is recorded on any worker.
#[tokio::test]
async fn team_run_checks_without_a_worker_runs_in_the_lead_checkout() {
    let (root, _state, _config, team, worker_id) =
        check_run_fixture("runChecks05", &["git --version"]).await;
    let tip = phase3::tip(root.path()).await.expect("lead tip");
    let mut notices = team.subscribe_board();
    let answer = team
        .handle_lead_host_tool("team_run_checks", json!({}))
        .await;
    assert!(answer.success, "{answer:?}");
    let notice = drain_notice_within(
        &mut notices,
        "lead checkout",
        std::time::Duration::from_secs(120),
    )
    .await
    .expect("the run ends with a notice");
    assert!(
        notice.contains(&format!(
            "Mnemo ran the checks in the lead checkout (wt/mnemo at {}): 1 passed, 0 failed.",
            &tip[..8]
        )),
        "{notice}"
    );
    let worker = team.worker(&worker_id).await.expect("worker");
    assert!(worker.checks.is_empty(), "{:?}", worker.checks);
    team.shutdown().await;
}

/// The routed-fix prompt asks for the narrowest covering tests instead of the
/// full checks.
#[test]
fn route_fix_brief_asks_for_narrow_tests() {
    let root = tempfile::tempdir().expect("workspace");
    let mut record = worker(root.path(), "narrowfix001");
    let routed = open_finding("finding1");
    record.findings = vec![routed.clone()];
    let brief = route_fix_brief(&record, &routed);
    assert!(
        brief.ends_with(
            "\nCommit fixes for every finding above. Verify them with the narrowest tests that cover your change (for example the touched crate's tests or the tests the findings name), not with run_checks: Mnemo runs the full checks once at the reviewed tip. Report the commit and the tests you ran for delta review."
        ),
        "{brief}"
    );
}

/// A command that exits 0 but rewrites tracked files is not a passed check:
/// the pump's counting rule rejects it, Mnemo records it failed with the
/// reason, and the merge gate refuses because of it.
#[tokio::test]
async fn team_run_checks_does_not_count_a_command_that_changes_files() {
    let (_root, _state, _config, team, worker_id) =
        check_run_fixture("runChecks06", &["git mv change.txt moved.txt"]).await;
    let mut notices = team.subscribe_board();
    let answer = team
        .handle_lead_host_tool(
            "team_review",
            json!({
                "worker_id": worker_id,
                "summary": "checked the diff",
                "findings": [],
                "evidence": serde_json::to_value(evidence()).expect("evidence"),
            }),
        )
        .await;
    assert!(answer.success, "{answer:?}");
    let notice = drain_notice_within(
        &mut notices,
        "Mnemo ran the checks for",
        std::time::Duration::from_secs(120),
    )
    .await
    .expect("the run ends with a notice");
    assert!(notice.contains("0 passed, 1 failed"), "{notice}");
    let worker = team.worker(&worker_id).await.expect("worker");
    let check = worker
        .checks
        .iter()
        .find(|check| check.name == "git mv change.txt moved.txt")
        .expect("the command is recorded");
    assert_eq!(check.status, "failed");
    let detail = check.detail.clone().unwrap_or_default();
    assert!(detail.starts_with("run by Mnemo: exit 0, "), "{detail}");
    assert!(
        detail.ends_with(", but it changed the checkout's files, so it does not count. Commit or discard the change, or fix the command."),
        "{detail}"
    );
    // The command left the checkout dirty and its check is failed: the merge
    // is refused (the dirty-tree gate answers first).
    let refused = team
        .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
        .await;
    assert!(!refused.success, "{refused:?}");
    assert!(
        refused.output.contains("the worker working tree must be clean"),
        "{}",
        refused.output
    );
    team.shutdown().await;
}

/// A turn-end proof cannot claim a checkout while Mnemo's check run measures
/// it: the proof's edit and restore would taint what the checks see.
#[tokio::test]
async fn a_proof_cannot_claim_during_a_check_run() {
    let (_root, _state, team, worker_id) = proof_fixture("proveVsChecks1").await;
    assert!(team.check_runs.hold_for_test(&worker_id));
    let error = team
        .proof_ctx()
        .spawn(&worker_id, &[proving::ProofJob::Regression])
        .await
        .expect_err("a proof is refused while the checks run");
    assert_eq!(
        error,
        format!("Mnemo is running the checks for {worker_id}; wait for its notice.")
    );
    team.shutdown().await;
}

/// The run uses the configured core-operation list, like a worker session's
/// tool: a check command that is one of them is refused, not run.
#[tokio::test]
async fn mnemo_check_run_refuses_a_configured_core_operation() {
    let (_root, _state, config, team, worker_id) =
        check_run_fixture("runChecks07", &["git --version", "git status"]).await;
    let mut text = std::fs::read_to_string(config.path().join("config.toml")).expect("config.toml");
    text.push_str("\n[git]\ncore_operations = [\"status\"]\n");
    std::fs::write(config.path().join("config.toml"), text).expect("config.toml");
    let mut notices = team.subscribe_board();
    team.run_checks_tool(Some(&worker_id))
        .await
        .expect("the run starts");
    // The run's git processes take as long as the machine's load makes them:
    // wait for its notice itself, not for a fixed budget.
    let notice = next_notice(&mut notices, "Mnemo ran the checks for").await;
    assert!(notice.contains("1 passed, 1 failed"), "{notice}");
    assert!(
        notice.contains("FAIL git status (refused: core git operation)"),
        "{notice}"
    );
    let worker = team.worker(&worker_id).await.expect("worker");
    let check = worker
        .checks
        .iter()
        .find(|check| check.name == "git status")
        .expect("the refused command is recorded");
    assert_eq!(check.status, "failed");
    team.shutdown().await;
}

/// Mnemo checks only a committed tip: a checkout with uncommitted changes is
/// refused up front, and the automatic start after a clean review says so in
/// the review result instead of starting.
#[tokio::test]
async fn team_run_checks_refuses_a_dirty_checkout() {
    let (_root, _state, _config, team, worker_id) =
        check_run_fixture("runChecks08", &["git --version"]).await;
    let worker = team.worker(&worker_id).await.expect("worker");
    std::fs::write(worker.worktree.join("scratch.txt"), "uncommitted\n").expect("dirty file");
    let sentence = format!(
        "{worker_id}'s checkout has uncommitted changes; Mnemo checks only a committed tip. Commit or discard them first."
    );
    assert_eq!(
        team.run_checks_tool(Some(&worker_id))
            .await
            .expect_err("a dirty checkout is refused"),
        sentence
    );
    let answer = team
        .handle_lead_host_tool(
            "team_review",
            json!({
                "worker_id": worker_id,
                "summary": "checked the diff",
                "findings": [],
                "evidence": serde_json::to_value(evidence()).expect("evidence"),
            }),
        )
        .await;
    assert!(answer.success, "{answer:?}");
    assert!(answer.output.contains(&sentence), "{}", answer.output);
    assert!(!answer.output.contains("Mnemo is running the missing checks"), "{}", answer.output);
    team.shutdown().await;
}

/// A lead branch that moves while the lead-checkout run waits for a slot gets
/// the moved-tip notice, with no pass claim.
#[tokio::test]
async fn the_lead_check_run_reports_a_moved_tip() {
    let (root, _state, config, team, _worker_id) =
        check_run_fixture("runChecks09", &["git --version"]).await;
    let slots = hold_all_slots(config.path());
    let mut notices = team.subscribe_board();
    team.run_checks_tool(None).await.expect("the run starts");
    run_git(
        root.path(),
        &["commit", "--allow-empty", "-m", "the lead moves under the run"],
    );
    drop(slots);
    let notice = drain_notice_within(
        &mut notices,
        "while the checks ran",
        std::time::Duration::from_secs(120),
    )
    .await
    .expect("the run says the lead branch moved");
    assert!(notice.contains("the lead branch moved from "), "{notice}");
    assert!(notice.contains("run team_run_checks again"), "{notice}");
    assert!(!notice.contains("passed"), "{notice}");
    assert!(!notice.contains("PASS"), "{notice}");
    team.shutdown().await;
}

/// A check run that panics still tells the lead, records nothing, and gives
/// the claim back, so the next request is accepted.
#[tokio::test]
async fn a_panicking_check_run_still_notifies() {
    let (_root, _state, _config, team, worker_id) =
        check_run_fixture("runChecks10", &["git --version"]).await;
    team.check_runs
        .panic_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut notices = team.subscribe_board();
    team.run_checks_tool(Some(&worker_id))
        .await
        .expect("the run starts");
    let notice = drain_notice_within(
        &mut notices,
        "stopped unexpectedly",
        std::time::Duration::from_secs(120),
    )
    .await
    .expect("the stopped run still sends a notice");
    assert!(
        notice.contains(&format!(
            "Mnemo's check run for {worker_id} stopped unexpectedly; nothing was recorded. Run team_run_checks again."
        )),
        "{notice}"
    );
    let worker = team.worker(&worker_id).await.expect("worker");
    assert!(worker.checks.is_empty(), "{:?}", worker.checks);
    eventually(|| async { (!team.check_runs.is_active(&worker_id)).then_some(()) }).await;
    team.run_checks_tool(Some(&worker_id))
        .await
        .expect("the claim was released, so a new run is accepted");
    team.shutdown().await;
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

/// The checkout folder name the recording check writes under.
fn checkout_name(worker: &WorkerRecord) -> String {
    worker
        .worktree
        .file_name()
        .expect("a checkout folder")
        .to_string_lossy()
        .into_owned()
}

/// Another idle pool worker on a committed change in `team`.
async fn add_checked_worker(team: &TeamRuntime, id: &str) -> WorkerRecord {
    let worker = provision_pool_worker(team, id).await;
    std::fs::write(worker.worktree.join("change.txt"), "change\n").expect("worker change");
    run_git(&worker.worktree, &["add", "change.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    team.update_worker(&worker.id, |current| {
        current.status = WorkerStatus::Completed;
    })
    .await;
    team.worker(&worker.id).await.expect("worker")
}

/// Set the machine's heavy-command limit in the fixture's config.
fn set_heavy_commands(config: &std::path::Path, slots: usize) {
    let path = config.join("config.toml");
    let mut text = std::fs::read_to_string(&path).expect("config.toml");
    text.push_str(&format!("\n[general.machine]\nheavy_commands = {slots}\n"));
    std::fs::write(&path, text).expect("config.toml");
}

/// Take the machine-wide check-run lock, as another Mnemo instance's run would.
fn hold_check_run_lock(config: &std::path::Path) -> mnemo::machine_slots::SlotGuard {
    mnemo::machine_slots::HeavySlots::new(super::check_run::check_run_lock_dir(config), 1)
        .try_take()
        .guard()
        .expect("the check-run lock is free")
}

/// Two full check runs on one machine run one after the other, even with heavy
/// slots to spare: the second waits for the first and says it is queued.
#[tokio::test(flavor = "multi_thread")]
async fn two_check_runs_run_one_after_the_other() {
    let marks = tempfile::tempdir().expect("marks dir");
    let command = recording_check(marks.path());
    let (_root, _state, config, team, first) =
        check_run_fixture("oneRun01", &[command.as_str()]).await;
    // Plenty of heavy slots: only the check-run line keeps the runs apart.
    set_heavy_commands(config.path(), 8);
    let second = add_checked_worker(&team, "oneRun02").await;
    let mut notices = team.subscribe_board();
    let answer = team.run_checks_tool(Some(&first)).await.expect("the first run starts");
    assert!(!answer.contains("queued behind"), "{answer}");
    let answer = team
        .run_checks_tool(Some(&second.id))
        .await
        .expect("the second run starts");
    assert!(answer.contains(", queued behind 1 check run(s); a notice follows"), "{answer}");
    for _ in 0..2 {
        let notice = next_notice(&mut notices, "Mnemo ran the checks for").await;
        assert!(notice.contains("1 passed, 0 failed"), "{notice}");
    }
    let first = team.worker(&first).await.expect("worker");
    for worker in [&first, &second] {
        let seen = std::fs::read_to_string(
            marks.path().join(format!("{}.seen", checkout_name(worker))),
        )
        .expect("the run recorded its start");
        assert_eq!(seen.trim(), "1", "{} overlapped another run", worker.id);
    }
    assert!(team.check_runs.queued_for_test().is_empty());
    team.shutdown().await;
}

/// Runs queued behind a held machine start in the order they arrived, and the
/// first one's notice says how long it waited for the machine's check run.
#[tokio::test(flavor = "multi_thread")]
async fn queued_runs_start_in_arrival_order() {
    let marks = tempfile::tempdir().expect("marks dir");
    let command = recording_check(marks.path());
    let (_root, _state, config, team, first) =
        check_run_fixture("oneRun03", &[command.as_str()]).await;
    set_heavy_commands(config.path(), 8);
    let second = add_checked_worker(&team, "oneRun04").await;
    let third = add_checked_worker(&team, "oneRun05").await;
    let first = team.worker(&first).await.expect("worker");
    // Another instance's run holds the machine.
    let lock = hold_check_run_lock(config.path());
    let mut notices = team.subscribe_board();
    for (worker, ahead) in [(&first, 0), (&second, 1), (&third, 2)] {
        let answer = team
            .run_checks_tool(Some(&worker.id))
            .await
            .expect("the run starts");
        if ahead == 0 {
            assert!(!answer.contains("queued behind"), "{answer}");
        } else {
            assert!(
                answer.contains(&format!(", queued behind {ahead} check run(s)")),
                "{answer}"
            );
        }
    }
    assert_eq!(
        team.check_runs.queued_for_test(),
        vec![first.id.clone(), second.id.clone(), third.id.clone()]
    );
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    drop(lock);
    let mut texts = Vec::new();
    for _ in 0..3 {
        texts.push(next_notice(&mut notices, "Mnemo ran the checks for").await);
    }
    let order = std::fs::read_to_string(marks.path().join("order")).expect("order");
    let order: Vec<&str> = order.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    assert_eq!(
        order,
        vec![
            checkout_name(&first).as_str(),
            checkout_name(&second).as_str(),
            checkout_name(&third).as_str()
        ]
    );
    let first_notice = texts
        .iter()
        .find(|text| text.starts_with(&format!("worker_id={}\n", first.id)))
        .expect("the first run's notice");
    assert!(
        first_notice.starts_with(&format!(
            "worker_id={}\nMnemo waited ",
            first.id
        )) && first_notice.contains(" for the machine's check run.\n"),
        "{first_notice}"
    );
    team.shutdown().await;
}

/// A run that waits for the machine already holds its worker: team_merge
/// refuses while it waits, and the waiting answers at once.
#[tokio::test]
async fn a_queued_worker_still_refuses_merge() {
    let (_root, _state, config, team, worker_id) =
        check_run_fixture("oneRun06", &["git --version"]).await;
    let lock = hold_check_run_lock(config.path());
    let mut notices = team.subscribe_board();
    team.run_checks_tool(Some(&worker_id))
        .await
        .expect("the run starts while the machine is held");
    assert_eq!(team.check_runs.queued_for_test(), vec![worker_id.clone()]);
    let refused = team
        .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
        .await;
    assert!(!refused.success, "{refused:?}");
    assert!(
        refused.output.contains(&format!(
            "Mnemo is running the checks for {worker_id}; wait for its notice."
        )),
        "{}",
        refused.output
    );
    drop(lock);
    let notice = next_notice(&mut notices, "Mnemo ran the checks for").await;
    assert!(notice.contains("1 passed, 0 failed"), "{notice}");
    team.shutdown().await;
}

/// A run that panics leaves the machine's line: the next run is not queued
/// behind it and finishes.
#[tokio::test]
async fn a_panicking_run_frees_the_queue() {
    let (_root, _state, _config, team, worker_id) =
        check_run_fixture("oneRun07", &["git --version"]).await;
    let other = add_checked_worker(&team, "oneRun08").await;
    team.check_runs
        .panic_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut notices = team.subscribe_board();
    team.run_checks_tool(Some(&worker_id))
        .await
        .expect("the run starts");
    next_notice(&mut notices, "stopped unexpectedly").await;
    eventually(|| async { team.check_runs.queued_for_test().is_empty().then_some(()) }).await;
    let answer = team
        .run_checks_tool(Some(&other.id))
        .await
        .expect("the next run starts");
    assert!(!answer.contains("queued behind"), "{answer}");
    let notice = next_notice(&mut notices, "Mnemo ran the checks for").await;
    assert!(notice.contains("1 passed, 0 failed"), "{notice}");
    team.shutdown().await;
}

/// A full check run never takes the machine's last heavy slot: with a worker
/// command on one of two slots, the run waits and the other slot stays free
/// for the next worker or proof command.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_run_leaves_a_heavy_slot_for_workers() {
    let marks = tempfile::tempdir().expect("marks dir");
    let command = recording_check(marks.path());
    let (_root, _state, config, team, worker_id) =
        check_run_fixture("oneRun09", &[command.as_str()]).await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let seen = marks.path().join(format!("{}.seen", checkout_name(&worker)));
    // The default two slots; a worker's build holds the first one.
    let slots = mnemo::machine_slots::HeavySlots::new(
        mnemo::machine_slots::default_dir(config.path()),
        2,
    );
    let worker_build = slots.try_take().guard().expect("a free slot");
    let mut notices = team.subscribe_board();
    team.run_checks_tool(Some(&worker_id))
        .await
        .expect("the run starts");
    // The run has its turn on the machine once it holds the check-run lock;
    // from then on it only needs a heavy slot to start its command. A run
    // that may take the last slot takes it within the window below.
    let lock = mnemo::machine_slots::HeavySlots::new(
        super::check_run::check_run_lock_dir(config.path()),
        1,
    );
    eventually(|| async {
        matches!(lock.try_take(), mnemo::machine_slots::SlotAttempt::Busy).then_some(())
    })
    .await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        assert!(!seen.exists(), "the check run took the machine's last heavy slot");
        let another = slots
            .try_take()
            .guard()
            .expect("a worker command still finds a free heavy slot");
        drop(another);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    drop(worker_build);
    let notice = next_notice(&mut notices, "Mnemo ran the checks for").await;
    assert!(notice.contains("1 passed, 0 failed"), "{notice}");
    assert!(seen.exists(), "the run ran once the slot was free");
    team.shutdown().await;
}

// --- Merge trains: several reviewed workers checked in one run (plan f8088ffd, step 8) ---

/// Named for the module filter: `cargo test --lib merge_train` runs them.
mod merge_train {
    use super::*;

    /// A clean `team_review` of `worker_id`; returns the review answer, which says
    /// whether the missing checks started.
    async fn review_clean(team: &TeamRuntime, worker_id: &str) -> String {
        let answer = team
            .handle_lead_host_tool(
                "team_review",
                json!({
                    "worker_id": worker_id,
                    "summary": "checked the diff",
                    "findings": [],
                    "evidence": serde_json::to_value(evidence()).expect("evidence"),
                }),
            )
            .await;
        assert!(answer.success, "{answer:?}");
        answer.output
    }

    /// Commit `contents` to `file` in `worker`'s checkout and return the new tip.
    async fn commit_in(worker: &WorkerRecord, file: &str, contents: &str) -> String {
        std::fs::write(worker.worktree.join(file), contents).expect("worker file");
        run_git(&worker.worktree, &["add", file]);
        run_git(&worker.worktree, &["commit", "-m", "worker change"]);
        phase3::tip(&worker.worktree).await.expect("worker tip")
    }

    /// Collect lead notices until, for each `(worker id, needle)`, one notice for
    /// that worker contains the needle. Returns every notice seen, in order.
    async fn gather_notices(
        receiver: &mut tokio::sync::broadcast::Receiver<BoardSignal>,
        wanted: &[(&str, &str)],
    ) -> Vec<String> {
        let mut texts: Vec<String> = Vec::new();
        let complete = |texts: &[String]| {
            wanted
                .iter()
                .all(|(id, needle)| find_notice_in(texts, id, needle).is_some())
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !complete(&texts) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match tokio::time::timeout(left, receiver.recv()).await {
                Ok(Ok(BoardSignal::Notice { text, .. })) => texts.push(text),
                Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    panic!("the board closed; notices so far: {texts:#?}")
                }
                Err(_) => panic!("not every notice of {wanted:?} came within 120 s: {texts:#?}"),
            }
        }
        texts
    }

    /// The index of the first notice for `worker_id` that contains `needle`.
    fn find_notice_in(texts: &[String], worker_id: &str, needle: &str) -> Option<usize> {
        texts.iter().position(|text| {
            text.starts_with(&format!("worker_id={worker_id}\n")) && text.contains(needle)
        })
    }

    /// The train sha a member's check detail names.
    fn train_sha_of(check: &WorkerCheck) -> String {
        check
            .detail
            .as_deref()
            .and_then(|detail| detail.strip_prefix("passed on merge train "))
            .and_then(|rest| rest.split(' ').next())
            .unwrap_or_else(|| panic!("a train detail: {check:?}"))
            .to_string()
    }

    /// Whether `ancestor` is in the history of `commit` in `root`'s repository.
    fn is_ancestor(root: &std::path::Path, ancestor: &str, commit: &str) -> bool {
        std::process::Command::new("git")
            .args(["merge-base", "--is-ancestor", ancestor, commit])
            .current_dir(root)
            .status()
            .expect("run git")
            .success()
    }

    /// A check command that appends its checkout folder's name to `<dir>/order`
    /// and fails only in the train checkout.
    fn fails_in_train_check(dir: &std::path::Path) -> String {
        let shown = dir.display();
        if cfg!(windows) {
            let script = dir.join("train.ps1");
            std::fs::write(
                &script,
                format!(
                    "$n = Split-Path -Leaf (Get-Location)\n\
                     Add-Content -LiteralPath '{shown}\\order' -Value $n\n\
                     if ($n -eq 'check-train') {{ Write-Output 'the train breaks'; exit 1 }}\n\
                     exit 0\n"
                ),
            )
            .expect("train.ps1");
            format!(
                "powershell -NoProfile -ExecutionPolicy Bypass -File \"{}\"",
                script.display()
            )
        } else {
            let script = dir.join("train.sh");
            std::fs::write(
                &script,
                format!(
                    "n=$(basename \"$PWD\")\n\
                     echo \"$n\" >> \"{shown}/order\"\n\
                     if [ \"$n\" = check-train ]; then echo 'the train breaks'; exit 1; fi\n\
                     exit 0\n"
                ),
            )
            .expect("train.sh");
            format!("sh \"{}\"", script.display())
        }
    }

    /// Two reviewed workers waiting behind a held machine are checked together:
    /// each one's checks carry its own tip and the train detail, and team_merge
    /// accepts both.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_waiting_workers_pass_as_one_train_and_both_can_merge() {
        let (root, _state, config, team, first) =
            check_run_fixture("train01", &["git --version", "git status"]).await;
        let second = add_checked_worker(&team, "train02").await;
        let first = team.worker(&first).await.expect("worker");
        let first_tip = phase3::tip(&first.worktree).await.expect("tip");
        let second_tip = phase3::tip(&second.worktree).await.expect("tip");
        // Another instance's run holds the machine.
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        let answer = review_clean(&team, &first.id).await;
        assert!(answer.contains("Mnemo is running the missing checks"), "{answer}");
        let answer = review_clean(&team, &second.id).await;
        assert!(answer.contains(", queued behind 1 check run(s)"), "{answer}");
        assert_eq!(
            team.check_runs.train.waiting_for_test(),
            vec![first.id.clone(), second.id.clone()]
        );
        drop(lock);
        let texts = gather_notices(
            &mut notices,
            &[(&first.id, "on merge train"), (&second.id, "on merge train")],
        )
        .await;
        let mut shas = Vec::new();
        for (worker, tip, other) in [
            (&first, &first_tip, &second.id),
            (&second, &second_tip, &first.id),
        ] {
            let notice = &texts[find_notice_in(&texts, &worker.id, "on merge train").expect("notice")];
            assert!(notice.contains("2 passed, 0 failed"), "{notice}");
            assert!(
                notice.contains(&format!(
                    "Merging {}, then {} in this queue order onto the lead tip ",
                    first.id, second.id
                )) && notice.contains(" matches what was checked."),
                "{notice}"
            );
            assert!(notice.ends_with("Merge it with team_merge."), "{notice}");
            let current = team.worker(&worker.id).await.expect("worker");
            assert_eq!(current.checks.len(), 2, "{:?}", current.checks);
            for check in &current.checks {
                assert_eq!(check.status, "passed", "{check:?}");
                assert_eq!(&check.tip, tip, "recorded on the member's own tip: {check:?}");
                let detail = check.detail.clone().unwrap_or_default();
                assert!(detail.starts_with("passed on merge train "), "{detail}");
                assert!(detail.ends_with(&format!(" with {other}")), "{detail}");
                shas.push(train_sha_of(check));
            }
        }
        shas.dedup();
        assert_eq!(shas.len(), 1, "one train: {shas:?}");
        // The train commit holds both tips, merged onto the lead tip.
        assert!(is_ancestor(root.path(), &first_tip, &shas[0]));
        assert!(is_ancestor(root.path(), &second_tip, &shas[0]));
        let checkout = crate::mnemo2::team::merge_train::train_checkout(root.path());
        assert!(checkout.join(".git").exists(), "the train checkout stays for the next train");
        assert!(!mnemo::app::worktrees::is_pool_checkout(&checkout));
        for worker in [&first, &second] {
            let merged = team
                .handle_lead_host_tool("team_merge", json!({"worker_id": worker.id}))
                .await;
            assert!(merged.success, "{merged:?}");
        }
        team.shutdown().await;
    }

    /// A worker whose tip conflicts with the train leaves it and runs its own
    /// checks next; the others still pass as a train.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_conflicting_worker_leaves_the_train_and_runs_alone() {
        let (root, _state, config, team, first) =
            check_run_fixture("train03", &["git --version"]).await;
        let first = team.worker(&first).await.expect("worker");
        let second = add_checked_worker(&team, "train04").await;
        let third = add_checked_worker(&team, "train05").await;
        commit_in(&second, "conflict.txt", "second\n").await;
        let third_tip = commit_in(&third, "conflict.txt", "third\n").await;
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        for worker in [&first, &second, &third] {
            let answer = review_clean(&team, &worker.id).await;
            assert!(answer.contains("Mnemo is running the missing checks"), "{answer}");
        }
        drop(lock);
        let alone = format!("Mnemo ran the checks for {} at", third.id);
        let texts = gather_notices(
            &mut notices,
            &[
                (&first.id, "on merge train"),
                (&second.id, "on merge train"),
                (&third.id, "conflicts with the train"),
                (&third.id, &alone),
            ],
        )
        .await;
        let left = &texts[find_notice_in(&texts, &third.id, "conflicts with the train").expect("left")];
        assert!(left.contains("its own check run follows"), "{left}");
        let single = &texts[find_notice_in(&texts, &third.id, &alone).expect("single")];
        assert!(!single.contains("merge train"), "{single}");
        assert!(single.contains("1 passed, 0 failed"), "{single}");
        for (worker, other) in [(&first, &second.id), (&second, &first.id)] {
            let current = team.worker(&worker.id).await.expect("worker");
            let detail = current.checks[0].detail.clone().unwrap_or_default();
            assert!(detail.ends_with(&format!(" with {other}")), "{detail}");
        }
        let third_now = team.worker(&third.id).await.expect("worker");
        assert_eq!(third_now.checks.len(), 1, "{:?}", third_now.checks);
        assert_eq!(third_now.checks[0].tip, third_tip);
        let detail = third_now.checks[0].detail.clone().unwrap_or_default();
        assert!(detail.starts_with("run by Mnemo: exit 0"), "{detail}");
        // The aborted merge left the train checkout clean.
        let checkout = crate::mnemo2::team::merge_train::train_checkout(root.path());
        let status = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(&checkout)
            .output()
            .expect("git status");
        assert!(status.status.success());
        assert!(status.stdout.is_empty(), "{}", String::from_utf8_lossy(&status.stdout));
        team.shutdown().await;
    }

    /// A train that fails records nothing on its members, names the train sha and
    /// the failed command, and every member then runs alone, in queue order.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_train_records_nothing_and_falls_back_to_single_runs() {
        let marks = tempfile::tempdir().expect("marks dir");
        let command = fails_in_train_check(marks.path());
        let (root, _state, config, team, first) =
            check_run_fixture("train06", &[command.as_str()]).await;
        let first = team.worker(&first).await.expect("worker");
        let second = add_checked_worker(&team, "train07").await;
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        for worker in [&first, &second] {
            review_clean(&team, &worker.id).await;
        }
        drop(lock);
        let single = |worker: &WorkerRecord| format!("Mnemo ran the checks for {} at", worker.id);
        let (first_single, second_single) = (single(&first), single(&second));
        let texts = gather_notices(
            &mut notices,
            &[
                (&first.id, "Merge train "),
                (&second.id, "Merge train "),
                (&first.id, &first_single),
                (&second.id, &second_single),
            ],
        )
        .await;
        for (worker, own) in [(&first, &first_single), (&second, &second_single)] {
            let failed = find_notice_in(&texts, &worker.id, "Merge train ").expect("failed");
            let notice = &texts[failed];
            assert!(notice.contains(&format!("failed `{command}`")), "{notice}");
            assert!(
                notice.contains(&format!(
                    "nothing was recorded on {}. Its own check run follows.",
                    worker.id
                )),
                "{notice}"
            );
            let sha = notice
                .split("Merge train ")
                .nth(1)
                .and_then(|rest| rest.split(' ').next())
                .expect("the train sha");
            let tip = phase3::tip(&worker.worktree).await.expect("tip");
            assert!(is_ancestor(root.path(), &tip, sha), "{notice}");
            let ran = find_notice_in(&texts, &worker.id, own).expect("single");
            assert!(failed < ran, "the single run follows the train's notice");
            assert!(texts[ran].contains("1 passed, 0 failed"), "{}", texts[ran]);
            let current = team.worker(&worker.id).await.expect("worker");
            assert_eq!(current.checks.len(), 1, "{:?}", current.checks);
            let detail = current.checks[0].detail.clone().unwrap_or_default();
            assert!(detail.starts_with("run by Mnemo: exit 0"), "{detail}");
            assert!(!detail.contains("merge train"), "{detail}");
        }
        let order = std::fs::read_to_string(marks.path().join("order")).expect("order");
        let order: Vec<&str> = order.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
        assert_eq!(
            order,
            vec![
                "check-train",
                checkout_name(&first).as_str(),
                checkout_name(&second).as_str()
            ]
        );
        team.shutdown().await;
    }

    /// A remote worker's checks run on its node: its run takes no seat, never
    /// joins the train, and the local workers' train names only them.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_remote_worker_never_joins_a_train() {
        let rig = Rig::start().await;
        let (mut remote, _node, remote_tip) = rig.worker_on_node("abcd1299", true).await;
        let root = remote
            .worktree
            .parent()
            .and_then(std::path::Path::parent)
            .expect("the rig root")
            .to_path_buf();
        std::fs::create_dir_all(root.join(".coding")).expect("coding dir");
        std::fs::write(
            root.join(".coding/checks.toml"),
            "commands = [\"git --version\"]\n",
        )
        .expect("checks.toml");
        let review_at = |tip: &str| ReviewRecord {
            summary: "reviewed".into(),
            tip: tip.to_string(),
            reviewed_at_ms: 1,
            evidence: Some(evidence()),
            lane: None,
        };
        remote.review = Some(review_at(&remote_tip));
        let team = rig.team().await;
        // The record goes in at once: the team releases node checkouts no
        // record claims.
        team.records.lock().await.push(remote.clone());
        let mut locals = Vec::new();
        for id in ["trainL01", "trainL02"] {
            let mut record = worker(&root, id);
            run_git(
                &root,
                &[
                    "worktree",
                    "add",
                    "-q",
                    record.worktree.to_str().expect("utf-8 path"),
                    "-b",
                    &record.branch,
                ],
            );
            let tip = commit_in(&record, &format!("local-{id}.txt"), "local\n").await;
            record.review = Some(review_at(&tip));
            locals.push(record);
        }
        team.records.lock().await.extend(locals.iter().cloned());
        let lock = hold_check_run_lock(&team.config_dir);
        let mut notices = team.subscribe_board();
        for record in [&locals[0], &remote, &locals[1]] {
            let line = team.start_missing_checks(record).await.expect("the run starts");
            assert!(line.contains("Mnemo is running the missing checks"), "{line}");
        }
        assert_eq!(
            team.check_runs.train.waiting_for_test(),
            vec!["trainL01".to_string(), "trainL02".to_string()]
        );
        assert_eq!(
            team.check_runs.queued_for_test(),
            vec!["trainL01".to_string(), "trainL02".to_string()]
        );
        // The remote run finishes on its node while the machine is still held.
        let texts = gather_notices(&mut notices, &[("abcd1299", "on host node-a")]).await;
        let notice = &texts[find_notice_in(&texts, "abcd1299", "on host node-a").expect("remote")];
        assert!(notice.contains("1 passed, 0 failed"), "{notice}");
        assert!(!notice.contains("merge train"), "{notice}");
        drop(lock);
        gather_notices(
            &mut notices,
            &[("trainL01", "on merge train"), ("trainL02", "on merge train")],
        )
        .await;
        for (id, other) in [("trainL01", "trainL02"), ("trainL02", "trainL01")] {
            let current = team.worker(id).await.expect("worker");
            let detail = current.checks[0].detail.clone().unwrap_or_default();
            assert!(detail.ends_with(&format!(" with {other}")), "{detail}");
        }
        let remote_now = team.worker("abcd1299").await.expect("worker");
        let detail = remote_now.checks[0].detail.clone().unwrap_or_default();
        assert!(!detail.contains("merge train"), "{detail}");
    }

    /// A worker whose tip moves while it waits leaves the line with a notice and
    /// keeps no claim; the others still pass as a train.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_that_changes_while_queued_leaves_the_train() {
        let (_root, _state, config, team, first) =
            check_run_fixture("train08", &["git --version"]).await;
        let first = team.worker(&first).await.expect("worker");
        let second = add_checked_worker(&team, "train09").await;
        let third = add_checked_worker(&team, "train10").await;
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        for worker in [&first, &second, &third] {
            review_clean(&team, &worker.id).await;
        }
        // The second worker commits while it waits.
        commit_in(&second, "later.txt", "later\n").await;
        drop(lock);
        let texts = gather_notices(
            &mut notices,
            &[
                (&first.id, "on merge train"),
                (&third.id, "on merge train"),
                (&second.id, "changed while it waited"),
            ],
        )
        .await;
        let left = &texts[find_notice_in(&texts, &second.id, "changed while it waited").expect("left")];
        assert!(left.contains("its tip moved from"), "{left}");
        assert!(left.contains("Nothing was run or recorded"), "{left}");
        assert!(!team.check_runs.is_active(&second.id), "the claim went with the seat");
        let second_now = team.worker(&second.id).await.expect("worker");
        assert!(second_now.checks.is_empty(), "{:?}", second_now.checks);
        for (worker, other) in [(&first, &third.id), (&third, &first.id)] {
            let current = team.worker(&worker.id).await.expect("worker");
            let detail = current.checks[0].detail.clone().unwrap_or_default();
            assert!(detail.ends_with(&format!(" with {other}")), "{detail}");
        }
        team.shutdown().await;
    }

    /// A train records its results on every member, so two waiting workers
    /// that queued with different command lists are never trained together:
    /// each runs alone and records its own list.
    #[tokio::test(flavor = "multi_thread")]
    async fn workers_with_different_command_lists_are_not_trained_together() {
        let (root, _state, config, team, first) =
            check_run_fixture("train11", &["git --version"]).await;
        let first = team.worker(&first).await.expect("worker");
        let second = add_checked_worker(&team, "train12").await;
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        review_clean(&team, &first.id).await;
        // The project's list grows before the second worker queues.
        std::fs::write(
            root.path().join(".coding/checks.toml"),
            "commands = [\"git --version\", \"git status\"]\n",
        )
        .expect("checks.toml");
        review_clean(&team, &second.id).await;
        assert_eq!(
            team.check_runs.train.waiting_for_test(),
            vec![first.id.clone(), second.id.clone()]
        );
        drop(lock);
        let single = |worker: &WorkerRecord| format!("Mnemo ran the checks for {} at", worker.id);
        let (first_single, second_single) = (single(&first), single(&second));
        let texts = gather_notices(
            &mut notices,
            &[(&first.id, &first_single), (&second.id, &second_single)],
        )
        .await;
        assert!(
            texts.iter().all(|text| !text.contains("merge train")),
            "{texts:#?}"
        );
        for (worker, count) in [(&first, 1), (&second, 2)] {
            let current = team.worker(&worker.id).await.expect("worker");
            assert_eq!(current.checks.len(), count, "{:?}", current.checks);
            for check in &current.checks {
                let detail = check.detail.clone().unwrap_or_default();
                assert!(detail.starts_with("run by Mnemo: exit 0"), "{detail}");
            }
        }
        team.shutdown().await;
    }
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
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    fixture
        .team
        .dispatch_request(agent_dispatch_request(
            &fixture.plan_id,
            "implement the agent-tier handling",
            worker_id,
        ))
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
        .handle_lead_host_tool("team_status", serde_json::json!({"worker_id": worker_id}))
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

#[tokio::test]
async fn team_agent_started_records_the_agent_and_its_transcript() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch01").await;
    let team = &fixture.team;
    // The documented location is searched when no path is given; a missing
    // file stores the id and says so.
    let early = start_agent(team, "agentWatch01", serde_json::json!({})).await;
    assert!(early.success, "{}", early.output);
    assert!(early.output.contains("not found yet"), "{}", early.output);
    let worker = team.worker("agentWatch01").await.expect("worker");
    assert_eq!(worker.claude_agent_id.as_deref(), Some("a1b2c3"));
    assert_eq!(worker.claude_agent_transcript, None);
    // The file appears: a later read finds it and keeps it on the record.
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    let agent = status_agent(team, "agentWatch01").await;
    assert_eq!(agent["transcript"], transcript.to_string_lossy().as_ref());
    let worker = team.worker("agentWatch01").await.expect("worker");
    assert_eq!(
        worker.claude_agent_transcript.as_deref(),
        Some(transcript.to_string_lossy().as_ref())
    );
    // A given path wins, and an unknown worker is refused.
    let named = start_agent(
        team,
        "agentWatch01",
        serde_json::json!({"transcript_path": transcript.to_string_lossy()}),
    )
    .await;
    assert!(named.success, "{}", named.output);
    assert!(named.output.contains("follows its transcript"), "{}", named.output);
    let missing = start_agent(team, "noSuchWorker1", serde_json::json!({})).await;
    assert!(!missing.success);
    // The watcher runs while the registered worker works, and stops on shutdown.
    assert!(team.agent_watch.running_for_test());
    team.shutdown().await;
    assert!(!team.agent_watch.running_for_test());
}

#[tokio::test]
async fn team_status_shows_agent_activity_from_the_transcript() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch02").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    assert!(start_agent(team, "agentWatch02", serde_json::json!({})).await.success);
    let agent = status_agent(team, "agentWatch02").await;
    assert_eq!(agent["id"], "a1b2c3");
    assert_eq!(agent["tool_calls"], 2, "{agent}");
    assert_eq!(agent["tokens"], 1125, "{agent}");
    assert_eq!(agent["finished"], false);
    assert_eq!(agent["stalled"], false);
    assert!(agent["last_activity_ms"].as_u64().unwrap_or(0) > 0, "{agent}");
    // Reading is incremental: a second look counts nothing twice, and an
    // appended line counts once.
    let again = status_agent(team, "agentWatch02").await;
    assert_eq!(again["tool_calls"], 2);
    let mut text = AGENT_TRANSCRIPT.to_string();
    text.push_str("{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"t3\",\"name\":\"Bash\",\"input\":{}}],\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n");
    write_agent_transcript(&transcript, &text);
    let more = status_agent(team, "agentWatch02").await;
    assert_eq!(more["tool_calls"], 3, "{more}");
    assert_eq!(more["tokens"], 1130, "{more}");
    team.shutdown().await;
}

#[tokio::test]
async fn a_silent_agent_is_flagged_stalled() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch03").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    assert!(start_agent(team, "agentWatch03", serde_json::json!({})).await.success);
    let mut notices = team.subscribe_board();
    team.agent_watch_tick().await;
    assert!(count_notices(&mut notices, "has written nothing").is_empty());
    assert_eq!(status_agent(team, "agentWatch03").await["stalled"], false);

    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(11 * 60);
    std::fs::File::options()
        .write(true)
        .open(&transcript)
        .expect("open")
        .set_modified(old)
        .expect("set mtime");
    assert_eq!(status_agent(team, "agentWatch03").await["stalled"], true);
    team.agent_watch_tick().await;
    team.agent_watch_tick().await;
    let sent = count_notices(&mut notices, "has written nothing");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].contains("agentWatch03's Claude Code agent has written nothing for 11 minutes; it may have stalled or stopped. Check it, then continue it with SendMessage, or mark the run failed with team_agent_done."),
        "{}",
        sent[0]
    );
    team.shutdown().await;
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

/// Date a transcript's last write `secs` seconds back.
fn age_transcript(path: &std::path::Path, secs: u64) {
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(old)
        .expect("set mtime");
}

/// A registered agent worker whose agent's transcript says it ended, after
/// one watcher pass.
async fn auto_finished_agent(
    worker_id: &str,
) -> (RoutingFixture, tempfile::TempDir, std::path::PathBuf) {
    let (fixture, projects, transcript) = agent_watch_fixture(worker_id).await;
    write_agent_transcript(&transcript, FINISHED_TRANSCRIPT);
    assert!(start_agent(&fixture.team, worker_id, serde_json::json!({})).await.success);
    // Only the notices of the finish count.
    fixture.team.drain_external_notices();
    append_agent_jsonl(&transcript, FINISHED_HANDBACK);
    std::fs::write(
        transcript.with_extension("meta.json"),
        "{\"agentType\":\"general-purpose\",\"finished\":true}",
    )
    .expect("meta");
    fixture.team.agent_watch_tick().await;
    (fixture, projects, transcript)
}

fn finished_notices(team: &TeamRuntime, worker_id: &str) -> Vec<String> {
    team.drain_external_notices()
        .into_iter()
        .filter(|notice| notice.contains(worker_id) && notice.contains("finished its turn"))
        .collect()
}

#[tokio::test]
async fn a_finished_agent_transcript_finishes_the_worker_without_team_agent_done() {
    let (fixture, _projects, _transcript) = auto_finished_agent("agentWatch04").await;
    let team = &fixture.team;
    let worker = team.worker("agentWatch04").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 1);
    assert_eq!(worker.report.as_deref(), Some("Committed abc1234; the tests pass."));
    // Further passes finish nothing again.
    team.agent_watch_tick().await;
    team.agent_watch_tick().await;
    let sent = finished_notices(team, "agentWatch04");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("Review it now"), "{}", sent[0]);
    assert!(sent[0].contains("Committed abc1234; the tests pass."), "{}", sent[0]);
    assert!(!sent[0].contains("call team_agent_done"), "{}", sent[0]);
    // It survives the lead's stale-notice filter, as a session's does.
    assert_eq!(team.current_notices(sent).await.len(), 1);
    assert_eq!(team.worker("agentWatch04").await.expect("worker").turns, 1);
    team.shutdown().await;
}

#[tokio::test]
async fn an_agent_without_a_final_message_finishes_with_the_fallback_report() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch12").await;
    let team = &fixture.team;
    write_agent_transcript(
        &transcript,
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"Bash\",\"input\":{}}]}}\n",
    );
    assert!(start_agent(team, "agentWatch12", serde_json::json!({})).await.success);
    std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
    // Without a hand-back, only after the stall window of silence.
    age_transcript(&transcript, 11 * 60);
    team.agent_watch_tick().await;
    let worker = team.worker("agentWatch12").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(
        worker.report.as_deref(),
        Some("The Claude Code agent finished without a final message.")
    );
    team.shutdown().await;
}

#[tokio::test]
async fn team_agent_done_after_an_auto_finish_keeps_one_notice_and_takes_the_leads_report() {
    let (fixture, _projects, _transcript) = auto_finished_agent("agentWatch13").await;
    let team = &fixture.team;
    assert_eq!(finished_notices(team, "agentWatch13").len(), 1);
    let done = team
        .agent_done("agentWatch13", "The lead's fuller report.".into(), false)
        .await
        .expect("team_agent_done on a run Mnemo finished succeeds");
    assert_eq!(done.status, WorkerStatus::Completed);
    assert_eq!(done.turns, 1, "the run is not counted twice");
    assert_eq!(done.report.as_deref(), Some("The lead's fuller report."));
    assert!(finished_notices(team, "agentWatch13").is_empty(), "no second notice");
    // An empty report keeps the one stored.
    let again = team
        .agent_done("agentWatch13", "  ".into(), false)
        .await
        .expect("a second call on the same run");
    assert_eq!(again.report.as_deref(), Some("The lead's fuller report."));
    assert!(team.drain_external_notices().is_empty());
    team.shutdown().await;
}

#[tokio::test]
async fn team_agent_done_failed_after_an_auto_finish_marks_it_failed() {
    let (fixture, _projects, _transcript) = auto_finished_agent("agentWatch14").await;
    let team = &fixture.team;
    assert_eq!(finished_notices(team, "agentWatch14").len(), 1);
    let failed = team
        .agent_done("agentWatch14", "the build never passed".into(), true)
        .await
        .expect("team_agent_done failed on a run Mnemo finished");
    assert_eq!(failed.status, WorkerStatus::Failed);
    assert_eq!(failed.turns, 1);
    assert_eq!(failed.report.as_deref(), Some("the build never passed"));
    let notices = team.current_notices(team.drain_external_notices()).await;
    let notice = notices
        .iter()
        .find(|notice| notice.contains("agentWatch14"))
        .expect("the failed notice");
    assert!(notice.contains("could not finish its turn"), "{notice}");
    // The run is closed now: a further call is refused.
    assert!(team.agent_done("agentWatch14", "again".into(), false).await.is_err());
    team.shutdown().await;
}

#[tokio::test]
async fn a_lead_team_agent_done_before_the_watcher_leaves_nothing_to_finish() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch15").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, FINISHED_TRANSCRIPT);
    assert!(start_agent(team, "agentWatch15", serde_json::json!({})).await.success);
    std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
    team.drain_external_notices();
    // The watcher saw the finish, but the lead's call won the merge lock.
    let run = super::agent_watch::FinishedRun {
        worker_id: "agentWatch15".into(),
        agent_id: "a1b2c3".into(),
        turns: 0,
        transcript: Some(transcript.to_string_lossy().into_owned()),
        report: None,
    };
    team.agent_done("agentWatch15", "the lead's report".into(), false)
        .await
        .expect("the lead closes the run");
    assert!(!team.auto_finish_agent(&run).await.expect("no error"));
    let worker = team.worker("agentWatch15").await.expect("worker");
    assert_eq!(worker.turns, 1);
    assert_eq!(worker.report.as_deref(), Some("the lead's report"));
    assert_eq!(finished_notices(team, "agentWatch15").len(), 1);
    team.shutdown().await;
}

// --- An agent worker finishes on its hand-back (plan f8088ffd, step 3) ------

/// The fragment an agent writes before it waits on its own background work.
const WAITING_TEXT: &str = "I'll wait for the completion notification.";

/// A transcript whose agent is waiting on its own background work: Claude
/// Code flags it finished, but it has handed nothing back.
fn waiting_transcript() -> String {
    format!(
        "{FINISHED_TRANSCRIPT}{}\n",
        serde_json::json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [{"type": "text", "text": WAITING_TEXT}],
                "stop_reason": "end_turn",
            },
        })
    )
}

/// The id Claude Code gave the background command a fixture's agent started.
const BACKGROUND_ID: &str = "btest7x2k";

/// A transcript whose agent started a background command of its own and waits
/// for its completion notification: Claude Code flags it finished, and it
/// writes nothing while it waits.
fn background_transcript() -> String {
    format!(
        "{FINISHED_TRANSCRIPT}{}\n{}\n{}\n",
        serde_json::json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "Running the full suite."},
                    {
                        "type": "tool_use",
                        "id": "toolu_bg1",
                        "name": "Bash",
                        "input": {"command": "cargo test --workspace", "run_in_background": true},
                    },
                ],
                "stop_reason": "tool_use",
            },
        }),
        serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "tool_use_id": "toolu_bg1",
                    "type": "tool_result",
                    "content": format!(
                        "Command running in background with ID: {BACKGROUND_ID}. Output is being written to: C:\\Users\\me\\AppData\\Local\\Temp\\claude\\tasks\\{BACKGROUND_ID}.output. You will be notified when it completes - do not poll that file or sleep while waiting."
                    ),
                    "is_error": false,
                }],
            },
        }),
        serde_json::json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [{"type": "text", "text": WAITING_TEXT}],
                "stop_reason": "end_turn",
            },
        })
    )
}

/// The task notification Claude Code appends to the transcript when a
/// background command ends: a meta user entry whose text names its task id.
fn background_done_notice(id: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({
            "type": "user",
            "isMeta": true,
            "message": {
                "role": "user",
                "content": format!(
                    "[SYSTEM NOTIFICATION - NOT USER INPUT]\nThis is an automated background-task event, NOT a message from the user.\n\n<task-notification>\n<task-id>{id}</task-id>\n<tool-use-id>toolu_bg1</tool-use-id>\n<status>completed</status>\n<summary>Background command \"cargo test --workspace\" completed (exit code 0)</summary>\n</task-notification>"
                ),
            },
            "origin": {"kind": "task-notification", "producer": "session-task"},
        })
    )
}

#[tokio::test]
async fn a_handback_finishes_the_worker_with_its_message() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentHandback01").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, &waiting_transcript());
    assert!(start_agent(team, "agentHandback01", serde_json::json!({})).await.success);
    team.drain_external_notices();
    // The hand-back alone finishes it: no meta flag is written.
    append_agent_jsonl(&transcript, &handback_line("toolu_h1", "Handed back: abc1234, tests green."));
    team.agent_watch_tick().await;
    let worker = team.worker("agentHandback01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 1);
    assert_eq!(worker.report.as_deref(), Some("Handed back: abc1234, tests green."));
    let sent = finished_notices(team, "agentHandback01");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("Handed back: abc1234, tests green."), "{}", sent[0]);
    assert!(!sent[0].contains(WAITING_TEXT), "{}", sent[0]);
    // The lead may still replace the report; no second notice goes out.
    let done = team
        .agent_done("agentHandback01", "The lead's report.".into(), false)
        .await
        .expect("team_agent_done after the hand-back");
    assert_eq!(done.turns, 1);
    assert_eq!(done.report.as_deref(), Some("The lead's report."));
    assert!(finished_notices(team, "agentHandback01").is_empty(), "no second notice");
    team.shutdown().await;
}

#[tokio::test]
async fn a_finished_flag_without_a_handback_does_not_finish_early() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentHandback02").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, &waiting_transcript());
    assert!(start_agent(team, "agentHandback02", serde_json::json!({})).await.success);
    team.drain_external_notices();
    std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
    team.agent_watch_tick().await;
    team.agent_watch_tick().await;
    let worker = team.worker("agentHandback02").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Working, "the flag alone finishes nothing");
    assert_eq!(worker.turns, 0);
    assert!(finished_notices(team, "agentHandback02").is_empty());
    let agent = status_agent(team, "agentHandback02").await;
    assert_eq!(agent["finished"], false, "{agent}");
    assert_eq!(agent["stalled"], false, "{agent}");
    // Its background work done, the agent hands back: now it finishes.
    append_agent_jsonl(&transcript, &handback_line("toolu_h1", "The real report."));
    team.agent_watch_tick().await;
    let worker = team.worker("agentHandback02").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.report.as_deref(), Some("The real report."));
    assert_eq!(finished_notices(team, "agentHandback02").len(), 1);
    team.shutdown().await;
}

#[tokio::test]
async fn an_agent_that_never_hands_back_finishes_after_the_stall_window() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentHandback03").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, &waiting_transcript());
    assert!(start_agent(team, "agentHandback03", serde_json::json!({})).await.success);
    team.drain_external_notices();
    let mut notices = team.subscribe_board();
    std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
    age_transcript(&transcript, 9 * 60);
    team.agent_watch_tick().await;
    assert_eq!(
        team.worker("agentHandback03").await.expect("worker").status,
        WorkerStatus::Working,
        "inside the stall window it is not finished"
    );
    // Silent past the stall window: finished with its last message, today's
    // rule, and no stall notice.
    age_transcript(&transcript, 11 * 60);
    team.agent_watch_tick().await;
    let worker = team.worker("agentHandback03").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 1);
    assert_eq!(worker.report.as_deref(), Some(WAITING_TEXT));
    assert_eq!(finished_notices(team, "agentHandback03").len(), 1);
    assert!(count_notices(&mut notices, "has written nothing").is_empty());
    team.shutdown().await;
}

#[tokio::test]
async fn an_agent_waiting_on_its_background_command_is_not_finished_by_silence() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentBackground01").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, &background_transcript());
    assert!(start_agent(team, "agentBackground01", serde_json::json!({})).await.success);
    team.drain_external_notices();
    let mut notices = team.subscribe_board();
    std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
    // Silent past the stall window while its own command still runs: the
    // agent is waiting on that work, so the silence finishes nothing.
    age_transcript(&transcript, 11 * 60);
    team.agent_watch_tick().await;
    team.agent_watch_tick().await;
    let worker = team.worker("agentBackground01").await.expect("worker");
    assert_eq!(
        worker.status,
        WorkerStatus::Working,
        "a pending background command holds the silence fallback back"
    );
    assert_eq!(worker.turns, 0);
    assert!(finished_notices(team, "agentBackground01").is_empty());
    let agent = status_agent(team, "agentBackground01").await;
    assert_eq!(agent["finished"], false, "{agent}");
    assert_eq!(agent["stalled"], false, "{agent}");
    assert!(count_notices(&mut notices, "has written nothing").is_empty());
    // The command reports back: nothing is pending, so the silence fallback
    // takes the run as it does for any agent that never hands back.
    append_agent_jsonl(&transcript, &background_done_notice(BACKGROUND_ID));
    team.agent_watch_tick().await;
    age_transcript(&transcript, 11 * 60);
    team.agent_watch_tick().await;
    let worker = team.worker("agentBackground01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 1);
    assert_eq!(worker.report.as_deref(), Some(WAITING_TEXT));
    assert_eq!(finished_notices(team, "agentBackground01").len(), 1);
    team.shutdown().await;
}

#[tokio::test]
async fn a_lost_background_notification_stops_blocking_after_the_cap() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentBackground02").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, &background_transcript());
    assert!(start_agent(team, "agentBackground02", serde_json::json!({})).await.success);
    team.drain_external_notices();
    let mut notices = team.subscribe_board();
    // Inside the cap the pending command holds the stall notice back.
    age_transcript(&transcript, 11 * 60);
    team.agent_watch_tick().await;
    let agent = status_agent(team, "agentBackground02").await;
    assert_eq!(agent["stalled"], false, "{agent}");
    assert!(count_notices(&mut notices, "has written nothing").is_empty());
    // Past the cap a lost notification no longer blocks: the stall notice
    // goes out as it does for any silent agent.
    age_transcript(&transcript, 2 * 60 * 60 + 60);
    team.agent_watch_tick().await;
    let agent = status_agent(team, "agentBackground02").await;
    assert_eq!(agent["stalled"], true, "{agent}");
    team.agent_watch_tick().await;
    let sent = count_notices(&mut notices, "has written nothing");
    assert_eq!(sent.len(), 1, "{sent:?}");
    // So does the fallback that finishes a run whose meta flag says finished.
    std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
    team.agent_watch_tick().await;
    let worker = team.worker("agentBackground02").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.report.as_deref(), Some(WAITING_TEXT));
    team.shutdown().await;
}

#[tokio::test]
async fn an_old_runs_handback_does_not_finish_a_resumed_run() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentHandback04").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, FINISHED_TRANSCRIPT);
    assert!(start_agent(team, "agentHandback04", serde_json::json!({})).await.success);
    team.drain_external_notices();
    append_agent_jsonl(&transcript, FINISHED_HANDBACK);
    team.agent_watch_tick().await;
    let worker = team.worker("agentHandback04").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 1);
    assert_eq!(finished_notices(team, "agentHandback04").len(), 1);
    // The lead resumes the agent: the first run's hand-back is still in the
    // transcript, and the meta flag still says finished.
    std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
    continue_agent(team, "agentHandback04").await;
    team.agent_watch_tick().await;
    append_agent_line(&transcript, "Running the tests again.");
    team.agent_watch_tick().await;
    let worker = team.worker("agentHandback04").await.expect("worker");
    assert!(
        matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing),
        "{:?}",
        worker.status
    );
    assert_eq!(worker.turns, 1);
    assert!(finished_notices(team, "agentHandback04").is_empty());
    // The new run's own hand-back finishes it, with its message.
    append_agent_jsonl(&transcript, &handback_line("toolu_h2", "Second run: tests pass."));
    team.agent_watch_tick().await;
    let worker = team.worker("agentHandback04").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 2);
    assert_eq!(worker.report.as_deref(), Some("Second run: tests pass."));
    assert_eq!(finished_notices(team, "agentHandback04").len(), 1);
    team.shutdown().await;
}

#[tokio::test]
async fn team_progress_lands_in_the_log_and_notifies() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("agentWatch05").await;
    let team = &fixture.team;
    let mut notices = team.subscribe_board();
    let posted = team
        .handle_lead_host_tool(
            "team_progress",
            serde_json::json!({"worker_id": "agentWatch05", "note": "  the change is in  "}),
        )
        .await;
    assert!(posted.success, "{}", posted.output);
    let worker = team.worker("agentWatch05").await.expect("worker");
    let entry = worker.inbox.last().expect("the note is in the log");
    assert_eq!(entry.sender, MessageSender::ClaudeAgent);
    assert_eq!(entry.kind, InboxKind::Progress);
    assert_eq!(entry.text, "the change is in");
    let sent = count_notices(&mut notices, "progress:");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0], "worker_id=agentWatch05\nagentWatch05 progress: the change is in");
    for note in ["   ".to_string(), "x".repeat(501)] {
        let refused = team
            .handle_lead_host_tool(
                "team_progress",
                serde_json::json!({"worker_id": "agentWatch05", "note": note}),
            )
            .await;
        assert!(!refused.success, "{}", refused.output);
    }
    assert_eq!(team.worker("agentWatch05").await.expect("worker").inbox.len(), worker.inbox.len());
    team.shutdown().await;
}

#[test]
fn the_agent_prompt_uses_no_mnemo_tools_and_no_cd_rule() {
    let mut record = worker(std::path::Path::new("D:/proj"), "agentWatch06");
    record.claude_agent = Some("opus".into());
    let prompt = super::record::agent_prompt(&record);
    let worktree = record.worktree.display().to_string();
    assert!(
        prompt.contains(&format!(
            "- You run in your own checkout of this project on branch {}; commit your work there.",
            record.branch
        )),
        "{prompt}"
    );
    assert!(prompt.contains("- Do not use Mnemo's team_* or plan_* tools."), "{prompt}");
    assert!(prompt.contains("- Run shell commands in the foreground."), "{prompt}");
    // The live run (plan 4d920eec step 6) showed the agent still prefixing
    // every command with a cd into the folder it already ran in.
    assert!(
        prompt.contains("- Your shell already starts in that checkout: run each command as it is, without a cd into the checkout first."),
        "{prompt}"
    );
    assert!(prompt.contains("Mnemo runs the full checks in .coding/checks.toml on your final commit."), "{prompt}");
    for gone in ["cd \"", "Set-Location", "team_progress", "plan_show", "Work only inside"] {
        assert!(!prompt.contains(gone), "{gone} is gone from the prompt: {prompt}");
    }
    assert!(!prompt.contains(&worktree), "the prompt names no folder: {prompt}");
}

// --- Audit fixes for the agent watch (plan ca7f2177, step 1) ----------------

fn notice_keys(
    receiver: &mut tokio::sync::broadcast::Receiver<BoardSignal>,
    needle: &str,
) -> Vec<String> {
    let mut found = Vec::new();
    while let Ok(signal) = receiver.try_recv() {
        if let BoardSignal::Notice { key, text } = signal {
            if text.contains(needle) {
                found.push(key);
            }
        }
    }
    found
}

#[tokio::test]
async fn team_agent_started_ignores_a_path_outside_claude_projects() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch07").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    let outside = tempfile::tempdir().expect("outside folder");
    let stray = outside.path().join("agent-a1b2c3.jsonl");
    std::fs::write(&stray, AGENT_TRANSCRIPT).expect("stray file");
    let result = start_agent(
        team,
        "agentWatch07",
        serde_json::json!({"transcript_path": stray.to_string_lossy()}),
    )
    .await;
    assert!(result.success, "{}", result.output);
    assert!(result.output.contains("was ignored"), "{}", result.output);
    let worker = team.worker("agentWatch07").await.expect("worker");
    // The documented location is used instead.
    assert_eq!(
        worker.claude_agent_transcript.as_deref(),
        Some(transcript.to_string_lossy().as_ref())
    );
    // A file under the projects folder with another agent's name is ignored too.
    let other = transcript.with_file_name("agent-zzz.jsonl");
    std::fs::write(&other, AGENT_TRANSCRIPT).expect("other file");
    let result = start_agent(
        team,
        "agentWatch07",
        serde_json::json!({"transcript_path": other.to_string_lossy()}),
    )
    .await;
    assert!(result.output.contains("was ignored"), "{}", result.output);
    team.shutdown().await;
}

#[tokio::test]
async fn a_replaced_transcript_resets_the_counts() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch08").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    assert!(start_agent(team, "agentWatch08", serde_json::json!({})).await.success);
    assert_eq!(status_agent(team, "agentWatch08").await["tool_calls"], 2);
    // Same length, different content.
    let replaced = AGENT_TRANSCRIPT.replace("tool_use", "tool_xyz");
    assert_eq!(replaced.len(), AGENT_TRANSCRIPT.len());
    write_agent_transcript(&transcript, &replaced);
    let agent = status_agent(team, "agentWatch08").await;
    assert_eq!(agent["tool_calls"], 0, "{agent}");
    assert_eq!(agent["tokens"], 1125, "{agent}");
    team.shutdown().await;
}

#[tokio::test]
async fn a_partial_line_is_read_once() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch09").await;
    let team = &fixture.team;
    let lines: Vec<&str> = AGENT_TRANSCRIPT.lines().collect();
    let (first, second) = (lines[1], lines[3]);
    let cut = second.len() / 2;
    write_agent_transcript(
        &transcript,
        &format!("{first}\n{}", &second[..cut]),
    );
    assert!(start_agent(team, "agentWatch09", serde_json::json!({})).await.success);
    let agent = status_agent(team, "agentWatch09").await;
    assert_eq!(agent["tool_calls"], 1, "{agent}");
    // The unfinished half is kept, not reread.
    assert_eq!(team.agent_watch.tail_len_for_test("agentWatch09"), Some(cut));
    write_agent_transcript(&transcript, &format!("{first}\n{second}\n"));
    let agent = status_agent(team, "agentWatch09").await;
    assert_eq!(agent["tool_calls"], 2, "{agent}");
    assert_eq!(agent["tokens"], 1125, "{agent}");
    assert_eq!(team.agent_watch.tail_len_for_test("agentWatch09"), Some(0));
    team.shutdown().await;
}

#[tokio::test]
async fn a_second_finish_notifies_again() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch10").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, FINISHED_TRANSCRIPT);
    assert!(start_agent(team, "agentWatch10", serde_json::json!({})).await.success);
    team.drain_external_notices();
    let meta = transcript.with_extension("meta.json");
    append_agent_jsonl(&transcript, FINISHED_HANDBACK);
    std::fs::write(&meta, "{\"finished\":true}").expect("meta");
    team.agent_watch_tick().await;
    let first = finished_notices(team, "agentWatch10");
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(team.worker("agentWatch10").await.expect("worker").turns, 1);
    // The lead continued the agent: the worker works again. A finish the
    // agent has not left yet is not a new one.
    continue_agent(team, "agentWatch10").await;
    team.agent_watch_tick().await;
    assert_eq!(team.worker("agentWatch10").await.expect("worker").status, WorkerStatus::Working);
    std::fs::write(&meta, "{\"finished\":false}").expect("meta");
    append_agent_line(&transcript, "Second run done.");
    team.agent_watch_tick().await;
    append_agent_jsonl(&transcript, &handback_line("toolu_h2", "Second run done."));
    std::fs::write(&meta, "{\"finished\":true}").expect("meta");
    team.agent_watch_tick().await;
    let second = finished_notices(team, "agentWatch10");
    assert_eq!(second.len(), 1, "{second:?}");
    assert_ne!(first[0], second[0], "a new turn's notice");
    let worker = team.worker("agentWatch10").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 2);
    team.shutdown().await;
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

#[tokio::test]
async fn a_short_continuation_between_ticks_is_still_finished() {
    let (fixture, _projects, transcript) = auto_finished_agent("agentWatch16").await;
    let team = &fixture.team;
    assert_eq!(finished_notices(team, "agentWatch16").len(), 1);
    continue_agent(team, "agentWatch16").await;
    // The whole continuation runs between two passes: the transcript grows
    // and the agent ends again, so no pass ever sees it unfinished.
    append_agent_line(&transcript, "Tests pass again.");
    append_agent_jsonl(&transcript, &handback_line("toolu_h2", "Tests pass again."));
    team.agent_watch_tick().await;
    let worker = team.worker("agentWatch16").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 2);
    assert_eq!(worker.report.as_deref(), Some("Tests pass again."));
    assert_eq!(finished_notices(team, "agentWatch16").len(), 1);
    team.agent_watch_tick().await;
    assert!(finished_notices(team, "agentWatch16").is_empty());
    team.shutdown().await;
}

#[tokio::test]
async fn a_tick_during_a_continuation_start_does_not_finish_the_new_run() {
    let (fixture, _projects, transcript) = auto_finished_agent("agentWatch17").await;
    let team = &fixture.team;
    assert_eq!(finished_notices(team, "agentWatch17").len(), 1);
    // A watcher pass runs right after team_message put the worker back to
    // work, while the previous run's finished flag is still in the meta file.
    team.arm_run_start_probe();
    continue_agent(team, "agentWatch17").await;
    let probed = team.take_run_start_probe();
    assert!(probed.is_empty(), "the old finish was taken for the new run: {probed:?}");
    team.agent_watch_tick().await;
    let worker = team.worker("agentWatch17").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Working);
    assert_eq!(worker.turns, 1);
    assert!(finished_notices(team, "agentWatch17").is_empty());
    // The new run ends: now it finishes, with its own report.
    append_agent_line(&transcript, "The new run is done.");
    append_agent_jsonl(&transcript, &handback_line("toolu_h2", "The new run is done."));
    team.agent_watch_tick().await;
    let worker = team.worker("agentWatch17").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.report.as_deref(), Some("The new run is done."));
    team.shutdown().await;
}

#[tokio::test]
async fn an_auto_finish_closes_a_fix_round() {
    let (fixture, _projects, transcript) = auto_finished_agent("agentFix03").await;
    let team = &fixture.team;
    assert_eq!(finished_notices(team, "agentFix03").len(), 1);
    team.update_worker("agentFix03", |worker| {
        worker.status = WorkerStatus::InReview;
        worker.findings.push(open_finding("fixMe03"));
        worker.review_rounds = 1;
    })
    .await;
    // A pass right after the fix round starts does not finish it either.
    team.arm_run_start_probe();
    let routed = team
        .handle_lead_host_tool_from(
            "team_route_fix",
            json!({"worker_id": "agentFix03", "finding_id": "fixMe03"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(routed.success, "{}", routed.output);
    assert!(team.take_run_start_probe().is_empty());
    let fixing = team.worker("agentFix03").await.expect("worker");
    assert_eq!(fixing.status, WorkerStatus::Fixing);
    assert_eq!(fixing.fixer_finding_id.as_deref(), Some("fixMe03"));
    // The agent fixes it and ends.
    append_agent_line(&transcript, "Fixed fixMe03 at def5678.");
    append_agent_jsonl(&transcript, &handback_line("toolu_h2", "Fixed fixMe03 at def5678."));
    team.agent_watch_tick().await;
    let closed = team.worker("agentFix03").await.expect("worker");
    assert_eq!(closed.status, WorkerStatus::Completed);
    assert_eq!(closed.fixer_finding_id, None);
    assert_eq!(closed.turns, fixing.turns + 1);
    assert_eq!(closed.report.as_deref(), Some("Fixed fixMe03 at def5678."));
    assert_eq!(finished_notices(team, "agentFix03").len(), 1);
    team.shutdown().await;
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

/// A Mnemo2 start with one registered agent worker at work in the saved
/// ledger, and a projects folder holding (or not) its transcript.
struct RestartFixture {
    _root: tempfile::TempDir,
    _state: tempfile::TempDir,
    _config: tempfile::TempDir,
    _projects: tempfile::TempDir,
    _projects_root: ThreadProjectsRoot,
    team: TeamRuntime,
    transcript: std::path::PathBuf,
}

async fn restart_with_agent(
    worker_id: &str,
    transcript_text: Option<&str>,
    silent_for: std::time::Duration,
) -> RestartFixture {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    let projects = tempfile::tempdir().expect("projects");
    init_git(root.path());
    let projects_root = ThreadProjectsRoot::set(projects.path());
    let transcript = std::fs::canonicalize(projects.path())
        .expect("canonical projects folder")
        .join("D--proj")
        .join("session1")
        .join("subagents")
        .join("agent-a1b2c3.jsonl");
    let then = std::time::SystemTime::now() - silent_for;
    if let Some(text) = transcript_text {
        write_agent_transcript(&transcript, text);
        std::fs::File::options()
            .write(true)
            .open(&transcript)
            .expect("open")
            .set_modified(then)
            .expect("set mtime");
    }
    let checkout = root.path().join("checkout");
    std::fs::create_dir_all(&checkout).expect("checkout");
    let mut record = test_worker_record(worker_id);
    record.claude_agent = Some("opus".into());
    record.claude_agent_id = Some("a1b2c3".into());
    record.claude_agent_transcript = Some(transcript.to_string_lossy().into_owned());
    record.status = WorkerStatus::Working;
    record.worktree = checkout;
    record.last_activity_ms = then
        .duration_since(std::time::UNIX_EPOCH)
        .expect("epoch")
        .as_millis();
    // These starts hand back at once, as they did before the grace existed.
    write_hand_back_grace(config.path(), 0);
    let team = open_test_team_with_config(root.path(), state.path(), vec![record], config.path())
        .await;
    RestartFixture {
        _root: root,
        _state: state,
        _config: config,
        _projects: projects,
        _projects_root: projects_root,
        team,
        transcript,
    }
}

#[tokio::test]
async fn a_running_agent_worker_survives_a_restart_and_is_finished_by_mnemo() {
    let fixture = restart_with_agent(
        "restartAgent01",
        Some(FINISHED_TRANSCRIPT),
        std::time::Duration::from_secs(60),
    )
    .await;
    let team = &fixture.team;
    // Still an agent worker at work, and watched.
    let worker = team.worker("restartAgent01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Working);
    assert_eq!(worker.claude_agent_id.as_deref(), Some("a1b2c3"));
    assert!(team.agent_watch.running_for_test(), "the agent watch runs");
    assert!(team.take_undelivered_notices().is_empty(), "nothing was handed back");
    // The agent ends: Mnemo finishes the worker.
    append_agent_jsonl(&fixture.transcript, FINISHED_HANDBACK);
    std::fs::write(fixture.transcript.with_extension("meta.json"), "{\"finished\":true}")
        .expect("meta");
    team.agent_watch_tick().await;
    let worker = team.worker("restartAgent01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 1);
    assert_eq!(worker.report.as_deref(), Some("Committed abc1234; the tests pass."));
    let held = team.take_undelivered_notices();
    assert_eq!(
        held.iter()
            .filter(|notice| notice.contains("restartAgent01") && notice.contains("finished its turn"))
            .count(),
        1,
        "{held:?}"
    );
    team.shutdown().await;
}

#[tokio::test]
async fn a_stalled_agent_is_handed_back_at_startup() {
    let fixture = restart_with_agent(
        "restartAgent02",
        Some(AGENT_TRANSCRIPT),
        std::time::Duration::from_secs(11 * 60),
    )
    .await;
    let team = &fixture.team;
    let worker = team.worker("restartAgent02").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Interrupted);
    assert_eq!(worker.claude_agent, None);
    assert_eq!(worker.claude_agent_id, None);
    assert!(worker.error.as_deref().is_some_and(|error| error.starts_with("Its Claude Code lead was away longer than")));
    let held = team.take_undelivered_notices();
    assert_eq!(
        held.iter().filter(|notice| notice.contains("restartAgent02 was handed back")).count(),
        1,
        "{held:?}"
    );
    team.shutdown().await;
}

#[tokio::test]
async fn an_agent_without_a_transcript_is_handed_back_at_startup() {
    let fixture = restart_with_agent(
        "restartAgent03",
        None,
        std::time::Duration::from_secs(11 * 60),
    )
    .await;
    let team = &fixture.team;
    let worker = team.worker("restartAgent03").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Interrupted);
    assert_eq!(worker.claude_agent, None);
    assert!(worker.error.as_deref().is_some_and(|error| error.starts_with("Its Claude Code lead was away longer than")));
    team.shutdown().await;
}

#[tokio::test]
async fn a_recent_agent_without_a_transcript_survives_a_restart() {
    let fixture = restart_with_agent(
        "restartAgent04",
        None,
        std::time::Duration::from_secs(60),
    )
    .await;
    let worker = fixture.team.worker("restartAgent04").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Working);
    assert!(worker.claude_agent.is_some());
    fixture.team.shutdown().await;
}

/// One worker's `team_status` entry.
async fn status_entry(team: &TeamRuntime, worker_id: &str) -> serde_json::Value {
    let result = team
        .handle_lead_host_tool("team_status", serde_json::json!({"worker_id": worker_id}))
        .await;
    assert!(result.success, "{}", result.output);
    let parsed: serde_json::Value = serde_json::from_str(&result.output).expect("status json");
    parsed["result"][0].clone()
}

/// One worker as the window's snapshot sends it.
async fn snapshot_worker(team: &TeamRuntime, worker_id: &str) -> serde_json::Value {
    let snapshot = serde_json::to_value(team.snapshot().await).expect("snapshot json");
    snapshot["workers"]
        .as_array()
        .expect("workers")
        .iter()
        .find(|worker| worker["id"] == worker_id)
        .cloned()
        .expect("the worker is in the snapshot")
}

#[tokio::test]
async fn an_unlaunched_agent_worker_reports_awaiting_launch() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentPhase01").await;
    let team = &fixture.team;
    assert_eq!(status_entry(team, "agentPhase01").await["agent_phase"], "awaiting_launch");
    assert_eq!(snapshot_worker(team, "agentPhase01").await["agent_phase"], "awaiting_launch");
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    assert!(start_agent(team, "agentPhase01", serde_json::json!({})).await.success);
    assert_eq!(status_entry(team, "agentPhase01").await["agent_phase"], "running");
    assert_eq!(snapshot_worker(team, "agentPhase01").await["agent_phase"], "running");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(11 * 60);
    std::fs::File::options()
        .write(true)
        .open(&transcript)
        .expect("open")
        .set_modified(old)
        .expect("set mtime");
    assert_eq!(status_entry(team, "agentPhase01").await["agent_phase"], "stalled");
    std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
    assert_eq!(snapshot_worker(team, "agentPhase01").await["agent_phase"], "finished");
    // Finished, the worker is no agent in work: no phase.
    team.agent_watch_tick().await;
    let entry = status_entry(team, "agentPhase01").await;
    assert!(entry.get("agent_phase").is_none(), "{entry}");
    assert!(snapshot_worker(team, "agentPhase01").await.get("agent_phase").is_none());
    team.shutdown().await;
}

#[tokio::test]
async fn agent_phase_is_not_written_to_team_json() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("agentPhase02").await;
    let team = &fixture.team;
    assert_eq!(snapshot_worker(team, "agentPhase02").await["agent_phase"], "awaiting_launch");
    team.persist().await.expect("save the ledger");
    let saved = std::fs::read_to_string(&team.persistence.path).expect("team.json");
    assert!(saved.contains("agentPhase02"), "the worker is saved");
    assert!(!saved.contains("agent_phase"), "{saved}");
    assert!(!saved.contains("awaiting_launch"), "{saved}");
    team.shutdown().await;
}

#[tokio::test]
async fn a_detached_lead_hands_back_an_unlaunched_agent_worker() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("handBack01").await;
    let team = &fixture.team;
    set_hand_back_grace(team, 0);
    let before = team.worker("handBack01").await.expect("worker");
    assert!(before.claude_agent.is_some());
    assert!(team.leave_external_lead().await, "the lead was attached");
    let worker = team.worker("handBack01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Interrupted);
    assert_eq!(worker.claude_agent, None);
    assert_eq!(worker.claude_agent_effort, None);
    assert_eq!(worker.claude_agent_id, None);
    assert_eq!(
        worker.error.as_deref(),
        Some(super::agent_watch::HANDED_BACK_REASON)
    );
    assert_eq!(worker.branch, before.branch);
    assert_eq!(worker.worktree, before.worktree);
    assert!(worker.worktree.is_dir(), "the checkout stays");
    // Saved, not only in memory.
    let saved = std::fs::read_to_string(&team.persistence.path).expect("team.json");
    assert!(saved.contains("Its Claude Code lead was away longer than"), "{saved}");
    // The next lead hears of it once.
    let held = team.take_undelivered_notices();
    let handed: Vec<_> = held
        .iter()
        .filter(|notice| notice.contains("handBack01 was handed back from Claude Code: Its Claude Code lead was away longer than"))
        .collect();
    assert_eq!(handed.len(), 1, "{held:?}");
    assert!(entry_has_no_phase(&status_entry(team, "handBack01").await));
    // An ordinary interrupted worker: team_resume starts it on a Mnemo model.
    let resumed = team
        .handle_lead_host_tool(
            "team_resume",
            serde_json::json!({"worker_id": "handBack01", "tier": "routine"}),
        )
        .await;
    assert!(resumed.success, "{}", resumed.output);
    let worker = team.worker("handBack01").await.expect("worker");
    assert_eq!(worker.claude_agent, None);
    assert_eq!(worker.branch, before.branch);
    assert!(team.live.lock().await.contains_key("handBack01"), "a Mnemo session runs it");
    team.shutdown().await;
}

fn entry_has_no_phase(entry: &serde_json::Value) -> bool {
    entry.get("agent_phase").is_none()
}

#[tokio::test]
async fn a_stalled_agent_is_handed_back_when_the_lead_leaves() {
    let (fixture, _projects, transcript) = agent_watch_fixture("handBack02").await;
    let team = &fixture.team;
    set_hand_back_grace(team, 0);
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    assert!(start_agent(team, "handBack02", serde_json::json!({})).await.success);
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(11 * 60);
    std::fs::File::options()
        .write(true)
        .open(&transcript)
        .expect("open")
        .set_modified(old)
        .expect("set mtime");
    assert!(team.leave_external_lead().await);
    let worker = team.worker("handBack02").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Interrupted);
    assert_eq!(worker.claude_agent, None);
    assert_eq!(worker.claude_agent_id, None);
    assert!(worker.error.as_deref().is_some_and(|error| error.starts_with("Its Claude Code lead was away longer than")));
    team.shutdown().await;
}

#[tokio::test]
async fn a_running_agent_is_left_alone_when_the_lead_leaves() {
    let (fixture, _projects, transcript) = agent_watch_fixture("handBack03").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    assert!(start_agent(team, "handBack03", serde_json::json!({})).await.success);
    assert!(team.leave_external_lead().await);
    let worker = team.worker("handBack03").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Working);
    assert_eq!(worker.claude_agent.as_deref(), Some("opus"));
    assert_eq!(worker.claude_agent_id.as_deref(), Some("a1b2c3"));
    assert!(team
        .take_undelivered_notices()
        .iter()
        .all(|notice| !notice.contains("handed back")));
    team.shutdown().await;
}

#[tokio::test]
async fn a_lead_that_came_back_keeps_its_agent_workers() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("handBack04").await;
    let team = &fixture.team;
    // The lead left and attached again before the hand-back ran.
    assert!(team.detach_external_lead());
    assert!(team.attach_external_lead());
    assert!(team.hand_back_agent_workers().await.expect("no error").is_empty());
    let worker = team.worker("handBack04").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Working);
    assert!(worker.claude_agent.is_some());
    team.shutdown().await;
}

#[tokio::test]
async fn mnemo2_start_hands_back_an_unlaunched_agent_worker() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    init_git(root.path());
    let projects = tempfile::tempdir().expect("projects");
    let _projects_root = ThreadProjectsRoot::set(projects.path());
    let mut waiting = test_worker_record("handBack05");
    waiting.claude_agent = Some("opus".into());
    waiting.status = WorkerStatus::Working;
    waiting.worktree = root.path().join("checkout");
    write_hand_back_grace(config.path(), 0);
    let team = open_test_team_with_config(root.path(), state.path(), vec![waiting], config.path())
        .await;
    let worker = team.worker("handBack05").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Interrupted);
    assert_eq!(worker.claude_agent, None);
    assert!(worker.error.as_deref().is_some_and(|error| error.starts_with("Its Claude Code lead was away longer than")));
    let held = team.take_undelivered_notices();
    assert_eq!(
        held.iter().filter(|notice| notice.contains("handBack05 was handed back")).count(),
        1,
        "{held:?}"
    );
    team.shutdown().await;
}

// --- Agent workers go back to Mnemo only when the lead is really gone
// (plan ee73bd2f) --------------------------------------------------------

/// Write `[routing] agent_hand_back_minutes` into a config folder before a
/// team opens there.
fn write_hand_back_grace(config: &std::path::Path, minutes: u64) {
    std::fs::write(
        crate::mnemo2::dispatch_routing::routing_settings_path(config),
        format!("[routing]\nagent_hand_back_minutes = {minutes}\n"),
    )
    .expect("mnemo2.toml");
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

/// An agent worker the lead left with a grace of 0, so it was handed back
/// at once.
async fn handed_back_agent(worker_id: &str) -> (RoutingFixture, tempfile::TempDir, std::path::PathBuf) {
    let (fixture, projects, transcript) = agent_watch_fixture(worker_id).await;
    set_hand_back_grace(&fixture.team, 0);
    assert!(fixture.team.leave_external_lead().await, "the lead was attached");
    let worker = fixture.team.worker(worker_id).await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Interrupted);
    assert!(worker.handed_back.is_some(), "handed back: {worker:?}");
    (fixture, projects, transcript)
}

#[test]
fn hand_back_grace_passed_decides_from_the_clock() {
    use super::agent_watch::hand_back_grace_passed;
    // A lead is attached: never.
    assert!(!hand_back_grace_passed(None, 10_000_000, 0));
    // A grace of 0: as soon as the lead is gone.
    assert!(hand_back_grace_passed(Some(5_000), 5_000, 0));
    let grace = 30 * 60_000;
    assert!(!hand_back_grace_passed(Some(1_000), 1_000 + grace - 1, grace));
    assert!(hand_back_grace_passed(Some(1_000), 1_000 + grace, grace));
    // A clock that went backwards counts as no time away.
    assert!(!hand_back_grace_passed(Some(9_000), 1_000, grace));
}

#[tokio::test]
async fn agent_worker_is_not_handed_back_before_the_grace_period() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("graceBack01").await;
    let team = &fixture.team;
    assert_eq!(team.routing_settings_for_test().agent_hand_back_minutes, 30);
    let still_an_agent_worker = || async {
        let worker = team.worker("graceBack01").await.expect("worker");
        worker.status == WorkerStatus::Working
            && worker.claude_agent.as_deref() == Some("opus")
            && worker.handed_back.is_none()
    };
    // The lead leaves while the worker awaits its launch: nothing goes back.
    assert!(team.leave_external_lead().await, "the lead was attached");
    assert!(still_an_agent_worker().await, "handed back as the lead left");
    assert!(team.hand_back_agent_workers().await.expect("no error").is_empty());
    // 29 minutes later the periodic check still hands nothing back.
    team.backdate_lead_away_for_test(29 * 60_000);
    team.agent_watch_tick().await;
    assert!(still_an_agent_worker().await, "handed back inside the grace");
    // The lead re-attaches inside the grace: the clock stops, and a later
    // leave starts it over, so the earlier 29 minutes do not count.
    assert!(team.attach_external_lead());
    assert_eq!(team.lead_away_since_for_test(), None);
    team.agent_watch_tick().await;
    assert!(team.leave_external_lead().await);
    assert!(team.lead_away_since_for_test().is_some());
    team.agent_watch_tick().await;
    assert!(still_an_agent_worker().await, "the re-attach did not reset the clock");
    assert!(handed_back_notices(team, "graceBack01").is_empty());
    // Past the grace the periodic check hands it back.
    team.backdate_lead_away_for_test(31 * 60_000);
    team.agent_watch_tick().await;
    let worker = team.worker("graceBack01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Interrupted);
    assert_eq!(worker.claude_agent, None);
    let handed = worker.handed_back.expect("what was taken away is kept");
    assert_eq!(handed.claude_agent, "opus");
    assert_eq!(handed.status, WorkerStatus::Working);
    assert_eq!(handed_back_notices(team, "graceBack01").len(), 1);
    team.shutdown().await;
}

/// An idle-released lead counts as present until its hold ends: the release
/// starts no hand-back clock and hands nothing back, however long the agent
/// watch runs. At the ceiling (`agent_hand_back_minutes`) the hold becomes a
/// real release and the hand-back runs then, at once (the grace has passed).
#[tokio::test]
async fn an_idle_hold_turns_into_a_release_after_the_grace() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("idleHold01").await;
    let team = &fixture.team;
    assert_eq!(team.routing_settings_for_test().agent_hand_back_minutes, 30);
    let still_an_agent_worker = || async {
        let worker = team.worker("idleHold01").await.expect("worker");
        worker.status == WorkerStatus::Working && worker.claude_agent.is_some()
    };
    let released_at = crate::mnemo2::run_file::now_ms() - 31 * 60_000;
    assert!(team.idle_release_external_lead(released_at).await, "the lead was attached");
    assert_eq!(team.lead_away_since_for_test(), None, "an idle lead is not away");
    team.agent_watch_tick().await;
    assert!(still_an_agent_worker().await, "handed back during the idle hold");
    assert!(handed_back_notices(team, "idleHold01").is_empty());

    assert!(!team.idle_hold_expired(released_at + 29 * 60_000));
    assert!(team.idle_hold_expired(released_at + 30 * 60_000));
    assert!(team.end_idle_hold().await, "the lead was idle");
    assert_eq!(team.external_lead_idle_since_ms(), None);
    assert_eq!(team.lead_away_since_for_test(), Some(released_at));
    let worker = team.worker("idleHold01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Interrupted, "handed back at the ceiling");
    assert_eq!(handed_back_notices(team, "idleHold01").len(), 1, "once");
    assert!(!team.end_idle_hold().await, "the hold ends once");
    team.shutdown().await;
}

/// One transcript line: the user message an agent starts with.
fn first_user_line(text: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({"type": "user", "message": {"role": "user", "content": text}})
    )
}

/// The user entries Claude Code writes before a prompt: a meta entry and a
/// command caveat, both naming the branch, which must not be read as it.
fn meta_lines(branch: &str) -> String {
    format!(
        "{}\n{}\n",
        serde_json::json!({"type": "user", "isMeta": true, "message": {"role": "user", "content": format!("You run on branch {branch}.")}}),
        serde_json::json!({"type": "user", "message": {"role": "user", "content": format!("<local-command-caveat>Caveat: on branch {branch}</local-command-caveat>")}}),
    )
}

/// Write a transcript and set its last write time.
fn write_transcript_at(path: &std::path::Path, text: &str, modified: std::time::SystemTime) {
    write_agent_transcript(path, text);
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(modified)
        .expect("set mtime");
}

/// The folder a fixture's agent transcripts live in.
fn subagents_folder(projects: &tempfile::TempDir) -> std::path::PathBuf {
    std::fs::canonicalize(projects.path())
        .expect("canonical projects folder")
        .join("D--proj")
        .join("session1")
        .join("subagents")
}

#[tokio::test]
async fn hand_back_registers_a_launched_agent_transcript_instead() {
    let (fixture, projects, _transcript) = agent_watch_fixture("launchBack01").await;
    let team = &fixture.team;
    set_hand_back_grace(team, 0);
    let worker = team.worker("launchBack01").await.expect("worker");
    let subagents = subagents_folder(&projects);
    let now = std::time::SystemTime::now();
    let prompt = |branch: &str| format!("Your task is below.\nYou run in your own checkout of this project on branch {branch}; commit your work there.");
    // Two agents the lead launched for this worker, each after a meta entry
    // and a caveat: the newer one wins.
    let older = subagents.join("agent-launch41.jsonl");
    write_transcript_at(
        &older,
        &format!("{}{}", meta_lines(&worker.branch), first_user_line(&prompt(&worker.branch))),
        now,
    );
    let launched = subagents.join("agent-launch42.jsonl");
    write_transcript_at(
        &launched,
        &format!("{}{}", meta_lines(&worker.branch), first_user_line(&prompt(&worker.branch))),
        now + std::time::Duration::from_secs(60),
    );
    // Newest of all, but its agent is registered to another worker.
    write_transcript_at(
        &subagents.join("agent-taken33.jsonl"),
        &first_user_line(&prompt(&worker.branch)),
        now + std::time::Duration::from_secs(120),
    );
    let mut other = test_worker_record("otherWorker1");
    other.claude_agent = Some("opus".into());
    other.claude_agent_id = Some("taken33".into());
    other.status = WorkerStatus::Completed;
    team.records.lock().await.push(other);
    // An agent for some other branch is never taken.
    write_agent_transcript(
        &subagents.join("agent-other77.jsonl"),
        &first_user_line(&prompt("wt/agent-somebody")),
    );
    // One that names this branch but was written before the dispatch is old.
    write_transcript_at(
        &subagents.join("agent-stale11.jsonl"),
        &first_user_line(&prompt(&worker.branch)),
        now - std::time::Duration::from_secs(24 * 3600),
    );
    assert!(team.leave_external_lead().await, "the lead was attached");
    let worker = team.worker("launchBack01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Working);
    assert_eq!(worker.claude_agent.as_deref(), Some("opus"));
    assert_eq!(worker.claude_agent_id.as_deref(), Some("launch42"), "the newest free match");
    assert_eq!(
        worker.claude_agent_transcript.as_deref(),
        Some(launched.to_string_lossy().as_ref())
    );
    assert!(worker.handed_back.is_none());
    assert!(handed_back_notices(team, "launchBack01").is_empty());
    // Registered, it is followed like any agent: a running agent stays.
    team.agent_watch_tick().await;
    let worker = team.worker("launchBack01").await.expect("worker");
    assert_eq!(worker.claude_agent_id.as_deref(), Some("launch42"));
    assert_eq!(worker.status, WorkerStatus::Working);
    team.shutdown().await;
}

#[tokio::test]
async fn rediscovery_ignores_a_prompt_that_only_mentions_the_checkout() {
    let (fixture, projects, _transcript) = agent_watch_fixture("launchBack02").await;
    let team = &fixture.team;
    let worker = team.worker("launchBack02").await.expect("worker");
    let subagents = subagents_folder(&projects);
    // A sibling's agent: its brief names this worker's checkout and branch
    // only to keep away from them, and it runs on another branch.
    write_agent_transcript(
        &subagents.join("agent-sibling5.jsonl"),
        &first_user_line(&format!(
            "Never touch {} or the branch {}.\nYou run in your own checkout of this project on branch {}-other; commit your work there.",
            worker.worktree.display(),
            worker.branch,
            worker.branch
        )),
    );
    let since = worker.created_at_ms;
    assert!(
        super::agent_watch::find_launched_agent(&team.agent_watch, &worker, since, &[]).is_none(),
        "a prompt that only mentions the checkout was taken"
    );
    // A prompt that says the agent runs on this branch is this worker's.
    write_agent_transcript(
        &subagents.join("agent-mine9.jsonl"),
        &format!(
            "{}{}",
            meta_lines(&worker.branch),
            first_user_line(&format!(
                "Your task.\nYou run in your own checkout of this project ON BRANCH {}; commit your work there.",
                worker.branch
            ))
        ),
    );
    let found = super::agent_watch::find_launched_agent(&team.agent_watch, &worker, since, &[])
        .expect("this worker's agent");
    assert_eq!(found.agent_id, "mine9");
    assert_eq!(found.matches, 1);
    team.shutdown().await;
}

#[tokio::test]
async fn handed_back_worker_with_uncommitted_changes_is_not_resumed_on_a_mnemo_model() {
    let (fixture, _projects, _transcript) = handed_back_agent("dirtyBack01").await;
    let team = &fixture.team;
    let worker = team.worker("dirtyBack01").await.expect("worker");
    let checkout = worker.worktree.clone();
    // The agent the lead launched was writing here.
    std::fs::write(checkout.join("agent_edit.txt"), "half done\n").expect("an agent's edit");
    let mut notices = team.subscribe_board();
    let refused = |result: &ToolResult| {
        !result.success
            && result.output.contains("uncommitted changes")
            && result.output.contains(&checkout.display().to_string())
            && result.output.contains("team_agent_started")
    };
    let still_handed_back = || async {
        let worker = team.worker("dirtyBack01").await.expect("worker");
        worker.status == WorkerStatus::Interrupted
            && worker.handed_back.is_some()
            && !team.live.lock().await.contains_key("dirtyBack01")
    };
    // team_resume onto a Mnemo tier, and without a tier.
    let on_tier = team
        .handle_lead_host_tool_from(
            "team_resume",
            serde_json::json!({"worker_id": "dirtyBack01", "tier": "routine"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(refused(&on_tier), "{}", on_tier.output);
    assert!(still_handed_back().await);
    let plain = team
        .handle_lead_host_tool_from(
            "team_resume",
            serde_json::json!({"worker_id": "dirtyBack01"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(refused(&plain), "{}", plain.output);
    assert!(still_handed_back().await);
    // The path the usage-limit auto-resume takes.
    let model = team
        .lead_model_choice(Some("routine"), None)
        .expect("the routine tier resolves");
    let auto = team
        .resume_on_tier_locked("dirtyBack01", Some("routine"), model, None, ChangeSource::Lead)
        .await;
    assert!(
        auto.as_ref().is_err_and(|error| error.contains("uncommitted changes")),
        "{auto:?}"
    );
    assert!(still_handed_back().await);
    // The in-app lead's tool has no keep_changes switch.
    let in_app = team
        .handle_lead_host_tool(
            "team_resume",
            serde_json::json!({"worker_id": "dirtyBack01", "tier": "routine", "keep_changes": true}),
        )
        .await;
    assert!(refused(&in_app), "{}", in_app.output);
    assert!(still_handed_back().await);
    // Each refusal told the lead, naming the checkout.
    let keys = notice_keys(&mut notices, &checkout.display().to_string());
    assert_eq!(
        keys.iter().filter(|key| key.starts_with("handed-back-dirty:dirtyBack01:")).count(),
        4,
        "{keys:?}"
    );
    // A clean checkout resumes on a Mnemo model, which ends the hand-back.
    std::fs::remove_file(checkout.join("agent_edit.txt")).expect("remove the edit");
    let clean = team
        .handle_lead_host_tool_from(
            "team_resume",
            serde_json::json!({"worker_id": "dirtyBack01", "tier": "routine"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(clean.success, "{}", clean.output);
    let worker = team.worker("dirtyBack01").await.expect("worker");
    assert!(worker.handed_back.is_none());
    assert!(team.live.lock().await.contains_key("dirtyBack01"), "a Mnemo session runs it");
    team.shutdown().await;

    // keep_changes: true from the external lead lets a Mnemo model take over.
    let (fixture, _projects, _transcript) = handed_back_agent("dirtyBack02").await;
    let team = &fixture.team;
    let checkout = team.worker("dirtyBack02").await.expect("worker").worktree;
    std::fs::write(checkout.join("agent_edit.txt"), "half done\n").expect("an agent's edit");
    let kept = team
        .handle_lead_host_tool_from(
            "team_resume",
            serde_json::json!({"worker_id": "dirtyBack02", "tier": "routine", "keep_changes": true}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(kept.success, "{}", kept.output);
    let worker = team.worker("dirtyBack02").await.expect("worker");
    assert!(worker.handed_back.is_none(), "a Mnemo model ran");
    assert!(team.live.lock().await.contains_key("dirtyBack02"));
    assert!(checkout.join("agent_edit.txt").is_file(), "the changes were kept");
    team.shutdown().await;
}

#[tokio::test]
async fn agent_started_reclaims_a_handed_back_worker_no_mnemo_model_ran_on() {
    let (fixture, _projects, transcript) = handed_back_agent("reclaim01").await;
    let team = &fixture.team;
    let handed = team
        .worker("reclaim01")
        .await
        .expect("worker")
        .handed_back
        .expect("handed back");
    // The lead comes back; its agent did launch after all.
    assert!(team.attach_external_lead());
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    let started = start_agent(team, "reclaim01", serde_json::json!({})).await;
    assert!(started.success, "{}", started.output);
    assert!(
        started
            .output
            .starts_with("Restored reclaim01 as a Claude Code agent worker and registered agent a1b2c3"),
        "{}",
        started.output
    );
    let worker = team.worker("reclaim01").await.expect("worker");
    assert_eq!(worker.status, handed.status);
    assert_eq!(worker.claude_agent.as_deref(), Some(handed.claude_agent.as_str()));
    assert_eq!(worker.claude_agent_effort, handed.claude_agent_effort);
    assert_eq!(worker.claude_agent_id.as_deref(), Some("a1b2c3"));
    assert_eq!(
        worker.claude_agent_transcript.as_deref(),
        Some(transcript.to_string_lossy().as_ref())
    );
    assert_eq!(worker.error, None);
    assert!(worker.handed_back.is_none());
    // Saved, and followed like any registered agent.
    let saved = std::fs::read_to_string(&team.persistence.path).expect("team.json");
    assert!(!saved.contains("handed_back"), "{saved}");
    assert_eq!(status_entry(team, "reclaim01").await["agent_phase"], "running");
    team.shutdown().await;

    // A worker a Mnemo model ran on since it was handed back is refused.
    let (fixture, _projects, _transcript) = handed_back_agent("reclaim02").await;
    let team = &fixture.team;
    let resumed = team
        .handle_lead_host_tool(
            "team_resume",
            serde_json::json!({"worker_id": "reclaim02", "tier": "routine"}),
        )
        .await;
    assert!(resumed.success, "{}", resumed.output);
    team.stop("reclaim02").await.expect("stop the Mnemo session");
    assert!(team.attach_external_lead());
    let refused = start_agent(team, "reclaim02", serde_json::json!({})).await;
    assert!(!refused.success);
    assert!(
        refused.output.contains("a Mnemo model has run on it since it was handed back"),
        "{}",
        refused.output
    );
    let worker = team.worker("reclaim02").await.expect("worker");
    assert_eq!(worker.claude_agent, None);
    assert_eq!(worker.claude_agent_id, None);
    team.shutdown().await;
}

#[tokio::test]
async fn hand_back_notice_names_the_worker_and_the_recovery_calls() {
    let mut worker = test_worker_record("noticeBack01");
    worker.worktree = std::path::PathBuf::from("D:/proj/.worktrees/pool-7");
    let dirty = super::agent_watch::handed_back_notice(&worker, true);
    for needed in [
        "worker_id=noticeBack01",
        "noticeBack01 was handed back from Claude Code",
        "away longer than the hand-back grace period",
        "D:/proj/.worktrees/pool-7 has uncommitted changes",
        "team_agent_started (worker_id=noticeBack01, agent_id=",
        "team_resume (worker_id=noticeBack01, tier=",
        "keep_changes: true",
    ] {
        assert!(dirty.contains(needed), "missing {needed:?} in {dirty}");
    }
    let clean = super::agent_watch::handed_back_notice(&worker, false);
    assert!(clean.contains("D:/proj/.worktrees/pool-7 has no uncommitted changes"), "{clean}");
    // A real hand-back sends that notice, with the checkout's state.
    let (fixture, _projects, _transcript) = agent_watch_fixture("noticeBack02").await;
    let team = &fixture.team;
    set_hand_back_grace(team, 0);
    let checkout = team.worker("noticeBack02").await.expect("worker").worktree;
    std::fs::write(checkout.join("agent_edit.txt"), "half done\n").expect("an agent's edit");
    assert!(team.leave_external_lead().await);
    let held = handed_back_notices(team, "noticeBack02");
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(
        held[0].contains(&format!("{} has uncommitted changes", checkout.display())),
        "{}",
        held[0]
    );
    assert!(held[0].contains("team_agent_started"), "{}", held[0]);
    team.shutdown().await;
}

#[tokio::test]
async fn redispatch_of_a_handed_back_worker_respects_the_dirty_guard() {
    let (fixture, _projects, _transcript) = handed_back_agent("redisp01").await;
    let team = &fixture.team;
    // A worker whose brief never reached a Mnemo session (it went straight
    // to an agent): a re-dispatch with its identity starts it.
    team.update_worker("redisp01", |worker| worker.brief_sent = false)
        .await;
    let before = team.worker("redisp01").await.expect("worker");
    let checkout = before.worktree.clone();
    std::fs::write(checkout.join("agent_edit.txt"), "half done\n").expect("an agent's edit");
    let mut notices = team.subscribe_board();
    let redispatch = || {
        let mut request = agent_dispatch_request(
            &fixture.plan_id,
            "implement the agent-tier handling",
            "redisp01",
        );
        // The same identity: no tier, so the record's own model is kept.
        request.tier = None;
        request
    };
    let refused = team.dispatch_request(redispatch()).await;
    assert!(
        refused.as_ref().is_err_and(|error| error.contains("uncommitted changes")
            && error.contains(&checkout.display().to_string())),
        "{refused:?}"
    );
    let worker = team.worker("redisp01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Interrupted);
    assert!(worker.handed_back.is_some());
    assert!(!team.live.lock().await.contains_key("redisp01"));
    assert_eq!(
        notice_keys(&mut notices, &checkout.display().to_string())
            .iter()
            .filter(|key| key.starts_with("handed-back-dirty:redisp01:"))
            .count(),
        1
    );
    // Clean, the re-dispatch starts a Mnemo session, which ends the
    // hand-back: the worker is no longer reclaimable.
    std::fs::remove_file(checkout.join("agent_edit.txt")).expect("remove the edit");
    team.dispatch_request(redispatch())
        .await
        .expect("a clean checkout re-dispatches");
    let worker = team.worker("redisp01").await.expect("worker");
    assert!(worker.handed_back.is_none(), "a Mnemo model ran: {worker:?}");
    assert!(team.live.lock().await.contains_key("redisp01"), "a Mnemo session runs it");
    team.stop("redisp01").await.expect("stop the Mnemo session");
    assert!(team.attach_external_lead());
    let reclaim = start_agent(team, "redisp01", serde_json::json!({})).await;
    assert!(!reclaim.success, "{}", reclaim.output);
    assert!(
        reclaim.output.contains("a Mnemo model has run on it since it was handed back"),
        "{}",
        reclaim.output
    );
    team.shutdown().await;
}

#[tokio::test]
async fn handed_back_survives_a_restart_and_stays_reclaimable() {
    let (fixture, projects, transcript) = handed_back_agent("restartBack01").await;
    let team = &fixture.team;
    let handed = team
        .worker("restartBack01")
        .await
        .expect("worker")
        .handed_back
        .expect("handed back");
    let state_dir = team.state_dir().to_path_buf();
    let root = team.workspace_root.clone();
    team.shutdown().await;
    // Reopen the team from its saved team.json.
    let saved = std::fs::read_to_string(state_dir.join("team.json")).expect("team.json");
    assert!(saved.contains("\"handed_back\""), "{saved}");
    let persisted = TeamPersistence::new(&state_dir)
        .load()
        .expect("load the ledger")
        .expect("a saved ledger");
    let record = persisted
        .workers
        .into_iter()
        .find(|worker| worker.id == "restartBack01")
        .expect("the saved worker");
    assert_eq!(record.handed_back.as_ref(), Some(&handed));
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    let _projects_root = ThreadProjectsRoot::set(projects.path());
    let reopened = open_test_team_with_config(&root, state.path(), vec![record], config.path()).await;
    let worker = reopened.worker("restartBack01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Interrupted);
    assert_eq!(worker.handed_back.as_ref(), Some(&handed));
    // The lead's agent did launch: team_agent_started reclaims the worker.
    assert!(reopened.attach_external_lead());
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    let started = start_agent(&reopened, "restartBack01", serde_json::json!({})).await;
    assert!(started.success, "{}", started.output);
    assert!(
        started.output.starts_with("Restored restartBack01 as a Claude Code agent worker"),
        "{}",
        started.output
    );
    let worker = reopened.worker("restartBack01").await.expect("worker");
    assert_eq!(worker.status, handed.status);
    assert_eq!(worker.claude_agent.as_deref(), Some(handed.claude_agent.as_str()));
    assert_eq!(worker.claude_agent_id.as_deref(), Some("a1b2c3"));
    assert!(worker.handed_back.is_none());
    reopened.shutdown().await;
}

#[tokio::test]
async fn two_progress_notes_in_one_tick_both_notify() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("agentWatch11").await;
    let team = &fixture.team;
    let mut notices = team.subscribe_board();
    // Two notes of equal length in the same millisecond.
    super::agent_watch::PROGRESS_CLOCK_FIXED.store(1_700_000_000_000, std::sync::atomic::Ordering::SeqCst);
    for note in ["read the code", "made the code"] {
        let posted = team
            .handle_lead_host_tool(
                "team_progress",
                serde_json::json!({"worker_id": "agentWatch11", "note": note}),
            )
            .await;
        assert!(posted.success, "{}", posted.output);
    }
    super::agent_watch::PROGRESS_CLOCK_FIXED.store(0, std::sync::atomic::Ordering::SeqCst);
    let keys = notice_keys(&mut notices, "progress:");
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert_ne!(keys[0], keys[1], "the lead pump drops a repeated key");
    team.shutdown().await;
}

/// Link `link` to the folder `target`: a junction on Windows, a symlink
/// elsewhere. `false` when the machine cannot make one.
fn make_dir_link(link: &std::path::Path, target: &std::path::Path) -> bool {
    let status = if std::env::consts::OS == "windows" {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
    } else {
        std::process::Command::new("ln")
            .arg("-s")
            .arg(target)
            .arg(link)
            .output()
    };
    status.is_ok_and(|out| out.status.success()) && link.exists()
}

#[tokio::test]
async fn a_link_below_the_projects_root_is_rejected() {
    let (fixture, projects, transcript) = agent_watch_fixture("agentWatch12").await;
    let team = &fixture.team;
    let root = projects.path();
    // R/link points back at R: R/link/D--proj/session1/subagents/... is the
    // same file, one link deeper than the canonical path is.
    let link = root.join("link");
    if !make_dir_link(&link, root) {
        eprintln!("skipped: this machine cannot create a directory link");
        team.shutdown().await;
        return;
    }
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    let through_link = link
        .join("D--proj")
        .join("session1")
        .join("subagents")
        .join("agent-a1b2c3.jsonl");
    assert!(through_link.is_file());
    let result = start_agent(
        team,
        "agentWatch12",
        serde_json::json!({"transcript_path": through_link.to_string_lossy()}),
    )
    .await;
    assert!(result.output.contains("was ignored"), "{}", result.output);
    // The glob finds the real file; the stored path is the canonical one.
    let worker = team.worker("agentWatch12").await.expect("worker");
    assert_eq!(
        worker.claude_agent_transcript.as_deref(),
        Some(transcript.to_string_lossy().as_ref())
    );
    team.shutdown().await;
}

#[tokio::test]
async fn an_over_cap_line_is_skipped() {
    let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch13").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, "");
    assert!(start_agent(team, "agentWatch13", serde_json::json!({})).await.success);
    // The first look creates the reading state; then the cap drops to 100.
    status_agent(team, "agentWatch13").await;
    team.agent_watch.set_line_cap_for_test("agentWatch13", 100);
    let small = "{\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\"}]}}";
    let big = format!(
        "{{\"message\":{{\"role\":\"assistant\",\"pad\":\"{}\",\"content\":[{{\"type\":\"tool_use\"}}]}}}}",
        "x".repeat(150)
    );
    assert!(small.len() <= 100 && big.len() > 100);
    write_agent_transcript(&transcript, &format!("{small}\n{big}\n{small}\n"));
    let agent = status_agent(team, "agentWatch13").await;
    assert_eq!(agent["tool_calls"], 2, "the over-cap line is skipped: {agent}");
    team.shutdown().await;
}

// --- plan e52e0be1 step 1: team_tiers, tier changes and bypass warnings ---

/// A `team_dispatch` from Claude Code (the external lead) on the fixture's
/// plan, with the given tier and model.
async fn external_dispatch(
    fixture: &RoutingFixture,
    worker_id: &str,
    tier: Option<&str>,
    model: Option<&str>,
) -> ToolResult {
    let mut args = json!({
        "worker_id": worker_id,
        "plan_id": fixture.plan_id,
        "step": 1,
        "brief": "Implement the step exactly and run its focused regression tests.",
    });
    if let Some(tier) = tier {
        args["tier"] = json!(tier);
    }
    if let Some(model) = model {
        args["model"] = json!(model);
    }
    fixture
        .team
        .handle_lead_host_tool_from("team_dispatch", args, MessageSender::ExternalLead)
        .await
}

/// The `warnings` of a dispatch result.
fn dispatch_warnings(result: &ToolResult) -> Vec<String> {
    result
        .data
        .as_ref()
        .and_then(|data| data["warnings"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|line| line.as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn team_tiers_reports_models_health_and_run_as() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into(), "test/ghost".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let until = unix_ms() + 60 * 60 * 1000;
    fixture
        .team
        .usage_limits()
        .mark_model_unavailable("test/scripted-average", until);

    let answer = fixture
        .team
        .handle_lead_host_tool_from("team_tiers", json!({}), MessageSender::ExternalLead)
        .await;
    assert!(answer.success, "{}", answer.output);
    let view = answer.data.expect("team_tiers data");
    assert_eq!(view["lead"], "claude_code", "{view}");
    assert!(view["tiers_changed_at"].is_string(), "the usage limit is a change: {view}");
    let tiers = view["tiers"].as_array().expect("tiers");
    assert_eq!(
        tiers.iter().map(|tier| tier["id"].as_str().unwrap()).collect::<Vec<_>>(),
        ["trivial", "routine", "medium", "high", "escalate"]
    );

    let high = &tiers[3];
    assert_eq!(
        high["models"],
        json!([
            {"spec": "test/scripted-difficult", "health": "available"},
            {"spec": "test/ghost", "health": "not configured"},
        ])
    );
    assert_eq!(
        high["run_as"],
        json!({"kind": "claude_agent", "model": "opus", "effort": null, "applies": true})
    );
    assert_eq!(high["resolves_to"], json!({"tier": "high", "model": "claude-code/opus"}));
    assert_eq!(
        high["mnemo_resolves_to"],
        json!({"tier": "high", "model": "test/scripted-difficult"})
    );

    let routine = &tiers[1];
    assert_eq!(
        routine["models"],
        json!([{
            "spec": "test/scripted-average",
            "health": format!("unavailable until {} (usage limit)", routing::local_hh_mm(until)),
        }])
    );
    assert_eq!(routine["run_as"], json!({"kind": "mnemo"}));
    // Its only model is out, so a routine dispatch folds down to trivial.
    assert_eq!(
        routine["resolves_to"],
        json!({"tier": "trivial", "model": "test/scripted-simple"})
    );
    assert!(routine.get("mnemo_resolves_to").is_none());

    // With the in-app lead the agent tier still shows how it would run.
    fixture.team.detach_external_lead();
    let view = fixture
        .team
        .handle_lead_host_tool("team_tiers", json!({}))
        .await
        .data
        .expect("team_tiers data");
    assert_eq!(view["lead"], "in_app");
    assert_eq!(view["tiers"][3]["run_as"]["applies"], false);
    assert_eq!(
        view["tiers"][3]["resolves_to"],
        json!({"tier": "high", "model": "test/scripted-difficult"})
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_tier_change_is_flagged_until_the_lead_reads_team_tiers() {
    let fixture = routing_fixture(RoutingMode::Off, None, false).await;
    assert!(fixture.team.attach_external_lead());
    let changed = |result: &ToolResult| {
        dispatch_warnings(result).iter().any(|line| {
            line.starts_with("Tiers changed at ")
                && line.ends_with(" since you last read them; call team_tiers for the live setup.")
        })
    };

    let first = external_dispatch(&fixture, "chgOne01", Some("routine"), None).await;
    assert!(first.success, "{}", first.output);
    assert!(!changed(&first), "nothing changed since the lead attached: {:?}", dispatch_warnings(&first));
    fixture.team.stop("chgOne01").await.expect("stop");

    // The same ladder again is no change.
    fixture
        .team
        .set_tiers(mnemo::headless::TiersDto::from(fixture.team.tier_ladder()));
    let same = external_dispatch(&fixture, "chgTwo01", Some("routine"), None).await;
    assert!(same.success, "{}", same.output);
    assert!(!changed(&same), "{:?}", dispatch_warnings(&same));
    fixture.team.stop("chgTwo01").await.expect("stop");

    // High now runs as a Claude Code agent: the setup changed.
    let mut dto = mnemo::headless::TiersDto::from(fixture.team.tier_ladder());
    dto.tiers[3].claude_agent = Some("opus".into());
    fixture.team.set_tiers(dto);
    let second = external_dispatch(&fixture, "chgThree1", Some("routine"), None).await;
    assert!(second.success, "{}", second.output);
    assert!(changed(&second), "{:?}", dispatch_warnings(&second));
    fixture.team.stop("chgThree1").await.expect("stop");

    // Reading team_tiers clears it.
    let read = fixture
        .team
        .handle_lead_host_tool_from("team_tiers", json!({}), MessageSender::ExternalLead)
        .await;
    assert!(read.success, "{}", read.output);
    let third = external_dispatch(&fixture, "chgFour01", Some("routine"), None).await;
    assert!(third.success, "{}", third.output);
    assert!(!changed(&third), "{:?}", dispatch_warnings(&third));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn pinned_model_on_an_agent_tier_warns() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let warning = "model test/scripted-difficult bypasses tier high's Claude Code agent (opus); dispatch by tier to use the agent.";

    // (a) The tier runs as an agent and the lead pins a model on it.
    let pinned = external_dispatch(
        &fixture,
        "bypOne01",
        Some("high"),
        Some("test/scripted-difficult"),
    )
    .await;
    assert!(pinned.success, "{}", pinned.output);
    assert!(
        dispatch_warnings(&pinned).iter().any(|line| line == warning),
        "{:?}",
        dispatch_warnings(&pinned)
    );
    let data = pinned.data.clone().expect("dispatch data");
    assert!(data["claude_agent"].is_null(), "a pinned model starts a Mnemo worker: {data}");
    let worker = fixture.team.worker("bypOne01").await.expect("worker");
    assert!(worker.claude_agent.is_none());
    assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
    fixture.team.stop("bypOne01").await.expect("stop");

    // (b) No tier: the model is listed in a tier that runs as an agent.
    let untiered =
        external_dispatch(&fixture, "bypTwo01", None, Some("test/scripted-difficult")).await;
    assert!(untiered.success, "{}", untiered.output);
    assert!(
        dispatch_warnings(&untiered).iter().any(|line| line == warning),
        "{:?}",
        dispatch_warnings(&untiered)
    );
    assert!(fixture
        .team
        .worker("bypTwo01")
        .await
        .expect("worker")
        .claude_agent
        .is_none());
    fixture.team.stop("bypTwo01").await.expect("stop");

    // A model on a tier without an agent is no bypass.
    let plain = external_dispatch(
        &fixture,
        "bypThree1",
        Some("routine"),
        Some("test/scripted-average"),
    )
    .await;
    assert!(plain.success, "{}", plain.output);
    assert!(
        dispatch_warnings(&plain).iter().all(|line| !line.contains("bypasses tier")),
        "{:?}",
        dispatch_warnings(&plain)
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn laya_label_on_an_agent_tier_notifies_the_pinned_dispatch() {
    let fixture = agent_fixture(
        RoutingMode::Shadow,
        routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.9),
        true,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let result = external_dispatch(
        &fixture,
        "layaBypass01",
        Some("routine"),
        Some("test/scripted-average"),
    )
    .await;
    assert!(result.success, "{}", result.output);
    let routing = wait_laya_label(&fixture.team, "layaBypass01").await;
    assert_eq!(routing.laya_tier.as_deref(), Some("high"));
    let expected = "Laya reads layaBypass01's step as high, which runs as a Claude Code agent (opus); the pinned model test/scripted-average bypassed it.";
    let notices = || {
        fixture
            .team
            .peek_external_notices()
            .into_iter()
            .filter(|notice| notice.contains(expected))
            .count()
    };
    eventually(|| async { (notices() == 1).then_some(()) }).await;

    // At most once per worker.
    fixture
        .team
        .notice_laya_bypass("layaBypass01", "high", "test/scripted-average");
    assert_eq!(notices(), 1);
    fixture.team.shutdown().await;
}

// --- plan e52e0be1 step 3: a move onto an agent tier hands the step to the lead's agent ---

/// The continuation paragraph an agent block's prompt ends with.
fn continuation(previous: &str, base: &str) -> String {
    format!(
        "A Mnemo worker on {previous} already worked on this step in this checkout. Before you change anything, run git status, git log --oneline {base}..HEAD and git diff to see where it stopped, then finish the step."
    )
}

#[tokio::test]
async fn resume_onto_an_agent_tier_returns_a_claude_agent_block() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let started = external_dispatch(&fixture, "handOne01", Some("routine"), None).await;
    assert!(started.success, "{}", started.output);
    let before = fixture.team.worker("handOne01").await.expect("worker");
    assert!(before.claude_agent.is_none(), "routine runs a Mnemo worker");
    let previous = super::record::session_model_spec(&before).to_string();
    let base = before.base_commit.clone().expect("the dispatch records its base");

    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "handOne01", "tier": "high"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let data = answer.data.clone().expect("resume data");
    let block = &data["claude_agent"];
    assert_eq!(block["model"], "opus", "{data}");
    assert_eq!(block["branch"], json!(before.branch));
    let prompt = block["prompt"].as_str().expect("prompt");
    assert!(prompt.ends_with(&continuation(&previous, &base)), "{prompt}");
    assert!(prompt.contains("This step runs as a Claude Code agent"), "{prompt}");
    let output: Value = serde_json::from_str(answer.output.lines().next().unwrap()).expect("json");
    assert_eq!(output["result"]["claude_agent"], *block);

    let worker = fixture.team.worker("handOne01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Working);
    assert_eq!(worker.claude_agent.as_deref(), Some("opus"));
    assert_eq!(worker.tier.as_deref(), Some("high"));
    assert_eq!(worker.branch, before.branch);
    assert_eq!(worker.worktree, before.worktree);
    assert!(!fixture.team.live.lock().await.contains_key("handOne01"), "no Mnemo session");
    assert!(matches!(
        worker.reroutes.last(),
        Some(DispatchRoutingRow::LeadReroute { to_tier, to_model, nudged: false, .. })
            if to_tier == "high" && to_model.as_deref() == Some("claude-code/opus")
    ));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn auto_escalation_onto_an_agent_tier_notifies_the_lead_with_a_block() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let started = external_dispatch(&fixture, "handTwo01", Some("routine"), None).await;
    assert!(started.success, "{}", started.output);
    fixture.team.stop("handTwo01").await.expect("stop");
    let before = fixture.team.worker("handTwo01").await.expect("worker");
    let previous = super::record::session_model_spec(&before).to_string();
    let base = before.base_commit.clone().expect("base");
    fixture
        .team
        .update_worker("handTwo01", |worker| {
            worker.routing = Some(WorkerRouting {
                laya_tier: None,
                confidence: None,
                cleared: false,
                lead_tier: Some("routine".into()),
                routed_by: "lead".into(),
                ran_tier: Some("routine".into()),
                nudged: Some("high".into()),
            });
        })
        .await;
    let mut notices = fixture.team.signals.subscribe();

    assert!(fixture.team.auto_escalate_worker("handTwo01").await.expect("escalate"));
    let notice = drain_notice(
        &mut notices,
        "handTwo01 moved to tier high, which runs as a Claude Code agent: launch your Agent with this block; Mnemo finishes the worker when the agent ends.",
    )
    .await
    .expect("the hand-off notice");
    let block: Value =
        serde_json::from_str(notice.lines().last().expect("block line")).expect("block json");
    assert_eq!(block["model"], "opus");
    assert!(
        block["prompt"].as_str().unwrap().ends_with(&continuation(&previous, &base)),
        "{block}"
    );

    let worker = fixture.team.worker("handTwo01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Working);
    assert_eq!(worker.claude_agent.as_deref(), Some("opus"));
    assert_eq!(worker.routing.as_ref().and_then(|r| r.nudged.as_deref()), None);
    assert!(matches!(
        worker.reroutes.last(),
        Some(DispatchRoutingRow::LeadReroute { to_tier, nudged: true, .. }) if to_tier == "high"
    ));
    // A second try finds nothing left to hand over.
    assert!(!fixture.team.auto_escalate_worker("handTwo01").await.expect("again"));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn without_an_external_lead_resume_switches_models() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    let started = fixture
        .team
        .handle_lead_host_tool(
            "team_dispatch",
            json!({
                "worker_id": "handThree1",
                "plan_id": fixture.plan_id,
                "step": 1,
                "tier": "routine",
                "brief": "Implement the step exactly and run its focused regression tests.",
            }),
        )
        .await;
    assert!(started.success, "{}", started.output);
    fixture.team.stop("handThree1").await.expect("stop");

    let answer = fixture
        .team
        .handle_lead_host_tool("team_resume", json!({"worker_id": "handThree1", "tier": "high"}))
        .await;
    assert!(answer.success, "{}", answer.output);
    assert!(!answer.data.as_ref().expect("data")["claude_agent"].is_object());
    assert!(!answer.output.contains("runs as a Claude Code agent"), "{}", answer.output);
    let worker = fixture.team.worker("handThree1").await.expect("worker");
    assert!(worker.claude_agent.is_none());
    assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
    assert_eq!(worker.tier.as_deref(), Some("high"));
    fixture.team.shutdown().await;
}

/// Escalation never moves an audit to an agent; only the lead's own
/// `team_resume` does, and then as the read-only audit agent (plan c0387e12).
#[tokio::test]
async fn audits_move_to_an_agent_only_on_the_leads_resume() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let started = external_dispatch(&fixture, "handFour1", Some("routine"), None).await;
    assert!(started.success, "{}", started.output);
    fixture.team.stop("handFour1").await.expect("stop");
    let implementation = fixture.team.worker("handFour1").await.expect("worker");
    assert!(fixture.team.agent_handoff_target(&implementation, "high").is_some());

    fixture
        .team
        .update_worker("handFour1", |worker| worker.kind = "audit".into())
        .await;
    let audit = fixture.team.worker("handFour1").await.expect("worker");
    assert!(fixture.team.agent_handoff_target(&audit, "high").is_none());
    let handed = {
        let _guard = fixture.team.merge_lock.lock().await;
        fixture
            .team
            .hand_to_agent_locked("handFour1", "high", ChangeSource::Escalation)
            .await
            .expect("no error")
    };
    assert!(handed.is_none(), "escalation leaves audits on Mnemo models");
    assert!(fixture.team.worker("handFour1").await.expect("worker").claude_agent.is_none());
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "handFour1", "tier": "high"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let data = answer.data.as_ref().expect("the answer data");
    assert_eq!(
        data["claude_agent"]["subagent_type"],
        json!(super::record::AUDIT_SUBAGENT_TYPE),
        "{}",
        answer.output
    );
    assert_eq!(
        fixture.team.worker("handFour1").await.expect("worker").claude_agent.as_deref(),
        Some("opus")
    );
    fixture.team.shutdown().await;
}

// --- plan ca7f2177 step 2: lifecycle tools speak agent ---

/// `team_route_fix` from Claude Code on `finding_id`, after the worker's
/// first run closed and its review left that finding open.
async fn route_agent_fix(team: &TeamRuntime, worker_id: &str, finding_id: &str) -> ToolResult {
    team.agent_done(worker_id, "first run done".into(), false)
        .await
        .expect("the first run closes");
    team.update_worker(worker_id, |worker| {
        worker.status = WorkerStatus::InReview;
        worker.findings.push(open_finding(finding_id));
        worker.review_rounds = 1;
    })
    .await;
    team.handle_lead_host_tool_from(
        "team_route_fix",
        json!({"worker_id": worker_id, "finding_id": finding_id}),
        MessageSender::ExternalLead,
    )
    .await
}

#[tokio::test]
async fn team_message_on_an_agent_worker_returns_the_sendmessage_instruction() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("agentMsg01").await;
    let team = &fixture.team;
    team.agent_done("agentMsg01", "first run done".into(), false)
        .await
        .expect("the first run closes");

    // No agent is registered: start a new one with the message.
    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "agentMsg01", "text": "Also add the doc comment."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let worker = team.worker("agentMsg01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Working);
    assert!(
        answer.output.contains(
            "No agent is registered for agentMsg01: start a new Agent with isolation \"worktree\" and this message; Mnemo hands it this worker's checkout and registers it."
        ),
        "{}",
        answer.output
    );
    // The message for the new agent carries a fresh one-time launch token on
    // its first line, recorded on the worker for the agent gate.
    let token = worker.launch_token.clone().expect("a fresh launch token");
    assert!(token.starts_with("mnemo-launch-"), "{token}");
    assert_eq!(
        answer.data.expect("data")["continue_agent"],
        json!({
            "agent_id": null,
            "worktree": worker.worktree,
            "message": format!(
                "Mnemo launch token: {token} (Mnemo's gate starts this agent without a permission prompt once)\n\nAlso add the doc comment."
            ),
        })
    );
    let entry = worker.inbox.last().expect("the inbox entry");
    assert_eq!(entry.sender, MessageSender::ExternalLead);
    assert_eq!(entry.text, "Also add the doc comment.");
    assert!(!team.live.lock().await.contains_key("agentMsg01"), "no session starts");

    // A registered agent: continue it with SendMessage.
    let started = start_agent(team, "agentMsg01", json!({})).await;
    assert!(started.success, "{}", started.output);
    team.agent_done("agentMsg01", "second run done".into(), false)
        .await
        .expect("the second run closes");
    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "agentMsg01", "text": "Run the tests again."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    assert!(
        answer.output.ends_with(
            "Continue agentMsg01's Claude Code agent with SendMessage to a1b2c3, sending the message below; Mnemo finishes the worker when the agent ends.\n\nRun the tests again."
        ),
        "{}",
        answer.output
    );
    assert_eq!(answer.data.expect("data")["continue_agent"]["agent_id"], "a1b2c3");

    // The in-app lead has no agent to continue: it is still refused.
    let refused = team
        .handle_lead_host_tool(
            "team_message",
            json!({"worker_id": "agentMsg01", "text": "From the in-app lead."}),
        )
        .await;
    assert!(!refused.success, "{}", refused.output);
    team.shutdown().await;
}

#[tokio::test]
async fn team_route_fix_on_an_agent_worker_records_the_round_and_returns_the_fix_text() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("agentFix01").await;
    let team = &fixture.team;
    let answer = route_agent_fix(team, "agentFix01", "fixMe01").await;
    assert!(answer.success, "{}", answer.output);

    let worker = team.worker("agentFix01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Fixing);
    assert_eq!(worker.fixer_finding_id.as_deref(), Some("fixMe01"));
    assert_eq!(worker.fix_rounds, 1);
    assert_eq!(worker.review_rounds, 1);
    assert!(worker.checks.is_empty());
    assert!(worker.review.is_none());
    let entry = worker.inbox.last().expect("the fix brief");
    assert_eq!(entry.sender, MessageSender::Mnemo);
    assert_eq!(entry.kind, InboxKind::Fix);
    assert!(entry.text.contains("the unchecked path"), "{}", entry.text);
    let block = &answer.data.as_ref().expect("data")["continue_agent"];
    // No agent is registered, so the fix brief goes to a new agent with a
    // fresh one-time launch token on its first line.
    let token = worker.launch_token.clone().expect("a fresh launch token");
    assert_eq!(
        block["message"],
        json!(format!(
            "Mnemo launch token: {token} (Mnemo's gate starts this agent without a permission prompt once)\n\n{}",
            entry.text
        ))
    );
    assert!(
        answer.output.contains("No agent is registered for agentFix01"),
        "{}",
        answer.output
    );
    assert!(answer.output.ends_with(&entry.text), "{}", answer.output);
    assert!(!team.live.lock().await.contains_key("agentFix01"), "no session starts");
    team.shutdown().await;
}

#[tokio::test]
async fn team_agent_done_closes_a_fix_round() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("agentFix02").await;
    let team = &fixture.team;
    let answer = route_agent_fix(team, "agentFix02", "fixMe02").await;
    assert!(answer.success, "{}", answer.output);
    let turns = team.worker("agentFix02").await.expect("worker").turns;

    let closed = team
        .agent_done("agentFix02", "fixed at abc1234".into(), false)
        .await
        .expect("the fix round closes");
    assert_eq!(closed.status, WorkerStatus::Completed);
    assert_eq!(closed.fixer_finding_id, None);
    assert_eq!(closed.turns, turns + 1);
    assert_eq!(closed.report.as_deref(), Some("fixed at abc1234"));
    // Once per run: a closed worker cannot be closed again.
    assert!(team.agent_done("agentFix02", "again".into(), false).await.is_err());
    team.shutdown().await;
}

#[tokio::test]
async fn gate_allows_agents_while_an_agent_worker_fixes() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("agentGate1").await;
    let team = &fixture.team;
    team.agent_done("agentGate1", "first run done".into(), false)
        .await
        .expect("the first run closes");
    assert!(
        team.agent_gate_view().await.running.is_empty(),
        "nothing runs while it is reviewed"
    );
    team.update_worker("agentGate1", |worker| {
        worker.status = WorkerStatus::InReview;
        worker.findings.push(open_finding("gateFix1"));
    })
    .await;
    let answer = team
        .handle_lead_host_tool_from(
            "team_route_fix",
            json!({"worker_id": "agentGate1", "finding_id": "gateFix1"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let running: Vec<(String, String)> = team
        .agent_gate_view()
        .await
        .running
        .into_iter()
        .map(|worker| (worker.id, worker.tier))
        .collect();
    assert_eq!(running, vec![("agentGate1".to_string(), "high".to_string())]);
    team.shutdown().await;
}

#[tokio::test]
async fn resume_and_compact_still_refuse_agent_workers_with_guidance() {
    let (fixture, _projects, _transcript) = agent_watch_fixture("agentRes01").await;
    let team = &fixture.team;
    team.agent_done("agentRes01", "done".into(), false)
        .await
        .expect("the run closes");
    let guidance = "agentRes01 runs as a Claude Code agent: Mnemo can't resume or compact it. Continue it with team_message (which gives you the SendMessage instruction) or start a new Agent.";
    for (tool, args) in [
        ("team_resume", json!({"worker_id": "agentRes01"})),
        ("team_resume", json!({"worker_id": "agentRes01", "tier": "routine"})),
        ("team_compact", json!({"worker_id": "agentRes01"})),
    ] {
        let answer = team
            .handle_lead_host_tool_from(tool, args, MessageSender::ExternalLead)
            .await;
        assert!(!answer.success, "{tool}: {}", answer.output);
        assert!(answer.output.contains(guidance), "{tool}: {}", answer.output);
    }
    team.shutdown().await;
}

// --- plan ca7f2177 step 3: team_integrate ---

/// A branch `name` off the lead checkout's HEAD with one commit writing
/// `file`; the lead checkout is back on its own branch afterwards.
fn side_branch(root: &std::path::Path, name: &str, file: &str, text: &str) -> String {
    run_git(root, &["checkout", "-q", "-b", name]);
    std::fs::write(root.join(file), text).expect("side file");
    run_git(root, &["add", file]);
    run_git(root, &["commit", "-q", "-m", &format!("{name} work")]);
    let tip = git_stdout(root, &["rev-parse", "HEAD"]);
    run_git(root, &["checkout", "-q", "-"]);
    tip
}

async fn integrate(fixture: &RoutingFixture, branch: &str) -> ToolResult {
    fixture
        .team
        .handle_lead_host_tool(
            "team_integrate",
            json!({"worker_id": "routingworker", "branch": branch}),
        )
        .await
}

#[tokio::test]
async fn team_integrate_merges_a_branch_into_the_worker() {
    let (fixture, _notices) = nudge_fixture(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    side_branch(root, "side", "side.txt", "from the side\n");

    let answer = integrate(&fixture, "side").await;
    assert!(answer.success, "{}", answer.output);
    let tip = git_stdout(&settled.worktree, &["rev-parse", "HEAD"]);
    assert!(settled.worktree.join("side.txt").is_file());
    assert_eq!(
        git_stdout(&settled.worktree, &["log", "-1", "--format=%s"]),
        format!("integrate side into {} (team_integrate)", settled.branch)
    );
    let parents = git_stdout(&settled.worktree, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    assert_eq!(parents.split_whitespace().count(), 3, "a merge commit: {parents}");
    let record = fixture.team.worker("routingworker").await.expect("record");
    assert_eq!(record.integrations.len(), 1);
    assert_eq!(record.integrations[0].branch, "side");
    assert_eq!(record.integrations[0].commit, tip);
    assert_eq!(
        record.integration_note.as_deref(),
        Some(
            format!(
                "[From Mnemo2] Mnemo merged side into your branch at {}; read git log -1 --stat to see what came in.",
                &tip[..8]
            )
            .as_str()
        )
    );
    assert!(
        answer.output.contains(&format!("Merged side into routingworker at {}", &tip[..8])),
        "{}",
        answer.output
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn team_integrate_reports_conflicts_and_changes_nothing() {
    let (fixture, _notices) = nudge_fixture(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    std::fs::write(settled.worktree.join("README.md"), "the worker's readme\n").expect("edit");
    run_git(&settled.worktree, &["add", "README.md"]);
    run_git(&settled.worktree, &["commit", "-q", "-m", "worker readme"]);
    let before = git_stdout(&settled.worktree, &["rev-parse", "HEAD"]);
    side_branch(root, "rival", "README.md", "the rival readme\n");

    let answer = integrate(&fixture, "rival").await;
    assert!(!answer.success, "{}", answer.output);
    assert!(
        answer
            .output
            .contains("merging rival into routingworker conflicts in: README.md; nothing changed."),
        "{}",
        answer.output
    );
    assert_eq!(git_stdout(&settled.worktree, &["rev-parse", "HEAD"]), before);
    assert_eq!(git_stdout(&settled.worktree, &["status", "--porcelain"]), "");
    let record = fixture.team.worker("routingworker").await.expect("record");
    assert!(record.integrations.is_empty());
    assert!(record.integration_note.is_none());
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn team_integrate_refuses_a_busy_or_dirty_worker() {
    let (fixture, _notices) = nudge_fixture(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    side_branch(root, "side", "side.txt", "from the side\n");
    let before = git_stdout(&settled.worktree, &["rev-parse", "HEAD"]);

    // Busy: its turn has not ended.
    let busy = fixture
        .team
        .live
        .lock()
        .await
        .get("routingworker")
        .expect("live worker")
        .busy
        .clone();
    busy.store(true, std::sync::atomic::Ordering::SeqCst);
    let answer = integrate(&fixture, "side").await;
    assert!(answer.output.contains("routingworker is busy"), "{}", answer.output);
    busy.store(false, std::sync::atomic::Ordering::SeqCst);

    // Dirty: an uncommitted change in its checkout.
    std::fs::write(settled.worktree.join("scratch.txt"), "uncommitted\n").expect("dirty");
    let answer = integrate(&fixture, "side").await;
    assert!(answer.output.contains("uncommitted changes"), "{}", answer.output);
    std::fs::remove_file(settled.worktree.join("scratch.txt")).expect("clean again");

    // Its own branch, and a branch that does not exist.
    let answer = integrate(&fixture, &settled.branch).await;
    assert!(answer.output.contains("own branch"), "{}", answer.output);
    let answer = integrate(&fixture, "no-such-branch").await;
    assert!(
        answer.output.contains("there is no local branch named no-such-branch"),
        "{}",
        answer.output
    );
    assert_eq!(git_stdout(&settled.worktree, &["rev-parse", "HEAD"]), before);
    assert!(fixture.team.worker("routingworker").await.expect("record").integrations.is_empty());
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn the_next_prompt_names_the_integration() {
    let (fixture, _notices) = nudge_fixture(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    side_branch(root, "side", "side.txt", "from the side\n");
    let answer = integrate(&fixture, "side").await;
    assert!(answer.success, "{}", answer.output);
    let tip = git_stdout(&settled.worktree, &["rev-parse", "HEAD"]);

    fixture
        .team
        .message("routingworker", "carry on".to_string(), MessageSender::Lead)
        .await
        .expect("message the worker");
    let expected = format!(
        "[From Mnemo2] Mnemo merged side into your branch at {}; read git log -1 --stat to see what came in.",
        &tip[..8]
    );
    eventually(|| async {
        transcript_text(&fixture.team, "routingworker")
            .await
            .contains(&expected)
            .then_some(())
    })
    .await;
    let record = fixture.team.worker("routingworker").await.expect("record");
    assert!(record.integration_note.is_none(), "the note is consumed");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn integrating_the_lead_branch_clears_stale_base() {
    let (fixture, _notices) = nudge_fixture(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    std::fs::write(settled.worktree.join("work.txt"), "work\n").expect("worker file");
    run_git(&settled.worktree, &["add", "work.txt"]);
    run_git(&settled.worktree, &["commit", "-q", "-m", "worker commit"]);
    lead_commit(root, "lead.txt", "lead moves on");
    let worker = fixture.team.worker("routingworker").await.expect("record");
    assert_eq!(fixture.team.stale_base(&worker).await, Some(1));

    let lead = git_stdout(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let answer = integrate(&fixture, &lead).await;
    assert!(answer.success, "{}", answer.output);
    let worker = fixture.team.worker("routingworker").await.expect("record");
    assert_eq!(fixture.team.stale_base(&worker).await, None);
    assert!(settled.worktree.join("lead.txt").is_file());
    fixture.team.shutdown().await;
}

// --- plan 4d920eec step 2: the WorktreeCreate hook's claim ---

#[tokio::test]
async fn worktree_claim_hands_the_waiting_agent_worker_its_pool() {
    let (fixture, projects, transcript) = agent_watch_fixture("claimOne01").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
    let lead_transcript = std::fs::canonicalize(projects.path())
        .expect("canonical projects folder")
        .join("D--proj")
        .join("session1.jsonl");
    let before = team.worker("claimOne01").await.expect("worker");
    assert!(before.claude_agent_id.is_none(), "the agent is not launched yet");

    let claimed = team
        .claim_agent_checkout("agent-a1b2c3", Some(&lead_transcript.to_string_lossy()))
        .await
        .expect("the claim");
    assert_eq!(claimed, Some((before.worktree.clone(), "claimOne01".to_string())));
    let worker = team.worker("claimOne01").await.expect("worker");
    assert_eq!(worker.claude_agent_id.as_deref(), Some("a1b2c3"));
    assert_eq!(
        worker.claude_agent_transcript.as_deref(),
        Some(transcript.to_string_lossy().as_ref())
    );
    let agent = status_agent(team, "claimOne01").await;
    assert_eq!(agent["tool_calls"], 2, "Mnemo follows the agent's transcript: {agent}");

    // The worker no longer waits: the next isolated agent is not Mnemo work.
    assert_eq!(
        team.claim_agent_checkout("agent-ffff01", None).await.expect("second claim"),
        None
    );
    team.shutdown().await;
}

#[tokio::test]
async fn worktree_claim_without_a_waiting_worker_falls_back() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    assert_eq!(
        fixture.team.claim_agent_checkout("agent-a1b2c3", None).await.expect("claim"),
        None
    );
    // A malformed name is never Mnemo's either.
    assert_eq!(
        fixture.team.claim_agent_checkout("../escape", None).await.expect("claim"),
        None
    );
    fixture.team.shutdown().await;
}

// --- plan 4d920eec step 3: dispatch rules and the agent block ---

#[tokio::test]
async fn a_second_waiting_agent_dispatch_is_refused() {
    let fixture = agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
    assert!(fixture.team.attach_external_lead());
    let (first, _, _) = fixture
        .team
        .dispatch_request(agent_dispatch_request(&fixture.plan_id, "the first agent step", "waitOne01"))
        .await
        .expect("the first agent dispatch");
    assert!(first.claude_agent.is_some());
    let refused = fixture
        .team
        .dispatch_request(agent_dispatch_request(&fixture.plan_id, "the second agent step", "waitTwo01"))
        .await
        .expect_err("a second waiting agent is refused");
    assert_eq!(
        refused,
        "waitOne01 is waiting for its agent: launch it (Agent with isolation \"worktree\") before dispatching another agent step."
    );
    // Once the first agent is launched (registered), the next dispatch goes through.
    fixture
        .team
        .update_worker("waitOne01", |worker| worker.claude_agent_id = Some("a1".into()))
        .await;
    fixture
        .team
        .dispatch_request(agent_dispatch_request(&fixture.plan_id, "the second agent step", "waitTwo01"))
        .await
        .expect("the second agent dispatch after the first launch");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn agent_workers_are_capped_at_three() {
    let fixture = agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
    assert!(fixture.team.attach_external_lead());
    fixture.team.persistence.slots.store(8, std::sync::atomic::Ordering::SeqCst);
    for (index, id) in ["capOne01", "capTwo01", "capThree1"].iter().enumerate() {
        fixture
            .team
            .dispatch_request(agent_dispatch_request(&fixture.plan_id, &format!("agent step {index}"), id))
            .await
            .expect("an agent dispatch under the cap");
        fixture
            .team
            .update_worker(id, |worker| worker.claude_agent_id = Some(format!("agent{index}")))
            .await;
    }
    let refused = fixture
        .team
        .dispatch_request(agent_dispatch_request(&fixture.plan_id, "agent step 3", "capFour01"))
        .await
        .expect_err("a fourth running agent worker is refused");
    assert_eq!(
        refused,
        "3 Claude Code agent workers are already running (capOne01, capTwo01, capThree1); wait for one to finish (Mnemo finishes it when its agent ends) before starting another."
    );
    fixture
        .team
        .agent_done("capOne01", "done".into(), false)
        .await
        .expect("one finishes");
    fixture
        .team
        .dispatch_request(agent_dispatch_request(&fixture.plan_id, "agent step 3", "capFour01"))
        .await
        .expect("room again after one finished");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn the_agent_block_asks_for_worktree_isolation() {
    let fixture = agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
    assert!(fixture.team.attach_external_lead());
    let (record, _, _) = fixture
        .team
        .dispatch_request(agent_dispatch_request(&fixture.plan_id, "an agent step", "isoBlock01"))
        .await
        .expect("the agent dispatch");
    let block = claude_agent_block(&record).expect("the agent block");
    assert_eq!(block["isolation"], "worktree", "{block}");
    assert_eq!(block["model"], "opus");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_hand_off_counts_toward_the_waiting_rule() {
    let fixture = agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
    assert!(fixture.team.attach_external_lead());
    fixture
        .team
        .dispatch_request(agent_dispatch_request(&fixture.plan_id, "an agent step", "handWait01"))
        .await
        .expect("an agent worker waiting for its launch");
    let started = external_dispatch(&fixture, "handMove01", Some("routine"), None).await;
    assert!(started.success, "{}", started.output);
    fixture.team.stop("handMove01").await.expect("stop");
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "handMove01", "tier": "high"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!answer.success, "{}", answer.output);
    assert!(answer.output.contains("handWait01 is waiting for its agent"), "{}", answer.output);
    let worker = fixture.team.worker("handMove01").await.expect("worker");
    assert!(worker.claude_agent.is_none(), "the refused hand-off changed nothing");
    fixture.team.shutdown().await;
}

// --- plan 4d920eec step 4: pools return when no worker needs them ---

/// A routine Mnemo worker, stopped, in its pool checkout.
async fn stopped_pool_worker() -> (RoutingFixture, std::path::PathBuf) {
    let fixture = routing_fixture(RoutingMode::Off, None, false).await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    fixture.team.stop("routingworker").await.expect("stop");
    let worktree = fixture.team.worker("routingworker").await.expect("worker").worktree;
    assert!(mnemo::app::worktrees::is_pool_checkout(&worktree), "{}", worktree.display());
    (fixture, worktree)
}

#[tokio::test]
async fn a_reported_audit_releases_its_pool() {
    let (fixture, pool) = stopped_pool_worker().await;
    fixture
        .team
        .update_worker("routingworker", |worker| {
            worker.kind = "audit".into();
            worker.report_delivered = true;
            worker.report = Some("no findings".into());
        })
        .await;
    fixture.team.release_idle_checkouts().await;
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert!(worker.worktree.as_os_str().is_empty(), "the record no longer holds the pool");
    assert_eq!(worker.report.as_deref(), Some("no findings"), "the report stays");
    assert!(pool.join(".git").exists(), "the pool folder stays for reuse");
    assert_eq!(git_stdout(&pool, &["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_stopped_worker_on_a_done_step_releases_its_pool() {
    let (fixture, pool) = stopped_pool_worker().await;
    let board = fixture.team.board().expect("board");
    board.tick(&fixture.plan_id, 0, "done by the lead").expect("tick");
    fixture.team.release_idle_checkouts().await;
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert!(worker.worktree.as_os_str().is_empty());
    assert!(pool.join(".git").exists());
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_stopped_worker_on_an_open_step_keeps_its_pool() {
    let (fixture, pool) = stopped_pool_worker().await;
    fixture.team.release_idle_checkouts().await;
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.worktree, pool, "it may still be resumed");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_released_audit_pool_is_reused_warm() {
    let (fixture, pool) = stopped_pool_worker().await;
    let root = fixture._root.path().to_path_buf();
    let exclude = root.join(".git").join("info").join("exclude");
    let mut ignored = std::fs::read_to_string(&exclude).unwrap_or_default();
    ignored.push_str("\ntarget/\n");
    std::fs::write(&exclude, ignored).expect("ignore target/");
    std::fs::create_dir_all(pool.join("target")).expect("target");
    std::fs::write(pool.join("target").join("WARM_MARKER"), "warm\n").expect("marker");
    fixture
        .team
        .update_worker("routingworker", |worker| {
            worker.kind = "audit".into();
            worker.report_delivered = true;
        })
        .await;

    let next = external_dispatch(&fixture, "warmNext01", Some("routine"), None).await;
    assert!(next.success, "{}", next.output);
    let worker = fixture.team.worker("warmNext01").await.expect("worker");
    assert_eq!(worker.worktree, pool, "the next dispatch reuses the released pool");
    assert!(pool.join("target").join("WARM_MARKER").exists(), "with its build output");
    fixture.team.shutdown().await;
}

// --- plan aa4903ac step 1: Mnemo closes an audit once its verdict is used ---

/// Whether the board told its subscribers it changed since the last drain.
fn drained_board_changed(signals: &mut broadcast::Receiver<BoardSignal>) -> bool {
    let mut changed = false;
    while let Ok(signal) = signals.try_recv() {
        changed |= matches!(signal, BoardSignal::Changed);
    }
    changed
}

/// A reviewed implementation worker on `wt/mnemo`, ready to merge, beside
/// the audit records `audits` builds for its id and tip.
async fn mergeable_with_audits(
    audits: impl FnOnce(&str, &str) -> Vec<WorkerRecord>,
) -> (tempfile::TempDir, tempfile::TempDir, TeamRuntime, WorkerRecord) {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut target = worker(root.path(), "00000001000000000001");
    target.status = WorkerStatus::InReview;
    provision_agent_worktree(
        root.path().to_path_buf(),
        target.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    std::fs::write(target.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&target.worktree, &["add", "merged.txt"]);
    run_git(&target.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&target.worktree).await.expect("worker tip");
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
    let team = open_test_team(root.path(), state.path(), records).await;
    (root, state, team, target)
}

/// One reported audit record of `target` at `tip`.
fn reported_audit(target: &str, tip: &str) -> WorkerRecord {
    let mut audit = audit_worker(WorkerStatus::Completed, target, tip);
    audit.report_delivered = true;
    audit.report = Some("Read-only audit: no findings.".into());
    audit
}

#[tokio::test]
async fn an_adjudicated_audit_is_closed_and_frees_its_slot() {
    let (fixture, pool) = stopped_pool_worker().await;
    let root = fixture._root.path();
    let target = worker(root, "auditTarget01");
    provision_agent_worktree(root.to_path_buf(), target.id.clone(), "main".to_string())
        .await
        .expect("provision the target checkout");
    fixture.team.records.lock().await.push(target.clone());
    let tip = fixture.team.worker_tip(&target).await.expect("target tip");
    // The pool worker becomes the target's reported audit with an idle live
    // session that holds a slot, as a reported audit kept for follow-ups.
    let audit_record = fixture.team.worker("routingworker").await.expect("audit");
    let session = fixture
        .team
        .spawn_worker_session(WorkerSessionSpec {
            model: None,
            reasoning_effort: None,
            worktree: pool.clone(),
            resume: None,
            kind: "audit".to_string(),
            trace_identity: TeamRuntime::worker_trace_identity(&audit_record),
            pinned_task: None,
            check_commands: std::sync::Arc::new(Vec::new()),
            remote: None,
        })
        .await
        .expect("open the audit session");
    fixture.team.live.lock().await.insert(
        "routingworker".to_string(),
        LiveWorker {
            session,
            pump: tokio::spawn(async {}),
            cleanup_retry_only: false,
            busy: Arc::new(AtomicBool::new(false)),
            strikes: Arc::new(Mutex::new(route_question::Strikes::new(NUDGE_STRIKE_LIMIT))),
            steer_pending: Arc::new(AtomicBool::new(false)),
        },
    );
    assert_eq!(fixture.team.active_workers_for_slots().await, 1);
    fixture
        .team
        .update_worker("routingworker", |audit| {
            audit.kind = "audit".into();
            audit.audit_target = Some(target.id.clone());
            audit.audit_tip = Some(tip.clone());
            audit.report_delivered = true;
            audit.report = Some("no findings".into());
            audit.status = WorkerStatus::Completed;
        })
        .await;

    let mut linked = evidence();
    linked.independent_reviewer_id = Some("routingworker".into());
    linked.audit_adjudication = Some("accepted: no findings".into());
    fixture
        .team
        .review(&target.id, "reviewed with the audit".into(), Vec::new(), linked)
        .await
        .expect("the review linking the audit");

    let audit = fixture.team.worker("routingworker").await.expect("audit");
    assert_eq!(audit.status, WorkerStatus::Stopped, "{audit:?}");
    assert!(audit.worktree.as_os_str().is_empty(), "the checkout is released");
    assert_eq!(audit.report.as_deref(), Some("no findings"), "the report stays");
    assert!(audit.report_delivered);
    assert!(!fixture.team.live.lock().await.contains_key("routingworker"));
    assert_eq!(fixture.team.active_workers_for_slots().await, 0, "the slot is free");
    assert!(pool.join(".git").exists(), "the pool folder stays for reuse");
    // Closing again is a no-op.
    fixture.team.close_used_audit("routingworker").await;
    let again = fixture.team.worker("routingworker").await.expect("audit");
    assert_eq!(again.status, WorkerStatus::Stopped);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn an_audit_closes_when_its_target_merges() {
    let (_root, _state, team, target) =
        mergeable_with_audits(|target, tip| vec![reported_audit(target, tip)]).await;

    let merged = team.merge(&target.id).await.expect("merge");

    assert_eq!(merged.status, WorkerStatus::Merged);
    let audit = team.worker("auditor0001").await.expect("audit");
    assert_eq!(audit.status, WorkerStatus::Stopped, "{audit:?}");
    assert_eq!(audit.report.as_deref(), Some("Read-only audit: no findings."));
    team.shutdown().await;
}

#[tokio::test]
async fn an_unreported_audit_stays_open_after_its_target_merges() {
    let (_root, _state, team, target) = mergeable_with_audits(|target, tip| {
        vec![audit_worker(WorkerStatus::Working, target, tip)]
    })
    .await;
    // Opening the team recovers the sessionless audit as interrupted; the
    // merge must leave whatever state it is in alone.
    let before = team.worker("auditor0001").await.expect("audit").status;
    assert_ne!(before, WorkerStatus::Stopped);

    team.merge(&target.id).await.expect("merge");

    let audit = team.worker("auditor0001").await.expect("audit");
    assert_eq!(audit.status, before, "{audit:?}");
    assert!(!audit.report_delivered);
    team.shutdown().await;
}

#[tokio::test]
async fn deleting_a_target_stops_its_audit() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let target = worker(root.path(), "00000001000000000001");
    provision_agent_worktree(root.path().to_path_buf(), target.id.clone(), "main".to_string())
        .await
        .expect("provision the worker checkout");
    let tip = phase3::tip(&target.worktree).await.expect("tip");
    let audit = audit_worker(WorkerStatus::Working, &target.id, &tip);
    let team = open_test_team(root.path(), state.path(), vec![target.clone(), audit]).await;

    let outcome = team
        .delete_workers(std::slice::from_ref(&target.id), true)
        .await
        .expect("delete the target");

    assert!(outcome.results[0].error.is_none(), "{:?}", outcome.results);
    let audit = team.worker("auditor0001").await.expect("the audit record stays");
    assert_eq!(audit.status, WorkerStatus::Stopped, "{audit:?}");
    team.shutdown().await;
}

#[tokio::test]
async fn merge_and_stop_refresh_the_board() {
    let (root, _state, team, target) = mergeable_with_audits(|_, _| Vec::new()).await;
    let other = worker(root.path(), "00000002000000000002");
    team.records.lock().await.push(other.clone());
    let mut signals = team.subscribe_board();

    team.merge(&target.id).await.expect("merge");
    assert!(drained_board_changed(&mut signals), "a merge refreshes the board");

    team.stop(&other.id).await.expect("stop");
    assert!(drained_board_changed(&mut signals), "a stop refreshes the board");
    team.shutdown().await;
}

#[tokio::test]
async fn lowering_slots_trims_idle_pools_above_the_new_count() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    team.set_slots(3).await.expect("three worker slots");
    // Three RELEASED pools: detached, clean, held by no worker record.
    let mut pools = Vec::new();
    for index in 1..=3 {
        let pool = root.path().join(".worktrees").join(format!("pool-{index}"));
        let pool_path = pool.to_str().expect("pool path").to_string();
        run_git(root.path(), &["worktree", "add", "--detach", &pool_path, "main"]);
        pools.push(pool);
    }
    // The warm build cache of the pool at the slot count must survive.
    let warm = pools[0].join("target").join("warm");
    std::fs::create_dir_all(warm.parent().expect("target")).expect("target folder");
    std::fs::write(&warm, "warm\n").expect("warm cache");

    team.set_slots(1).await.expect("one worker slot");

    assert!(!pools[1].exists(), "pool-2 is removed with the lower cap");
    assert!(!pools[2].exists(), "pool-3 is removed with the lower cap");
    assert!(pools[0].is_dir(), "pool-1 stays: it is at the slot count");
    assert!(warm.exists(), "pool-1 keeps its warm target/");
    team.shutdown().await;
}

#[tokio::test]
async fn event_receiver_from_broadcast_delivers_events() {
    let (sender, receiver) = tokio::sync::broadcast::channel::<u32>(4);
    let mut receiver = mnemo::headless::EventReceiver::from_broadcast(receiver);
    sender.send(7).expect("a live receiver");
    assert_eq!(receiver.recv().await, Ok(7));
    assert_eq!(receiver.try_recv(), Ok(None));
    drop(sender);
    assert_eq!(
        receiver.recv().await,
        Err(mnemo::headless::RecvError::Closed)
    );
}

#[tokio::test]
async fn local_worker_session_reports_closed_after_close() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let worker = worker(root.path(), "00000001000000000001");
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision worker");
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    let session = team
        .spawn_worker_session(WorkerSessionSpec {
            model: None,
            reasoning_effort: None,
            worktree: worker.worktree.clone(),
            resume: None,
            kind: "implementation".to_string(),
            trace_identity: TeamRuntime::worker_trace_identity(&worker),
            pinned_task: None,
            check_commands: Arc::new(Vec::new()),
            remote: None,
        })
        .await
        .expect("spawn worker session");

    session
        .send(SessionCommand::Interrupt)
        .await
        .expect("an open session takes a command");
    session.close().await.expect("close the session");
    let error = session
        .send(SessionCommand::Interrupt)
        .await
        .expect_err("a closed session refuses commands");
    assert!(error.contains("closed"), "unexpected error: {error}");
    team.shutdown().await;
}

#[tokio::test]
async fn local_worker_session_is_open_until_closed() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let worker = worker(root.path(), "00000001000000000001");
    provision_agent_worktree(
        root.path().to_path_buf(),
        worker.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision worker");
    let team = open_test_team(root.path(), state.path(), vec![worker.clone()]).await;
    let session = team
        .spawn_worker_session(WorkerSessionSpec {
            model: None,
            reasoning_effort: None,
            worktree: worker.worktree.clone(),
            resume: None,
            kind: "implementation".to_string(),
            trace_identity: TeamRuntime::worker_trace_identity(&worker),
            pinned_task: None,
            check_commands: Arc::new(Vec::new()),
            remote: None,
        })
        .await
        .expect("spawn worker session");

    assert!(session.is_open().await, "a spawned session is open");
    session.close().await.expect("close the session");
    assert!(!session.is_open().await, "a closed session is not open");
    // The reason the check exists: a closed session still answers a snapshot,
    // with an empty one.
    let snapshot = session.snapshot().await.expect("a closed snapshot answers");
    assert!(snapshot.transcript.messages.is_empty());
    team.shutdown().await;
}

/// The three host-related lead tools keep their contract (plan 9a2f4b67,
/// step 5): the action set, the optional `host` on dispatch and resume, the
/// approval safety, the timeout, and the key phrases the lead reads — not the
/// prose verbatim. Without a host directory (a window that runs no hub)
/// `team_hosts` says so instead of failing obscurely.
#[tokio::test]
async fn team_hosts_schema_and_texts() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let specs = team.lead_host_tools();

    let hosts = specs
        .iter()
        .find(|spec| spec.name == "team_hosts")
        .expect("team_hosts is exposed to the lead");
    assert_eq!(
        hosts.parameters["properties"]["action"]["enum"],
        json!(["list", "pair", "revoke", "link", "unlink"]),
        "the five host actions are the whole surface"
    );
    assert_eq!(hosts.parameters["required"], json!(["action"]));
    assert_eq!(hosts.parameters["properties"]["name"]["type"], "string");
    assert_eq!(hosts.parameters["properties"]["ssh"]["type"], "string");
    assert_eq!(hosts.timeout_ms, Some(30_000));
    assert_eq!(
        hosts.safety,
        SafetyLevel::NeedsApproval,
        "pairing and revoking a host change who can run code for the project"
    );
    for phrase in [
        "Manage worker hosts",
        "list",
        "pair",
        "revoke",
        "link",
        "unlink",
        "one-time code",
        "10 minutes",
        "user's approval",
        "pass host to team_dispatch",
    ] {
        assert!(
            hosts.description.contains(phrase),
            "team_hosts names {phrase}: {}",
            hosts.description
        );
    }

    let dispatch = specs
        .iter()
        .find(|spec| spec.name == "team_dispatch")
        .expect("team_dispatch");
    let host = &dispatch.parameters["properties"]["host"];
    assert_eq!(host["type"], "string");
    assert!(
        host["description"]
            .as_str()
            .expect("a host description")
            .contains("team_hosts"),
        "the host field points at team_hosts: {host}"
    );
    assert!(
        !dispatch.parameters["required"]
            .as_array()
            .expect("required")
            .iter()
            .any(|name| name == "host"),
        "host is optional"
    );
    let resume = specs
        .iter()
        .find(|spec| spec.name == "team_resume")
        .expect("team_resume");
    let resume_host = &resume.parameters["properties"]["host"];
    assert_eq!(resume_host["type"], "string");
    assert!(
        resume_host["description"]
            .as_str()
            .expect("a host description")
            .contains("\"local\""),
        "the resume host names the local escape: {resume_host}"
    );
    assert!(
        !resume.parameters["required"]
            .as_array()
            .expect("required")
            .iter()
            .any(|name| name == "host"),
        "host is optional on resume too"
    );

    for args in [
        json!({"action": "list"}),
        json!({"action": "pair"}),
        json!({"action": "revoke", "name": "node-a"}),
    ] {
        let result = team.handle_lead_host_tool("team_hosts", args).await;
        assert!(!result.success, "{}", result.output);
        assert!(
            result.output.contains("not available in this window"),
            "the no-hub window says why: {}",
            result.output
        );
    }
    team.shutdown().await;
}

/// `team_status` names the host of every worker: "local" for a local one, the
/// node's name for a remote one, and how long a remote worker's host has been
/// away.
#[tokio::test]
async fn team_status_shows_host() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let local = reviewed_worker(root.path(), "00000001000000000001");
    let mut remote = reviewed_worker(root.path(), "00000001000000000002");
    // Only an active worker's away host is reported (plan e8cb5112, step 2):
    // a finished one keeps its host without an away age.
    remote.status = WorkerStatus::NeedsYou;
    remote.remote = Some(super::record::RemoteCheckout {
        node_id: "a".repeat(32),
        node_name: "mac-mini".to_string(),
        os: "macos".to_string(),
        project: "0123456789ab".to_string(),
        checkout: "pool-1".to_string(),
        path: "/Users/mini/mnemo/checkouts/pool-1".to_string(),
        synced_tip: None,
        offline_since_ms: None,
        ssh: None,
    });
    let team = open_test_team(root.path(), state.path(), vec![local, remote]).await;

    let answer = team_status_answer(&team, json!({})).await;
    let entries = answer["result"].as_array().expect("a worker array");
    let by_id = |id: &str| {
        entries
            .iter()
            .find(|entry| entry["id"] == id)
            .unwrap_or_else(|| panic!("{id} listed: {answer}"))
    };
    assert_eq!(by_id("00000001000000000001")["host"], "local");
    assert!(by_id("00000001000000000001").get("host_offline_s").is_none());
    assert_eq!(by_id("00000001000000000002")["host"], "mac-mini");
    assert!(
        by_id("00000001000000000002").get("host_offline_s").is_none(),
        "a connected host has no offline age"
    );

    team.update_worker("00000001000000000002", |worker| {
        if let Some(remote) = worker.remote.as_mut() {
            remote.offline_since_ms = Some(phase3::now_ms() as u64 - 30_000);
        }
    })
    .await;
    let answer = team_status_answer(&team, json!({})).await;
    let entry = answer["result"]
        .as_array()
        .expect("a worker array")
        .iter()
        .find(|entry| entry["id"] == "00000001000000000002")
        .expect("the remote worker");
    assert_eq!(entry["host"], "mac-mini");
    let offline = entry["host_offline_s"].as_u64().expect("an offline age");
    // The lower bound proves the age is computed from offline_since_ms; the
    // upper bound is only slack for a loaded machine, so it is wide.
    assert!((30..30 + 120).contains(&offline), "{entry}");
    team.shutdown().await;
}

/// Everything the hub itself injects into a worker's prompt names no operating
/// system or shell: the worker's own host supplies those (a remote worker runs
/// on whatever OS its node has), so the text is the same on every host.
#[tokio::test]
async fn hub_injected_worker_text_names_no_os() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;

    let mut texts = vec![
        ("KICKOFF".to_string(), super::record::KICKOFF.to_string()),
        (
            "READ_BACK_KICKOFF".to_string(),
            super::record::READ_BACK_KICKOFF.to_string(),
        ),
        (
            "executor prompt identity".to_string(),
            super::guardrails::executor_prompt().identity,
        ),
    ];
    for spec in team.worker_host_tools() {
        texts.push((format!("{} description", spec.name), spec.description.clone()));
        texts.push((format!("{} schema", spec.name), spec.parameters.to_string()));
    }
    for (label, text) in texts {
        for word in ["PowerShell", "Windows", "bash"] {
            assert!(!text.contains(word), "{label} names {word}: {text}");
        }
    }
    team.shutdown().await;
}

// ---------------------------------------------------------------------------
// Remote Claude Code agent workers (plan 5e64ccd5, step 4): an agent-tier
// dispatch on a host that links an SSH connection answers with the
// claude_session block the lead starts there; without a link it stays local
// exactly as before.
// ---------------------------------------------------------------------------

use crate::mnemo2::team::check_run::remote_testkit::Rig;

/// A rig's team with the agent fixture's tiers (the high tier runs as the Claude
/// Code agent `opus`) and a one-step plan on its board, so an explicit high-tier
/// dispatch from the external lead settles on an agent worker. The plan board's
/// folder is returned too: the board reads it while the worker is dispatched.
async fn remote_agent_team(
    rig: &Rig,
) -> (
    std::sync::Arc<super::TeamRuntime>,
    String,
    tempfile::TempDir,
) {
    use mnemo::app::plan_board::{PlanBoard, PlanDraft};

    let team = rig.team().await;
    let mut dto = tiers_dto! {
        difficult: vec!["test/scripted-difficult".into()],
        average: vec!["test/scripted-average".into()],
        simple: vec!["test/scripted-simple".into()],
    };
    dto.tiers[3].claude_agent = Some("opus".into());
    team.set_catalog(
        vec![
            lead_model("scripted-difficult"),
            lead_model("scripted-average"),
            lead_model("scripted-simple"),
        ],
        dto,
        Vec::new(),
    );
    let plans = tempfile::tempdir().expect("plan board");
    let board = std::sync::Arc::new(PlanBoard::new(
        plans.path().join("plans"),
        plans.path().join("reviews"),
    ));
    let plan = board
        .create(PlanDraft {
            title: "Remote agent worker test".into(),
            goal: "Start a Claude Code agent worker on a paired host".into(),
            context: "A linked SSH connection is the user's approval to start it there.".into(),
            steps: vec![
                "Implement the requested remote behavior in src-tauri/src/mnemo2/team.rs and verify it with focused regression tests".into(),
            ],
            ..PlanDraft::default()
        })
        .expect("create the remote plan");
    team.attach_board(board);
    assert!(team.attach_external_lead());
    (team, plan.id, plans)
}

/// The `team_dispatch` args an external lead sends for one agent-tier step.
fn remote_agent_dispatch_args(plan_id: &str, worker_id: &str) -> serde_json::Value {
    serde_json::json!({
        "worker_id": worker_id,
        "plan_id": plan_id,
        "step": 1,
        "brief": "Implement the remote session watch",
        "tier": "high",
    })
}

/// A remote checkout for the record-level tests: node-a's pool checkout.
fn sample_remote_checkout(ssh: Option<&str>) -> super::record::RemoteCheckout {
    super::record::RemoteCheckout {
        node_id: "a".repeat(32),
        node_name: "node-a".to_string(),
        os: "windows".to_string(),
        project: "0123456789ab".to_string(),
        checkout: "pool-1".to_string(),
        path: "C:/node/checkouts/pool-1".to_string(),
        synced_tip: None,
        offline_since_ms: None,
        ssh: ssh.map(str::to_string),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_agent_dispatch_answers_claude_session_block() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    // Linking the host to the connection is the user's approval to start Claude
    // workers there (plan decision D1 revised).
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    let answer = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&plan_id, "remoteagent01"),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let answer_json: Value =
        serde_json::from_str(answer.output.lines().next().expect("the answer's JSON line"))
            .expect("the dispatch answer JSON");
    let result = &answer_json["result"];
    let block = &result["claude_session"];
    assert!(!block.is_null(), "the answer carries claude_session: {answer_json}");
    assert!(
        result["claude_agent"].is_null(),
        "a remote agent worker gets no local launch block: {answer_json}"
    );

    let record = team.worker("remoteagent01").await.expect("the worker record");
    let remote = record.remote.as_ref().expect("the worker runs on the host");
    assert_eq!(
        remote.node_id,
        team.remote.host("node-a").expect("the paired host").node_id
    );
    assert_eq!(remote.ssh.as_deref(), Some("studio-ssh"));
    assert!(
        record.launch_token.is_none(),
        "a remote session carries no launch token"
    );
    assert!(record.claude_session.is_none(), "no session id until the lead reports it");

    // Everything the lead passes to start_session, unchanged.
    assert_eq!(block["target"], "ssh");
    assert_eq!(block["host"], "studio-ssh");
    assert_eq!(block["cwd"], remote.path);
    assert_eq!(block["use_worktree"], false);
    assert_eq!(block["context"], "fresh");
    assert_eq!(block["initiation"], "user_asked");
    assert_eq!(block["name"], "mnemo-remoteagent01");
    assert_eq!(block["title"], "Mnemo remoteagent01: plan step 1");
    assert_eq!(block["model"], "opus");
    assert_eq!(block["effort"], Value::Null);
    assert_eq!(block["wake_when_done"], true);
    assert_eq!(block["background"], super::dispatch::REMOTE_SESSION_BACKGROUND);
    assert_eq!(block["worker_id"], "remoteagent01");
    assert_eq!(block["branch"], record.branch);
    assert_eq!(block["node"], "node-a");
    assert!(
        std::path::Path::new(remote.path.as_str()).is_dir(),
        "the session works in the node checkout: {}",
        remote.path
    );

    // The prompt opens with the marker the host's transcript watch finds the
    // session by, names the node checkout, and carries no token.
    let prompt = block["prompt"].as_str().expect("the prompt text");
    let marker = format!(
        "Mnemo worker remoteagent01 on branch {}: this Claude Code session runs on host node-a; Mnemo follows its transcript.",
        record.branch
    );
    assert!(prompt.starts_with(&marker), "{prompt}");
    let checkout_line = format!(
        "- This session runs in Mnemo's checkout {} on host node-a, on branch {}; commit your work there.",
        remote.path, record.branch
    );
    assert!(prompt.contains(&checkout_line), "{prompt}");
    assert!(prompt.contains("Never push"), "{prompt}");
    assert!(prompt.contains("git stash"), "{prompt}");
    assert!(prompt.contains("Implement the remote session watch"), "{prompt}");
    assert!(!prompt.contains("launch token"), "the remote prompt carries no token: {prompt}");

    // The output tells the lead how to start the session and report it back.
    assert!(
        answer.output.contains(
            "remoteagent01 runs on host node-a as a Claude Code session over SSH connection 'studio-ssh'."
        ),
        "{}",
        answer.output
    );
    assert!(answer.output.contains("call start_session"), "{}", answer.output);
    assert!(answer.output.contains("call team_agent_started"), "{}", answer.output);

    // Both halves of the answer carry the block.
    assert_eq!(
        answer.data.as_ref().expect("the answer data")["claude_session"]["prompt"].as_str(),
        Some(prompt),
        "data carries the same block"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unlinked_agent_dispatch_keeps_claude_agent_block() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;

    let answer = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&plan_id, "localtier01"),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let answer_json: Value =
        serde_json::from_str(answer.output.lines().next().expect("the answer's JSON line"))
            .expect("the dispatch answer JSON");
    let result = &answer_json["result"];

    let record = team.worker("localtier01").await.expect("the worker record");
    assert!(
        record.remote.is_none(),
        "an agent worker stays local while no host links an SSH connection"
    );
    let block = claude_agent_block(&record).expect("the dispatch answer's claude_agent block");
    assert_eq!(result["claude_agent"]["prompt"], block["prompt"]);

    // The unlinked answer is the answer it always was: the same keys, no
    // claude_session half, and no session-start text.
    let keys: Vec<&String> = result.as_object().expect("an answer object").keys().collect();
    assert_eq!(
        keys,
        vec!["claude_agent", "reused", "routing_note", "warnings", "worker"],
        "{answer_json}"
    );
    assert!(
        answer.data.as_ref().expect("the answer data").get("claude_session").is_none(),
        "data carries no claude_session key"
    );
    assert!(!answer.output.contains("start_session"), "{}", answer.output);
    assert!(!answer.output.contains("over SSH connection"), "{}", answer.output);
    assert!(
        record.launch_token.is_some(),
        "a local agent worker still carries its one-time launch token"
    );
}

#[tokio::test]
async fn remote_agent_worker_is_not_the_waiting_local_worker() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;

    let mut remote = worker(root.path(), "remoteagent01");
    remote.claude_agent = Some("opus".into());
    remote.status = WorkerStatus::Working;
    remote.remote = Some(sample_remote_checkout(Some("studio-ssh")));
    team.records.lock().await.push(remote);

    // No WorktreeCreate hook runs on the host, so a remote agent worker never
    // blocks the next local launch and the hook hands out no checkout for it.
    assert!(
        team.agent_gate_view().await.waiting.is_none(),
        "a remote agent worker is no waiting local worker"
    );
    assert_eq!(
        team.claim_agent_checkout("agent-remote01", None)
            .await
            .expect("the hook asks"),
        None,
        "the hook gets no checkout for a remote worker"
    );

    // The local counterpart is still the one waiting worker.
    let mut local = worker(root.path(), "localagent01");
    local.claude_agent = Some("opus".into());
    local.status = WorkerStatus::Working;
    team.records.lock().await.push(local);
    let view = team.agent_gate_view().await;
    assert_eq!(
        view.waiting.as_ref().map(|worker| worker.id.as_str()),
        Some("localagent01")
    );
    assert_eq!(
        team.claim_agent_checkout("agent-local001", None)
            .await
            .expect("the hook asks")
            .map(|(_, worker_id)| worker_id),
        Some("localagent01".to_string())
    );
}

#[tokio::test]
async fn remote_agent_workers_use_host_slots_not_local() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let team = open_test_team(root.path(), state.path(), Vec::new()).await;
    let node_id = "a".repeat(32);

    let mut remote = worker(root.path(), "remoteagent01");
    remote.claude_agent = Some("opus".into());
    remote.status = WorkerStatus::Working;
    remote.remote = Some(sample_remote_checkout(Some("studio-ssh")));
    team.records.lock().await.push(remote);

    // A remote agent worker takes the host's slot, never this computer's.
    assert_eq!(
        team.active_workers_for_slots().await,
        0,
        "a remote agent worker takes no local slot"
    );
    assert_eq!(team.remote.busy_on(&node_id).await, 1, "the host counts it");

    // A local agent worker still takes a local slot, and no host slot.
    let mut local = worker(root.path(), "localagent01");
    local.claude_agent = Some("opus".into());
    local.status = WorkerStatus::Working;
    team.records.lock().await.push(local);
    assert_eq!(team.active_workers_for_slots().await, 1);
    assert_eq!(team.remote.busy_on(&node_id).await, 1);

    // Once the remote worker is finished, the host offers its slot again.
    team.update_worker("remoteagent01", |worker| {
        worker.status = WorkerStatus::Completed;
    })
    .await;
    assert_eq!(team.remote.busy_on(&node_id).await, 0);
}

/// The project's current tip, the base a node checkout is prepared on.
async fn remote_project_tip(team: &super::TeamRuntime) -> String {
    crate::mnemo2::team::remote::git_value(&team.workspace_root, &["rev-parse", "HEAD"])
        .await
        .expect("the project tip")
}

/// The paired host's node id.
fn remote_node_id(team: &super::TeamRuntime) -> String {
    team.remote
        .host("node-a")
        .expect("the paired host")
        .node_id
}

/// How long [`remove_checkout_dir`] waits out a transient Windows hold on a
/// checkout a test just prepared: a minute covers a lingering git child or a
/// slow on-access scanner without hanging a loaded test run.
const CHECKOUT_REMOVAL_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// Retry `op` only while it fails with a transient Windows hold — `os error 32`
/// (another process has a file open) or `os error 5` (access denied, which
/// Windows also returns for files an on-access scanner is reading) — backing
/// off until `budget` runs out. Every other error, and the last transient one
/// once the budget is spent, is returned at once.
fn retry_transient_removal<T>(
    budget: std::time::Duration,
    mut op: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const FIRST_BACKOFF: std::time::Duration = std::time::Duration::from_millis(25);
    const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_millis(500);
    let deadline = std::time::Instant::now() + budget;
    let mut backoff = FIRST_BACKOFF;
    loop {
        match op() {
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION) | Some(ERROR_ACCESS_DENIED)
                ) && deadline.saturating_duration_since(std::time::Instant::now()) >= backoff =>
            {
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
            answer => return answer,
        }
    }
}

/// Remove a prepared node checkout, waiting out the transient Windows hold on
/// it (a freshly prepared checkout can briefly be held open by a lingering git
/// child or an on-access scanner) and failing with the last error afterwards.
fn remove_checkout_dir(path: &std::path::Path) {
    retry_transient_removal(CHECKOUT_REMOVAL_BUDGET, || std::fs::remove_dir_all(path))
        .unwrap_or_else(|error| panic!("remove the prepared checkout: {error}"));
}

#[test]
fn retry_transient_removal_waits_out_a_sharing_violation() {
    let mut attempts = 0;
    let answer = retry_transient_removal(std::time::Duration::from_secs(5), || {
        attempts += 1;
        match attempts {
            1 => Err(std::io::Error::from_raw_os_error(32)),
            2 => Err(std::io::Error::from_raw_os_error(5)),
            _ => Ok(attempts),
        }
    });
    assert_eq!(answer.expect("the third attempt succeeds"), 3);
    assert_eq!(
        attempts, 3,
        "a sharing violation and an access denial are both retried"
    );
}

#[test]
fn retry_transient_removal_gives_up_with_the_last_transient_error() {
    let mut attempts = 0;
    let error = retry_transient_removal(std::time::Duration::from_millis(150), || {
        attempts += 1;
        let code = if attempts == 1 { 32 } else { 5 };
        Err::<(), _>(std::io::Error::from_raw_os_error(code))
    })
    .expect_err("a hold that never lifts fails");
    assert_eq!(
        error.raw_os_error(),
        Some(5),
        "the last transient error is the one reported"
    );
    assert!(
        (2..=8).contains(&attempts),
        "a spent budget stops the retries after a bounded count: {attempts}"
    );
}

#[test]
fn retry_transient_removal_fails_at_once_on_another_error() {
    let mut attempts = 0;
    let error = retry_transient_removal(std::time::Duration::from_secs(5), || {
        attempts += 1;
        Err::<(), _>(std::io::Error::from_raw_os_error(1))
    })
    .expect_err("an error that is not a transient hold fails");
    assert_eq!(attempts, 1, "os error 1 is not retried");
    assert_eq!(error.raw_os_error(), Some(1));
}

/// Put a plain file where the worker's node checkout would go, so the next
/// `checkout.prepare` for its branch fails on the node; returns that path.
async fn block_node_checkout(
    team: &super::TeamRuntime,
    worker_id: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let branch = agent_branch(worker_id);
    let node_id = remote_node_id(team);
    // No record names this checkout: reserve its branch, as a dispatch does,
    // so the host reconciler never releases (and holds open) the directory
    // while the test removes it.
    team.remote.reserve(&node_id, &branch);
    let checkout = team
        .remote
        .prepare_checkout(&node_id, &branch, &remote_project_tip(team).await, false)
        .await
        .expect("a node checkout to break");
    remove_checkout_dir(std::path::Path::new(&checkout.path));
    std::fs::write(&checkout.path, "not a checkout").expect("block the checkout path");
    team.remote.release_reservation(&node_id, &branch);
    let path = std::path::PathBuf::from(&checkout.path);
    let home = std::path::Path::parent(path.parent().expect("the checkouts dir"))
        .expect("the node home");
    let repo = home
        .join("repos")
        .join(format!("{}.git", team.remote.project()));
    (path, repo)
}

/// Undo [`block_node_checkout`]: free the path and prune the node's stale
/// worktree entry, exactly as the node repairs itself after a deleted pool.
async fn unblock_node_checkout(blocked: &(std::path::PathBuf, std::path::PathBuf)) {
    std::fs::remove_file(&blocked.0).expect("free the checkout path");
    let text = blocked.1.to_string_lossy().into_owned();
    crate::mnemo2::team::remote::git_value(
        blocked.1.parent().expect("the node home"),
        &["--git-dir", &text, "worktree", "prune"],
    )
    .await
    .expect("prune the node's worktrees");
}

#[tokio::test(flavor = "multi_thread")]
async fn dispatch_agent_fallback_respects_the_waiting_worker() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    // One local agent worker already waits for its agent: the one
    // WorktreeCreate hook cannot tell two checkouts apart.
    let scratch = tempfile::tempdir().expect("scratch");
    let mut waiting = worker(scratch.path(), "waiting01");
    waiting.claude_agent = Some("opus".into());
    waiting.status = WorkerStatus::Working;
    waiting.brief_sent = true;
    team.records.lock().await.push(waiting);
    team.persist().await.expect("persist the waiting worker");

    // The node's checkout cannot be prepared, so the unpinned dispatch falls
    // back to this computer — where a second waiting agent worker must not
    // start.
    let blocked = block_node_checkout(&team, "fallback01").await;
    let answer = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&plan_id, "fallback01"),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!answer.success, "the fallback must refuse: {}", answer.output);
    let refusal = team
        .agent_launch_refusal_for(None, false)
        .await
        .expect("the waiting worker still refuses a launch");
    let expected =
        format!("{refusal}; retry with the same worker ID once the waiting worker is launched");
    assert_eq!(answer.output, expected);

    let record = team.worker("fallback01").await.expect("the worker record");
    assert_eq!(record.status, WorkerStatus::Failed);
    assert_eq!(record.error.as_deref(), Some(expected.as_str()));
    assert!(
        record.claude_agent.is_none(),
        "the fallback started no second waiting agent worker: {}",
        record.error.as_deref().unwrap_or_default()
    );
    assert!(record.remote.is_none());
    let waiting_workers = team
        .records
        .lock()
        .await
        .iter()
        .filter(|worker| super::agent_watch::waits_for_local_agent(worker))
        .map(|worker| worker.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(waiting_workers, vec!["waiting01".to_string()]);

    unblock_node_checkout(&blocked).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_retry_after_busy_slots_stays_an_agent() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    // The node's checkout cannot be prepared and this computer has no free
    // slot: the unpinned fallback refuses.
    let blocked = block_node_checkout(&team, "busyslots01").await;
    team.persistence
        .slots
        .store(0, std::sync::atomic::Ordering::SeqCst);
    let args = remote_agent_dispatch_args(&plan_id, "busyslots01");
    let first = team
        .handle_lead_host_tool_from("team_dispatch", args.clone(), MessageSender::ExternalLead)
        .await;
    assert!(!first.success, "the fallback must refuse: {}", first.output);
    assert_eq!(first.output, "all 0 worker slots are busy");

    // The refusal fails the record: it never stays Dispatching.
    let failed = team.worker("busyslots01").await.expect("the failed record");
    assert_eq!(failed.status, WorkerStatus::Failed);
    assert_eq!(failed.error.as_deref(), Some("all 0 worker slots are busy"));
    assert!(failed.claude_agent.is_none(), "the step never started");
    assert!(!failed.brief_sent);

    // The node is back: the retry takes the agent path again.
    unblock_node_checkout(&blocked).await;
    team.persistence
        .slots
        .store(8, std::sync::atomic::Ordering::SeqCst);
    let retry = team
        .handle_lead_host_tool_from("team_dispatch", args, MessageSender::ExternalLead)
        .await;
    assert!(retry.success, "{}", retry.output);
    let record = team.worker("busyslots01").await.expect("the retried record");
    assert_eq!(record.claude_agent.as_deref(), Some("opus"));
    assert!(record.remote.is_some(), "the retry runs on the node");
    assert!(team.live.lock().await.is_empty(), "no Mnemo session started");
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_retry_with_auto_tier_stays_an_agent() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    let blocked = block_node_checkout(&team, "autotier01").await;
    let mut args = remote_agent_dispatch_args(&plan_id, "autotier01");
    args["host"] = serde_json::json!("node-a");
    let first = team
        .handle_lead_host_tool_from("team_dispatch", args.clone(), MessageSender::ExternalLead)
        .await;
    assert!(!first.success, "the first dispatch fails to prepare: {}", first.output);
    let failed = team.worker("autotier01").await.expect("the failed record");
    assert_eq!(failed.status, WorkerStatus::Failed);
    assert!(failed.claude_agent.is_none());

    // The retry asks for tier "auto": it means the tier the record settled on,
    // so the step stays an agent worker.
    unblock_node_checkout(&blocked).await;
    args["tier"] = serde_json::json!("auto");
    let retry = team
        .handle_lead_host_tool_from("team_dispatch", args, MessageSender::ExternalLead)
        .await;
    assert!(retry.success, "{}", retry.output);
    let record = team.worker("autotier01").await.expect("the retried record");
    assert_eq!(
        record.claude_agent.as_deref(),
        Some("opus"),
        "an auto-tier retry stayed an agent worker"
    );
    assert!(record.remote.is_some());
    assert!(team.live.lock().await.is_empty(), "no Mnemo session started");
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_retry_on_node_respects_the_cap() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    let blocked = block_node_checkout(&team, "capretry01").await;
    let mut args = remote_agent_dispatch_args(&plan_id, "capretry01");
    args["host"] = serde_json::json!("node-a");
    let first = team
        .handle_lead_host_tool_from("team_dispatch", args.clone(), MessageSender::ExternalLead)
        .await;
    assert!(!first.success, "the first dispatch fails to prepare: {}", first.output);
    unblock_node_checkout(&blocked).await;

    // The cap is reached by running agent workers meanwhile.
    let scratch = tempfile::tempdir().expect("scratch");
    for index in 0..super::agent_watch::AGENT_WORKER_CAP {
        let mut running = worker(scratch.path(), &format!("running{index:02}"));
        running.claude_agent = Some("opus".into());
        running.claude_agent_id = Some(format!("agent-{index}"));
        running.status = WorkerStatus::Working;
        running.brief_sent = true;
        team.records.lock().await.push(running);
    }
    let refusal = team
        .agent_launch_refusal_for(None, true)
        .await
        .expect("the cap refuses");
    let retry = team
        .handle_lead_host_tool_from("team_dispatch", args, MessageSender::ExternalLead)
        .await;
    assert!(!retry.success, "the retry must refuse: {}", retry.output);
    assert!(retry.output.contains(&refusal), "{}", retry.output);
    let record = team.worker("capretry01").await.expect("the record");
    assert_eq!(record.status, WorkerStatus::Failed);
    assert!(record.claude_agent.is_none());
    assert!(record.remote.is_none(), "no node checkout was prepared");
}

// ---------------------------------------------------------------------------
// Remote Claude Code agent workers (plan 5e64ccd5, step 6): a lost node link
// only marks a remote agent worker offline (its SSH session does not depend on
// the link), and a revoke fails it with the stop-the-session text.
// ---------------------------------------------------------------------------

/// Every notice the team has sent since `signals` was last drained, as
/// `(key, text)`.
fn drain_host_notices(signals: &mut broadcast::Receiver<BoardSignal>) -> Vec<(String, String)> {
    let mut notices = Vec::new();
    while let Ok(signal) = signals.try_recv() {
        if let BoardSignal::Notice { key, text } = signal {
            notices.push((key, text));
        }
    }
    notices
}

/// A running remote agent worker on `node_id`, its session known.
fn remote_agent_record(root: &std::path::Path, id: &str, node_id: &str) -> WorkerRecord {
    let mut record = worker(root, id);
    record.claude_agent = Some("opus".into());
    record.claude_session = Some(format!("session-{id}"));
    record.status = WorkerStatus::Working;
    let mut remote = sample_remote_checkout(Some("studio-ssh"));
    remote.node_id = node_id.to_string();
    record.remote = Some(remote);
    record
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_agent_worker_survives_link_loss_past_budget() {
    let rig = Rig::start().await;
    let team = rig.team().await;
    let mut signals = team.signals.subscribe();
    // Zero budget: the next poll is past it, with no wall-clock window.
    team.remote.set_outage_budget(std::time::Duration::ZERO);

    // The worker's node is not connected: its link is lost.
    let lost_node = "d".repeat(32);
    let record = remote_agent_record(team.workspace_root.as_path(), "remoteagent01", &lost_node);
    team.records.lock().await.push(record);

    team.poll_hosts().await;
    let marked_at = {
        let records = team.records.lock().await;
        let stored = records
            .iter()
            .find(|stored| stored.id == "remoteagent01")
            .expect("the worker record");
        assert_eq!(stored.status, WorkerStatus::Working);
        stored
            .remote
            .as_ref()
            .and_then(|remote| remote.offline_since_ms)
            .expect("the lost host is marked")
    };
    let offline: Vec<(String, String)> = drain_host_notices(&mut signals)
        .into_iter()
        .filter(|(key, _)| key == "host-offline:remoteagent01")
        .collect();
    assert_eq!(offline.len(), 1, "one offline notice: {offline:?}");
    assert!(
        offline[0].1.contains("lost its host node-a")
            && offline[0].1.contains("may keep working")
            && offline[0].1.contains("remoteagent01"),
        "the offline notice names the host and the worker: {}",
        offline[0].1
    );

    // Backdate the mark so the next polls are unambiguously past the (zero)
    // outage budget: a Mnemo worker would fail there. The polls must neither
    // renew nor clear it for an agent worker.
    let backdated = marked_at.saturating_sub(60_000);
    team.update_worker("remoteagent01", |worker| {
        if let Some(remote) = worker.remote.as_mut() {
            remote.offline_since_ms = Some(backdated);
        }
    })
    .await;
    team.poll_hosts().await;
    team.poll_hosts().await;
    {
        let records = team.records.lock().await;
        let stored = records
            .iter()
            .find(|stored| stored.id == "remoteagent01")
            .expect("the worker record");
        assert_eq!(
            stored.status,
            WorkerStatus::Working,
            "an agent worker is never failed for a lost link: {:?}",
            stored.error
        );
        assert!(stored.error.is_none());
        assert_eq!(
            stored.remote.as_ref().and_then(|remote| remote.offline_since_ms),
            Some(backdated),
            "the mark stays and is not renewed"
        );
    }
    let later = drain_host_notices(&mut signals);
    assert!(
        later.iter().all(|(key, _)| !key.starts_with("host-lost:")),
        "no lost-host failure notice: {later:?}"
    );
    assert!(
        later.iter().all(|(key, _)| key != "host-offline:remoteagent01"),
        "the offline notice is sent once: {later:?}"
    );

    // The host comes back: the mark clears and the lead hears it.
    team.update_worker("remoteagent01", |worker| {
        if let Some(remote) = worker.remote.as_mut() {
            remote.node_id = remote_node_id(&team);
        }
    })
    .await;
    team.poll_hosts().await;
    let stored = team.worker("remoteagent01").await.expect("the worker record");
    assert_eq!(stored.status, WorkerStatus::Working);
    assert_eq!(
        stored.remote.as_ref().and_then(|remote| remote.offline_since_ms),
        None,
        "the returned host clears the mark"
    );
    let back: Vec<(String, String)> = drain_host_notices(&mut signals)
        .into_iter()
        .filter(|(key, _)| key == "host-back:remoteagent01")
        .collect();
    assert_eq!(back.len(), 1, "one back notice: {back:?}");
    assert!(
        back[0].1.contains("Host node-a is back")
            && back[0].1.contains("remoteagent01")
            && back[0].1.contains("continues"),
        "the back notice names the host and the worker: {}",
        back[0].1
    );
    assert!(
        team.live.lock().await.is_empty(),
        "a remote agent worker holds no Mnemo session"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_a_host_fails_its_remote_agent_workers() {
    let rig = Rig::start().await;
    let team = rig.team().await;

    let mut revoked = remote_agent_record(team.workspace_root.as_path(), "revokedagent01", &remote_node_id(&team));
    revoked.base_commit = Some("1111111111111111111111111111111111111111".to_string());
    if let Some(remote) = revoked.remote.as_mut() {
        remote.synced_tip = Some("2222222222222222222222222222222222222222".to_string());
    }
    // A finished agent worker of the same host keeps its outcome, and a
    // running one on another host is not touched.
    let mut finished = remote_agent_record(team.workspace_root.as_path(), "finishedagent1", &remote_node_id(&team));
    finished.status = WorkerStatus::Completed;
    let elsewhere = remote_agent_record(team.workspace_root.as_path(), "otherhostagent1", &"e".repeat(32));
    {
        let mut records = team.records.lock().await;
        records.push(revoked);
        records.push(finished);
        records.push(elsewhere);
    }

    let answer = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "revoke", "name": "node-a"}),
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let answer_json: Value = serde_json::from_str(&answer.output).expect("the revoke answer");
    assert_eq!(
        answer_json["failed_workers"],
        serde_json::json!(["revokedagent01"]),
        "{answer_json}"
    );

    let failed = team.worker("revokedagent01").await.expect("the failed record");
    assert_eq!(failed.status, WorkerStatus::Failed);
    assert_eq!(
        failed.error.as_deref(),
        Some("host 'node-a' was revoked; Mnemo can no longer follow worker 'revokedagent01's Claude Code session there. Stop that session (SendMessage it to stop, or end it in the app), then team_resume continues the worker here with host \"local\" from its last synced commit 2222222.")
    );
    assert!(
        failed.remote.is_some(),
        "the record keeps its checkout for team_resume"
    );

    let finished = team.worker("finishedagent1").await.expect("the finished record");
    assert_eq!(finished.status, WorkerStatus::Completed);
    assert!(finished.error.is_none());
    let other = team.worker("otherhostagent1").await.expect("the other record");
    assert_eq!(other.status, WorkerStatus::Working);
    assert!(other.error.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn pinned_agent_prepare_failure_retry_stays_an_agent() {
    let rig = Rig::start().await;
    let (team, plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            serde_json::json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    // The host takes the worker but its checkout cannot be prepared: the pinned
    // arm fails the worker and keeps none of it.
    let blocked = block_node_checkout(&team, "pinned01").await;
    let mut args = remote_agent_dispatch_args(&plan_id, "pinned01");
    args["host"] = serde_json::json!("node-a");
    let first = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            args.clone(),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!first.success, "the first dispatch fails to prepare: {}", first.output);
    let failed = team.worker("pinned01").await.expect("the failed record");
    assert_eq!(failed.status, WorkerStatus::Failed);
    assert!(failed.claude_agent.is_none(), "the step never started");
    assert!(!failed.brief_sent);
    assert!(failed.remote.is_none());

    // The node is back: the retry takes the agent path again instead of
    // turning the step into a Mnemo session.
    unblock_node_checkout(&blocked).await;
    let retry = team
        .handle_lead_host_tool_from("team_dispatch", args, MessageSender::ExternalLead)
        .await;
    assert!(retry.success, "{}", retry.output);
    let answer_json: Value =
        serde_json::from_str(retry.output.lines().next().expect("the answer's JSON line"))
            .expect("the retry answer JSON");
    let result = &answer_json["result"];
    assert_eq!(result["claude_session"]["target"], "ssh");
    assert_eq!(result["claude_session"]["host"], "studio-ssh");
    assert!(
        result["claude_agent"].is_null(),
        "the retry answers the session block, not a local launch: {answer_json}"
    );
    assert!(retry.output.contains("call team_agent_started"), "{}", retry.output);

    let record = team.worker("pinned01").await.expect("the retried record");
    assert_eq!(
        record.claude_agent.as_deref(),
        Some("opus"),
        "the retry stayed an agent worker"
    );
    assert!(record.launch_token.is_none());
    assert!(record.claude_session.is_none());
    let remote = record.remote.as_ref().expect("the retried node checkout");
    assert_eq!(remote.ssh.as_deref(), Some("studio-ssh"));
    assert!(
        std::path::Path::new(remote.path.as_str()).is_dir(),
        "the retried session works in the node checkout: {}",
        remote.path
    );
    assert!(
        team.live.lock().await.is_empty(),
        "no Mnemo session started for an agent tier"
    );
}

// --- Remote agent workers: follow, finish, continue and hand back (plan
// 5e64ccd5 step 5) ---------------------------------------------------------

/// A rig whose node serves the Claude session watch over its own projects
/// folder, its team with node-a linked to the SSH connection `studio-ssh`, and
/// remote agent workers dispatched there with [`dispatch_remote_session`].
struct RemoteSessionRig {
    team: std::sync::Arc<TeamRuntime>,
    plan_id: String,
    projects: tempfile::TempDir,
    _plans: tempfile::TempDir,
    _rig: Rig,
}

async fn remote_session_rig() -> RemoteSessionRig {
    use super::claude_node::{ClaudeNodeExtension, MnemoNodeExtension};

    let projects = tempfile::tempdir().expect("the node's projects folder");
    let extension = std::sync::Arc::new(MnemoNodeExtension {
        claude: ClaudeNodeExtension::with_projects_root(projects.path().to_path_buf()),
    });
    let rig = Rig::start_with_extension(extension).await;
    let (team, plan_id, plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);
    RemoteSessionRig {
        team,
        plan_id,
        projects,
        _plans: plans,
        _rig: rig,
    }
}

/// Dispatch one agent-tier worker onto node-a; returns its record.
async fn dispatch_remote_session(fixture: &RemoteSessionRig, worker_id: &str) -> WorkerRecord {
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&fixture.plan_id, worker_id),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let record = fixture.team.worker(worker_id).await.expect("the worker record");
    assert!(record.remote.is_some(), "the worker runs on the host");
    assert!(record.claude_agent.is_some(), "the worker runs as a Claude Code agent");
    record
}

/// The node transcript of `session` for `worker`, in the projects folder
/// Claude Code names after the worker's node checkout.
fn remote_session_path(fixture: &RemoteSessionRig, worker: &WorkerRecord, session: &str) -> std::path::PathBuf {
    let checkout = &worker.remote.as_ref().expect("a remote worker").path;
    let slug: String = checkout
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let folder = fixture.projects.path().join(slug);
    std::fs::create_dir_all(&folder).expect("the session folder");
    folder.join(format!("{session}.jsonl"))
}

/// The session's prompt record: the marker the node finds the worker by.
fn remote_prompt_record(worker: &WorkerRecord) -> String {
    json!({"type": "user", "message": {"role": "user", "content": format!(
        "Mnemo worker {} on branch {}: this Claude Code session runs on host node-a; Mnemo follows its transcript.\n\nDo the step.",
        worker.id, worker.branch
    )}})
    .to_string()
}

fn remote_text_record(text: &str) -> String {
    json!({"type": "assistant", "message": {
        "role": "assistant",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
    }})
    .to_string()
}

fn remote_tool_record() -> String {
    json!({"type": "assistant", "message": {
        "role": "assistant",
        "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 40, "output_tokens": 2},
    }})
    .to_string()
}

fn remote_user_record(text: &str) -> String {
    json!({"type": "user", "message": {"role": "user", "content": text}}).to_string()
}

/// Write `lines` as a whole transcript.
fn write_remote_session(path: &std::path::Path, lines: &[String]) {
    let mut body = lines.join("\n");
    body.push('\n');
    std::fs::write(path, body).expect("the session transcript");
}

/// Back-date a transcript's last write by `by`.
fn age_remote_session(path: &std::path::Path, by: std::time::Duration) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open the transcript")
        .set_modified(std::time::SystemTime::now() - by)
        .expect("set the transcript's time");
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_agent_session_is_discovered_and_registered() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let worker = dispatch_remote_session(&fixture, "rwatch01").await;
    // Dispatched a while ago: an older session of the worker is still its.
    team.update_worker("rwatch01", |record| {
        record.created_at_ms = record.created_at_ms.saturating_sub(60_000)
    })
    .await;
    let older = remote_session_path(&fixture, &worker, "session-older");
    write_remote_session(&older, &[remote_prompt_record(&worker), remote_tool_record()]);
    age_remote_session(&older, std::time::Duration::from_secs(10));
    let newer = remote_session_path(&fixture, &worker, "session-newer");
    write_remote_session(&newer, &[remote_prompt_record(&worker), remote_tool_record()]);
    let mut notices = team.subscribe_board();

    team.watch_agents_now().await;

    let record = team.worker("rwatch01").await.expect("the worker");
    assert_eq!(record.claude_agent_id.as_deref(), Some("session-newer"));
    assert!(
        record
            .claude_agent_transcript
            .as_deref()
            .is_some_and(|path| path.ends_with("session-newer.jsonl")),
        "the host's transcript path is recorded: {:?}",
        record.claude_agent_transcript
    );
    assert_eq!(record.status, WorkerStatus::Working);
    assert!(record.claude_session.is_none(), "the lead has not reported a session");
    let sent = count_notices(&mut notices, "More than one Claude Code session");
    assert_eq!(
        sent,
        vec!["worker_id=rwatch01\nMore than one Claude Code session on host node-a names rwatch01; Mnemo follows the newest.".to_string()]
    );
    let agent = status_agent(team, "rwatch01").await;
    assert_eq!(agent["id"], "session-newer");
    assert_eq!(agent["tool_calls"], 1);
    assert_eq!(agent["tokens"], 42);
    assert_eq!(agent["finished"], false);

    // A later pass names the session: no second notice.
    team.watch_agents_now().await;
    assert!(count_notices(&mut notices, "More than one Claude Code session").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_agent_turn_end_finishes_with_last_text() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let worker = dispatch_remote_session(&fixture, "rfinish01").await;
    let path = remote_session_path(&fixture, &worker, "session-done");
    write_remote_session(
        &path,
        &[
            remote_prompt_record(&worker),
            remote_tool_record(),
            remote_text_record("Done on the host: commit abc123."),
        ],
    );
    team.drain_external_notices();

    team.watch_agents_now().await;

    let record = team.worker("rfinish01").await.expect("the worker");
    assert_eq!(record.status, WorkerStatus::Completed);
    assert_eq!(record.report.as_deref(), Some("Done on the host: commit abc123."));
    assert_eq!(record.turns, 1);
    let notices = team.drain_external_notices();
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("Done on the host: commit abc123.")),
        "the finished notice quotes the session's last text: {notices:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_agent_stall_notice_after_silence() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let worker = dispatch_remote_session(&fixture, "rstall01").await;
    // The session's last word is a tool call: it never counts as ended, so
    // silence is a stall (the pinned clock is the back-dated transcript).
    let path = remote_session_path(&fixture, &worker, "session-stall");
    write_remote_session(&path, &[remote_prompt_record(&worker), remote_tool_record()]);
    let mut notices = team.subscribe_board();
    team.watch_agents_now().await;
    assert!(count_notices(&mut notices, "has written nothing").is_empty());
    assert_eq!(status_agent(team, "rstall01").await["stalled"], false);

    age_remote_session(&path, std::time::Duration::from_secs(11 * 60));
    team.watch_agents_now().await;
    team.watch_agents_now().await;
    let sent = count_notices(&mut notices, "has written nothing");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].contains("rstall01's Claude Code agent has written nothing for 11 minutes"),
        "{}",
        sent[0]
    );
    assert_eq!(status_agent(team, "rstall01").await["stalled"], true);

    // A host that is away is offline, not silent.
    team.update_worker("rstall01", |record| {
        if let Some(remote) = record.remote.as_mut() {
            remote.offline_since_ms = Some(unix_ms());
        }
    })
    .await;
    assert_eq!(status_agent(team, "rstall01").await["stalled"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_agent_continue_block_names_session() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "rcontinue01").await;

    // Before the lead reports the session, the block names the session name
    // its start used.
    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "rcontinue01", "text": "Also cover the edge case."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let block = &answer.data.as_ref().expect("the answer data")["continue_session"];
    assert_eq!(block["session"], "mnemo-rcontinue01");
    assert_eq!(block["host"], "studio-ssh");
    assert_eq!(block["message"], "Also cover the edge case.");

    let started = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rcontinue01", "agent_id": "local_sess42"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(started.success, "{}", started.output);
    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "rcontinue01", "text": "Run the tests again."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let data = answer.data.as_ref().expect("the answer data");
    assert!(data["continue_agent"].is_null(), "no local continue block: {data}");
    let block = &data["continue_session"];
    assert_eq!(block["session"], "local_sess42");
    assert_eq!(block["host"], "studio-ssh");
    assert_eq!(block["message"], "Run the tests again.");
    let result: Value =
        serde_json::from_str(answer.output.lines().next().expect("the JSON line")).expect("json");
    assert_eq!(result["result"]["continue_session"], *block);
    assert!(
        answer.output.contains("Continue rcontinue01's Claude Code session on host node-a with SendMessage to local_sess42, sending the message below; Mnemo finishes the worker when the session ends its turn."),
        "{}",
        answer.output
    );
    assert!(!answer.output.contains("launch token"), "{}", answer.output);
    let record = team.worker("rcontinue01").await.expect("the worker");
    assert!(record.launch_token.is_none(), "a remote session never gets a launch token");
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_agent_team_agent_started_records_session_handle() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let worker = dispatch_remote_session(&fixture, "rstarted01").await;

    let bad = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rstarted01", "agent_id": "not a session!"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!bad.success);
    assert!(bad.output.contains("team_agent_started requires the agent's id"), "{}", bad.output);

    let started = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rstarted01", "agent_id": "sess-a"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(started.success, "{}", started.output);
    assert_eq!(
        started.output,
        "Registered Claude Code session sess-a for rstarted01; Mnemo follows its transcript on host node-a."
    );
    let record = team.worker("rstarted01").await.expect("the worker");
    assert_eq!(record.claude_session.as_deref(), Some("sess-a"));
    assert!(record.claude_agent_id.is_none(), "the watcher finds the transcript");
    assert!(record.claude_agent_transcript.is_none());

    // The watcher finds the session's transcript on the host.
    let path = remote_session_path(&fixture, &worker, "transcript-a");
    write_remote_session(&path, &[remote_prompt_record(&worker), remote_tool_record()]);
    team.watch_agents_now().await;
    let record = team.worker("rstarted01").await.expect("the worker");
    assert_eq!(record.claude_agent_id.as_deref(), Some("transcript-a"));
    assert_eq!(record.claude_session.as_deref(), Some("sess-a"));

    // The same session again changes nothing.
    let again = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rstarted01", "agent_id": "sess-a"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(again.success, "{}", again.output);
    assert_eq!(
        team.worker("rstarted01").await.expect("the worker").claude_agent_id.as_deref(),
        Some("transcript-a")
    );

    // Another session starts the following over.
    let other = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rstarted01", "agent_id": "sess-b"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(other.success, "{}", other.output);
    let record = team.worker("rstarted01").await.expect("the worker");
    assert_eq!(record.claude_session.as_deref(), Some("sess-b"));
    assert!(record.claude_agent_id.is_none());
    assert!(record.claude_agent_transcript.is_none());
    assert!(team.agent_watch.remote_seen("rstarted01").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_agent_continue_does_not_finish_on_the_old_turn_end() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let worker = dispatch_remote_session(&fixture, "rturnid01").await;
    let path = remote_session_path(&fixture, &worker, "session-turns");
    let mut lines = vec![remote_prompt_record(&worker), remote_text_record("First run done.")];
    write_remote_session(&path, &lines);
    team.watch_agents_now().await;
    let record = team.worker("rturnid01").await.expect("the worker");
    assert_eq!(record.status, WorkerStatus::Completed);
    assert_eq!(record.report.as_deref(), Some("First run done."));

    // The lead continues the session; the host still reports the old turn end
    // until the lead's message lands.
    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "rturnid01", "text": "Fix the review finding."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    assert_eq!(
        team.worker("rturnid01").await.expect("the worker").status,
        WorkerStatus::Working
    );
    team.watch_agents_now().await;
    let record = team.worker("rturnid01").await.expect("the worker");
    assert_eq!(
        record.status,
        WorkerStatus::Working,
        "the previous turn's end is not this run's"
    );
    assert_eq!(record.turns, 1);

    // The continued turn ends.
    lines.push(remote_user_record("Fix the review finding."));
    lines.push(remote_text_record("Second run done."));
    write_remote_session(&path, &lines);
    team.watch_agents_now().await;
    let record = team.worker("rturnid01").await.expect("the worker");
    assert_eq!(record.status, WorkerStatus::Completed);
    assert_eq!(record.report.as_deref(), Some("Second run done."));
    assert_eq!(record.turns, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_agent_hand_back_checks_node_dirty() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let never = dispatch_remote_session(&fixture, "rhandone").await;
    dispatch_remote_session(&fixture, "rhandtwo").await;
    // rhand02's session was started and reported, but not found yet.
    let started = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rhandtwo", "agent_id": "sess-running"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(started.success, "{}", started.output);
    // The node checkout holds uncommitted work; the hub's shadow does not.
    let node_checkout = std::path::PathBuf::from(&never.remote.as_ref().expect("remote").path);
    std::fs::write(node_checkout.join("left-behind.txt"), "uncommitted\n").expect("write");
    assert!(team.worker_checkout_dirty(&never).await);
    assert!(!super::agent_watch::checkout_dirty(&never.worktree).await, "the shadow is clean");

    set_hand_back_grace(team, 0);
    assert!(team.detach_external_lead());
    // Before the host answered, nothing goes back.
    assert!(team.hand_back_agent_workers().await.expect("no error").is_empty());

    team.watch_agents_now().await;

    let handed = team.worker("rhandone").await.expect("the worker");
    assert_eq!(handed.status, WorkerStatus::Interrupted);
    assert!(handed.claude_agent.is_none());
    assert!(handed.remote.is_some(), "the record still names its host");
    let notices = handed_back_notices(team, "rhandone");
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("has uncommitted changes"), "{}", notices[0]);
    let named = format!("Its checkout {} on host node-a has", node_checkout.display());
    assert!(notices[0].contains(&named), "{}", notices[0]);

    let kept = team.worker("rhandtwo").await.expect("the worker");
    assert_eq!(kept.status, WorkerStatus::Working, "a reported session may be writing");
    assert_eq!(kept.claude_agent.as_deref(), Some("opus"));
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_agent_resume_local_gives_claude_agent_block() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "rlocal01").await;
    dispatch_remote_session(&fixture, "rlocal02").await;

    // A registered session may still write the node checkout.
    let started = team
        .handle_lead_host_tool_from(
            "team_agent_started",
            json!({"worker_id": "rlocal02", "agent_id": "sess-busy"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(started.success, "{}", started.output);
    let refused = team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "rlocal02", "host": "local"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!refused.success);
    assert_eq!(
        refused.output,
        "worker 'rlocal02' has a Claude Code session on host 'node-a'; stop it, mark the run with team_agent_done, then resume with host \"local\"."
    );

    // A tier with host "local" is refused: the move keeps the worker as it is.
    let refused = team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "rlocal01", "host": "local", "tier": "high"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!refused.success);
    assert_eq!(
        refused.output,
        "team_resume with host \"local\" moves the worker here unchanged; resume it here first, then change its tier."
    );
    assert!(team.worker("rlocal01").await.expect("the worker").remote.is_some());

    let moved = team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "rlocal01", "host": "local"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(moved.success, "{}", moved.output);
    let record = team.worker("rlocal01").await.expect("the worker");
    assert!(record.remote.is_none(), "the worker runs here now");
    assert_eq!(record.status, WorkerStatus::Working);
    assert_eq!(record.claude_agent.as_deref(), Some("opus"));
    let token = record.launch_token.clone().expect("a fresh launch token");
    let block = &moved.data.as_ref().expect("the answer data")["claude_agent"];
    assert_eq!(block["isolation"], "worktree");
    assert_eq!(block["branch"], record.branch);
    let prompt = block["prompt"].as_str().expect("the prompt");
    assert!(prompt.starts_with("Mnemo launch token: "), "{prompt}");
    assert!(prompt.contains(&token), "{prompt}");
    assert!(super::agent_watch::waits_for_local_agent(&record));
}

/// Put a worker on the rig's node and into `team.records` without a window
/// in which the node checkout exists but no record references it.
///
/// The team's host monitor (`attach_hosts` runs `reconcile_hosts` at once and
/// again on every link change) releases a `wt/agent-*` checkout that no live
/// record references, deleting its branch. Two guards close that window the
/// way a real dispatch does: the branch is reserved on the team's remote seam
/// (the reconciler skips a reserved branch, checked after it lists the node's
/// checkouts), and the records lock is held across the node preparation so a
/// pass parks at its records read until the record is in place; `shape` edits
/// the record while the lock is held.
async fn stage_worker_on_node(
    rig: &Rig,
    team: &TeamRuntime,
    id: &str,
    commit: bool,
    shape: impl FnOnce(&mut WorkerRecord, &RemoteCheckout, &str),
) -> (RemoteCheckout, String) {
    let branch = format!("wt/agent-{id}");
    let node_id = remote_node_id(team);
    team.remote.reserve(&node_id, &branch);
    let mut records = team.records.lock().await;
    let (mut record, remote, tip) = rig.worker_on_node(id, commit).await;
    shape(&mut record, &remote, &tip);
    records.push(record);
    drop(records);
    team.remote.release_reservation(&node_id, &branch);
    (remote, tip)
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_handoff_without_ssh_link_is_refused() {
    let rig = Rig::start().await;
    let (team, _plan_id, _plans) = remote_agent_team(&rig).await;
    stage_worker_on_node(&rig, &team, "rhandoff01", false, |record, _remote, _tip| {
        record.status = WorkerStatus::Interrupted;
        record.model = Some("test/scripted-average".into());
        record.tier = Some("medium".into());
    })
    .await;
    team.persist().await.expect("persist the remote worker");

    let refused = {
        let _guard = team.merge_lock.lock().await;
        team.hand_to_agent_locked("rhandoff01", "high", ChangeSource::Lead)
            .await
            .err()
            .expect("the hand-off is refused")
    };
    assert_eq!(
        refused,
        "host 'node-a' has no SSH connection linked; team_resume with host \"local\" first or link the host with team_hosts"
    );
    let record = team.worker("rhandoff01").await.expect("the worker");
    assert!(record.claude_agent.is_none(), "nothing changed");
    assert!(record.launch_token.is_none());
    assert_eq!(record.status, WorkerStatus::Interrupted);
    assert!(record.remote.as_ref().is_some_and(|remote| remote.ssh.is_none()));
    let blocked = team.agent_handoff_blocked(&record).await;
    assert_eq!(blocked.as_deref(), Some(refused.as_str()), "escalation folds onto a model");

    // Linked, the hand-off answers the session block with the host's
    // connection and no launch token.
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);
    let handed = {
        let _guard = team.merge_lock.lock().await;
        team.hand_to_agent_locked("rhandoff01", "high", ChangeSource::Lead)
            .await
            .expect("no error")
            .expect("a hand-off")
    };
    assert!(handed.claude_agent.is_none());
    let block = handed.claude_session.as_ref().expect("the session block");
    assert_eq!(block["host"], "studio-ssh");
    let prompt = block["prompt"].as_str().expect("the prompt");
    assert!(prompt.starts_with("Mnemo worker rhandoff01 on branch "), "{prompt}");
    assert!(prompt.contains("already worked on this step in this checkout"), "{prompt}");
    let record = team.worker("rhandoff01").await.expect("the worker");
    assert_eq!(record.claude_agent.as_deref(), Some("opus"));
    assert!(record.launch_token.is_none());
    assert_eq!(
        record.remote.as_ref().and_then(|remote| remote.ssh.as_deref()),
        Some("studio-ssh")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_refusal_retry_hint_covers_both_refusals() {
    let rig = Rig::start().await;
    let team = rig.team().await;
    let scratch = tempfile::tempdir().expect("scratch");
    let mut waiting = worker(scratch.path(), "hintwait01");
    waiting.claude_agent = Some("opus".into());
    waiting.status = WorkerStatus::Working;
    team.records.lock().await.push(waiting);
    let waiting_refusal = team
        .agent_launch_refusal_for(None, false)
        .await
        .expect("the waiting worker refuses a local launch");
    assert_eq!(
        super::agent_watch::agent_refusal_retry_hint(&waiting_refusal),
        "retry with the same worker ID once the waiting worker is launched"
    );
    for index in 0..super::agent_watch::AGENT_WORKER_CAP {
        let mut running = worker(scratch.path(), &format!("hintrun{index:02}"));
        running.claude_agent = Some("opus".into());
        running.claude_agent_id = Some(format!("agent-{index}"));
        running.status = WorkerStatus::Working;
        team.records.lock().await.push(running);
    }
    // A remote start skips the waiting check: the cap refuses it.
    let cap_refusal = team
        .agent_launch_refusal_for(None, true)
        .await
        .expect("the cap refuses");
    assert_eq!(
        super::agent_watch::agent_refusal_retry_hint(&cap_refusal),
        "retry with the same worker ID when an agent worker finishes"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn handoff_after_unlink_is_refused() {
    let rig = Rig::start().await;
    let (team, _plan_id, _plans) = remote_agent_team(&rig).await;
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "studio-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);
    // The checkout still carries the connection it was placed with.
    stage_worker_on_node(&rig, &team, "unlinkho1", false, |record, _remote, _tip| {
        record.status = WorkerStatus::Interrupted;
        record.model = Some("test/scripted-average".into());
        record.tier = Some("medium".into());
        if let Some(remote) = record.remote.as_mut() {
            remote.ssh = Some("studio-ssh".into());
        }
    })
    .await;
    team.persist().await.expect("persist the remote worker");
    // The user withdraws the approval.
    let unlinked = team
        .handle_lead_host_tool("team_hosts", json!({"action": "unlink", "name": "node-a"}))
        .await;
    assert!(unlinked.success, "{}", unlinked.output);

    let refused = {
        let _guard = team.merge_lock.lock().await;
        team.hand_to_agent_locked("unlinkho1", "high", ChangeSource::Lead)
            .await
            .err()
            .expect("the hand-off is refused")
    };
    assert_eq!(
        refused,
        "host 'node-a' has no SSH connection linked; team_resume with host \"local\" first or link the host with team_hosts"
    );
    let record = team.worker("unlinkho1").await.expect("the worker");
    assert!(record.claude_agent.is_none(), "nothing changed");
    assert!(record.launch_token.is_none());
    assert_eq!(record.status, WorkerStatus::Interrupted);
    assert!(team.agent_handoff_blocked(&record).await.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn reused_dispatch_after_unlink_gives_no_session_block() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "reuseunl1").await;
    let unlinked = team
        .handle_lead_host_tool("team_hosts", json!({"action": "unlink", "name": "node-a"}))
        .await;
    assert!(unlinked.success, "{}", unlinked.output);

    let again = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&fixture.plan_id, "reuseunl1"),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(again.success, "{}", again.output);
    let answer: Value =
        serde_json::from_str(again.output.lines().next().expect("the JSON line")).expect("json");
    assert_eq!(answer["result"]["reused"], true, "{answer}");
    assert!(answer["result"].get("claude_session").is_none(), "{answer}");
    assert!(answer["result"]["claude_agent"].is_null(), "{answer}");
    let data = again.data.as_ref().expect("the answer data");
    assert!(data.get("claude_session").is_none(), "{data}");
    assert!(!again.output.contains("call start_session"), "{}", again.output);
    assert!(
        again.output.contains("host 'node-a' is no longer linked to an SSH connection; team_resume with host \"local\" moves the worker here, or link the host again"),
        "{}",
        again.output
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn relocate_local_refuses_while_another_local_agent_waits() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "relocwt01").await;
    // A local agent worker waits for its launch: the one WorktreeCreate hook
    // could not tell two waiting checkouts apart.
    let scratch = tempfile::tempdir().expect("scratch");
    let mut waiting = worker(scratch.path(), "waitlocal1");
    waiting.claude_agent = Some("opus".into());
    waiting.status = WorkerStatus::Working;
    team.records.lock().await.push(waiting);
    let expected = team
        .agent_launch_refusal_for(Some("relocwt01"), false)
        .await
        .expect("the waiting worker refuses a local launch");

    let refused = team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({"worker_id": "relocwt01", "host": "local"}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!refused.success);
    assert_eq!(refused.output, expected);
    let record = team.worker("relocwt01").await.expect("the worker");
    assert!(record.remote.is_some(), "the worker stays on its host");
    assert!(record.launch_token.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn reused_dispatch_after_relink_names_the_live_connection() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "relinkre1").await;
    // The user moves the approval from studio-ssh to another connection.
    let unlinked = team
        .handle_lead_host_tool("team_hosts", json!({"action": "unlink", "name": "node-a"}))
        .await;
    assert!(unlinked.success, "{}", unlinked.output);
    let relinked = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "office-ssh"}),
        )
        .await;
    assert!(relinked.success, "{}", relinked.output);

    let again = team
        .handle_lead_host_tool_from(
            "team_dispatch",
            remote_agent_dispatch_args(&fixture.plan_id, "relinkre1"),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(again.success, "{}", again.output);
    let answer: Value =
        serde_json::from_str(again.output.lines().next().expect("the JSON line")).expect("json");
    assert_eq!(answer["result"]["reused"], true, "{answer}");
    assert_eq!(answer["result"]["claude_session"]["host"], "office-ssh", "{answer}");
    let data = again.data.as_ref().expect("the answer data");
    assert_eq!(data["claude_session"]["host"], "office-ssh", "{data}");
    assert!(
        again.output.contains("over SSH connection 'office-ssh'"),
        "{}",
        again.output
    );
    assert!(!again.output.contains("studio-ssh"), "{}", again.output);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_releases_a_merged_remote_workers_checkout() {
    let rig = Rig::start().await;
    let team = rig.team().await;
    // The worker merged: its local worktree is gone, its `remote` record stays
    // for history and display. Its node checkout must be released so the next
    // dispatch can use that pool.
    let (remote, _tip) = stage_worker_on_node(&rig, &team, "releasem1", true, |record, _, _| {
        record.status = WorkerStatus::Merged;
        record.worktree = std::path::PathBuf::new();
    })
    .await;
    team.persist().await.expect("persist the merged remote worker");

    team.reconcile_hosts().await;

    let listed: mnemo::remote::repo::CheckoutListAnswer = serde_json::from_value(
        rig.call_node(
            &remote,
            mnemo::remote::repo::CHECKOUT_LIST,
            json!(mnemo::remote::repo::CheckoutList {
                project: remote.project.clone(),
            }),
            std::time::Duration::from_secs(30),
        )
        .await
        .expect("the node lists its checkouts"),
    )
    .expect("checkout.list is JSON");
    let info = listed
        .checkouts
        .into_iter()
        .find(|info| info.checkout == remote.checkout)
        .expect("the released checkout is still listed");
    assert!(
        info.branch.is_none(),
        "the merged worker's checkout is detached: {info:?}"
    );
    let record = team.worker("releasem1").await.expect("the worker");
    assert_eq!(record.status, WorkerStatus::Merged);
    assert!(
        record.remote.is_some(),
        "the remote record stays for history and display"
    );
}

/// A reconcile pass that read the records before a dispatch prepared its node
/// checkout, and listed the node after the dispatch stored the record and
/// dropped its reservation, must not take the fresh checkout for an orphan:
/// the live worker keeps its branch, and a later bundle of it succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_remote_workers_branch_survives_reconcile_and_releases() {
    let rig = Rig::start().await;
    let team = rig.team().await;
    let node_id = remote_node_id(&team);
    let host = team.remote.host("node-a").expect("the paired host");

    // The dispatch's record exists before its node checkout, as in a real
    // dispatch: a live shadow worktree, no `remote` yet.
    let id = "livebr01";
    let branch = format!("wt/agent-{id}");
    let root = team.workspace_root.clone();
    let base = super::remote::git_value(&root, &["rev-parse", "HEAD"])
        .await
        .expect("base commit");
    let shadow = root.join(".worktrees").join(format!("agent-{id}"));
    run_git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            shadow.to_str().expect("utf-8 path"),
            "-b",
            &branch,
            &base,
        ],
    );
    let mut record = worker(&root, id);
    record.branch = branch.clone();
    record.worktree = shadow;
    record.base_commit = Some(base.clone());
    record.status = WorkerStatus::Working;
    team.records.lock().await.push(record.clone());

    // Hold one reconcile pass just before it lists the node's checkouts.
    let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
    let (proceed_tx, proceed_rx) = tokio::sync::oneshot::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel::<()>();
    team.remote
        .set_reconcile_gate(super::remote::ReconcileGate {
            reached: reached_tx,
            proceed: proceed_rx,
            finished: finished_tx,
        });
    let pass = {
        let team = team.clone();
        tokio::spawn(async move { team.reconcile_hosts().await })
    };
    reached_rx.await.expect("a reconcile pass reaches the checkout list");

    // The dispatch prepares the node checkout, stores the record, drops the
    // reservation, and the worker commits on the node.
    let choice = super::placement::NodeChoice {
        node_id: node_id.clone(),
        name: host.name.clone(),
        os: host.os.clone(),
        pinned: true,
        ssh: None,
    };
    team.prepare_remote_checkout(&mut record, &choice, &base, false, None)
        .await
        .expect("prepare the node checkout");
    assert!(!team.remote.is_reserved(&node_id, &branch));
    let remote = record.remote.clone().expect("the record names its checkout");
    let node_checkout = std::path::PathBuf::from(&remote.path);
    std::fs::write(node_checkout.join("work.txt"), "remote work\n").expect("write");
    for args in [
        &["config", "user.name", "Mnemo2 Test"][..],
        &["config", "user.email", "mnemo2@example.invalid"][..],
        &["add", "-A"][..],
        &["commit", "-q", "-m", "remote work"][..],
    ] {
        run_git(&node_checkout, args);
    }
    let tip = super::remote::git_value(&node_checkout, &["rev-parse", "HEAD"])
        .await
        .expect("the node tip");

    // The held pass lists the node and finishes.
    proceed_tx.send(()).expect("the held pass waits");
    let _ = finished_rx.await;
    pass.await.expect("the reconcile pass");

    let listed: mnemo::remote::repo::CheckoutListAnswer = serde_json::from_value(
        rig.call_node(
            &remote,
            mnemo::remote::repo::CHECKOUT_LIST,
            json!(mnemo::remote::repo::CheckoutList {
                project: remote.project.clone(),
            }),
            std::time::Duration::from_secs(30),
        )
        .await
        .expect("the node lists its checkouts"),
    )
    .expect("checkout.list is JSON");
    let info = listed
        .checkouts
        .into_iter()
        .find(|info| info.checkout == remote.checkout)
        .expect("the worker's checkout is listed");
    assert_eq!(
        info.branch.as_deref(),
        Some(branch.as_str()),
        "the live worker's checkout keeps its branch: {info:?}"
    );
    assert_eq!(info.tip, tip, "the worker's commit stays on its branch");
    let synced = team
        .sync_remote(id)
        .await
        .expect("the hub bundles the live worker's branch from the node");
    assert_eq!(synced.tip, tip);
}

/// A pair answer with the fields that change on every call removed.
fn without_pairing_noise(mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.remove("code");
        object.remove("expires_in_s");
        object.remove("commands");
    }
    value
}

#[tokio::test(flavor = "multi_thread")]
async fn hosts_action_matches_the_team_hosts_tool_output() {
    let rig = Rig::start().await;
    let (team, _plan_id, _plans) = remote_agent_team(&rig).await;

    let tool = team
        .handle_lead_host_tool("team_hosts", json!({"action": "list"}))
        .await;
    assert!(tool.success, "{}", tool.output);
    let tool: Value = serde_json::from_str(&tool.output).expect("list JSON");
    let action = team
        .hosts_action("list", None, None)
        .await
        .expect("the list action");
    // The catalog finishes syncing between the two calls, so it may differ.
    let steady = |mut value: Value| {
        if let Some(hosts) = value["hosts"].as_array_mut() {
            for host in hosts {
                host["catalog_ready"] = Value::Null;
            }
        }
        value
    };
    assert_eq!(steady(tool), steady(action.clone()));
    assert_eq!(action["action"], "team_hosts");
    assert_eq!(action["hosts"][0]["name"], "node-a");

    let tool = team
        .handle_lead_host_tool("team_hosts", json!({"action": "pair", "name": "studio"}))
        .await;
    assert!(tool.success, "{}", tool.output);
    let tool: Value = serde_json::from_str(&tool.output).expect("pair JSON");
    let action = team
        .hosts_action("pair", Some("studio"), None)
        .await
        .expect("the pair action");
    assert_eq!(
        without_pairing_noise(tool.clone()),
        without_pairing_noise(action.clone())
    );
    assert!(action["code"].as_str().is_some_and(|code| !code.is_empty()));
    assert!(action["expires_in_s"].as_u64().is_some());
    assert_eq!(action["commands"].as_array().map(Vec::len), Some(2));
    assert_eq!(tool["hub"], action["hub"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn hosts_action_link_unlink_round_trip() {
    let rig = Rig::start().await;
    let (team, _plan_id, _plans) = remote_agent_team(&rig).await;

    let linked = team
        .hosts_action("link", Some("node-a"), Some("studio-ssh"))
        .await
        .expect("link");
    assert_eq!(linked["linked"]["ssh"], "studio-ssh");
    let listed = team.hosts_action("list", None, None).await.expect("list");
    assert_eq!(listed["hosts"][0]["ssh"], "studio-ssh");

    let unlinked = team
        .hosts_action("unlink", Some("node-a"), None)
        .await
        .expect("unlink");
    assert_eq!(unlinked["unlinked"]["name"], "node-a");
    assert_eq!(unlinked["unlinked"]["ssh"], Value::Null);
    let listed = team.hosts_action("list", None, None).await.expect("list");
    assert_eq!(listed["hosts"][0]["ssh"], Value::Null);

    // A bad ssh gives the tool's own error text.
    let tool = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "  "}),
        )
        .await;
    assert!(!tool.success);
    let error = team
        .hosts_action("link", Some("node-a"), Some("  "))
        .await
        .expect_err("a blank ssh is refused");
    assert_eq!(error, tool.output);
}

#[tokio::test(flavor = "multi_thread")]
async fn hosts_action_unknown_action_errors() {
    let rig = Rig::start().await;
    let (team, _plan_id, _plans) = remote_agent_team(&rig).await;
    let error = team
        .hosts_action("explode", None, None)
        .await
        .expect_err("an unknown action");
    assert_eq!(
        error,
        "team_hosts requires 'action' to be list, pair, revoke, link, or unlink"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn continue_after_relink_names_the_live_connection() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    let placed = dispatch_remote_session(&fixture, "rrelink01").await;
    assert_eq!(
        placed.remote.as_ref().and_then(|remote| remote.ssh.as_deref()),
        Some("studio-ssh"),
        "the record stores the connection its host was placed with"
    );
    // The user withdraws the approval from studio-ssh and gives it to another
    // connection: the continue answer must name the live one.
    let unlinked = team
        .handle_lead_host_tool("team_hosts", json!({"action": "unlink", "name": "node-a"}))
        .await;
    assert!(unlinked.success, "{}", unlinked.output);
    let linked = team
        .handle_lead_host_tool(
            "team_hosts",
            json!({"action": "link", "name": "node-a", "ssh": "office-ssh"}),
        )
        .await;
    assert!(linked.success, "{}", linked.output);

    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "rrelink01", "text": "Also cover the edge case."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let result: Value =
        serde_json::from_str(answer.output.lines().next().expect("the JSON line")).expect("json");
    assert_eq!(
        result["result"]["continue_session"]["host"], "office-ssh",
        "{result}"
    );
    let data = answer.data.as_ref().expect("the answer data");
    assert_eq!(data["continue_session"]["host"], "office-ssh", "{data}");
    assert!(!answer.output.contains("studio-ssh"), "{}", answer.output);
    assert!(
        !data.to_string().contains("studio-ssh"),
        "the answer never names the withdrawn connection: {data}"
    );

    // Only the answer changed: the stored record still names the connection
    // the worker was placed with.
    let stored = team.worker("rrelink01").await.expect("the worker");
    assert_eq!(
        stored.remote.as_ref().and_then(|remote| remote.ssh.as_deref()),
        Some("studio-ssh")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn continue_after_unlink_explains_the_missing_link() {
    let fixture = remote_session_rig().await;
    let team = &fixture.team;
    dispatch_remote_session(&fixture, "runlinkc1").await;
    let unlinked = team
        .handle_lead_host_tool("team_hosts", json!({"action": "unlink", "name": "node-a"}))
        .await;
    assert!(unlinked.success, "{}", unlinked.output);

    let answer = team
        .handle_lead_host_tool_from(
            "team_message",
            json!({"worker_id": "runlinkc1", "text": "Also cover the edge case."}),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let result: Value =
        serde_json::from_str(answer.output.lines().next().expect("the JSON line")).expect("json");
    assert!(
        result["result"]["continue_session"]["host"].is_null(),
        "{result}"
    );
    let data = answer.data.as_ref().expect("the answer data");
    assert!(data["continue_session"]["host"].is_null(), "{data}");
    assert_eq!(data["continue_session"]["session"], "mnemo-runlinkc1", "{data}");
    let explanation = super::control::unlinked_session_text("node-a");
    assert!(answer.output.contains(&explanation), "{}", answer.output);

    // The stored record keeps the connection its host was placed with.
    let stored = team.worker("runlinkc1").await.expect("the worker");
    assert_eq!(
        stored.remote.as_ref().and_then(|remote| remote.ssh.as_deref()),
        Some("studio-ssh")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn merged_remote_worker_has_no_offline_mark() {
    let rig = Rig::start().await;
    let team = rig.team().await;
    // The node link went down while the worker ran: its record carries the
    // away mark the host monitor set.
    stage_worker_on_node(&rig, &team, "mergedrm01", true, |record, remote, tip| {
        record.status = WorkerStatus::InReview;
        record.checks = vec![WorkerCheck {
            name: "cargo test --workspace".into(),
            status: "passed".into(),
            detail: None,
            tip: tip.to_string(),
        }];
        record.review = Some(ReviewRecord {
            summary: "reviewed".into(),
            tip: tip.to_string(),
            reviewed_at_ms: 1,
            evidence: Some(evidence()),
            lane: None,
        });
        assert!(remote.offline_since_ms.is_none());
        if let Some(remote) = record.remote.as_mut() {
            remote.offline_since_ms = Some(phase3::now_ms() as u64 - 30_000);
        }
    })
    .await;
    team.persist().await.expect("persist the remote worker");
    let staged = team.worker("mergedrm01").await.expect("the staged worker");
    assert!(
        staged
            .remote
            .as_ref()
            .and_then(|remote| remote.offline_since_ms)
            .is_some(),
        "the away mark is stored before the merge"
    );

    let merged = team.merge("mergedrm01").await.expect("merge the remote worker");
    assert_eq!(merged.status, WorkerStatus::Merged);
    let remote = merged
        .remote
        .expect("the remote record stays for history and display");
    assert_eq!(
        remote.offline_since_ms, None,
        "a merged worker's host is not away any more"
    );
    let stored = team.worker("mergedrm01").await.expect("the merged worker");
    assert_eq!(
        stored.remote.and_then(|remote| remote.offline_since_ms),
        None
    );
}

#[tokio::test]
async fn team_status_hides_host_offline_for_finished_workers() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    let mut finished = reviewed_worker(root.path(), "00000001000000000001");
    finished.status = WorkerStatus::Completed;
    let mut active = reviewed_worker(root.path(), "00000001000000000002");
    active.status = WorkerStatus::Working;
    let mut interrupted = reviewed_worker(root.path(), "00000001000000000003");
    interrupted.status = WorkerStatus::Interrupted;
    for worker in [&mut finished, &mut active, &mut interrupted] {
        worker.remote = Some(super::record::RemoteCheckout {
            node_id: "a".repeat(32),
            node_name: "mac-mini".to_string(),
            os: "macos".to_string(),
            project: "0123456789ab".to_string(),
            checkout: "pool-1".to_string(),
            path: "/Users/mini/mnemo/checkouts/pool-1".to_string(),
            synced_tip: None,
            offline_since_ms: None,
            ssh: None,
        });
    }
    let team = open_test_team(
        root.path(),
        state.path(),
        vec![finished, active, interrupted],
    )
    .await;
    // The host monitor marked the host away while the workers ran: one has
    // finished, one was working, one had its turn interrupted.
    for id in [
        "00000001000000000001",
        "00000001000000000002",
        "00000001000000000003",
    ] {
        team.update_worker(id, |worker| {
            if let Some(remote) = worker.remote.as_mut() {
                remote.offline_since_ms = Some(phase3::now_ms() as u64 - 30_000);
            }
        })
        .await;
    }

    let answer = team_status_answer(&team, json!({})).await;
    let entries = answer["result"].as_array().expect("a worker array");
    let by_id = |id: &str| {
        entries
            .iter()
            .find(|entry| entry["id"] == id)
            .unwrap_or_else(|| panic!("{id} listed: {answer}"))
    };
    assert_eq!(by_id("00000001000000000001")["host"], "mac-mini");
    assert!(
        by_id("00000001000000000001").get("host_offline_s").is_none(),
        "a finished worker's host is not reported away: {answer}"
    );
    for id in ["00000001000000000002", "00000001000000000003"] {
        let entry = by_id(id);
        assert_eq!(entry["host"], "mac-mini", "{answer}");
        let offline = entry["host_offline_s"]
            .as_u64()
            .unwrap_or_else(|| panic!("an unfinished worker's host is away: {answer}"));
        assert!(offline >= 30, "the mark I set has aged: {answer}");
    }
    // An interrupted worker keeps the away state: it decides whether the turn
    // can be resumed on that host.
    assert_eq!(
        by_id("00000001000000000003")["status"], "interrupted",
        "{answer}"
    );
    team.shutdown().await;
}

// ---------------------------------------------------------------------------
// Audits on Claude Code agent tiers (plan c0387e12): an audit on a tier that
// runs as a Claude Code agent while Claude Code leads is a read-only agent.
// ---------------------------------------------------------------------------

/// An idle implementation worker on the fixture's board plan, with a live
/// checkout, ready to be audited.
async fn audit_target_in(fixture: &RoutingFixture, id: &str) -> WorkerRecord {
    let mut target = worker(fixture._root.path(), id);
    target.plan_id = Some(fixture.plan_id.clone());
    target.plan_step = Some(0);
    target.report = Some("IMPLEMENTER SUMMARY: everything is perfect".to_string());
    provision_agent_worktree(
        fixture._root.path().to_path_buf(),
        target.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the audit target");
    fixture.team.records.lock().await.push(target.clone());
    target
}

#[tokio::test]
async fn a_high_tier_audit_runs_as_a_claude_agent_when_claude_code_leads() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let target = audit_target_in(&fixture, "tgtone0001").await;

    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({
                "worker_id": target.id,
                "reviewer_id": "agentaudit01",
                "brief": "Audit the step independently.",
            }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let answer_json: Value =
        serde_json::from_str(answer.output.lines().next().expect("the answer's JSON line"))
            .expect("the audit answer JSON");
    let block = &answer_json["result"]["claude_agent"];
    assert_eq!(block["model"], json!("opus"), "{answer_json}");
    assert_eq!(block["subagent_type"], json!(super::record::AUDIT_SUBAGENT_TYPE), "{answer_json}");
    let prompt = block["prompt"].as_str().expect("the audit prompt");
    assert!(prompt.starts_with("Mnemo launch token: mnemo-launch-"), "{prompt}");
    assert!(prompt.contains("# Independent read-only audit"), "{prompt}");
    assert!(prompt.contains("Audit the step independently."), "{prompt}");
    assert!(!prompt.contains("IMPLEMENTER SUMMARY"), "never the worker's summary: {prompt}");
    assert!(!prompt.contains("commit your work"), "an audit commits nothing: {prompt}");
    // The agent gate tells the audit's launch apart, without spending it.
    let owner = Some(("agentaudit01".to_string(), true));
    assert_eq!(fixture.team.launch_token_owner(prompt).await, owner);
    assert_eq!(fixture.team.launch_token_owner(prompt).await, owner);
    assert_eq!(fixture.team.launch_token_owner("no token").await, None);
    let checkout = fixture.team.worker("agentaudit01").await.expect("audit").worktree;
    assert!(prompt.contains(&checkout.display().to_string()), "the prompt names the checkout: {prompt}");
    assert!(fixture.team.is_audit_worker("agentaudit01").await);
    assert!(!fixture.team.is_audit_worker(&target.id).await);

    let audit = fixture.team.worker("agentaudit01").await.expect("the audit record");
    assert_eq!(audit.kind, "audit");
    assert_eq!(audit.claude_agent.as_deref(), Some("opus"));
    assert_eq!(audit.tier.as_deref(), Some("high"));
    assert_eq!(audit.status, WorkerStatus::Working);
    assert!(audit.launch_token.is_some());
    assert!(
        fixture.team.live.lock().await.get("agentaudit01").is_none(),
        "a Claude audit has no Mnemo session"
    );
    let target = fixture.team.worker(&target.id).await.expect("the target");
    assert_eq!(target.audits, 1, "the audit still counts on its target");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_mnemo_led_audit_keeps_the_tier_model() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    let target = audit_target_in(&fixture, "tgttwo0002").await;

    // Mnemo2's own lead leads: the high tier runs on its Mnemo model.
    let answer = fixture
        .team
        .handle_lead_host_tool(
            "team_audit_dispatch",
            json!({ "worker_id": target.id, "reviewer_id": "mnemoledau01" }),
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let data = answer.data.as_ref().expect("the answer data");
    assert!(data["claude_agent"].is_null(), "{data}");
    let audit = fixture.team.worker("mnemoledau01").await.expect("the audit record");
    assert!(audit.claude_agent.is_none());
    assert_eq!(audit.model.as_deref(), Some("test/scripted-difficult"));
    assert_eq!(audit.tier.as_deref(), Some("high"));

    // Claude Code leads, but an explicit Mnemo model keeps the audit on it.
    let target = audit_target_in(&fixture, "tgtthree003").await;
    assert!(fixture.team.attach_external_lead());
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({
                "worker_id": target.id,
                "reviewer_id": "explicitau02",
                "model": "test/scripted-difficult",
            }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let data = answer.data.as_ref().expect("the answer data");
    assert!(data["claude_agent"].is_null(), "{data}");
    let audit = fixture.team.worker("explicitau02").await.expect("the audit record");
    assert!(audit.claude_agent.is_none());
    assert_eq!(audit.model.as_deref(), Some("test/scripted-difficult"));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_dirty_claude_audit_checkout_fails_the_audit() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let target = audit_target_in(&fixture, "tgtfour0004").await;
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({ "worker_id": target.id, "reviewer_id": "dirtyaudit01" }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let audit = fixture.team.worker("dirtyaudit01").await.expect("the audit record");
    assert!(audit.claude_agent.is_some(), "{audit:?}");

    // The agent wrote into its read-only checkout.
    std::fs::write(audit.worktree.join("sneaky.txt"), "written by the audit").expect("write");
    let finished = fixture
        .team
        .agent_done("dirtyaudit01", "No findings.".into(), false)
        .await
        .expect("the run closes");
    assert_eq!(finished.status, WorkerStatus::Failed, "{finished:?}");
    let report = finished.report.clone().unwrap_or_default();
    assert!(report.starts_with("Audit failed:"), "{report}");
    assert!(report.contains("sneaky.txt"), "{report}");
    assert!(audit_finished(&finished), "a failed agent audit has ended for good");

    // A failed audit can never be linked as the independent review.
    let records = fixture.team.records.lock().await.clone();
    let evidence = ReviewEvidence {
        independent_reviewer_id: Some("dirtyaudit01".into()),
        audit_adjudication: Some("Read the audit.".into()),
        ..evidence()
    };
    let tip = finished.audit_tip.clone().expect("the audited tip");
    let refused = super::audit::validate_audit_linkage(&records, &evidence, &target.id, &tip)
        .expect_err("a failed audit is not linked");
    assert!(refused.contains("can never be linked"), "{refused}");

    // Its pool checkout goes back, the audit's writes discarded; the reason
    // stays on the record.
    let pool = finished.worktree.clone();
    assert!(mnemo::app::worktrees::is_pool_checkout(&pool), "{}", pool.display());
    fixture.team.release_idle_checkouts().await;
    let released = fixture.team.worker("dirtyaudit01").await.expect("the audit record");
    assert!(released.worktree.as_os_str().is_empty(), "{released:?}");
    assert!(!pool.join("sneaky.txt").exists(), "the audit's writes are discarded");
    assert!(released.audit_violation.is_some(), "the reason stays: {released:?}");
    assert_eq!(released.report, finished.report);

    // A clean checkout at the audited tip finishes as usual.
    let target = audit_target_in(&fixture, "tgtfive0005").await;
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({ "worker_id": target.id, "reviewer_id": "cleanaudit01" }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let clean = fixture
        .team
        .agent_done("cleanaudit01", "No findings.".into(), false)
        .await
        .expect("the clean run closes");
    assert_eq!(clean.status, WorkerStatus::Completed, "{clean:?}");
    assert_eq!(clean.report.as_deref(), Some("No findings."));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn an_unreported_audit_resumed_onto_an_agent_tier_gets_the_audit_agent_block() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    let target = audit_target_in(&fixture, "tgtsix0006").await;
    // Dispatched while Mnemo2's own lead led: a Mnemo audit.
    let (audit, _) = fixture
        .team
        .audit_dispatch(&target.id, "resumeaudit1", None, None, None)
        .await
        .expect("the Mnemo audit");
    assert!(audit.claude_agent.is_none());
    fixture.team.stop(&audit.id).await.expect("stop the audit");

    assert!(fixture.team.attach_external_lead());
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_resume",
            json!({ "worker_id": audit.id, "tier": "high" }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let data = answer.data.as_ref().expect("the answer data");
    let block = &data["claude_agent"];
    assert_eq!(block["subagent_type"], json!(super::record::AUDIT_SUBAGENT_TYPE), "{data}");
    assert_eq!(block["model"], json!("opus"), "{data}");
    let prompt = block["prompt"].as_str().expect("the audit prompt");
    assert!(prompt.starts_with("Mnemo launch token: mnemo-launch-"), "{prompt}");
    assert!(prompt.contains("# Independent read-only audit"), "{prompt}");
    assert!(!prompt.contains("already worked on this step"), "{prompt}");
    let resumed = fixture.team.worker(&audit.id).await.expect("the audit");
    assert_eq!(resumed.claude_agent.as_deref(), Some("opus"));
    assert_eq!(resumed.status, WorkerStatus::Working);
    assert!(fixture.rows().is_empty(), "audit switches are not training labels");
    fixture.team.shutdown().await;
}

/// A Claude Code audit dispatched from the external lead on the fixture's
/// agent tier, for a fresh target `target_id`.
async fn claude_audit_in(fixture: &RoutingFixture, target_id: &str, audit_id: &str) -> WorkerRecord {
    let target = audit_target_in(fixture, target_id).await;
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({ "worker_id": target.id, "reviewer_id": audit_id }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let audit = fixture.team.worker(audit_id).await.expect("the audit record");
    assert!(audit.claude_agent.is_some(), "{audit:?}");
    audit
}

#[tokio::test]
async fn a_failed_audit_is_not_reused_by_its_reviewer_id() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let audit = claude_audit_in(&fixture, "reusetgt010", "reuseaudit10").await;
    std::fs::write(audit.worktree.join("sneaky.txt"), "written by the audit").expect("write");
    let failed = fixture
        .team
        .agent_done(&audit.id, "No findings.".into(), false)
        .await
        .expect("the run closes");
    assert_eq!(failed.status, WorkerStatus::Failed, "{failed:?}");
    let refusal =
        "Audit reuseaudit10 ended without a usable report; dispatch a fresh audit with a new reviewer_id.";

    // The same reviewer_id for the same target and tip: refused, not
    // restarted or handed back.
    let target = failed.audit_target.clone().expect("the target");
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({ "worker_id": target, "reviewer_id": audit.id }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!answer.success, "{}", answer.output);
    assert!(answer.output.contains(refusal), "{}", answer.output);
    let after = fixture.team.worker(&audit.id).await.expect("the audit");
    assert_eq!(after.status, WorkerStatus::Failed, "{after:?}");

    // Resume, compact, message and model change say the same.
    let error = fixture.team.resume(&audit.id).await.expect_err("resume refuses it");
    assert_eq!(error, refusal);
    let error = fixture.team.compact(&audit.id).await.expect_err("compact refuses it");
    assert_eq!(error, refusal);
    let error = fixture
        .team
        .message(&audit.id, "Look again.".into(), MessageSender::ExternalLead)
        .await
        .expect_err("team_message refuses it");
    assert_eq!(error, refusal);
    let error = fixture
        .team
        .change_model(&audit.id, Some("test/scripted-average".into()), None, ChangeSource::User)
        .await
        .expect_err("a model change refuses it");
    assert_eq!(error, refusal);
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_failed_claude_audit_with_a_clean_checkout_is_not_reused() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let audit = claude_audit_in(&fixture, "gaveuptgt12", "gaveupaud12").await;
    let failed = fixture
        .team
        .agent_done(&audit.id, "The agent gave up.".into(), true)
        .await
        .expect("the failed run closes");
    assert_eq!(failed.status, WorkerStatus::Failed, "{failed:?}");
    assert!(failed.audit_violation.is_none(), "a clean checkout: {failed:?}");
    assert!(!failed.report_delivered, "{failed:?}");

    let target = failed.audit_target.clone().expect("the target");
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({ "worker_id": target, "reviewer_id": audit.id }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(!answer.success, "{}", answer.output);
    assert!(
        answer.output.contains(
            "Audit gaveupaud12 ended without a usable report; dispatch a fresh audit with a new reviewer_id."
        ),
        "{}",
        answer.output
    );
    let after = fixture.team.worker(&audit.id).await.expect("the audit");
    assert_eq!(after.status, WorkerStatus::Failed, "{after:?}");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_delivered_audit_retry_returns_the_existing_record() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let audit = claude_audit_in(&fixture, "retrytgt011", "retryaudit11").await;
    let delivered = fixture
        .team
        .agent_done(&audit.id, "No findings.".into(), false)
        .await
        .expect("the clean run closes");
    assert_eq!(delivered.status, WorkerStatus::Completed, "{delivered:?}");

    // A timed-out dispatch retried with the same reviewer_id for the same
    // target and tip: an idempotent reuse of the delivered audit.
    let target = delivered.audit_target.clone().expect("the target");
    let answer = fixture
        .team
        .handle_lead_host_tool_from(
            "team_audit_dispatch",
            json!({ "worker_id": target, "reviewer_id": audit.id }),
            MessageSender::ExternalLead,
        )
        .await;
    assert!(answer.success, "{}", answer.output);
    let receipt: Value =
        serde_json::from_str(answer.output.lines().next().expect("the answer's JSON line"))
            .expect("the receipt JSON");
    assert_eq!(receipt.pointer("/result/reused"), Some(&json!(true)), "{receipt}");
    let after = fixture.team.worker(&audit.id).await.expect("the audit");
    assert_eq!(after.status, WorkerStatus::Completed);
    assert_eq!(after.report.as_deref(), Some("No findings."));
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_failed_claude_audit_stays_unlinkable_after_team_stop() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let audit = claude_audit_in(&fixture, "stopone0007", "stopaudit07").await;
    std::fs::write(audit.worktree.join("sneaky.txt"), "written by the audit").expect("write");
    let failed = fixture
        .team
        .agent_done(&audit.id, "No findings.".into(), false)
        .await
        .expect("the run closes");
    assert_eq!(failed.status, WorkerStatus::Failed);
    // The failed notice's own advice used to be: team_stop it.
    fixture.team.stop(&audit.id).await.expect("stop the failed audit");
    let stopped = fixture.team.worker(&audit.id).await.expect("the audit");
    assert_eq!(stopped.status, WorkerStatus::Stopped);

    let records = fixture.team.records.lock().await.clone();
    let linked = ReviewEvidence {
        independent_reviewer_id: Some(audit.id.clone()),
        audit_adjudication: Some("Read the audit.".into()),
        ..evidence()
    };
    let tip = stopped.audit_tip.clone().expect("the audited tip");
    let target = stopped.audit_target.clone().expect("the target");
    super::audit::validate_audit_linkage(&records, &linked, &target, &tip)
        .expect_err("a failed audit is never linked, stopped or not");

    // A clean, completed audit that is stopped afterwards is still linkable.
    let clean = claude_audit_in(&fixture, "stoptwo0008", "cleanstop08").await;
    fixture
        .team
        .agent_done(&clean.id, "No findings.".into(), false)
        .await
        .expect("the clean run closes");
    fixture.team.stop(&clean.id).await.expect("stop the used audit");
    let records = fixture.team.records.lock().await.clone();
    let linked = ReviewEvidence {
        independent_reviewer_id: Some(clean.id.clone()),
        ..linked
    };
    super::audit::validate_audit_linkage(
        &records,
        &linked,
        clean.audit_target.as_deref().expect("target"),
        clean.audit_tip.as_deref().expect("tip"),
    )
    .expect("a clean audit stays linkable after its stop");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_dirty_claude_audit_fails_when_mnemo_finishes_it() {
    let fixture = agent_fixture(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    let audit = claude_audit_in(&fixture, "autotgt0009", "autoaudit09").await;
    fixture
        .team
        .update_worker(&audit.id, |worker| worker.claude_agent_id = Some("a9b8c7".into()))
        .await;
    std::fs::write(audit.worktree.join("sneaky.txt"), "written by the audit").expect("write");
    fixture.team.drain_external_notices();
    let run = super::agent_watch::FinishedRun {
        worker_id: audit.id.clone(),
        agent_id: "a9b8c7".into(),
        turns: 0,
        transcript: None,
        report: Some("No findings.".into()),
    };
    assert!(fixture.team.auto_finish_agent(&run).await.expect("no error"));
    let failed = fixture.team.worker(&audit.id).await.expect("the audit");
    assert_eq!(failed.status, WorkerStatus::Failed, "{failed:?}");
    let report = failed.report.clone().unwrap_or_default();
    assert!(report.starts_with("Audit failed:"), "{report}");
    let notices = fixture.team.drain_external_notices().join("\n");
    assert!(notices.contains("team_audit_dispatch"), "{notices}");
    assert!(notices.contains("new reviewer_id"), "{notices}");

    // A later team_agent_done from the lead never replaces the failure's
    // reason, whether it is refused or accepted.
    let _ = fixture
        .team
        .agent_done(&audit.id, "All good, no findings.".into(), false)
        .await;
    let after = fixture.team.worker(&audit.id).await.expect("the audit");
    let report = after.report.clone().unwrap_or_default();
    assert!(report.starts_with("Audit failed:"), "{report}");
    assert_eq!(after.status, WorkerStatus::Failed);
    fixture.team.shutdown().await;
}

/// A team with one pool worker whose single commit writes `files`, and a
/// `.coding/checks.toml` whose only command is a program that does not exist: a
/// run of it fails, a skip never runs it.
async fn docs_skip_fixture(
    id: &str,
    files: &[(&str, &str)],
) -> (tempfile::TempDir, tempfile::TempDir, Arc<TeamRuntime>, String) {
    paths_skip_fixture(id, "commands = [\"mnemo-no-such-tool --version\"]\n", files).await
}

/// [`docs_skip_fixture`] with the given `.coding/checks.toml`.
async fn paths_skip_fixture(
    id: &str,
    checks_toml: &str,
    files: &[(&str, &str)],
) -> (tempfile::TempDir, tempfile::TempDir, Arc<TeamRuntime>, String) {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(root.path());
    std::fs::create_dir_all(root.path().join(".coding")).expect("coding dir");
    std::fs::write(root.path().join(".coding/checks.toml"), checks_toml).expect("checks.toml");
    let team = Arc::new(open_test_team(root.path(), state.path(), Vec::new()).await);
    let worker = provision_pool_worker(&team, id).await;
    if !files.is_empty() {
        for (rel, contents) in files {
            let path = worker.worktree.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("change parent");
            }
            std::fs::write(&path, contents).expect("worker change");
            run_git(&worker.worktree, &["add", rel]);
        }
        run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    }
    team.update_worker(&worker.id, |current| {
        current.status = WorkerStatus::Completed;
    })
    .await;
    (root, state, team, worker.id)
}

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
    let tip = phase3::tip(&record.worktree).await.expect("worker tip");
    (notice, record.checks, tip)
}

/// A worker whose diff changes Markdown files only records every command as
/// passed without running it: the command here would fail if it ran.
#[tokio::test]
async fn a_docs_only_worker_records_skipped_checks_without_running_them() {
    let (_root, _state, team, id) = docs_skip_fixture(
        "docsSkip01",
        &[("README.md", "changed\n"), ("docs/NOTES.MD", "new\n")],
    )
    .await;
    let (notice, checks, tip) = run_worker_checks_for_test(&team, &id).await;
    assert_eq!(checks.len(), 1, "{checks:?}");
    assert_eq!(checks[0].name, "mnemo-no-such-tool --version");
    assert_eq!(checks[0].status, "passed", "{checks:?}");
    assert_eq!(
        checks[0].detail.as_deref(),
        Some("skipped: documentation-only change (no code changed)")
    );
    assert_eq!(checks[0].tip, tip, "recorded at the worker tip");
    assert!(notice.contains("SKIPPED"), "{notice}");
    assert!(notice.contains("documentation-only"), "{notice}");
    assert!(notice.contains("1 passed, 0 failed"), "{notice}");
    team.shutdown().await;
}

/// One code file among Markdown changes runs every command.
#[tokio::test]
async fn a_worker_with_one_code_file_runs_every_check() {
    let (_root, _state, team, id) = docs_skip_fixture(
        "docsSkip02",
        &[("README.md", "changed\n"), ("src/lib.rs", "fn a() {}\n")],
    )
    .await;
    let (notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    assert_eq!(checks.len(), 1, "{checks:?}");
    assert_eq!(checks[0].status, "failed", "the command really ran: {checks:?}");
    assert!(
        !checks[0].detail.as_deref().unwrap_or("").contains("skipped"),
        "{checks:?}"
    );
    assert!(!notice.contains("SKIPPED"), "{notice}");
    team.shutdown().await;
}

const CARGO_CMD: &str = "mnemo-no-such-cargo --version";
const NPM_CMD: &str = "mnemo-no-such-npm --version";
const SKIPPED_NO_PATH_DETAIL: &str = "skipped: no changed file matches its paths";

/// A `.coding/checks.toml` with a cargo-like and an npm-like command (neither
/// program exists, so a run fails and a skip is visible), each with its paths.
fn two_command_checks() -> String {
    format!(
        "commands = [\"{CARGO_CMD}\", \"{NPM_CMD}\"]\n[paths]\n\"{CARGO_CMD}\" = [\"src/**\", \"Cargo.toml\"]\n\"{NPM_CMD}\" = [\"mnemo2/**\", \"package.json\"]\n"
    )
}

fn check_named<'a>(checks: &'a [WorkerCheck], name: &str) -> &'a WorkerCheck {
    checks.iter().find(|check| check.name == name).expect("the check")
}

/// A change under mnemo2/ only skips the cargo command and still runs npm.
#[tokio::test]
async fn a_frontend_only_change_skips_the_cargo_commands() {
    let (_root, _state, team, id) = paths_skip_fixture(
        "pathSkip01",
        &two_command_checks(),
        &[("mnemo2/src/app.ts", "export {};\n")],
    )
    .await;
    let (notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    assert_eq!(checks.len(), 2, "{checks:?}");
    let cargo = check_named(&checks, CARGO_CMD);
    assert_eq!(cargo.status, "passed", "{checks:?}");
    assert_eq!(cargo.detail.as_deref(), Some(SKIPPED_NO_PATH_DETAIL));
    let npm = check_named(&checks, NPM_CMD);
    assert_eq!(npm.status, "failed", "the npm command really ran: {checks:?}");
    assert!(notice.contains("SKIPPED"), "{notice}");
    assert!(notice.contains(&format!("{CARGO_CMD}: {SKIPPED_NO_PATH_DETAIL}")), "{notice}");
    team.shutdown().await;
}

/// A change under src/ only skips the npm command and still runs cargo.
#[tokio::test]
async fn a_rust_only_change_skips_the_npm_commands() {
    let (_root, _state, team, id) = paths_skip_fixture(
        "pathSkip02",
        &two_command_checks(),
        &[("src/lib.rs", "fn a() {}\n")],
    )
    .await;
    let (_notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    let npm = check_named(&checks, NPM_CMD);
    assert_eq!(npm.status, "passed", "{checks:?}");
    assert_eq!(npm.detail.as_deref(), Some(SKIPPED_NO_PATH_DETAIL));
    assert_eq!(check_named(&checks, CARGO_CMD).status, "failed", "{checks:?}");
    team.shutdown().await;
}

/// A changed file no command lists (and that is not Markdown) runs everything.
#[tokio::test]
async fn an_unknown_file_runs_every_command() {
    let (_root, _state, team, id) = paths_skip_fixture(
        "pathSkip03",
        &two_command_checks(),
        &[("mnemo2/src/app.ts", "export {};\n"), ("tools/odd.bin", "x\n")],
    )
    .await;
    let (notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    assert_eq!(checks.len(), 2, "{checks:?}");
    assert!(
        checks.iter().all(|check| check.status == "failed"),
        "both commands really ran: {checks:?}"
    );
    assert!(!notice.contains("SKIPPED"), "{notice}");
    team.shutdown().await;
}

/// A command with no [paths] entry runs whatever changed.
#[tokio::test]
async fn a_command_without_paths_always_runs() {
    const THIRD: &str = "mnemo-no-such-third --version";
    let toml = format!(
        "commands = [\"{CARGO_CMD}\", \"{NPM_CMD}\", \"{THIRD}\"]\n[paths]\n\"{CARGO_CMD}\" = [\"src/**\"]\n\"{THIRD}\" = [\"web/**\"]\n"
    );
    let (_root, _state, team, id) =
        paths_skip_fixture("pathSkip05", &toml, &[("web/a.js", "export {};\n")]).await;
    let (_notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    let cargo = check_named(&checks, CARGO_CMD);
    assert_eq!(cargo.detail.as_deref(), Some(SKIPPED_NO_PATH_DETAIL), "{checks:?}");
    assert_eq!(check_named(&checks, THIRD).status, "failed", "it matched: {checks:?}");
    assert_eq!(check_named(&checks, NPM_CMD).status, "failed", "no entry: it ran: {checks:?}");
    team.shutdown().await;
}

/// The lead checkout's own run ignores [paths]: every command runs.
#[tokio::test]
async fn a_lead_run_ignores_paths() {
    let (_root, _state, team, _id) =
        paths_skip_fixture("pathSkip06", &two_command_checks(), &[]).await;
    let mut notices = team.signals.subscribe();
    team.run_checks_tool(None).await.expect("the lead run starts");
    let notice = next_notice(&mut notices, "in the lead checkout").await;
    assert!(notice.contains(&format!("FAIL {CARGO_CMD}")), "{notice}");
    assert!(notice.contains(&format!("FAIL {NPM_CMD}")), "{notice}");
    assert!(!notice.contains("SKIPPED"), "{notice}");
    team.shutdown().await;
}

/// A malformed [paths] table is ignored, every command runs, and the notice
/// says so.
#[tokio::test]
async fn a_malformed_paths_table_runs_everything_and_says_so() {
    let toml = format!(
        "commands = [\"{CARGO_CMD}\", \"{NPM_CMD}\"]\n[paths]\n\"{CARGO_CMD}\" = \"src/**\"\n\"{NPM_CMD}\" = [\"mnemo2/**\"]\n"
    );
    let (_root, _state, team, id) =
        paths_skip_fixture("pathSkip07", &toml, &[("src/lib.rs", "fn a() {}\n")]).await;
    let (notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    assert!(
        checks.iter().all(|check| check.status == "failed"),
        "every command really ran: {checks:?}"
    );
    assert_eq!(notice.matches("malformed").count(), 1, "{notice}");
    assert!(notice.contains("[paths]"), "{notice}");
    team.shutdown().await;
}

/// A worker with no change since the diff base is not documentation-only.
#[tokio::test]
async fn an_empty_diff_runs_the_checks() {
    let (_root, _state, team, id) = docs_skip_fixture("docsSkip03", &[]).await;
    let (notice, checks, _tip) = run_worker_checks_for_test(&team, &id).await;
    assert_eq!(checks.len(), 1, "{checks:?}");
    assert_eq!(checks[0].status, "failed", "the command really ran: {checks:?}");
    assert!(!notice.contains("SKIPPED"), "{notice}");
    team.shutdown().await;
}

/// A Mnemo restart keeps the run's floor: the previous run's hand-back does
/// not finish the run the lead continued before the restart (plan 3a8c46ab).
#[tokio::test]
async fn a_restart_keeps_the_run_floor_so_an_old_handback_does_not_finish() {
    let (fixture, projects, transcript) = agent_watch_fixture("agentFloor01").await;
    let team = &fixture.team;
    write_agent_transcript(&transcript, FINISHED_TRANSCRIPT);
    assert!(start_agent(team, "agentFloor01", serde_json::json!({})).await.success);
    team.drain_external_notices();
    append_agent_jsonl(&transcript, FINISHED_HANDBACK);
    std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
    team.agent_watch_tick().await;
    let worker = team.worker("agentFloor01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 1);
    assert_eq!(finished_notices(team, "agentFloor01").len(), 1);
    // The lead continues the agent: the current run starts at the
    // transcript's length now, and the record keeps that floor.
    continue_agent(team, "agentFloor01").await;
    let floor = std::fs::metadata(&transcript).expect("transcript").len();
    let worker = team.worker("agentFloor01").await.expect("worker");
    assert_eq!(
        worker.claude_agent_run_floor,
        Some(floor),
        "the run's floor is on the record"
    );
    // A Mnemo restart: the team comes back from its saved team.json.
    let state_dir = team.state_dir().to_path_buf();
    let root = team.workspace_root.clone();
    team.shutdown().await;
    let saved = std::fs::read_to_string(state_dir.join("team.json")).expect("team.json");
    assert!(saved.contains("\"claude_agent_run_floor\""), "{saved}");
    let persisted = TeamPersistence::new(&state_dir)
        .load()
        .expect("load the ledger")
        .expect("a saved ledger");
    let record = persisted
        .workers
        .into_iter()
        .find(|worker| worker.id == "agentFloor01")
        .expect("the saved worker");
    assert_eq!(
        record.claude_agent_run_floor,
        Some(floor),
        "the floor survives the save"
    );
    let state = tempfile::tempdir().expect("state");
    let config = tempfile::tempdir().expect("config");
    let _projects_root = ThreadProjectsRoot::set(projects.path());
    let reopened = open_test_team_with_config(&root, state.path(), vec![record], config.path()).await;
    assert!(reopened.attach_external_lead());
    // The previous run's hand-back is still in the transcript and the meta
    // flag still says finished: the current run is not finished by either.
    reopened.agent_watch_tick().await;
    let worker = reopened.worker("agentFloor01").await.expect("worker");
    assert!(
        matches!(worker.status, WorkerStatus::Working | WorkerStatus::Fixing),
        "{:?}",
        worker.status
    );
    assert_eq!(worker.turns, 1);
    assert!(
        finished_notices(&reopened, "agentFloor01").is_empty(),
        "the previous run's report did not finish it"
    );
    append_agent_line(&transcript, "Running the tests again.");
    reopened.agent_watch_tick().await;
    assert_eq!(
        reopened.worker("agentFloor01").await.expect("worker").status,
        WorkerStatus::Working
    );
    // The new run's own hand-back finishes it, with its message.
    append_agent_jsonl(&transcript, &handback_line("toolu_h2", "Second run: tests pass."));
    reopened.agent_watch_tick().await;
    let worker = reopened.worker("agentFloor01").await.expect("worker");
    assert_eq!(worker.status, WorkerStatus::Completed);
    assert_eq!(worker.turns, 2);
    assert_eq!(worker.report.as_deref(), Some("Second run: tests pass."));
    assert_eq!(finished_notices(&reopened, "agentFloor01").len(), 1);
    reopened.shutdown().await;
}
