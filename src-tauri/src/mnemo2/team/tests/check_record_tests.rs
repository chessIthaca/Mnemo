//! Workspace cleanup, the check allow-list, counted checks and `run_checks` recording.
use super::*;

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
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
        &CliGit,
        root.to_path_buf(),
        "clean001".to_string(),
        "wt/test".to_string(),
    )
    .await
    .expect("clean worktree");
    let (dirty_path, dirty_branch) = provision_agent_worktree(
        &CliGit,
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
            finished_kept: None,
            usage: ProjectUsage::default(),
        })
        .expect("ledger");

    let report = cleanup_workspace(
        &CliGit,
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

// Real-git tier: it needs git mv renames and checkout -- in a real status.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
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
    phase3::require_clean_lead(&CliGit, root, "lead")
        .await
        .expect("plans are ignored");
    let strict = phase3::require_clean(&CliGit, root, "worker")
        .await
        .expect_err("strict check");
    assert!(strict.contains("must be clean"), "{strict}");

    // Knowledge records are lead bookkeeping too; a source change still
    // blocks.
    std::fs::write(root.join(".coding/knowledge/note.md"), "note").expect("knowledge");
    phase3::require_clean_lead(&CliGit, root, "lead")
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
    phase3::require_clean_lead(&CliGit, root, "lead")
        .await
        .expect("OpenSpec specs and archives are lead bookkeeping too");
    std::fs::remove_dir_all(root.join(".coding/openspec")).expect("remove OpenSpec dir");
    std::fs::write(root.join("file.txt"), "changed").expect("change source");
    phase3::require_clean_lead(&CliGit, root, "lead")
        .await
        .expect_err("source change");
    lifecycle_git(root, &["checkout", "--", "file.txt"]);
    // A rename out of the plans dir is not a plan-only change.
    lifecycle_git(root, &["mv", ".coding/plans/renamed.md", "stolen.md"]);
    phase3::require_clean_lead(&CliGit, root, "lead")
        .await
        .expect_err("rename out of plans");
}

async fn worker_check_fixture(
    id: &str,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    TeamRuntime,
    WorkerRecord,
    TestGit,
) {
    let git = TestGit::Real;
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&git, root.path());
    git.create_branch(root.path(), "wt/mnemo");
    let worker = worker(root.path(), id);
    provision_agent_worktree(
        git.as_git(),
        root.path().to_path_buf(),
        id.to_string(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker worktree");
    let team = open_test_team(&git, root.path(), state.path(), vec![worker.clone()]).await;
    (root, state, team, worker, git)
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
        &CliGit,
        &team.merge_lock,
        &worker.id,
        worker.generation,
        &mut observations,
    )
    .await;
}

#[test]
fn check_allow_list_comes_only_from_valid_lead_root_config() {
    crate::mnemo2::test_budget::within_budget_sync("check_allow_list_comes_only_from_valid_lead_root_config", move || {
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
    });
}

#[test]
fn counted_check_accepts_only_allow_listed_unchanging_runs() {
    crate::mnemo2::test_budget::within_budget_sync("counted_check_accepts_only_allow_listed_unchanging_runs", move || {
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
    });
}

// Real-git tier: it compares phase3::content_tree trees, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_worker_run_check_on_the_committed_tree_is_recorded() {
    let (_root, _state, team, worker, _git) = worker_check_fixture("workercheck1").await;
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
    let tip = phase3::tip(&CliGit, &worker.worktree).await.expect("worker tip");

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

// Real-git tier: it compares phase3::content_tree trees, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_check_run_before_a_later_edit_is_not_recorded() {
    let (_root, _state, team, worker, _git) = worker_check_fixture("workercheck2").await;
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

// Real-git tier: it compares phase3::content_tree trees, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_failed_foreign_or_unmeasured_run_is_not_recorded() {
    let (_root, _state, team, worker, _git) = worker_check_fixture("workercheck3").await;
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

// Real-git tier: it compares phase3::content_tree trees, real git outside the seam.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_lead_check_with_the_same_name_still_replaces_it() {
    let (_root, _state, team, worker, _git) = worker_check_fixture("workercheck4").await;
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
// Real-git tier: the worker's shell and run_checks tools spawn real commands and hash the tree with real git.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_real_shell_check_run_records_a_check_at_turn_end() {
    let (root, _state, _config, team, mut events, _git) = report_streak_team_on(TestGit::Real, vec![tool_call_batch(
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
    let tip = phase3::tip(&CliGit, &finished.worktree).await.expect("worker tip");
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
    crate::mnemo2::test_budget::within_budget_sync("run_checks_result_counts_each_passing_check", move || {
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
    });
}

/// A run_checks entry that changed the tree, never exited (`exit_code: null`,
/// a killed check), or could not be measured records nothing.
#[test]
fn run_checks_tree_change_is_not_counted() {
    crate::mnemo2::test_budget::within_budget_sync("run_checks_tree_change_is_not_counted", move || {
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
    });
}

/// A real `run_checks` tool call rides the whole pump path like a counted
/// `shell` run: the worker session executes every allow-listed check for real,
/// and the finished turn records each passing one against the committed tip.
// Real-git tier: the worker's shell and run_checks tools spawn real commands and hash the tree with real git.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_real_run_checks_run_records_every_passing_check_at_turn_end() {
    let (root, _state, _config, team, mut events, _git) = report_streak_team_on(TestGit::Real, vec![tool_call_batch(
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
    let tip = phase3::tip(&CliGit, &finished.worktree).await.expect("worker tip");
    for check in &finished.checks {
        assert_eq!(check.status, "passed", "{:?}", finished.checks);
        assert_eq!(check.tip, tip, "{:?}", finished.checks);
        let detail = check.detail.as_deref().expect("worker detail");
        assert!(detail.contains("run by the worker"), "{detail}");
    }
    team.shutdown().await;
}

