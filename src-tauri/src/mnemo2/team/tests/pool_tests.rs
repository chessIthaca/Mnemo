//! Pool checkouts, screenshots, detached pools and merge tip pinning.
use super::*;
/// A record persisted before the review turn count existed decodes with the
/// unknown value, and the repeat rule never fires on that unknown — even
/// when the worker has since taken a turn.
#[tokio::test]
async fn legacy_review_rounds_without_a_turn_count_never_escalate() {
    crate::mnemo2::test_budget::within_budget("legacy_review_rounds_without_a_turn_count_never_escalate", async move {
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
    })
    .await;
}


async fn make_worker_reviewable(git: &TestGit, team: &TeamRuntime, worker: &WorkerRecord) {
    let file = format!("merged-{}.txt", worker.id);
    let tip = git.commit_files(&worker.worktree, "worker change", &[(&file, "merged\n")]);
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
    crate::mnemo2::test_budget::within_budget("two_live_workers_get_different_pool_checkouts", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;

        let first = provision_pool_worker(&team, "poola0001").await;
        let second = provision_pool_worker(&team, "poolb0001").await;
        let third = provision_pool_worker(&team, "poolc0001").await;

        for (worker, name) in [(&first, "pool-1"), (&second, "pool-2"), (&third, "pool-3")] {
            assert_eq!(worker.worktree.file_name().and_then(|name| name.to_str()), Some(name));
            assert!(worker.worktree.join(".git").is_file());
        }
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn concurrent_dispatches_never_share_a_pool() {
    crate::mnemo2::test_budget::within_budget("concurrent_dispatches_never_share_a_pool", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;

        let (first, second) = tokio::join!(
            provision_pool_worker(&team, "conca0001"),
            provision_pool_worker(&team, "concb0001"),
        );

        assert_ne!(first.worktree, second.worktree);
        assert!(first.worktree.join(".git").is_file());
        assert!(second.worktree.join(".git").is_file());
        team.shutdown().await;
    })
    .await;
}


#[tokio::test]
async fn a_merged_workers_pool_is_reused_by_the_next_dispatch() {
    crate::mnemo2::test_budget::within_budget("a_merged_workers_pool_is_reused_by_the_next_dispatch", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        git.write_exclude(root.path(), "target/\nnode_modules/\n");
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let first = provision_pool_worker(&team, "mergea0001").await;
        let pool = first.worktree.clone();
        std::fs::create_dir_all(pool.join("target")).expect("target cache");
        std::fs::write(pool.join("target/warm.txt"), "warm\n").expect("warm cache");
        std::fs::create_dir_all(pool.join(".coding/tmp")).expect("leftover dir");
        std::fs::write(pool.join(".coding/tmp/stale.txt"), "stale\n").expect("ignored leftover");
        make_worker_reviewable(&git, &team, &first).await;

        let merged = team.merge(&first.id).await.expect("merge pool worker");
        assert!(merged.worktree.as_os_str().is_empty());
        assert!(pool.exists());
        let detached = git
            .as_git()
            .current_branch(&pool)
            .await
            .expect("detached pool HEAD");
        assert_eq!(detached, None, "the released pool is detached");
        assert_eq!(
            std::fs::read_to_string(pool.join("target/warm.txt")).expect("cache survives"),
            "warm\n"
        );
        assert!(
            !branch_exists(git.as_git(), root.path(), &first.branch).await,
            "the merged worker branch is deleted"
        );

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
        let team = open_test_team(&git, root.path(), state.path(), saved.workers.clone()).await;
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
            mnemo::app::worktrees::current_branch(git.as_git(), &pool).await.expect("reused pool branch"),
            second.branch
        );
        team.shutdown().await;
    })
    .await;
}

/// The regression for a Landed worker's screenshots: the checkout is released
/// on merge, the next dispatch reuses and cleans the pool folder, and the
/// preview must still open the screenshot from Mnemo's own archive.
#[tokio::test]
async fn a_merged_workers_screenshot_still_opens() {
    crate::mnemo2::test_budget::within_budget("a_merged_workers_screenshot_still_opens", async move {
        let git = TestGit::fake();
        // The screenshot is untracked: `ls-files` lists nothing under its folder.
        git.as_fake().stub_run(&["ls-files"], "");
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        git.write_exclude(root.path(), "target/\nnode_modules/\n");
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let first = provision_pool_worker(&team, "shotsa0001").await;
        let pool = first.worktree.clone();
        // The offscreen browser writes its PNG inside the worker's checkout.
        let relative = ".coding/browser/screenshots/shot-1.png";
        let screenshot = pool.join(relative);
        std::fs::create_dir_all(screenshot.parent().expect("screenshot folder"))
            .expect("screenshot folder");
        std::fs::write(&screenshot, b"\x89PNG\r\n\x1a\nreal worker screenshot")
            .expect("worker screenshot");
        make_worker_reviewable(&git, &team, &first).await;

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
        let team = open_test_team(&git, root.path(), state.path(), saved.workers).await;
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
    })
    .await;
}

#[tokio::test]
async fn deleting_a_worker_removes_its_screenshot_archive() {
    crate::mnemo2::test_budget::within_budget("deleting_a_worker_removes_its_screenshot_archive", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.write_exclude(root.path(), "target/\nnode_modules/\n");
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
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
    })
    .await;
}

#[tokio::test]
async fn deleting_a_failed_worker_discards_and_frees_its_pool() {
    crate::mnemo2::test_budget::within_budget("deleting_a_failed_worker_discards_and_frees_its_pool", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.write_exclude(root.path(), "target/\n");
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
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
    })
    .await;
}


#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn legacy_agent_checkouts_still_merge_and_delete() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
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
        &TestGit::Real,
        root.path(),
        state.path(),
        vec![mergeable.clone(), failed.clone()],
    )
    .await;
    make_worker_reviewable(&TestGit::Real, &team, &mergeable).await;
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
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_dirty_free_pool_is_never_reused() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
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
    let team = open_test_team(&TestGit::Real, root.path(), state.path(), Vec::new()).await;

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
    crate::mnemo2::test_budget::within_budget("a_pool_held_by_another_record_is_blocked_in_preview_and_deletion", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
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
        assert!(branch_exists(git.as_git(), root.path(), &first.branch).await);
        assert_eq!(
            mnemo::app::worktrees::current_branch(git.as_git(), &first.worktree).await.expect("unchanged pool branch"),
            first.branch
        );
        team.shutdown().await;
    })
    .await;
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
#[ignore = "real-git tier: the gated git check runs it"]
async fn retry_after_a_lost_detach_save_persists_and_reuses_the_pool() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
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
    release_pool_checkout(&CliGit, root.path().to_path_buf(), pool.clone(), stale.branch.clone())
        .await
        .expect("detach before the lost save");
    stale.worktree = pool.clone();
    stale.status = WorkerStatus::Merged;
    stale.error = Some(format!("{WORKTREE_CLEANUP_ERROR}: simulated lost save"));

    let team = open_test_team(&TestGit::Real, root.path(), state.path(), vec![stale.clone()]).await;

    assert!(team.worker(&stale.id).await.expect("retried worker").worktree.as_os_str().is_empty());
    assert_saved_worktree_empty(state.path(), &stale.id);
    let next = provision_pool_worker(&team, "retrynext01").await;
    assert_eq!(next.worktree, pool);
    team.shutdown().await;
}


#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn merging_recovery_after_a_lost_detach_save_persists_and_reuses_the_pool() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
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
    let tip = phase3::tip(&CliGit, &pool).await.expect("worker tip");
    run_git(
        root.path(),
        &["merge", "--no-ff", &stale.branch, "-m", "merge worker"],
    );
    release_pool_checkout(&CliGit, root.path().to_path_buf(), pool.clone(), stale.branch.clone())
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

    let team = open_test_team(&TestGit::Real, root.path(), state.path(), vec![stale.clone()]).await;

    let recovered = team.worker(&stale.id).await.expect("recovered worker");
    assert_eq!(recovered.status, WorkerStatus::Merged);
    assert!(recovered.worktree.as_os_str().is_empty());
    assert_saved_worktree_empty(state.path(), &stale.id);
    let next = provision_pool_worker(&team, "recovnext01").await;
    assert_eq!(next.worktree, pool);
    team.shutdown().await;
}


#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn workspace_cleanup_after_a_lost_detach_save_persists_and_reuses_the_pool() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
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
    release_pool_checkout(&CliGit, root.path().to_path_buf(), pool.clone(), stale.branch.clone())
        .await
        .expect("detach before the lost save");
    stale.worktree = pool.clone();
    stale.status = WorkerStatus::Stopped;
    let persistence = TeamPersistence::new(state.path());
    persistence
        .save(&PersistedTeam {
            workers: vec![stale.clone()],
            slots: Some(2),
            finished_kept: None,
            usage: ProjectUsage::default(),
        })
        .expect("save stale cleanup record");

    let report = cleanup_workspace(
        &CliGit,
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
    let team = open_test_team(&TestGit::Real, root.path(), state.path(), saved.workers).await;
    let next = provision_pool_worker(&team, "cleannext01").await;
    assert_eq!(next.worktree, pool);
    team.shutdown().await;
}


#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_dirty_detached_pool_keeps_its_merged_record() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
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

    let team = open_test_team(&TestGit::Real, root.path(), state.path(), vec![stale.clone()]).await;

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
    crate::mnemo2::test_budget::within_budget("a_missing_held_pool_still_reserves_its_index", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        std::fs::create_dir_all(root.path().join(".worktrees/pool-1")).expect("pool-1 folder");
        let mut held = worker(root.path(), "heldpool01");
        held.worktree = root.path().join(".worktrees/pool-2");
        held.status = WorkerStatus::Failed;
        assert!(!held.worktree.exists());
        let team = open_test_team(&git, root.path(), state.path(), vec![held.clone()]).await;

        let next = provision_pool_worker(&team, "nextpool01").await;

        assert_eq!(next.worktree, root.path().join(".worktrees/pool-3"));
        assert!(!held.worktree.exists(), "the held missing pool is not recreated");
        team.shutdown().await;
    })
    .await;
}


async fn assert_detached_pool_can_be_deleted(dirty: bool) {
    let git = TestGit::fake();
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&git, root.path());
    let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
    let worker_id = if dirty { "detachdirty1" } else { "detachclean1" };
    let failed = provision_pool_worker(&team, worker_id).await;
    team.update_worker(&failed.id, |worker| worker.status = WorkerStatus::Failed)
        .await;
    let pool = failed.worktree.clone();
    release_pool_checkout(git.as_git(), root.path().to_path_buf(), pool.clone(), failed.branch.clone())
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
    assert!(!branch_exists(git.as_git(), root.path(), &failed.branch).await);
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
async fn a_detached_failed_worker_pool_can_be_deleted_clean_and_reused() {
    crate::mnemo2::test_budget::within_budget("a_detached_failed_worker_pool_can_be_deleted_clean_and_reused", async move {
        assert_detached_pool_can_be_deleted(false).await;
    })
    .await;
}

#[tokio::test]
async fn a_detached_failed_worker_pool_can_be_deleted_dirty_and_reused() {
    crate::mnemo2::test_budget::within_budget("a_detached_failed_worker_pool_can_be_deleted_dirty_and_reused", async move {
        assert_detached_pool_can_be_deleted(true).await;
    })
    .await;
}


#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn retry_save_failure_is_best_effort_for_the_merge_caller() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    let team = open_test_team(&TestGit::Real, root.path(), state.path(), Vec::new()).await;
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
    release_pool_checkout(&CliGit, root.path().to_path_buf(), pool.clone(), stale.branch.clone())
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
#[ignore = "real-git tier: the gated git check runs it"]
async fn an_unregistered_pool_is_left_alone_and_never_touches_the_lead_edit() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    let pool = root.path().join(".worktrees/pool-1");
    std::fs::create_dir_all(&pool).expect("plain unregistered pool");
    std::fs::write(pool.join("marker.txt"), "keep\n").expect("pool marker");
    let mut failed = worker(root.path(), "unregpool01");
    failed.worktree = pool.clone();
    failed.status = WorkerStatus::Failed;
    run_git(root.path(), &["branch", &failed.branch]);
    std::fs::write(root.path().join("README.md"), "uncommitted lead edit\n")
        .expect("lead edit");
    let team = open_test_team(&TestGit::Real, root.path(), state.path(), vec![failed.clone()]).await;

    let preview = team
        .deletion_preview(std::slice::from_ref(&failed.id))
        .await
        .expect("unregistered pool preview");
    assert!(preview[0].blocked.is_none());
    assert!(preview[0].pool && preview[0].checkout);
    let release = release_pool_checkout(
        &CliGit,
        root.path().to_path_buf(),
        pool.clone(),
        failed.branch.clone(),
    )
    .await
    .expect_err("unregistered release refuses");
    assert!(release.contains("registered"), "{release}");
    let discard = discard_and_release_pool_checkout(
        &CliGit,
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
    assert!(!branch_exists(&CliGit, root.path(), &failed.branch).await);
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
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_detached_pool_behind_its_branch_refuses_to_merge() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let team = open_test_team(&TestGit::Real, root.path(), state.path(), Vec::new()).await;
    let worker = provision_pool_worker(&team, "mergeguard1").await;
    make_worker_reviewable(&TestGit::Real, &team, &worker).await;
    let reviewed_tip = phase3::tip(&CliGit, &worker.worktree).await.expect("reviewed tip A");
    std::fs::write(worker.worktree.join("branch-b.txt"), "B\n").expect("branch B change");
    run_git(&worker.worktree, &["add", "branch-b.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "branch advances to B"]);
    let branch_tip = phase3::tip(&CliGit, &worker.worktree).await.expect("branch tip B");
    assert_ne!(reviewed_tip, branch_tip);
    run_git(
        &worker.worktree,
        &["switch", "--detach", &reviewed_tip],
    );
    let lead_tip = phase3::tip(&CliGit, root.path()).await.expect("lead tip before refusal");

    let error = team.merge(&worker.id).await.expect_err("detached A cannot merge B");

    assert_eq!(
        error,
        "the worker checkout is not on its branch; refusing to merge"
    );
    assert_eq!(
        phase3::tip(&CliGit, root.path()).await.expect("lead tip after refusal"),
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
    crate::mnemo2::test_budget::within_budget("merge_tip_pins_the_reviewed_commit_after_the_branch_advances", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let checkout = root.path().join(".worktrees/tip-worker");
        let branch = "wt/agent-immutable01";
        git.worktree_add(root.path(), &checkout, branch, "wt/mnemo");
        std::fs::write(checkout.join("a.txt"), "reviewed A\n").expect("reviewed change");
        git.commit_paths(&checkout, "reviewed A", &["a.txt"]);
        let reviewed = phase3::tip(git.as_git(), &checkout).await.expect("reviewed tip");
        std::fs::write(checkout.join("b.txt"), "later B\n").expect("later change");
        git.commit_paths(&checkout, "later B", &["b.txt"]);
        let later = phase3::tip(git.as_git(), &checkout).await.expect("later branch tip");

        let outcome = merge_tip(git.as_git(), root.path(), &reviewed, "merge exact reviewed tip")
            .await
            .expect("run exact-tip merge");
        assert!(
            matches!(outcome, mnemo::project::git_seam::MergeOutcome::Merged { .. }),
            "{outcome:?}"
        );

        assert_eq!(git.resolve(root.path(), "HEAD^2"), reviewed);
        assert_eq!(git.resolve(root.path(), branch), later);
        assert!(!root.path().join("b.txt").exists(), "later B is not merged");
    })
    .await;
}


#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn unregistered_pool_is_rejected_before_worker_cleanliness_or_tip_probes() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "guardorder1");
    worker.worktree = root.path().join(".worktrees/pool-1");
    worker.status = WorkerStatus::InReview;
    std::fs::create_dir_all(&worker.worktree).expect("plain pool folder");
    // If merge probes this folder before checking registration, Git fails on
    // this malformed gitfile instead of returning the registration refusal.
    std::fs::write(worker.worktree.join(".git"), "not a gitfile\n").expect("invalid gitfile");
    run_git(root.path(), &["branch", &worker.branch]);
    let lead_tip = phase3::tip(&CliGit, root.path()).await.expect("lead tip");
    let team = open_test_team(&TestGit::Real, root.path(), state.path(), vec![worker.clone()]).await;

    let error = team.merge(&worker.id).await.expect_err("unregistered pool refused");

    assert!(error.contains("not a registered worktree"), "{error}");
    assert!(!error.contains("gitfile"), "worker Git was probed first: {error}");
    assert_eq!(phase3::tip(&CliGit, root.path()).await.expect("unchanged lead"), lead_tip);
    assert_eq!(
        team.worker(&worker.id).await.expect("unchanged worker").status,
        WorkerStatus::InReview
    );
    team.shutdown().await;
}

