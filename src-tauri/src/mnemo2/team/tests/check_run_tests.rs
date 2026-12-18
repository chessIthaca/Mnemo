//! Branch-added checks, scopes, team_run_checks, the check queue and the nested `check_run_activity` module.
use super::*;
/// A branch whose checks.toml adds a command is checked with it: after the
/// lead's commands, in the lead's order. A review whose tip passed every lead
/// command still starts a run for it (plan f8088ffd step 15).
#[tokio::test]
async fn a_branch_that_adds_a_check_runs_it() {
    crate::mnemo2::test_budget::within_budget("a_branch_that_adds_a_check_runs_it", async move {
        let (_root, _state, config, team, worker_id, git) =
            check_run_fixture("branchAdd01", &[LEAD_A, LEAD_B]).await;
        let worker = team.worker(&worker_id).await.expect("worker");
        let tip = commit_branch_checks(
            &git,
            &worker.worktree,
            &checks_toml(&[LEAD_B, BRANCH_C, LEAD_A], ""),
            &[],
        );
        assert_eq!(
            team.check_list_at(&worker.worktree, &tip).await,
            vec![LEAD_A.to_string(), LEAD_B.to_string(), BRANCH_C.to_string()],
        );

        // Every lead command passed on the reviewed tip: only the branch's
        // command is missing, and the review starts the run for it. The held
        // slots keep that run waiting, so no command is spawned.
        let _slots = hold_all_slots(config.path());
        team.update_worker(&worker_id, |current| {
            current.status = WorkerStatus::InReview;
            current.checks = [LEAD_A, LEAD_B]
                .iter()
                .map(|name| WorkerCheck {
                    name: (*name).to_string(),
                    status: "passed".into(),
                    detail: None,
                    tip: tip.clone(),
                })
                .collect();
            current.review = Some(ReviewRecord {
                summary: "reviewed".into(),
                tip: tip.clone(),
                reviewed_at_ms: 1,
                evidence: Some(evidence()),
                lane: None,
            });
        })
        .await;
        let reviewed = team.worker(&worker_id).await.expect("worker");
        let line = team
            .start_missing_checks(&reviewed)
            .await
            .expect("the branch's command is missing, so a run starts");
        assert!(line.contains("Mnemo is running the missing checks"), "{line}");
        team.shutdown().await;
    })
    .await;
}

/// End to end: a worker check run of a branch that adds a command runs and
/// records it after the lead's command.
// Real-git tier: the check run spawns its commands and hashes the tree with real git.
#[tokio::test]
#[ignore = "real-git tier: the check run spawns its commands"]
async fn a_branch_that_adds_a_check_runs_it_for_real() {
    let (_root, _state, _config, team, worker_id, git) =
        check_run_fixture_on(TestGit::Real, "branchAdd02", &["git --version"]).await;
    let worker = team.worker(&worker_id).await.expect("worker");
    commit_branch_checks(&git, &worker.worktree, &checks_toml(&["git status"], ""), &[]);
    let (notice, checks, tip) = run_worker_checks_for_test(&team, &worker_id).await;
    let names: Vec<&str> = checks.iter().map(|check| check.name.as_str()).collect();
    assert_eq!(names, vec!["git --version", "git status"], "{notice}");
    assert!(checks.iter().all(|check| check.status == "passed" && check.tip == tip), "{checks:?}");
    team.shutdown().await;
}

/// A branch whose checks.toml leaves out a lead command is still checked with
/// it: a branch can only add. A malformed branch file is ignored with a note.
#[tokio::test]
async fn a_branch_cannot_drop_a_lead_check() {
    crate::mnemo2::test_budget::within_budget("a_branch_cannot_drop_a_lead_check", async move {
        let (_root, _state, _config, team, worker_id, git) =
            check_run_fixture("branchDrop01", &[LEAD_A, LEAD_B]).await;
        let worker = team.worker(&worker_id).await.expect("worker");
        let tip = commit_branch_checks(&git, &worker.worktree, &checks_toml(&[LEAD_B], ""), &[]);
        assert_eq!(
            team.check_list_at(&worker.worktree, &tip).await,
            vec![LEAD_A.to_string(), LEAD_B.to_string()],
        );

        let tip = commit_branch_checks(&git, &worker.worktree, "commands = [oops\n", &[]);
        let checks = super::check_run::branch_checks(
            &*team.git,
            &team.workspace_root,
            &worker.worktree,
            &tip,
        )
        .await;
        assert_eq!(checks.commands, vec![LEAD_A.to_string(), LEAD_B.to_string()]);
        let note = checks.note.expect("a malformed branch file leaves a note");
        assert!(note.contains("is malformed"), "{note}");
        assert!(note.contains("the lead's commands ran"), "{note}");
        team.shutdown().await;
    })
    .await;
}

/// `[paths]` come from the lead only: a branch whose own checks.toml would let
/// a lead command skip its change still runs that command.
#[tokio::test]
async fn a_branch_cannot_loosen_a_paths_entry() {
    crate::mnemo2::test_budget::within_budget("a_branch_cannot_loosen_a_paths_entry", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        // The branch forks from a lead whose committed checks.toml lets A skip
        // a src/ change; the lead's live file then drops A's entry, and the
        // branch's diff never touches checks.toml.
        let loose = checks_toml(
            &[LEAD_A, LEAD_B],
            &format!("[paths]\n{LEAD_A:?} = [\"never/**\"]\n{LEAD_B:?} = [\"src/**\"]\n"),
        );
        git.commit_files(
            root.path(),
            "loose paths",
            &[(".gitignore", ".worktrees/\n"), (".coding/checks.toml", &loose)],
        );
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let worker = provision_pool_worker(&team, "branchPaths01").await;
        let tip = git.commit_files(&worker.worktree, "worker change", &[("src/lib.rs", "fn a() {}\n")]);
        std::fs::write(
            root.path().join(".coding/checks.toml"),
            checks_toml(&[LEAD_A, LEAD_B], &format!("[paths]\n{LEAD_B:?} = [\"src/**\"]\n")),
        )
        .expect("the lead's live checks.toml");

        let commands = team.check_list_at(&worker.worktree, &tip).await;
        assert_eq!(commands, vec![LEAD_A.to_string(), LEAD_B.to_string()]);
        let paths = super::spawn::load_check_paths(&team.workspace_root);
        assert!(paths.globs_for(LEAD_A).is_none(), "the lead's entry, not the branch's");
        let changes = super::check_run::worker_changes(&*team.git, &team.workspace_root, &tip).await;
        assert_eq!(
            super::check_run::skip_reasons(&commands, &paths, changes.as_deref()),
            vec![None, None],
            "both commands run for the src/ change"
        );
        team.shutdown().await;
    })
    .await;
}

/// team_merge requires every command of the tip's list, the branch's added
/// one included, to have passed on that tip.
#[tokio::test]
async fn merge_requires_the_branchs_added_check() {
    crate::mnemo2::test_budget::within_budget("merge_requires_the_branchs_added_check", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        std::fs::create_dir_all(root.path().join(".coding")).expect("coding dir");
        std::fs::write(root.path().join(".coding/checks.toml"), checks_toml(&[LEAD_A], ""))
            .expect("the lead's checks.toml");
        let mut worker = worker(root.path(), "00000001500000000015");
        worker.status = WorkerStatus::InReview;
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            worker.id.clone(),
            "wt/mnemo".to_string(),
        )
        .await
        .expect("provision worker");
        let tip = commit_branch_checks(
            &git,
            &worker.worktree,
            &checks_toml(&[LEAD_A, BRANCH_C], ""),
            &[("merged.txt", "merged\n")],
        );
        let passed = |name: &str| WorkerCheck {
            name: name.to_string(),
            status: "passed".into(),
            detail: None,
            tip: tip.clone(),
        };
        worker.checks = vec![passed(LEAD_A)];
        worker.review = Some(ReviewRecord {
            summary: "reviewed".into(),
            tip: tip.clone(),
            reviewed_at_ms: 1,
            evidence: Some(evidence()),
            lane: None,
        });
        let team = open_test_team(&git, root.path(), state.path(), vec![worker.clone()]).await;

        let refused = team.merge(&worker.id).await.expect_err("the branch's check never ran");
        assert!(refused.contains(BRANCH_C), "{refused}");
        assert_eq!(team.worker(&worker.id).await.expect("worker").status, WorkerStatus::InReview);

        team.update_worker(&worker.id, |current| current.checks.push(passed(BRANCH_C)))
            .await;
        let merged = team.merge(&worker.id).await.expect("every command passed");
        assert_eq!(merged.status, WorkerStatus::Merged);
        team.shutdown().await;
    })
    .await;
}

/// A scope table for the fixtures: B is lead scope, C on_request.
const SCOPE_TABLE: &str = "[scope]\n\"mnemo-lead-b --version\" = \"lead\"\n\"mnemo-branch-c --version\" = \"on_request\"\n";

/// Rewrite the fixture's live `.coding/checks.toml`.
fn set_checks(root: &std::path::Path, commands: &[&str], extra: &str) {
    std::fs::write(root.join(".coding/checks.toml"), checks_toml(commands, extra))
        .expect("the lead's checks.toml");
}

/// A worker's check list (the run, the review's missing checks and the merge
/// all read it) leaves out the commands the lead's `[scope]` marks lead or
/// on_request.
#[tokio::test]
async fn worker_checks_leave_out_lead_and_on_request_commands() {
    crate::mnemo2::test_budget::within_budget("worker_checks_leave_out_lead_and_on_request_commands", async move {
        let (root, _state, _config, team, worker_id, _git) =
            check_run_fixture("scopeW01", &[LEAD_A, LEAD_B, BRANCH_C]).await;
        set_checks(root.path(), &[LEAD_A, LEAD_B, BRANCH_C], SCOPE_TABLE);
        let worker = team.worker(&worker_id).await.expect("worker");
        let tip = team.worker_tip(&worker).await.expect("tip");
        assert_eq!(team.check_list_at(&worker.worktree, &tip).await, vec![LEAD_A.to_string()]);
        team.shutdown().await;
    })
    .await;
}

/// The list every worker session (spawn, resume and takeover) gets for its own
/// `run_checks` tool leaves out the lead and on_request commands.
#[tokio::test]
async fn worker_sessions_get_only_worker_scope_commands() {
    crate::mnemo2::test_budget::within_budget("worker_sessions_get_only_worker_scope_commands", async move {
        let (root, _state, _config, team, _worker_id, _git) =
            check_run_fixture("scopeS01", &[LEAD_A, LEAD_B, BRANCH_C]).await;
        set_checks(root.path(), &[LEAD_A, LEAD_B, BRANCH_C], SCOPE_TABLE);
        let commands = super::check_run::worker_scope_commands(&team.workspace_root);
        assert_eq!(commands.as_slice(), [LEAD_A.to_string()]);
        team.shutdown().await;
    })
    .await;
}

/// A command only the branch's checks.toml adds is a worker check; one the
/// lead scopes to lead or on_request stays out even when the branch lists it.
#[tokio::test]
async fn branch_added_commands_stay_worker_scope() {
    crate::mnemo2::test_budget::within_budget("branch_added_commands_stay_worker_scope", async move {
        let (root, _state, _config, team, worker_id, git) =
            check_run_fixture("scopeB01", &[LEAD_A, LEAD_B]).await;
        set_checks(root.path(), &[LEAD_A, LEAD_B], SCOPE_TABLE);
        let worker = team.worker(&worker_id).await.expect("worker");
        let branch_only = "mnemo-branch-d --version";
        let tip = commit_branch_checks(
            &git,
            &worker.worktree,
            &checks_toml(&[LEAD_A, LEAD_B, BRANCH_C, branch_only], ""),
            &[],
        );
        assert_eq!(
            team.check_list_at(&worker.worktree, &tip).await,
            vec![LEAD_A.to_string(), BRANCH_C.to_string(), branch_only.to_string()],
            "C and D are only the branch's here (the lead's list lacks them); B stays the lead's"
        );
        team.shutdown().await;
    })
    .await;
}

/// The merge gate asks for the scoped list only: a tip with every worker
/// command passed is mergeable though no lead-scope command ever passed on it.
#[tokio::test]
async fn the_merge_gate_ignores_lead_scope_commands() {
    crate::mnemo2::test_budget::within_budget("the_merge_gate_ignores_lead_scope_commands", async move {
        let (root, _state, _config, team, worker_id, _git) =
            check_run_fixture("scopeG01", &[LEAD_A, LEAD_B, BRANCH_C]).await;
        set_checks(root.path(), &[LEAD_A, LEAD_B, BRANCH_C], SCOPE_TABLE);
        let worker = team.worker(&worker_id).await.expect("worker");
        let tip = team.worker_tip(&worker).await.expect("tip");
        let commands = team.check_list_at(&worker.worktree, &tip).await;
        let passed = vec![WorkerCheck {
            name: LEAD_A.to_string(),
            status: "passed".into(),
            detail: None,
            tip: tip.clone(),
        }];
        assert_eq!(super::check_run::first_unpassed(&commands, &passed, &tip), None);
        assert_eq!(
            super::check_run::first_unpassed(&commands, &[], &tip),
            Some(&LEAD_A.to_string())
        );
        team.shutdown().await;
    })
    .await;
}

/// `on_request` belongs to the lead check: with a worker it is refused before
/// anything starts.
#[tokio::test]
async fn on_request_with_a_worker_is_refused() {
    crate::mnemo2::test_budget::within_budget("on_request_with_a_worker_is_refused", async move {
        let (_root, _state, _config, team, worker_id, _git) =
            check_run_fixture("scopeR01", &[LEAD_A]).await;
        let message = "on_request applies only to the lead check; omit worker_id.";
        assert_eq!(
            team.start_checks(Some(&worker_id), false, true).await.err().as_deref(),
            Some(message)
        );
        assert_eq!(
            team.run_checks_with(Some(&worker_id), true).await.err().as_deref(),
            Some(message)
        );
        team.shutdown().await;
    })
    .await;
}

/// A merge train skips a command whose `[paths]` match none of the files its
/// members' merges changed (the train tip against the lead tip).
#[tokio::test]
async fn a_train_skips_commands_no_member_change_touches() {
    crate::mnemo2::test_budget::within_budget("a_train_skips_commands_no_member_change_touches", async move {
        let (root, _state, _config, team, worker_id, git) =
            check_run_fixture("trainS01", &[LEAD_A, LEAD_B]).await;
        set_checks(
            root.path(),
            &[LEAD_A, LEAD_B],
            &format!("[paths]\n{LEAD_A:?} = [\"mnemo2/**\"]\n{LEAD_B:?} = [\"src/**\"]\n"),
        );
        let worker = team.worker(&worker_id).await.expect("worker");
        // The fixture worker already holds a change.txt commit: the base is its tip.
        let lead_tip = phase3::tip(&*team.git, &worker.worktree).await.expect("base tip");
        let train_tip = git.commit_files(&worker.worktree, "frontend", &[("mnemo2/src/a.svelte", "a\n")]);
        let changes = super::merge_train::train_changes(&*team.git, &worker.worktree, &lead_tip, &train_tip).await;
        assert!(changes.is_some(), "the train's changes are readable");
        let paths = super::spawn::load_check_paths(&team.workspace_root);
        let commands = vec![LEAD_A.to_string(), LEAD_B.to_string()];
        let reasons = super::check_run::skip_reasons(&commands, &paths, changes.as_deref());
        assert_eq!(reasons.iter().map(Option::is_some).collect::<Vec<_>>(), vec![false, true]);
        team.shutdown().await;
    })
    .await;
}

/// A train whose members changed only Markdown skips every command.
#[tokio::test]
async fn a_docs_only_train_skips_everything() {
    crate::mnemo2::test_budget::within_budget("a_docs_only_train_skips_everything", async move {
        let (root, _state, _config, team, worker_id, git) =
            check_run_fixture("trainS02", &[LEAD_A, LEAD_B]).await;
        set_checks(
            root.path(),
            &[LEAD_A, LEAD_B],
            &format!("[paths]\n{LEAD_A:?} = [\"mnemo2/**\"]\n{LEAD_B:?} = [\"src/**\"]\n"),
        );
        let worker = team.worker(&worker_id).await.expect("worker");
        // The fixture worker already holds a change.txt commit: the base is its tip.
        let lead_tip = phase3::tip(&*team.git, &worker.worktree).await.expect("base tip");
        let train_tip = git.commit_files(&worker.worktree, "docs", &[("NOTES.md", "notes\n")]);
        let changes = super::merge_train::train_changes(&*team.git, &worker.worktree, &lead_tip, &train_tip).await;
        let paths = super::spawn::load_check_paths(&team.workspace_root);
        let commands = vec![LEAD_A.to_string(), LEAD_B.to_string()];
        let reasons = super::check_run::skip_reasons(&commands, &paths, changes.as_deref());
        assert!(reasons.iter().all(Option::is_some), "{reasons:?}");
        // Unknown changes run everything.
        let unknown = super::check_run::skip_reasons(&commands, &paths, None);
        assert!(unknown.iter().all(Option::is_none));
        team.shutdown().await;
    })
    .await;
}

/// A Markdown-only change still runs the command whose `[paths]` globs claim a
/// changed path: the crates embed `mnemo2/plugin/**` Markdown that their tests
/// guard, so a SKILL.md edit is not documentation-only to that command. A
/// command without an entry, or whose globs match no changed path, keeps the
/// documentation-only skip.
#[test]
fn a_markdown_change_under_a_command_globs_runs_that_command() {
    crate::mnemo2::test_budget::within_budget_sync("a_markdown_change_under_a_command_globs_runs_that_command", move || {
        let root = tempfile::tempdir().expect("workspace");
        std::fs::create_dir_all(root.path().join(".coding")).expect(".coding");
        set_checks(
            root.path(),
            &[LEAD_A, LEAD_B],
            &format!("[paths]\n{LEAD_A:?} = [\"mnemo2/plugin/**\"]\n{LEAD_B:?} = [\"src/**\"]\n"),
        );
        let paths = super::spawn::load_check_paths(root.path());
        // BRANCH_C has no `[paths]` entry: a Markdown-only change still skips it.
        let commands = vec![LEAD_A.to_string(), LEAD_B.to_string(), BRANCH_C.to_string()];
        let markdown = |path: &str| phase3::ChangedPath {
            path: path.to_string(),
            old_path: None,
            kind: phase3::ChangeKind::Doc,
            binary: false,
            lines: 3,
        };

        // Markdown a command's globs claim runs that command, and only it.
        let skill = [markdown("mnemo2/plugin/skills/mnemo-lead/SKILL.md")];
        let reasons = super::check_run::skip_reasons(&commands, &paths, Some(&skill));
        assert_eq!(
            reasons.iter().map(Option::is_some).collect::<Vec<_>>(),
            vec![false, true, true],
            "{reasons:?}"
        );

        // Markdown no glob claims skips every command, entry or not.
        let guide = [markdown("docs/guide.md")];
        let reasons = super::check_run::skip_reasons(&commands, &paths, Some(&guide));
        assert!(reasons.iter().all(Option::is_some), "{reasons:?}");
    });
}

/// Mnemo's check run records one check per command on the tip it started at,
/// names the exit code and run time in the detail, and the notice reports
/// each command and the next move.
// Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn team_run_checks_records_every_command_on_the_tip() {
    let (_root, _state, _config, team, worker_id, _git) = check_run_fixture_on(TestGit::Real, 
        "runChecks01",
        &["git --version", "git rev-parse --verify refs/heads/nope", "git status"],
    )
    .await;
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&CliGit, &worker.worktree).await.expect("tip");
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
// Real-git tier: the check run spawns its commands (PowerShell on Windows), real processes that do not fit the budget in the parallel run.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn team_run_checks_discards_results_when_the_tip_moves() {
    let (_root, _state, config, team, worker_id, git) =
        check_run_fixture("runChecks02", &["git --version"]).await;
    let slots = hold_all_slots(config.path());
    let mut notices = team.subscribe_board();
    team.run_checks_tool(Some(&worker_id))
        .await
        .expect("the run starts");
    let worker = team.worker(&worker_id).await.expect("worker");
    // The fake refuses an empty commit, so the moving commit carries a file.
    git.commit_files(
        &worker.worktree,
        "the tip moves under the run",
        &[("moved.txt", "moved\n")],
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
// Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_clean_review_starts_the_missing_checks() {
    let (_root, _state, config, team, worker_id, _git) =
        check_run_fixture_on(TestGit::Real, "runChecks03", &["git --version", "git status"]).await;
    let slots = hold_all_slots(config.path());
    let mut notices = team.subscribe_board();
    let worker = team.worker(&worker_id).await.expect("worker");
    let tip = phase3::tip(&CliGit, &worker.worktree).await.expect("tip");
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
    crate::mnemo2::test_budget::within_budget("merge_waits_for_a_running_check_run", async move {
        let (_root, _state, _config, team, worker_id, _git) =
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
    })
    .await;
}

/// Without a worker the run goes to the lead checkout: the notice names the
/// lead branch and its tip, and nothing is recorded on any worker.
// Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn team_run_checks_without_a_worker_runs_in_the_lead_checkout() {
    let (root, _state, _config, team, worker_id, _git) =
        check_run_fixture_on(TestGit::Real, "runChecks05", &["git --version"]).await;
    let tip = phase3::tip(&CliGit, root.path()).await.expect("lead tip");
    let mut notices = team.subscribe_board();
    let answer = team
        .handle_lead_host_tool("team_run_checks", json!({}))
        .await;
    assert!(answer.success, "{answer:?}");
    let notice = drain_notice_within(
        &mut notices,
        "Mnemo ran the checks on wt/mnemo",
        std::time::Duration::from_secs(120),
    )
    .await
    .expect("the run ends with a notice");
    assert!(
        notice.contains(&format!(
            "Mnemo ran the checks on wt/mnemo at {}: 1 passed, 0 failed.",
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
    crate::mnemo2::test_budget::within_budget_sync("route_fix_brief_asks_for_narrow_tests", move || {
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
    });
}

/// A command that exits 0 but rewrites tracked files is not a passed check:
/// the pump's counting rule rejects it, Mnemo records it failed with the
/// reason, and the merge gate refuses because of it.
// Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn team_run_checks_does_not_count_a_command_that_changes_files() {
    let (_root, _state, _config, team, worker_id, _git) =
        check_run_fixture_on(TestGit::Real, "runChecks06", &["git mv change.txt moved.txt"]).await;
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
#[ignore = "real-git tier: the gated git check runs it"]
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

// ---------------------------------------------------------------------------
// Queued lead calls (plan 55ffe93e step 4): team_merge and team_route_fix wait
// behind a running check run or regression proof instead of refusing.
// ---------------------------------------------------------------------------

/// A check run fixture whose worker is reviewed at its tip with no checks
/// yet, and whose runtime holds its own handle (as an attached board gives
/// it), so a queued call can run later. Returns the fixture and the tip.
async fn queued_merge_fixture(id: &str) -> (CheckRunFixture, String) {
    let fixture = check_run_fixture(id, &[LEAD_A]).await;
    let team = &fixture.3;
    let worker_id = &fixture.4;
    let _ = team.usage_limits.team.set(Arc::downgrade(team));
    let worker = team.worker(worker_id).await.expect("worker");
    let tip = team.queue_tip(&worker).await.expect("tip");
    team.update_worker(worker_id, |current| {
        current.status = WorkerStatus::InReview;
        current.review = Some(ReviewRecord {
            summary: "reviewed".into(),
            tip: tip.clone(),
            reviewed_at_ms: 1,
            evidence: Some(evidence()),
            lane: None,
        });
    })
    .await;
    (fixture, tip)
}

/// What Mnemo's check run records when it ends: `LEAD_A` at `tip`.
async fn record_lead_a(team: &TeamRuntime, worker_id: &str, tip: &str, status: &str) {
    team.update_worker(worker_id, |current| {
        current.checks = vec![WorkerCheck {
            name: LEAD_A.to_string(),
            status: status.to_string(),
            detail: Some("run by Mnemo".into()),
            tip: tip.to_string(),
        }];
    })
    .await;
}

#[tokio::test]
async fn a_merge_during_a_check_run_is_queued_and_runs_after_it() {
    crate::mnemo2::test_budget::within_budget("a_merge_during_a_check_run_is_queued_and_runs_after_it", async move {
        let ((_root, _state, _config, team, worker_id, _git), tip) =
            queued_merge_fixture("queueMerge01").await;
        let run = team.check_runs.claim(&worker_id).expect("the run claims the worker");
        team.check_runs.note_run(&worker_id, &tip, &[LEAD_A.to_string()]);
        let mut notices = team.subscribe_board();
        let answer = team
            .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
            .await;
        assert!(answer.success, "{answer:?}");
        assert!(
            answer.output.starts_with(&format!(
                "queued: team_merge for {worker_id} runs when the check run finishes; its result arrives as a notice."
            )),
            "{}",
            answer.output
        );
        assert_eq!(team.worker(&worker_id).await.expect("worker").status, WorkerStatus::InReview);
        // The run passes and records its check, then releases the worker.
        record_lead_a(&team, &worker_id, &tip, "passed").await;
        drop(run);
        let notice = next_notice(&mut notices, "The queued team_merge").await;
        assert!(notice.starts_with(&format!("worker_id={worker_id}\n")), "{notice}");
        assert!(
            notice.contains(&format!("The queued team_merge for {worker_id} ran after the check run finished.")),
            "{notice}"
        );
        assert_eq!(team.worker(&worker_id).await.expect("worker").status, WorkerStatus::Merged);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_queued_merge_reports_a_failed_check_instead_of_merging() {
    crate::mnemo2::test_budget::within_budget("a_queued_merge_reports_a_failed_check_instead_of_merging", async move {
        let ((_root, _state, _config, team, worker_id, _git), tip) =
            queued_merge_fixture("queueMerge02").await;
        let run = team.check_runs.claim(&worker_id).expect("the run claims the worker");
        team.check_runs.note_run(&worker_id, &tip, &[LEAD_A.to_string()]);
        let mut notices = team.subscribe_board();
        let answer = team
            .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
            .await;
        assert!(answer.success, "{answer:?}");
        assert!(answer.output.starts_with("queued: team_merge"), "{}", answer.output);
        record_lead_a(&team, &worker_id, &tip, "failed").await;
        drop(run);
        let notice = next_notice(&mut notices, "The queued team_merge").await;
        assert!(
            notice.contains(&format!(
                "The queued team_merge for {worker_id} was refused after the check run finished: check '{LEAD_A}' has not passed on the merge-time tip"
            )),
            "{notice}"
        );
        assert!(notice.contains("Nothing was merged."), "{notice}");
        assert_eq!(team.worker(&worker_id).await.expect("worker").status, WorkerStatus::InReview);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_queued_merge_is_dropped_when_the_tip_moves() {
    crate::mnemo2::test_budget::within_budget("a_queued_merge_is_dropped_when_the_tip_moves", async move {
        let ((_root, _state, _config, team, worker_id, git), tip) =
            queued_merge_fixture("queueMerge03").await;
        let run = team.check_runs.claim(&worker_id).expect("the run claims the worker");
        team.check_runs.note_run(&worker_id, &tip, &[LEAD_A.to_string()]);
        let mut notices = team.subscribe_board();
        let answer = team
            .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
            .await;
        assert!(answer.success, "{answer:?}");
        assert!(answer.output.starts_with("queued: team_merge"), "{}", answer.output);
        let worker = team.worker(&worker_id).await.expect("worker");
        let moved = git.commit_files(&worker.worktree, "the tip moves", &[("moved.txt", "moved\n")]);
        record_lead_a(&team, &worker_id, &tip, "passed").await;
        drop(run);
        let notice = next_notice(&mut notices, "dropped the queued team_merge").await;
        assert!(
            notice.contains(&format!(
                "Mnemo dropped the queued team_merge for {worker_id}: its tip moved from {} to {}",
                &tip[..7],
                &moved[..7]
            )),
            "{notice}"
        );
        assert_eq!(team.worker(&worker_id).await.expect("worker").status, WorkerStatus::InReview);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_merge_during_the_regression_proof_is_queued() {
    crate::mnemo2::test_budget::within_budget("a_merge_during_the_regression_proof_is_queued", async move {
        let ((_root, _state, _config, team, worker_id, _git), tip) =
            queued_merge_fixture("queueMerge04").await;
        record_lead_a(&team, &worker_id, &tip, "passed").await;
        assert!(team.proving.hold_for_test(&worker_id));
        let mut notices = team.subscribe_board();
        let answer = team
            .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
            .await;
        assert!(answer.success, "{answer:?}");
        assert!(
            answer.output.starts_with(&format!(
                "queued: team_merge for {worker_id} runs when the regression proof finishes; its result arrives as a notice."
            )),
            "{}",
            answer.output
        );
        // Every other refusal stays immediate: a missing check is not queued.
        team.update_worker(&worker_id, |current| current.checks.clear()).await;
        let refused = team
            .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
            .await;
        assert!(!refused.success, "{refused:?}");
        assert!(refused.output.contains("no checks have passed"), "{}", refused.output);
        assert!(
            refused.output.contains(&format!(
                "The queued team_merge for {worker_id} is dropped: this call replaces it."
            )),
            "{}",
            refused.output
        );
        record_lead_a(&team, &worker_id, &tip, "passed").await;
        let again = team
            .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
            .await;
        assert!(again.success, "{again:?}");
        assert!(again.output.starts_with("queued: team_merge"), "{}", again.output);
        team.proving.release_for_test(&worker_id);
        let notice = next_notice(&mut notices, "The queued team_merge").await;
        assert!(
            notice.contains(&format!(
                "The queued team_merge for {worker_id} ran after the regression proof finished."
            )),
            "{notice}"
        );
        assert_eq!(team.worker(&worker_id).await.expect("worker").status, WorkerStatus::Merged);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_route_fix_during_a_check_run_is_delivered_after_it() {
    crate::mnemo2::test_budget::within_budget("a_route_fix_during_a_check_run_is_delivered_after_it", async move {
        let ((_root, _state, _config, team, worker_id, _git), tip) =
            queued_merge_fixture("queueFix01").await;
        // A worker that runs as a Claude Code agent: its fix round is recorded
        // without a session, and the lead passes the brief on.
        team.update_worker(&worker_id, |current| {
            current.claude_agent = Some("opus".into());
            current.findings = vec![open_finding("finding1")];
        })
        .await;
        let run = team.check_runs.claim(&worker_id).expect("the run claims the worker");
        team.check_runs.note_run(&worker_id, &tip, &[LEAD_A.to_string()]);
        let mut notices = team.subscribe_board();
        let answer = team
            .handle_lead_host_tool(
                "team_route_fix",
                json!({"worker_id": worker_id, "finding_id": "finding1"}),
            )
            .await;
        assert!(answer.success, "{answer:?}");
        assert!(
            answer.output.starts_with(&format!(
                "queued: team_route_fix for {worker_id} runs when the check run finishes; its result arrives as a notice."
            )),
            "{}",
            answer.output
        );
        let waiting = team.worker(&worker_id).await.expect("worker");
        assert_eq!(waiting.status, WorkerStatus::InReview);
        assert_eq!(waiting.fix_rounds, 0);
        // An unknown finding is refused at once, not queued.
        let refused = team
            .handle_lead_host_tool(
                "team_route_fix",
                json!({"worker_id": worker_id, "finding_id": "nope"}),
            )
            .await;
        assert!(!refused.success, "{refused:?}");
        assert!(refused.output.contains("unknown open finding 'nope'"), "{}", refused.output);
        let answer = team
            .handle_lead_host_tool(
                "team_route_fix",
                json!({"worker_id": worker_id, "finding_id": "finding1"}),
            )
            .await;
        assert!(answer.output.starts_with("queued: team_route_fix"), "{}", answer.output);
        drop(run);
        let notice = next_notice(&mut notices, "The queued team_route_fix").await;
        assert!(
            notice.contains(&format!(
                "The queued team_route_fix for {worker_id} ran after the check run finished."
            )),
            "{notice}"
        );
        assert!(notice.contains("start a new Agent"), "{notice}");
        let fixing = team.worker(&worker_id).await.expect("worker");
        assert_eq!(fixing.status, WorkerStatus::Fixing);
        assert_eq!(fixing.fix_rounds, 1);
        team.shutdown().await;
    })
    .await;
}

/// The run uses the configured core-operation list, like a worker session's
/// tool: a check command that is one of them is refused, not run.
// Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn mnemo_check_run_refuses_a_configured_core_operation() {
    let (_root, _state, config, team, worker_id, _git) =
        check_run_fixture_on(TestGit::Real, "runChecks07", &["git --version", "git status"]).await;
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
    crate::mnemo2::test_budget::within_budget("team_run_checks_refuses_a_dirty_checkout", async move {
        let (_root, _state, _config, team, worker_id, _git) =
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
    })
    .await;
}

/// A lead branch that moves while the lead run waits for a slot keeps the
/// run: the notice reports the snapshot tip's result and where the branch
/// has moved since.
// Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn the_lead_check_run_reports_a_moved_tip() {
    let (root, _state, config, team, _worker_id, _git) =
        check_run_fixture_on(TestGit::Real, "runChecks09", &["git --version"]).await;
    let tip = phase3::tip(&CliGit, root.path()).await.expect("lead tip");
    let slots = hold_all_slots(config.path());
    let mut notices = team.subscribe_board();
    team.run_checks_tool(None).await.expect("the run starts");
    run_git(
        root.path(),
        &["commit", "--allow-empty", "-m", "the lead moves under the run"],
    );
    let moved = phase3::tip(&CliGit, root.path()).await.expect("moved tip");
    drop(slots);
    let notice = drain_notice_within(
        &mut notices,
        "the lead branch has since moved to",
        std::time::Duration::from_secs(120),
    )
    .await
    .expect("the run says the lead branch moved");
    assert!(
        notice.contains(&format!(
            "Mnemo ran the checks on wt/mnemo at {}: 1 passed, 0 failed.",
            &tip[..8]
        )),
        "{notice}"
    );
    assert!(
        notice.contains(&format!("the lead branch has since moved to {}", &moved[..8])),
        "{notice}"
    );
    assert!(!notice.contains("run team_run_checks again"), "{notice}");
    team.shutdown().await;
}

/// A check run that panics still tells the lead, records nothing, and gives
/// the claim back, so the next request is accepted.
#[tokio::test]
async fn a_panicking_check_run_still_notifies() {
    crate::mnemo2::test_budget::within_budget("a_panicking_check_run_still_notifies", async move {
        let (_root, _state, _config, team, worker_id, _git) =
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
    })
    .await;
}

// --- team_stop drops the worker's check run (plan f8088ffd, step 25) ---

/// Mark `worker_id` reviewed at its current tip, so its run takes a seat a
/// merge train may fill.
async fn review_at_tip(team: &TeamRuntime, worker_id: &str) {
    let worker = team.worker(worker_id).await.expect("worker");
    let tip = phase3::tip(&*team.git, &worker.worktree).await.expect("tip");
    team.update_worker(worker_id, |worker| {
        worker.review = Some(ReviewRecord {
            summary: "reviewed".into(),
            tip: tip.clone(),
            reviewed_at_ms: 1,
            evidence: Some(evidence()),
            lane: None,
        });
    })
    .await;
}

/// A stopped worker's queued check run leaves the line: its train seat and
/// its place in the machine's line go, nothing runs, and the stop answer says
/// so. While it waited, team_run_checks said it was queued, not running.
#[tokio::test]
async fn stopping_a_queued_worker_drops_its_check_run() {
    crate::mnemo2::test_budget::within_budget("stopping_a_queued_worker_drops_its_check_run", async move {
        let (_root, _state, _config, team, worker_id, _git) =
            check_run_fixture("stopRun01", &["git --version"]).await;
        review_at_tip(&team, &worker_id).await;
        // Another local run holds the machine's turn.
        let (_blocker, _) = team.check_runs.enqueue("@blocker");
        let answer = team
            .run_checks_tool(Some(&worker_id))
            .await
            .expect("the run queues");
        assert!(answer.contains(", queued behind 1 check run(s)"), "{answer}");
        assert_eq!(team.check_runs.train.waiting_for_test(), vec![worker_id.clone()]);
        assert_eq!(
            team.run_checks_tool(Some(&worker_id))
                .await
                .expect_err("a second run is refused"),
            format!(
                "Mnemo has queued the checks for {worker_id}, queued behind 1 check run(s); wait for its notice."
            )
        );
        let stopped = team
            .handle_lead_host_tool("team_stop", json!({"worker_id": worker_id}))
            .await;
        assert!(stopped.success, "{stopped:?}");
        assert!(
            stopped
                .output
                .contains("Mnemo dropped its queued check run; nothing ran or was recorded."),
            "{}",
            stopped.output
        );
        assert!(team.check_runs.train.waiting_for_test().is_empty());
        assert!(!team.check_runs.is_active(&worker_id));
        eventually(|| async {
            (team.check_runs.queued_for_test() == vec!["@blocker".to_string()]).then_some(())
        })
        .await;
        let worker = team.worker(&worker_id).await.expect("worker");
        assert!(worker.checks.is_empty(), "{:?}", worker.checks);
        team.shutdown().await;
    })
    .await;
}

/// A stopped worker's running check run is cancelled: it records nothing,
/// and its claim, its place in line and the machine's check-run lock are
/// freed, so the next run gets its turn at once.
#[tokio::test]
async fn stopping_a_running_worker_cancels_its_check_run() {
    crate::mnemo2::test_budget::within_budget("stopping_a_running_worker_cancels_its_check_run", async move {
        let (_root, _state, config, team, worker_id, _git) =
            check_run_fixture("stopRun02", &["git --version"]).await;
        // The run gets its turn, then its command waits for a heavy slot.
        let _slots = hold_all_slots(config.path());
        let answer = team
            .run_checks_tool(Some(&worker_id))
            .await
            .expect("the run starts");
        assert!(!answer.contains("queued behind"), "{answer}");
        // Its turn came: the Checks view shows it running.
        eventually(|| async {
            team.check_runs
                .activity
                .snapshot()
                .running
                .is_some_and(|running| running.worker_ids == vec![worker_id.clone()])
                .then_some(())
        })
        .await;
        assert_eq!(
            team.run_checks_tool(Some(&worker_id)).await.err(),
            Some(super::check_run::check_run_error(&worker_id))
        );
        let stopped = team
            .handle_lead_host_tool("team_stop", json!({"worker_id": worker_id}))
            .await;
        assert!(stopped.success, "{stopped:?}");
        assert!(
            stopped
                .output
                .contains("Mnemo cancelled its running check run; nothing was recorded"),
            "{}",
            stopped.output
        );
        eventually(|| async {
            (team.check_runs.queued_for_test().is_empty() && !team.check_runs.is_active(&worker_id))
                .then_some(())
        })
        .await;
        let (mut next, ahead) = team.check_runs.enqueue("@next");
        assert_eq!(ahead, 0);
        tokio::time::timeout(std::time::Duration::from_secs(5), next.wait(config.path()))
            .await
            .expect("the next run gets the local turn and the machine's lock at once");
        let worker = team.worker(&worker_id).await.expect("worker");
        assert!(worker.checks.is_empty(), "{:?}", worker.checks);
        drop(next);
        team.shutdown().await;
    })
    .await;
}

/// The worker ids in the Checks view's queue, in line order.
fn activity_queue(team: &TeamRuntime) -> Vec<String> {
    team.check_runs
        .activity
        .snapshot()
        .queue
        .into_iter()
        .filter_map(|queued| queued.worker_id)
        .collect()
}

/// The Checks view follows a stop: a dropped queued run leaves its queue, and
/// a cancelled running run ends in its recent runs as cancelled, naming the
/// stopped worker, not as stopped unexpectedly.
#[tokio::test]
async fn a_cancelled_check_run_leaves_the_activity_queue_and_ends_as_cancelled() {
    crate::mnemo2::test_budget::within_budget("a_cancelled_check_run_leaves_the_activity_queue_and_ends_as_cancelled", async move {
        let (_root, _state, config, team, first, _git) =
            check_run_fixture("actStop1", &["git --version"]).await;
        let second = add_checked_worker(&team, "actStop2").await.id;
        // The first run gets its turn, then waits for a heavy slot.
        let _slots = hold_all_slots(config.path());
        team.run_checks_tool(Some(&first)).await.expect("the first run starts");
        eventually(|| async {
            let snapshot = team.check_runs.activity.snapshot();
            snapshot
                .running
                .is_some_and(|running| running.worker_ids == vec![first.clone()])
                .then_some(())
        })
        .await;
        team.run_checks_tool(Some(&second)).await.expect("the second run queues");
        assert_eq!(activity_queue(&team), vec![second.clone()]);

        let stopped = team
            .handle_lead_host_tool("team_stop", json!({"worker_id": second}))
            .await;
        assert!(stopped.output.contains("dropped its queued check run"), "{}", stopped.output);
        eventually(|| async { activity_queue(&team).is_empty().then_some(()) }).await;
        assert!(team.check_runs.activity.snapshot().running.is_some());

        let stopped = team
            .handle_lead_host_tool("team_stop", json!({"worker_id": first}))
            .await;
        assert!(stopped.output.contains("cancelled its running check run"), "{}", stopped.output);
        let recent = eventually(|| async {
            let snapshot = team.check_runs.activity.snapshot();
            snapshot.running.is_none().then_some(snapshot.recent)
        })
        .await;
        assert_eq!(recent.len(), 1, "{recent:?}");
        assert_eq!(recent[0].result, "cancelled");
        assert_eq!(recent[0].worker_ids, vec![first.clone()]);
        assert_eq!(
            recent[0].note.as_deref(),
            Some(format!("cancelled: {first} was stopped").as_str())
        );
        team.shutdown().await;
    })
    .await;
}

// --- The check queue survives a restart (plan f8088ffd, step 22) ---

/// The saved line of check runs: (worker id, train, running) per run.
fn saved_line(team: &TeamRuntime) -> Vec<(String, bool, bool)> {
    team.check_runs
        .saved
        .runs_for_test()
        .into_iter()
        .map(|run| (run.worker_id, run.train, run.running))
        .collect()
}

/// A restart queues the saved check runs again in their order: the one that
/// was running goes first and is marked restarted, a train run takes its seat
/// again, and the rest follow.
#[tokio::test]
async fn a_restart_requeues_the_check_queue_in_order() {
    crate::mnemo2::test_budget::within_budget("a_restart_requeues_the_check_queue_in_order", async move {
        let (root, state, config, team, first, git) =
            check_run_fixture("reqA0001", &["git --version"]).await;
        let second = add_checked_worker(&team, "reqB0002").await.id;
        let third = add_checked_worker(&team, "reqC0003").await.id;
        review_at_tip(&team, &second).await;
        // The first run gets its turn, then waits for a heavy slot.
        let slots = hold_all_slots(config.path());
        team.run_checks_tool(Some(&first)).await.expect("the first run starts");
        // Its turn came: the Checks view shows it running.
        eventually(|| async {
            team.check_runs
                .activity
                .snapshot()
                .running
                .is_some_and(|running| running.worker_ids == vec![first.clone()])
                .then_some(())
        })
        .await;
        assert_eq!(
            team.run_checks_tool(Some(&first)).await.err(),
            Some(super::check_run::check_run_error(&first))
        );
        for id in [&second, &third] {
            let answer = team.run_checks_tool(Some(id)).await.expect("the run queues");
            assert!(answer.contains("queued behind"), "{answer}");
        }
        assert_eq!(
            saved_line(&team),
            vec![
                (first.clone(), false, true),
                (second.clone(), true, false),
                (third.clone(), false, false)
            ]
        );
        let workers = team.records.lock().await.clone();
        team.shutdown().await;
        eventually(|| async { team.check_runs.queued_for_test().is_empty().then_some(()) }).await;
        drop(slots);
        // The restarted runs wait in line, so nothing runs here.
        let _lock = hold_check_run_lock(config.path());
        let restarted =
            open_test_team_with_config(&git, root.path(), state.path(), workers, config.path()).await;
        assert_eq!(
            restarted.check_runs.queued_for_test(),
            vec![first.clone(), second.clone(), third.clone()]
        );
        assert_eq!(restarted.check_runs.train.waiting_for_test(), vec![second.clone()]);
        assert_eq!(
            activity_queue(&restarted),
            vec![first.clone(), second.clone(), third.clone()],
            "the Checks view shows the restored line in order"
        );
        assert!(restarted.check_runs.was_restarted(&first));
        assert!(!restarted.check_runs.was_restarted(&second));
        assert_eq!(
            saved_line(&restarted),
            vec![
                (first.clone(), false, false),
                (second.clone(), true, false),
                (third.clone(), false, false)
            ]
        );
        restarted.shutdown().await;
    })
    .await;
}

/// A saved run whose worker moved on while Mnemo was down is dropped at the
/// restart: nothing is queued for it and the saved line forgets it.
#[tokio::test]
async fn a_run_for_a_changed_worker_is_dropped_after_restart() {
    crate::mnemo2::test_budget::within_budget("a_run_for_a_changed_worker_is_dropped_after_restart", async move {
        let (root, state, config, team, worker_id, git) =
            check_run_fixture("dropA001", &["git --version"]).await;
        let lock = hold_check_run_lock(config.path());
        team.run_checks_tool(Some(&worker_id)).await.expect("the run queues");
        assert_eq!(saved_line(&team), vec![(worker_id.clone(), false, false)]);
        let workers = team.records.lock().await.clone();
        team.shutdown().await;
        eventually(|| async { team.check_runs.queued_for_test().is_empty().then_some(()) }).await;
        // The worker commits again while Mnemo is down.
        let worktree = workers
            .iter()
            .find(|worker| worker.id == worker_id)
            .expect("worker")
            .worktree
            .clone();
        git.commit_files(&worktree, "later change", &[("later.txt", "later\n")]);
        let restarted =
            open_test_team_with_config(&git, root.path(), state.path(), workers, config.path()).await;
        assert!(restarted.check_runs.queued_for_test().is_empty());
        assert!(!restarted.check_runs.is_active(&worker_id));
        assert!(saved_line(&restarted).is_empty());
        let file = std::fs::read_to_string(
            state.path().join(super::check_queue::CHECK_QUEUE_FILE),
        )
        .expect("the saved line");
        assert!(!file.contains(&worker_id), "{file}");
        drop(lock);
        restarted.shutdown().await;
    })
    .await;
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

/// Set the machine's heavy-command limit in the fixture's config.
fn set_heavy_commands(config: &std::path::Path, slots: usize) {
    let path = config.join("config.toml");
    let mut text = std::fs::read_to_string(&path).expect("config.toml");
    text.push_str(&format!("\n[general.machine]\nheavy_commands = {slots}\n"));
    std::fs::write(&path, text).expect("config.toml");
}

/// Two full check runs on one machine run one after the other, even with heavy
/// slots to spare: the second waits for the first and says it is queued.
// Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn two_check_runs_run_one_after_the_other() {
    let marks = tempfile::tempdir().expect("marks dir");
    let command = recording_check(marks.path());
    let (_root, _state, config, team, first, _git) =
        check_run_fixture_on(TestGit::Real, "oneRun01", &[command.as_str()]).await;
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
// Real-git tier: the check run spawns its commands (PowerShell on Windows), real processes that do not fit the budget in the parallel run.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn queued_runs_start_in_arrival_order() {
    let marks = tempfile::tempdir().expect("marks dir");
    let command = recording_check(marks.path());
    let (_root, _state, config, team, first, _git) =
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
// Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_queued_worker_still_refuses_merge() {
    let (_root, _state, config, team, worker_id, _git) =
        check_run_fixture_on(TestGit::Real, "oneRun06", &["git --version"]).await;
    let lock = hold_check_run_lock(config.path());
    let mut notices = team.subscribe_board();
    team.run_checks_tool(Some(&worker_id))
        .await
        .expect("the run starts while the machine is held");
    assert_eq!(team.check_runs.queued_for_test(), vec![worker_id.clone()]);
    // Every refusal while it waits says so; once the run found the lock
    // held, the refusal names the lock.
    let waiting = format!(
        "Mnemo has queued the checks for {worker_id}, waiting for the machine's check-run lock; wait for its notice."
    );
    eventually(|| async {
        let refused = team
            .handle_lead_host_tool("team_merge", json!({"worker_id": worker_id}))
            .await;
        assert!(!refused.success, "{refused:?}");
        refused.output.contains(&waiting).then_some(())
    })
    .await;
    drop(lock);
    let notice = next_notice(&mut notices, "Mnemo ran the checks for").await;
    assert!(notice.contains("1 passed, 0 failed"), "{notice}");
    team.shutdown().await;
}

/// A run that panics leaves the machine's line: the next run is not queued
/// behind it and finishes.
// Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_panicking_run_frees_the_queue() {
    let (_root, _state, _config, team, worker_id, _git) =
        check_run_fixture_on(TestGit::Real, "oneRun07", &["git --version"]).await;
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
// Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_check_run_leaves_a_heavy_slot_for_workers() {
    let marks = tempfile::tempdir().expect("marks dir");
    let command = recording_check(marks.path());
    let (_root, _state, config, team, worker_id, _git) =
        check_run_fixture_on(TestGit::Real, "oneRun09", &[command.as_str()]).await;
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

// --- lead_run: one allow-listed command in the lead checkout (plan 8a3f8b06, step 1) ---

/// A lead_run command that is on neither list is refused, naming where to add
/// it, and nothing queues or runs.
#[tokio::test]
async fn lead_run_refuses_a_command_not_on_the_list() {
    crate::mnemo2::test_budget::within_budget("lead_run_refuses_a_command_not_on_the_list", async move {
            let (_root, _state, _config, team, _worker_id, _git) =
                check_run_fixture("leadRunRf1", &["git --version"]).await;
            let refused = team
                .handle_lead_host_tool("lead_run", json!({"command": "rm -rf target"}))
                .await;
            assert!(!refused.success, "{refused:?}");
            assert!(
                refused
                    .output
                    .contains("[lead_run] commands in .coding/checks.toml"),
                "{}",
                refused.output
            );
            assert!(team.check_activity().queue.is_empty());
            assert!(team.check_activity().running.is_none());
            assert!(team.check_runs.queued_for_test().is_empty());
            assert!(!team.check_runs.is_active("@lead-run"));
            team.shutdown().await;
        },
    )
    .await;
}

/// A command in `[lead_run] commands` runs in the lead checkout through the
/// check line: the call answers at once, the activity holds a run of kind
/// command and the notice reports the result.
#[tokio::test]
async fn lead_run_runs_an_allowed_command_and_sends_a_notice() {
    crate::mnemo2::test_budget::within_budget("lead_run_runs_an_allowed_command_and_sends_a_notice", async move {
            let (root, _state, _config, team, _worker_id, _git) =
                check_run_fixture("leadRunOk1", &[]).await;
            std::fs::write(
                root.path().join(".coding/checks.toml"),
                checks_toml(&[], "[lead_run]\ncommands = [\"git --version\"]\n"),
            )
            .expect("checks.toml");
            let mut notices = team.subscribe_board();
            let answer = team
                .handle_lead_host_tool("lead_run", json!({"command": "git --version"}))
                .await;
            assert!(answer.success, "{answer:?}");
            assert!(
                answer
                    .output
                    .contains("Mnemo is running `git --version` in the lead checkout"),
                "{}",
                answer.output
            );
            let notice =
                next_notice(&mut notices, "Mnemo ran `git --version` in the lead checkout").await;
            assert!(notice.contains("1 passed, 0 failed"), "{notice}");
            let snapshot = team.check_activity();
            let run = snapshot.recent.first().expect("the finished run is recent");
            assert_eq!(
                run.kind,
                crate::mnemo2::team::check_run::activity::CheckRunKind::Command
            );
            assert_eq!(run.result, "passed", "{notice}
{snapshot:#?}");
            assert!(team.check_runs.queued_for_test().is_empty());
            team.shutdown().await;
        },
    )
    .await;
}

/// At most one lead_run at a time: while the `@lead-run` claim is held, a
/// second call is refused.
#[tokio::test]
async fn lead_run_allows_one_at_a_time() {
    crate::mnemo2::test_budget::within_budget("lead_run_allows_one_at_a_time", async move {
        let (root, _state, _config, team, _worker_id, _git) =
            check_run_fixture("leadRun1At", &[]).await;
        std::fs::write(
            root.path().join(".coding/checks.toml"),
            checks_toml(&[], "[lead_run]\ncommands = [\"git --version\"]\n"),
        )
        .expect("checks.toml");
        let _held = team.check_runs.claim("@lead-run").expect("the key is free");
        let refused = team
            .lead_run_tool("git --version")
            .await
            .expect_err("a second lead_run is refused");
        assert!(refused.contains("already running a lead_run"), "{refused}");
        assert!(team.check_runs.queued_for_test().is_empty());
        team.shutdown().await;
    })
    .await;
}

/// A commit landing on the lead branch while a lead_run command runs does
/// not fail the run: lead_run runs without the head guard, so the result
/// follows the command's exit code and the commit stays on the branch.
#[tokio::test]
async fn lead_run_is_not_failed_by_a_commit_on_the_lead_branch() {
    crate::mnemo2::test_budget::within_budget("lead_run_is_not_failed_by_a_commit_on_the_lead_branch", async move {
            let (root, _state, _config, team, _worker_id, _git) =
                check_run_fixture_on(TestGit::Real, "leadRunHd1", &[]).await;
            let commit = "git -c user.name=test -c user.email=test@example.com commit --quiet --allow-empty -m landed";
            std::fs::write(
                root.path().join(".coding/checks.toml"),
                checks_toml(&[], &format!("[lead_run]\ncommands = [{commit:?}]\n")),
            )
            .expect("checks.toml");
            let before = phase3::git_value(root.path(), &["rev-parse", "HEAD"])
                .await
                .expect("lead HEAD before");
            let mut notices = team.subscribe_board();
            let answer = team
                .handle_lead_host_tool("lead_run", json!({"command": commit}))
                .await;
            assert!(answer.success, "{answer:?}");
            let notice = next_notice(&mut notices, "Mnemo ran `git -c user.name=test").await;
            assert!(notice.contains("1 passed, 0 failed"), "{notice}");
            let after = phase3::git_value(root.path(), &["rev-parse", "HEAD"])
                .await
                .expect("lead HEAD after");
            assert_ne!(after, before, "the commit stays on the lead branch");
            assert_eq!(
                phase3::git_value(root.path(), &["rev-parse", "--abbrev-ref", "HEAD"])
                    .await
                    .as_deref(),
                Ok("wt/mnemo"),
                "the lead is still on its branch"
            );
            team.shutdown().await;
        },
    )
    .await;
}

/// The `[lead_run]` table is read from checks.toml: an invalid command is
/// dropped, a valid one kept, and a file without the table gives nothing.
#[test]
fn load_lead_run_commands_drops_invalid_entries() {
    crate::mnemo2::test_budget::within_budget_sync("load_lead_run_commands_drops_invalid_entries", || {
            let root = tempfile::tempdir().expect("workspace");
            std::fs::create_dir_all(root.path().join(".coding")).expect("coding dir");
            std::fs::write(
                root.path().join(".coding/checks.toml"),
                "commands = [\"git --version\"]\n",
            )
            .expect("checks.toml");
            assert!(
                crate::mnemo2::team::check_run::load_lead_run_commands(root.path()).is_empty()
            );
            std::fs::write(
                root.path().join(".coding/checks.toml"),
                "commands = []\n[lead_run]\ncommands = [\"a | b\", \"git --version\"]\n",
            )
            .expect("checks.toml");
            assert_eq!(
                crate::mnemo2::team::check_run::load_lead_run_commands(root.path()),
                vec!["git --version".to_string()]
            );
        },
    );
}

// --- The Checks view: what the machine's check runs are doing (plan aea46158, step 1) ---

/// Named for the module filter: `cargo test --lib check_run` runs them.
mod check_run_activity {
    use super::*;
    use crate::mnemo2::team::check_run::activity::CheckRunKind;

    /// Poll the activity until `probe` returns `Some`, or the run it watches
    /// ends (`running` is gone after it was seen): then `None`, so a test fails
    /// on its assertion at once instead of at the polling deadline.
    async fn watch_running<T>(
        team: &TeamRuntime,
        probe: impl Fn(&crate::mnemo2::team::check_run::activity::RunningCheck) -> Option<T>,
    ) -> Option<T> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let mut seen = false;
        loop {
            let snapshot = team.check_activity();
            match snapshot.running.as_ref() {
                Some(running) => {
                    seen = true;
                    if let Some(value) = probe(running) {
                        return Some(value);
                    }
                }
                None if seen || !snapshot.recent.is_empty() => return None,
                None => {}
            }
            assert!(std::time::Instant::now() < deadline, "the run never showed");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// A run shows in the queue while it waits, then as the running one with
    /// the command that runs, then in the recent runs with each command.
    // Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the check run spawns real check commands"]
    async fn check_activity_tracks_a_single_run_through_its_commands() {
        let marks = tempfile::tempdir().expect("marks dir");
        let slow = recording_check(marks.path());
        let (_root, _state, config, team, worker_id, _git) = check_run_fixture_on(
            TestGit::Real,
            "actvRun1",
            &["git --version", slow.as_str()],
        )
        .await;
        let tip = phase3::tip(&CliGit, &team.worker(&worker_id).await.expect("worker").worktree)
            .await
            .expect("tip");
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        team.run_checks_tool(Some(&worker_id))
            .await
            .expect("the run starts");
        let waiting = team.check_activity();
        assert!(waiting.running.is_none(), "{waiting:?}");
        assert_eq!(waiting.queue.len(), 1, "{waiting:?}");
        assert_eq!(waiting.queue[0].worker_id.as_deref(), Some(worker_id.as_str()));
        assert_eq!(waiting.queue[0].kind, CheckRunKind::Worker);
        drop(lock);

        // While the slow second command runs: the first is done, the second runs.
        let running = watch_running(&team, |running| {
            (running.finished.len() == 1 && running.command_index != Some(0))
                .then(|| running.clone())
        })
        .await
        .expect("the run showed its second command while it ran");
        assert_eq!(running.kind, CheckRunKind::Worker);
        assert_eq!(running.worker_ids, vec![worker_id.clone()]);
        assert_eq!(running.tip.as_deref(), Some(tip.as_str()));
        assert_eq!(running.commands, vec!["git --version".to_string(), slow.clone()]);
        assert_eq!(running.command_index, Some(1), "{running:?}");
        assert_eq!(running.command.as_deref(), Some(slow.as_str()));
        assert_eq!(running.finished[0].command, "git --version");
        assert_eq!(running.finished[0].status, "passed");
        assert!(team.check_activity().queue.is_empty());

        next_notice(&mut notices, "Mnemo ran the checks for").await;
        let done = team.check_activity();
        assert!(done.running.is_none(), "{done:?}");
        assert_eq!(done.recent.len(), 1, "{done:?}");
        let run = &done.recent[0];
        assert_eq!(run.kind, CheckRunKind::Worker);
        assert_eq!(run.worker_ids, vec![worker_id.clone()]);
        assert_eq!(run.result, "passed");
        assert_eq!(run.commands.len(), 2, "{run:?}");
        for command in &run.commands {
            assert_eq!(command.status, "passed", "{command:?}");
            assert!(command.duration_ms.is_some(), "{command:?}");
        }
        assert!(run.commands[1].duration_ms.unwrap_or(0) >= 1500, "{run:?}");
        // The lead reads the same picture, without the output tail.
        let answer = team_status_answer(&team, json!({})).await;
        assert_eq!(answer["check_activity"]["recent"][0]["worker_ids"], json!([worker_id]));
        assert!(answer["check_activity"]["running"].is_null(), "{answer}");
        assert!(!answer.to_string().contains("output_tail"), "{answer}");
        team.shutdown().await;
    }

    /// Runs waiting behind a held machine are listed in arrival order, the
    /// lead checkout's among them, and each lands in the recent runs.
    // Real-git tier: the check run spawns its commands and hashes the tree with git_ops::content_tree, real git outside the seam.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the check run spawns real check commands"]
    async fn check_activity_queue_lists_waiting_runs_in_order() {
        let (_root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "actvQue2", &["git --version"]).await;
        let second = add_checked_worker(&team, "actvQue3").await;
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        team.run_checks_tool(Some(&first)).await.expect("first starts");
        team.run_checks_tool(None).await.expect("the lead run starts");
        team.run_checks_tool(Some(&second.id)).await.expect("second starts");
        let queue = team.check_activity().queue;
        assert_eq!(
            queue.iter().map(|queued| queued.worker_id.clone()).collect::<Vec<_>>(),
            vec![Some(first.clone()), None, Some(second.id.clone())]
        );
        assert_eq!(
            queue.iter().map(|queued| queued.kind).collect::<Vec<_>>(),
            vec![CheckRunKind::Worker, CheckRunKind::Lead, CheckRunKind::Worker]
        );
        assert!(queue.windows(2).all(|pair| pair[0].queued_ms <= pair[1].queued_ms));
        drop(lock);
        for _ in 0..3 {
            next_notice(&mut notices, "Mnemo ran the checks").await;
        }
        let done = eventually(|| async {
            let snapshot = team.check_activity();
            (snapshot.recent.len() == 3).then_some(snapshot)
        })
        .await;
        assert!(done.queue.is_empty(), "{done:?}");
        // Newest first: the reverse of the line's order.
        assert_eq!(
            done.recent.iter().map(|run| run.kind).collect::<Vec<_>>(),
            vec![CheckRunKind::Worker, CheckRunKind::Lead, CheckRunKind::Worker]
        );
        assert_eq!(done.recent[0].worker_ids, vec![second.id.clone()]);
        assert!(done.recent[1].lead_tip.is_some(), "{:?}", done.recent[1]);
        assert_eq!(done.recent[2].worker_ids, vec![first.clone()]);
        team.shutdown().await;
    }

    /// A run that panics in the middle of its commands still leaves "now" and
    /// lands in the recent runs as failed.
    #[tokio::test]
    async fn a_panicking_run_lands_in_recent_as_failed() {
        crate::mnemo2::test_budget::within_budget("a_panicking_run_lands_in_recent_as_failed", async move {
        let (_root, _state, _config, team, worker_id, _git) =
            check_run_fixture("actvPan4", &["git --version"]).await;
        team.check_runs
            .activity
            .panic_at_command
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let mut notices = team.subscribe_board();
        team.run_checks_tool(Some(&worker_id))
            .await
            .expect("the run starts");
        next_notice(&mut notices, "stopped unexpectedly").await;
        let done = eventually(|| async {
            let snapshot = team.check_activity();
            (!snapshot.recent.is_empty()).then_some(snapshot)
        })
        .await;
        assert!(done.running.is_none(), "{done:?}");
        let run = &done.recent[0];
        assert_eq!(run.worker_ids, vec![worker_id.clone()]);
        assert_eq!(run.result, "failed");
        assert_eq!(run.note.as_deref(), Some("the check run stopped unexpectedly"));
        team.shutdown().await;
        })
        .await;
    }
}

