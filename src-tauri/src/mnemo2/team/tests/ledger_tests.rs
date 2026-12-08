//! Ledger load/save, inbox, snapshots, executor gate refusals, the temp sweep, telemetry flush and transcript files.
use super::*;

#[tokio::test]

async fn phase_two_ledgers_load_with_phase_three_defaults() {
    crate::mnemo2::test_budget::within_budget("phase_two_ledgers_load_with_phase_three_defaults", async move {
        let git = TestGit::fake();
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
            git.as_git(),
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
    })
    .await;
}

#[test]
fn worker_record_clones_share_the_transcript() {
    crate::mnemo2::test_budget::within_budget_sync("worker_record_clones_share_the_transcript", move || {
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
    });
}

#[test]
fn legacy_worker_routing_with_laya_tier_parses() {
    crate::mnemo2::test_budget::within_budget_sync("legacy_worker_routing_with_laya_tier_parses", move || {
        let old = serde_json::json!({"laya_tier":"high","confidence":0.91,"cleared":true,"lead_tier":null,"routed_by":"laya","nudged":null});
        let routing: WorkerRouting = serde_json::from_value(old).expect("old routing block");
        assert_eq!(routing.hint_tier.as_deref(), Some("high"));
        assert_eq!(routing.routed_by, "laya");
        assert_eq!(routing.ran_tier, None);
        let written = serde_json::to_value(&routing).expect("serialize");
        assert_eq!(written["hint_tier"], "high");
        assert!(written.get("laya_tier").is_none());
        let back: WorkerRouting = serde_json::from_value(written).expect("round trip");
        assert_eq!(back, routing);
        let missing: WorkerRouting = serde_json::from_value(serde_json::json!({"confidence":null,"cleared":false,"lead_tier":"routine","routed_by":"lead","nudged":null})).expect("no hint field");
        assert_eq!(missing.hint_tier, None);
    });
}

#[test]
fn worker_record_transcript_json_shape_is_unchanged() {
    crate::mnemo2::test_budget::within_budget_sync("worker_record_transcript_json_shape_is_unchanged", move || {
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
    });
}

#[test]
fn inbox_entries_use_the_stable_snapshot_shape() {
    crate::mnemo2::test_budget::within_budget_sync("inbox_entries_use_the_stable_snapshot_shape", move || {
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
    });
}

#[test]
fn inbox_keeps_only_the_latest_200_entries() {
    crate::mnemo2::test_budget::within_budget_sync("inbox_keeps_only_the_latest_200_entries", move || {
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
    });
}

#[tokio::test]
async fn team_snapshots_leave_out_transcripts_the_caller_holds() {
    crate::mnemo2::test_budget::within_budget("team_snapshots_leave_out_transcripts_the_caller_holds", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("root");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut record = worker(root.path(), "transcriptrevs");
        record.transcript = Arc::new(Transcript {
            messages: vec![mnemo::provider::Message::text(
                mnemo::provider::Role::User,
                "hello",
            )],
        });
        let team = open_test_team(&git, root.path(), state.path(), vec![record]).await;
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
    })
    .await;
}

/// Workers do the bulk of the work and run without any session limit.
/// The old 64-request cap and 30-minute wall clock (counted from spawn,
/// idle review time included) parked real implementation workers
/// mid-task.
#[test]
fn executor_sessions_have_no_limits() {
    crate::mnemo2::test_budget::within_budget_sync("executor_sessions_have_no_limits", move || {
        assert_eq!(executor_guardrails().limits, None);
    });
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
    crate::mnemo2::test_budget::within_budget("executor_gate_denies_integration_through_the_git_tool", async move {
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
    })
    .await;
}

#[tokio::test]
async fn executor_gate_denies_integration_through_the_shell() {
    crate::mnemo2::test_budget::within_budget("executor_gate_denies_integration_through_the_shell", async move {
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
    })
    .await;
}

/// A job runs the same commands as `shell`, so the gate that keeps workers out
/// of integration must cover `job` too (plans 5b85ab61 step 2, 5b498359) —
/// otherwise a worker could push or merge by wrapping the command in a job.
#[tokio::test]
async fn executor_gate_denies_integration_through_job() {
    crate::mnemo2::test_budget::within_budget("executor_gate_denies_integration_through_job", async move {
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
    })
    .await;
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
    crate::mnemo2::test_budget::within_budget("executor_gate_refuses_the_shared_stash_stack", async move {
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
    })
    .await;
}

/// The audit worker is read-only by construction: the job tools ride
/// `ToolGroup::Shell`, so they must be excluded from its surface by name
/// (plans 5b85ab61 step 2, 5b498359).
#[test]
fn audit_surface_excludes_the_job_tools() {
    crate::mnemo2::test_budget::within_budget_sync("audit_surface_excludes_the_job_tools", move || {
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
    });
}

#[test]
fn interrupted_ledger_replacement_recovers_the_backup() {
    crate::mnemo2::test_budget::within_budget_sync("interrupted_ledger_replacement_recovers_the_backup", move || {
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
        // A save never deletes the backup: it holds the previous ledger.
        let kept: PersistedTeam =
            serde_json::from_slice(&std::fs::read(&backup).expect("the backup stays"))
                .expect("the backup decodes");
        assert!(kept.workers.is_empty());
        assert!(persistence.load().expect("valid replacement").is_some());
        // With no backup, corruption still fails the load and touches nothing.
        std::fs::remove_file(&backup).expect("remove the backup");
        std::fs::write(&path, "not json").expect("corrupt replacement");
        assert!(
            persistence.load().is_err(),
            "corruption must not become an empty team"
        );
        assert_eq!(std::fs::read(&path).expect("the ledger stays"), b"not json");
    });
}

#[test]
fn a_save_keeps_the_previous_ledger_as_backup() {
    crate::mnemo2::test_budget::within_budget_sync("a_save_keeps_the_previous_ledger_as_backup", move || {
        let dir = tempfile::tempdir().expect("ledger dir");
        let root = tempfile::tempdir().expect("workspace");
        let persistence = TeamPersistence::new(dir.path());
        let team_a = team_of(root.path(), &["0000000c0000000000c1"]);
        let team_b = team_of(root.path(), &["0000000d0000000000d1", "0000000d0000000000d2"]);
        let backup = dir.path().join("team.json.bak");
        let backup_ids = || {
            let kept: PersistedTeam =
                serde_json::from_slice(&std::fs::read(&backup).expect("the backup"))
                    .expect("the backup decodes");
            kept.workers.into_iter().map(|worker| worker.id).collect::<Vec<_>>()
        };

        persistence.save(&team_a).expect("save team A");
        assert!(!backup.exists(), "the first save has no ledger to keep");
        persistence.save(&team_b).expect("save team B");
        assert_eq!(backup_ids(), worker_ids(&team_a));
        // The next save replaces the backup with the ledger it replaces.
        persistence.save(&team_a).expect("save team A again");
        assert_eq!(backup_ids(), worker_ids(&team_b));
        let current = persistence.load().expect("load").expect("some ledger");
        assert_eq!(worker_ids(&current), worker_ids(&team_a));

        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .expect("list the state dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "saves left temps behind: {leftovers:?}");
    });
}

#[test]
fn a_failed_backup_step_does_not_fail_the_save() {
    crate::mnemo2::test_budget::within_budget_sync("a_failed_backup_step_does_not_fail_the_save", move || {
        let dir = tempfile::tempdir().expect("ledger dir");
        let root = tempfile::tempdir().expect("workspace");
        let persistence = TeamPersistence::new(dir.path());
        let team_a = team_of(root.path(), &["0000000e0000000000e1"]);
        let team_b = team_of(root.path(), &["0000000f0000000000f1", "0000000f0000000000f2"]);
        persistence.save(&team_a).expect("save team A");
        // A non-empty directory where the backup goes: no rename can replace it.
        let backup = dir.path().join("team.json.bak");
        std::fs::create_dir(&backup).expect("block the backup");
        std::fs::write(backup.join("keep"), b"x").expect("fill the blocking dir");

        persistence
            .save(&team_b)
            .expect("a failed backup step must not fail the save");
        let loaded = persistence.load().expect("load").expect("some ledger");
        assert_eq!(worker_ids(&loaded), worker_ids(&team_b));
        assert!(backup.is_dir(), "the blocking directory is left alone");
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .expect("list the state dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "the failed backup left temps behind: {leftovers:?}");
    });
}

#[test]
fn no_decodable_backup_refuses_the_load_and_touches_nothing() {
    crate::mnemo2::test_budget::within_budget_sync("no_decodable_backup_refuses_the_load_and_touches_nothing", move || {
        let dir = tempfile::tempdir().expect("ledger dir");
        let path = dir.path().join(TEAM_STATE_FILE);
        let backup = dir.path().join("team.json.bak");
        let zeros = vec![0_u8; 64];
        std::fs::write(&path, &zeros).expect("a zeroed ledger");
        std::fs::write(&backup, b"not json").expect("a damaged backup");

        let error = TeamPersistence::new(dir.path())
            .load()
            .expect_err("neither ledger decodes");
        assert!(error.contains("could not decode"), "{error}");
        assert_eq!(std::fs::read(&path).expect("the ledger stays"), zeros);
        assert_eq!(std::fs::read(&backup).expect("the backup stays"), b"not json");
        assert!(!dir.path().join("team.json.corrupt").exists());
    });
}

#[test]
fn an_unreadable_ledger_fails_the_load_and_touches_nothing() {
    crate::mnemo2::test_budget::within_budget_sync("an_unreadable_ledger_fails_the_load_and_touches_nothing", move || {
        // Review finding ledger-read-error-moved-aside: a team.json that could
        // not be read may be the newest good ledger. Keeping it aside as
        // damaged would load the team one save older, and the next save would
        // drop the newest records.
        let dir = tempfile::tempdir().expect("ledger dir");
        let root = tempfile::tempdir().expect("workspace");
        let path = dir.path().join(TEAM_STATE_FILE);
        let backup = dir.path().join("team.json.bak");
        // A directory reads as an error on every platform, never as NotFound.
        std::fs::create_dir(&path).expect("an unreadable ledger");
        let kept = serde_json::to_vec(&team_of(root.path(), &["000000100000000010a1"]))
            .expect("encode the backup");
        std::fs::write(&backup, &kept).expect("a valid backup");

        let error = TeamPersistence::new(dir.path())
            .load()
            .expect_err("an unreadable ledger fails the load");
        assert!(
            error.contains(&format!("could not read {}", path.display())),
            "{error}"
        );
        assert!(path.is_dir(), "the unreadable ledger is left where it was");
        assert!(!dir.path().join("team.json.corrupt").exists());
        assert_eq!(std::fs::read(&backup).expect("the backup stays"), kept);
    });
}

/// Run the ledger's `retry_io` over an operation that fails with the raw OS
/// error `codes` in turn and then succeeds; returns the outcome and the
/// number of calls.
fn retried(codes: &[i32]) -> (std::io::Result<usize>, usize) {
    let calls = std::cell::Cell::new(0_usize);
    let outcome = super::super::persistence::retry_io(|| {
        let call = calls.get();
        calls.set(call + 1);
        match codes.get(call) {
            Some(&code) => Err(std::io::Error::from_raw_os_error(code)),
            None => Ok(call + 1),
        }
    });
    (outcome, calls.get())
}

#[test]
fn a_held_ledger_file_is_retried() {
    crate::mnemo2::test_budget::within_budget_sync("a_held_ledger_file_is_retried", move || {
        // Review finding ledger-read-error-moved-aside: an on-access scanner or
        // a second instance can hold team.json for a moment. Windows reports
        // that as a sharing (32) or lock (33) violation, which std does not map
        // to PermissionDenied; both are retried like a denied access.
        let (outcome, calls) = retried(&[32]);
        assert_eq!(outcome.expect("a sharing violation is waited out"), 2);
        assert_eq!(calls, 2);

        let (outcome, calls) = retried(&[33, 33]);
        assert_eq!(outcome.expect("a lock violation is waited out"), 3);
        assert_eq!(calls, 3);

        // Os error 2 is NotFound everywhere: not a hold, returned at once.
        let (outcome, calls) = retried(&[2]);
        assert_eq!(
            outcome.expect_err("a missing file is not retried").kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(calls, 1);

        // A hold that outlasts the retries reports its own error after five
        // calls; a sixth would have succeeded.
        let (outcome, calls) = retried(&[32; 5]);
        assert_eq!(
            outcome.expect_err("a lasting hold fails").raw_os_error(),
            Some(32)
        );
        assert_eq!(calls, 5);
    });
}

#[test]
fn copy_synced_makes_an_independent_synced_copy() {
    crate::mnemo2::test_budget::within_budget_sync("copy_synced_makes_an_independent_synced_copy", move || {
        use super::super::persistence::copy_synced;
        let dir = tempfile::tempdir().expect("copy dir");
        let source = dir.path().join("team.json");
        let copy = dir.path().join("team.json.bak.1.0.tmp");
        std::fs::write(&source, b"the first ledger").expect("the source");
        copy_synced(&source, &copy).expect("copy the ledger");
        assert_eq!(std::fs::read(&copy).expect("the copy"), b"the first ledger");
        // Not a link: rewriting the source in place leaves the copy alone.
        std::fs::write(&source, b"a second ledger").expect("rewrite the source in place");
        assert_eq!(std::fs::read(&copy).expect("the copy"), b"the first ledger");

        // Never into an existing file: its bytes may be shared with a ledger.
        let error = copy_synced(&source, &copy).expect_err("the target exists");
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&copy).expect("the copy"), b"the first ledger");

        // A read-only source still copies: the copy is a fresh file that does
        // not take the attribute, so its own write handle can sync it.
        let locked = dir.path().join("locked.json");
        std::fs::write(&locked, b"a read-only ledger").expect("the read-only source");
        let writable = std::fs::metadata(&locked).expect("source metadata").permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&locked, read_only).expect("make the source read-only");
        let locked_copy = dir.path().join("locked.json.bak.1.1.tmp");
        let copied = copy_synced(&locked, &locked_copy);
        std::fs::set_permissions(&locked, writable).expect("restore the source");
        copied.expect("a read-only source copies");
        assert_eq!(
            std::fs::read(&locked_copy).expect("the copy"),
            b"a read-only ledger"
        );
        assert!(
            !std::fs::metadata(&locked_copy)
                .expect("copy metadata")
                .permissions()
                .readonly(),
            "the copy does not take the read-only attribute"
        );
    });
}

/// A ledger holding exactly these workers, for the backup tests.
fn team_of(root: &Path, ids: &[&str]) -> PersistedTeam {
    PersistedTeam {
        workers: ids.iter().map(|id| worker(root, id)).collect(),
        slots: Some(4),
        finished_kept: None,
        usage: ProjectUsage::default(),
    }
}

/// The worker ids of a ledger, in order.
fn worker_ids(team: &PersistedTeam) -> Vec<&str> {
    team.workers.iter().map(|worker| worker.id.as_str()).collect()
}

#[test]
fn a_zeroed_ledger_loads_from_the_backup() {
    crate::mnemo2::test_budget::within_budget_sync("a_zeroed_ledger_loads_from_the_backup", move || {
        // Regression (plan 54aef4be): after a hard reset team.json was all zero
        // bytes - the rename of an unsynced temp survived, its data did not -
        // and the save before had deleted team.json.bak, so nothing loaded.
        let dir = tempfile::tempdir().expect("ledger dir");
        let root = tempfile::tempdir().expect("workspace");
        let persistence = TeamPersistence::new(dir.path());
        let team_a = team_of(root.path(), &["0000000a0000000000a1"]);
        let team_b = team_of(root.path(), &["0000000b0000000000b1", "0000000b0000000000b2"]);
        persistence.save(&team_a).expect("save team A");
        persistence.save(&team_b).expect("save team B");

        let path = dir.path().join(TEAM_STATE_FILE);
        let length = std::fs::metadata(&path).expect("team.json").len();
        let zeros = vec![0_u8; usize::try_from(length).expect("ledger length")];
        std::fs::write(&path, &zeros).expect("zero the ledger");

        let loaded = persistence
            .load()
            .expect("the backup loads")
            .expect("some ledger");
        assert_eq!(worker_ids(&loaded), worker_ids(&team_a));
        assert_eq!(
            std::fs::read(dir.path().join("team.json.corrupt")).expect("the damaged ledger is kept"),
            zeros
        );

        persistence.save(&team_b).expect("save team B again");
        let reloaded = persistence.load().expect("reload").expect("some ledger");
        assert_eq!(worker_ids(&reloaded), worker_ids(&team_b));
    });
}

#[test]
fn legacy_ledger_without_usage_decodes_with_an_empty_accumulator() {
    crate::mnemo2::test_budget::within_budget_sync("legacy_ledger_without_usage_decodes_with_an_empty_accumulator", move || {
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
                finished_kept: None,
                usage: usage.clone(),
            })
            .expect("usage-bearing save");
        let restored = persistence.load().expect("reload").expect("some ledger");
        assert_eq!(restored.usage, usage);
    });
}

#[test]
fn ledger_saves_are_compact_json() {
    crate::mnemo2::test_budget::within_budget_sync("ledger_saves_are_compact_json", move || {
        // Regression (PERF-1): the ledger is rewritten on every state change, so
        // it must not pay for pretty-printed indentation on top of every record.
        let dir = tempfile::tempdir().expect("ledger dir");
        let root = tempfile::tempdir().expect("workspace");
        let persistence = TeamPersistence::new(dir.path());
        persistence
            .save(&PersistedTeam {
                workers: vec![worker(root.path(), "00000004000000000004")],
                slots: Some(4),
                finished_kept: None,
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
    });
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
    crate::mnemo2::test_budget::within_budget_sync("a_crash_leftover_temp_is_swept_on_load", move || {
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
                finished_kept: None,
                usage: ProjectUsage::default(),
            })
            .expect("compact save");
        let stale = dir.path().join("team.json.123.0.tmp");
        std::fs::write(&stale, b"{\"workers\":[]}").expect("stale temp");
        age_file(&stale, std::time::Duration::from_secs(120));
        // A crash between the backup's link and its rename leaves one too.
        let stale_backup = dir.path().join("team.json.bak.123.1.tmp");
        std::fs::write(&stale_backup, b"{\"workers\":[]}").expect("stale backup temp");
        age_file(&stale_backup, std::time::Duration::from_secs(120));
        let loaded = persistence.load().expect("load").expect("some ledger");
        assert!(!stale.exists(), "the crash-leftover temp is swept on load");
        assert!(!stale_backup.exists(), "the backup's crash-leftover temp is swept on load");
        assert_eq!(loaded.workers.len(), 1);
        assert_eq!(loaded.workers[0].id, "00000005000000000005");
    });
}

#[test]
fn a_young_ledger_temp_survives_a_load() {
    crate::mnemo2::test_budget::within_budget_sync("a_young_ledger_temp_survives_a_load", move || {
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
                finished_kept: None,
                usage: ProjectUsage::default(),
            })
            .expect("compact save");
        let live = dir.path().join("team.json.456.1.tmp");
        std::fs::write(&live, b"{\"workers\":[]}").expect("live temp");
        let loaded = persistence.load().expect("load").expect("some ledger");
        assert!(live.exists(), "a young ledger temp is not swept");
        assert_eq!(loaded.workers.len(), 1);
    });
}

#[test]
fn a_reader_never_sees_the_ledger_missing() {
    crate::mnemo2::test_budget::within_budget_sync("a_reader_never_sees_the_ledger_missing", move || {
        // Regression: a save replaces the ledger atomically. Moving the live ledger
        // aside first left `team.json` absent for a window a reader could observe,
        // and a concurrent `decode` would report "no ledger".
        let dir = tempfile::tempdir().expect("ledger dir");
        let root = tempfile::tempdir().expect("workspace");
        let persistence = Arc::new(TeamPersistence::new(dir.path()));
        let team = PersistedTeam {
            workers: vec![worker(root.path(), "00000007000000000007")],
            slots: Some(4),
            finished_kept: None,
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
    });
}

#[tokio::test]
async fn usage_reports_reach_the_ledger_within_the_flush_delay() {
    crate::mnemo2::test_budget::within_budget("usage_reports_reach_the_ledger_within_the_flush_delay", async move {
        let git = TestGit::fake();
        // Regression (PERF-2): every usage report used to rewrite the whole
        // ledger. Reports now coalesce into one flush, which must still reach
        // team.json within the flush delay.
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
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
    })
    .await;
}

#[tokio::test]
async fn telemetry_saves_coalesce_into_one_pending_flush() {
    crate::mnemo2::test_budget::within_budget("telemetry_saves_coalesce_into_one_pending_flush", async move {
        let git = TestGit::fake();
        // Regression (PERF-2): usage and context-size updates arrive with every
        // LLM request. Twenty reports in a row must leave exactly one flush
        // pending, and that flush must still write the current state.
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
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
    })
    .await;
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
    crate::mnemo2::test_budget::within_budget_sync("transcripts_are_saved_beside_the_ledger", move || {
        let dir = tempfile::tempdir().expect("ledger dir");
        let root = tempfile::tempdir().expect("workspace");
        let persistence = TeamPersistence::new(dir.path());
        let mut record = worker(root.path(), "trans0001");
        record.transcript = transcript_of(&["hello"]);
        persistence
            .save(&PersistedTeam {
                workers: vec![record],
                slots: Some(4),
                finished_kept: None,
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
    });
}

#[test]
fn an_unchanged_transcript_is_not_rewritten() {
    crate::mnemo2::test_budget::within_budget_sync("an_unchanged_transcript_is_not_rewritten", move || {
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
            finished_kept: None,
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
    });
}

#[test]
fn a_deleted_transcript_file_is_written_again() {
    crate::mnemo2::test_budget::within_budget_sync("a_deleted_transcript_file_is_written_again", move || {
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
            finished_kept: None,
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
    });
}

#[test]
fn a_legacy_embedded_transcript_migrates_to_its_file() {
    crate::mnemo2::test_budget::within_budget_sync("a_legacy_embedded_transcript_migrates_to_its_file", move || {
        let dir = tempfile::tempdir().expect("ledger dir");
        let root = tempfile::tempdir().expect("workspace");
        let mut record = worker(root.path(), "legacy001");
        record.transcript = transcript_of(&["first", "second"]);
        let legacy = PersistedTeam {
            workers: vec![record],
            slots: Some(4),
            finished_kept: None,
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
    });
}

#[test]
fn a_transcript_file_wins_over_the_embedded_one() {
    crate::mnemo2::test_budget::within_budget_sync("a_transcript_file_wins_over_the_embedded_one", move || {
        let dir = tempfile::tempdir().expect("ledger dir");
        let root = tempfile::tempdir().expect("workspace");
        let mut record = worker(root.path(), "embedded1");
        record.transcript = transcript_of(&["embedded only"]);
        std::fs::write(
            dir.path().join(TEAM_STATE_FILE),
            serde_json::to_vec(&PersistedTeam {
                workers: vec![record],
                slots: Some(4),
                finished_kept: None,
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
    });
}

#[test]
fn a_removed_worker_loses_its_transcript_file() {
    crate::mnemo2::test_budget::within_budget_sync("a_removed_worker_loses_its_transcript_file", move || {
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
                finished_kept: None,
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
                finished_kept: None,
                usage: ProjectUsage::default(),
            })
            .expect("second save");
        assert!(
            !transcripts.join("dropme001.json").exists(),
            "a removed worker's transcript file is deleted"
        );
        assert!(transcripts.join("keepme001.json").exists());
    });
}

#[test]
fn a_failed_transcript_removal_is_retried() {
    crate::mnemo2::test_budget::within_budget_sync("a_failed_transcript_removal_is_retried", move || {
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
                finished_kept: None,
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
                finished_kept: None,
                usage: ProjectUsage::default(),
            })
            .expect("a failed removal does not fail the save");

        std::fs::remove_dir_all(&file).expect("unblock the transcript path");
        std::fs::write(&file, "stale").expect("a stale transcript file");
        persistence
            .save(&PersistedTeam {
                workers: Vec::new(),
                slots: Some(4),
                finished_kept: None,
                usage: ProjectUsage::default(),
            })
            .expect("the retried removal succeeds");
        assert!(!file.exists(), "the kept entry retries and removes the file");
    });
}

#[test]
fn a_transcript_this_instance_never_knew_survives_a_save() {
    crate::mnemo2::test_budget::within_budget_sync("a_transcript_this_instance_never_knew_survives_a_save", move || {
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
            finished_kept: None,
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
    });
}

#[test]
fn a_corrupt_transcript_file_keeps_the_embedded_one() {
    crate::mnemo2::test_budget::within_budget_sync("a_corrupt_transcript_file_keeps_the_embedded_one", move || {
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
                finished_kept: None,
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
    });
}

#[test]
fn a_worker_whose_transcript_is_damaged_is_quarantined_not_deleted() {
    crate::mnemo2::test_budget::within_budget_sync("a_worker_whose_transcript_is_damaged_is_quarantined_not_deleted", move || {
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
                finished_kept: None,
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
    });
}

#[test]
fn a_corrupt_transcript_is_kept_aside() {
    crate::mnemo2::test_budget::within_budget_sync("a_corrupt_transcript_is_kept_aside", move || {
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
                finished_kept: None,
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
    });
}

#[test]
fn a_lost_conversation_keeps_the_earlier_error_too() {
    crate::mnemo2::test_budget::within_budget_sync("a_lost_conversation_keeps_the_earlier_error_too", move || {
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
                finished_kept: None,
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
    });
}

#[test]
fn a_transcript_that_became_empty_rewrites_its_file() {
    crate::mnemo2::test_budget::within_budget_sync("a_transcript_that_became_empty_rewrites_its_file", move || {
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
            finished_kept: None,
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
    });
}

#[test]
fn a_missing_conversation_is_flagged_not_recreated() {
    crate::mnemo2::test_budget::within_budget_sync("a_missing_conversation_is_flagged_not_recreated", move || {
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
                finished_kept: None,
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
    });
}

#[test]
fn a_new_worker_is_not_flagged_and_gets_no_file() {
    crate::mnemo2::test_budget::within_budget_sync("a_new_worker_is_not_flagged_and_gets_no_file", move || {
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
                finished_kept: None,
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
    });
}

#[test]
fn a_worker_interrupted_in_its_first_turn_is_not_flagged() {
    crate::mnemo2::test_budget::within_budget_sync("a_worker_interrupted_in_its_first_turn_is_not_flagged", move || {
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
                finished_kept: None,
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
    });
}

#[test]
fn a_damaged_transcript_that_cannot_be_moved_refuses_to_load() {
    crate::mnemo2::test_budget::within_budget_sync("a_damaged_transcript_that_cannot_be_moved_refuses_to_load", move || {
        // If the damaged file cannot be kept aside, the load must refuse: the open
        // save would otherwise replace the only copy of the bytes.
        let dir = tempfile::tempdir().expect("ledger dir");
        let root = tempfile::tempdir().expect("workspace");
        let ledger = PersistedTeam {
            workers: vec![worker(root.path(), "stuck00001")],
            slots: Some(4),
            finished_kept: None,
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
    });
}

#[test]
fn a_transcript_read_failure_refuses_to_load() {
    crate::mnemo2::test_budget::within_budget_sync("a_transcript_read_failure_refuses_to_load", move || {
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
                finished_kept: None,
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
    });
}

#[test]
fn a_non_alphanumeric_worker_id_stays_embedded() {
    crate::mnemo2::test_budget::within_budget_sync("a_non_alphanumeric_worker_id_stays_embedded", move || {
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
                finished_kept: None,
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
    });
}

#[test]
fn a_failed_transcript_write_leaves_the_ledger_untouched() {
    crate::mnemo2::test_budget::within_budget_sync("a_failed_transcript_write_leaves_the_ledger_untouched", move || {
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
            finished_kept: None,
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
    });
}

/// A worker session the test drives by hand: its events are what the test
/// sends on `events`, and a snapshot answers with `conversation` as it stands
/// then, counting the call.
struct HandDrivenSession {
    id: SessionId,
    events: broadcast::Sender<SessionEvent>,
    conversation: std::sync::Mutex<Vec<mnemo::provider::Message>>,
    snapshots: std::sync::atomic::AtomicUsize,
}

impl HandDrivenSession {
    fn set_conversation(&self, texts: &[(mnemo::provider::Role, &str)]) {
        *self.conversation.lock().expect("conversation lock") = texts
            .iter()
            .map(|(role, text)| mnemo::provider::Message::text(*role, *text))
            .collect();
    }

    fn snapshots(&self) -> usize {
        self.snapshots.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl crate::mnemo2::team::worker_session::WorkerSession for HandDrivenSession {
    fn id(&self) -> SessionId {
        self.id
    }

    fn events(&self) -> mnemo::headless::EventReceiver<SessionEvent> {
        mnemo::headless::EventReceiver::from_broadcast(self.events.subscribe())
    }

    async fn is_open(&self) -> bool {
        true
    }

    async fn send(&self, _command: SessionCommand) -> Result<(), String> {
        Ok(())
    }

    async fn snapshot(&self) -> Result<mnemo::headless::SessionSnapshot, String> {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        Ok(mnemo::headless::SessionSnapshot {
            transcript: Transcript {
                messages: self.conversation.lock().expect("conversation lock").clone(),
            },
            model: None,
            used_tokens: 0,
            max_tokens: 0,
            pending: None,
        })
    }

    async fn set_model(
        &self,
        _model: &str,
        _effort: Option<String>,
    ) -> Result<mnemo::headless::session::ModelSwitch, String> {
        Err("not used by this test".to_string())
    }

    async fn close(&self) -> Result<(), String> {
        Ok(())
    }

    async fn close_and_wait(&self) -> Result<(), String> {
        Ok(())
    }
}

/// The texts of a worker record's transcript, in order.
async fn record_texts(team: &TeamRuntime, worker_id: &str) -> Vec<String> {
    team.worker(worker_id)
        .await
        .expect("worker")
        .transcript
        .messages
        .iter()
        .map(|message| message.content.as_text())
        .collect()
}

/// A compaction inside a live turn leaves the record's transcript to the turn
/// end. Mid-turn a session answers a snapshot with its pre-request history,
/// which lacks the turn's closing answer (or with nothing while a tool runs);
/// folded into the record it outlived Completed until the turn-end refresh
/// landed, so a reader saw the turn without its answer (the remote e2e's
/// "the worker's closing answer reaches the hub record: Some(\"\")"). The turn
/// end still folds the whole conversation, and a compaction between turns
/// still refreshes the record.
#[tokio::test]
async fn a_mid_turn_compaction_leaves_the_transcript_to_the_turn_end() {
    crate::mnemo2::test_budget::within_budget("a_mid_turn_compaction_leaves_the_transcript_to_the_turn_end", async move {
        use mnemo::provider::Role;
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let worker_id = "midcompact01";
        let generation = 1;
        let mut record = worker(root.path(), worker_id);
        record.generation = generation;
        record.transcript = transcript_of(&["the previous turn"]);
        let team = Arc::new(open_test_team(&git, root.path(), state.path(), vec![record]).await);

        let agent = 77;
        let (events, _) = broadcast::channel(64);
        let session = Arc::new(HandDrivenSession {
            id: serde_json::from_value(json!(agent)).expect("session id"),
            events: events.clone(),
            conversation: std::sync::Mutex::new(Vec::new()),
            snapshots: std::sync::atomic::AtomicUsize::new(0),
        });
        let shared: SharedWorkerSession = session.clone();
        let receiver = shared.events();
        let pump = tokio::spawn(pump_worker(
            worker_id.to_string(),
            generation,
            shared,
            receiver,
            team.events.clone(),
            Arc::new(AtomicBool::new(false)),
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
            Arc::new(Mutex::new(route_question::Strikes::new(NUDGE_STRIKE_LIMIT))),
            Arc::new(AtomicBool::new(false)),
            team.models.clone(),
            team.tiers.clone(),
            team.live.clone(),
            team.fail_next_close.clone(),
            team.board(),
            team.proof_ctx(),
            team.usage_limits(),
        ));
        let send = |event: SerializableAgentEvent| {
            events
                .send(SessionEvent {
                    agent,
                    event,
                    rates: None,
                })
                .expect("the pump listens");
        };

        // The turn runs, and compacts before its next model request: what a
        // snapshot answers now is the pre-request history.
        session.set_conversation(&[
            (Role::User, "the previous turn"),
            (Role::Assistant, ""),
            (Role::System, "post-compaction digest"),
        ]);
        send(SerializableAgentEvent::Started);
        send(SerializableAgentEvent::CompactStarted);
        eventually(|| async {
            let worker = team.worker(worker_id).await.ok()?;
            (worker.status == WorkerStatus::Working && worker.compacting).then_some(())
        })
        .await;
        send(SerializableAgentEvent::Compacted {
            before: 9_600,
            after: 9_700,
        });
        eventually(|| async {
            let worker = team.worker(worker_id).await.ok()?;
            (!worker.compacting).then_some(())
        })
        .await;
        // A refresh would snapshot 10 ms after the event: give it far more.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(
            session.snapshots(),
            0,
            "a compaction inside a live turn takes no snapshot"
        );
        assert_eq!(
            record_texts(&team, worker_id).await,
            vec!["the previous turn".to_string()],
            "the record keeps its transcript while the turn runs"
        );

        // The turn ends with its answer: the turn-end refresh folds it.
        session.set_conversation(&[
            (Role::User, "the previous turn"),
            (Role::Assistant, ""),
            (Role::System, "post-compaction digest"),
            (Role::Assistant, "done"),
        ]);
        send(SerializableAgentEvent::Finished {
            reason: mnemo::provider::FinishReason::Stop,
        });
        eventually(|| async {
            let worker = team.worker(worker_id).await.ok()?;
            let last = worker.transcript.messages.last()?.content.as_text();
            (worker.status == WorkerStatus::Completed && last == "done").then_some(())
        })
        .await;

        // A compaction between turns has no turn end after it: it refreshes.
        session.set_conversation(&[(Role::System, "the compacted conversation")]);
        send(SerializableAgentEvent::CompactStarted);
        send(SerializableAgentEvent::Compacted {
            before: 9_700,
            after: 120,
        });
        eventually(|| async {
            (record_texts(&team, worker_id).await == vec!["the compacted conversation".to_string()])
                .then_some(())
        })
        .await;

        pump.abort();
        team.shutdown().await;
    })
    .await;
}
