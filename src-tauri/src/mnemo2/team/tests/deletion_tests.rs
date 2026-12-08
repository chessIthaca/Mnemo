//! Deleting workers and checkouts: trash sweep, merge-close errors, merged-branch deletion and sweeps, stuck checkouts, mnemo1 worktrees.
use super::*;
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_half_removed_checkout_is_finished_after_merge() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    let worker = worker(root.path(), "00000001000000000001");
    provision_agent_worktree(
        &CliGit,
        root.path().to_path_buf(),
        worker.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the worker checkout");
    deregister_worktree(root.path(), &worker.id);
    assert!(worker.worktree.join(".git").is_file());

    cleanup_agent_worktree(&CliGit, root.path(), &worker, &[], state.path())
        .await
        .expect("finish removing the half-removed checkout");

    assert!(!worker.worktree.exists());
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_leftover_checkout_does_not_block_deleting_its_worker() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    let dangling = worker(root.path(), "00000001000000000001");
    provision_agent_worktree(
        &CliGit,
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
        &TestGit::Real,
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
                tier: worker.tier.clone(),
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
#[ignore = "real-git tier: the gated git check runs it"]
async fn delete_workers_continues_past_a_failed_worker() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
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
        &TestGit::Real,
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
    assert!(!branch_exists(&CliGit, root.path(), &first.branch).await);
    assert!(!branch_exists(&CliGit, root.path(), &third.branch).await);
    assert!(stuck.worktree.exists());
    assert!(branch_exists(&CliGit, root.path(), &stuck.branch).await);
    team.shutdown().await;
}

/// A deleted worker's checkout is renamed away with one move and its
/// worktree registration is pruned, so the delete flow never waits for
/// the file-by-file removal of a large checkout. The renamed folder is
/// removed by the trash sweep.
#[tokio::test]
async fn a_deleted_checkout_is_renamed_to_trash_and_deregistered() {
    crate::mnemo2::test_budget::within_budget("a_deleted_checkout_is_renamed_to_trash_and_deregistered", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let first = worker(root.path(), "00000001000000000001");
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            first.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        let team = open_test_team(&git, root.path(), state.path(), vec![first.clone()]).await;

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
            !checkout_is_registered(git.as_git(), root.path(), &first.worktree)
                .await
                .expect("worktree registry"),
            "the renamed checkout is deregistered"
        );
        assert!(!branch_exists(git.as_git(), root.path(), &first.branch).await);
        // The renamed folder leaves the trash with the sweep.
        sweep_trash(root.path()).await;
        assert!(trash_entries(root.path()).is_empty());
        team.shutdown().await;
    })
    .await;
}

/// The trash sweep removes every renamed-away checkout folder, one
/// locked folder never keeping the others.
#[tokio::test]
async fn the_trash_sweep_removes_renamed_checkouts() {
    crate::mnemo2::test_budget::within_budget("the_trash_sweep_removes_renamed_checkouts", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        init_git(&git, root.path());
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
    })
    .await;
}

/// The streamed preview emits one update per worker as each finishes,
/// while the returned previews stay in request order.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn deletion_preview_streams_each_worker_as_it_checks() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    let first = worker(root.path(), "00000001000000000001");
    let second = worker(root.path(), "00000002000000000002");
    for record in [&first, &second] {
        run_git(root.path(), &["branch", &record.branch, "main"]);
        std::fs::create_dir_all(&record.worktree).expect("checkout folder");
    }
    let team = open_test_team(
        &TestGit::Real,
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
    crate::mnemo2::test_budget::within_budget("a_held_checkout_falls_back_to_the_foreground_removal_and_reports_it", async move {
        let git = TestGit::fake();
        use std::os::windows::fs::OpenOptionsExt;

        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let held = worker(root.path(), "00000001000000000001");
        let other = worker(root.path(), "00000002000000000002");
        for record in [&held, &other] {
            provision_agent_worktree(
                git.as_git(),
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
            &git,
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
    })
    .await;
}

#[tokio::test]
async fn leftover_removal_never_leaves_the_worker_folder() {
    crate::mnemo2::test_budget::within_budget("leftover_removal_never_leaves_the_worker_folder", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let outside = tempfile::tempdir().expect("outside");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let leftover = worker(root.path(), "00000001000000000001");
        std::fs::create_dir_all(&leftover.worktree).expect("leftover checkout");
        std::fs::write(leftover.worktree.join("fragment.txt"), "leftover\n")
            .expect("leftover file");
        let sibling = root.path().join(".worktrees").join("keep.txt");
        std::fs::write(&sibling, "keep\n").expect("sibling file");
        let main_marker = root.path().join("README.md");
        let original_main = std::fs::read(&main_marker).expect("main checkout marker");

        cleanup_agent_worktree(git.as_git(), root.path(), &leftover, &[], state.path())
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
        let error = cleanup_agent_worktree(git.as_git(), root.path(), &linked, &[], state.path())
            .await
            .expect_err("a junction or symlink at the checkout path is refused");
        assert!(error.contains("refus"), "unexpected error: {error}");
        assert!(linked.worktree.exists());
        assert_eq!(
            std::fs::read_to_string(&outside_marker).expect("outside marker survives"),
            "outside\n"
        );
    })
    .await;
}

#[tokio::test]
async fn stop_close_error_is_persisted_and_retryable() {
    crate::mnemo2::test_budget::within_budget("stop_close_error_is_persisted_and_retryable", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let worker = worker(root.path(), "00000001000000000001");
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            worker.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision worker");
        let team = open_test_team(&git, root.path(), state.path(), vec![worker.clone()]).await;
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
    })
    .await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn merge_close_error_returns_to_review_and_retries_cleanup() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000001000000000001");
    worker.status = WorkerStatus::InReview;
    provision_agent_worktree(
        &CliGit,
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&CliGit, &worker.worktree).await.expect("worker tip");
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
    let team = open_test_team(&TestGit::Real, root.path(), state.path(), vec![worker.clone()]).await;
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
        branch_exists(&CliGit, root.path(), &worker.branch).await,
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
    assert!(!branch_exists(&CliGit, root.path(), &worker.branch).await);
    team.shutdown().await;
}

#[tokio::test]
async fn merge_closes_a_live_session_before_finishing_its_checkout() {
    crate::mnemo2::test_budget::within_budget("merge_closes_a_live_session_before_finishing_its_checkout", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let mut worker = worker(root.path(), "00000001000000000001");
        worker.status = WorkerStatus::InReview;
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            worker.id.clone(),
            "wt/mnemo".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
        git.commit_paths(&worker.worktree, "worker change", &["merged.txt"]);
        let tip = phase3::tip(git.as_git(), &worker.worktree).await.expect("worker tip");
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
        let team = open_test_team(&git, root.path(), state.path(), vec![worker.clone()]).await;
        let session = team
            .spawn_worker_session(WorkerSessionSpec {
                model: None,
                reasoning_effort: None,
                worktree: worker.worktree.clone(),
                resume: None,
                kind: "implementation".to_string(),
                tier: worker.tier.clone(),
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
    })
    .await;
}

/// A clean merge deletes the worker's branch with Git's safe delete, and
/// the merge commit keeps the reviewed tip as its second parent, so the
/// work is still there without the branch ref.
#[tokio::test]
async fn merge_deletes_the_merged_branch_and_keeps_the_work() {
    crate::mnemo2::test_budget::within_budget("merge_deletes_the_merged_branch_and_keeps_the_work", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let mut worker = worker(root.path(), "00000001000000000001");
        worker.status = WorkerStatus::InReview;
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            worker.id.clone(),
            "wt/mnemo".to_string(),
        )
        .await
        .expect("provision worker");
        std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
        git.commit_paths(&worker.worktree, "worker change", &["merged.txt"]);
        let tip = phase3::tip(git.as_git(), &worker.worktree).await.expect("worker tip");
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
        let team = open_test_team(&git, root.path(), state.path(), vec![worker.clone()]).await;
        assert!(branch_exists(git.as_git(), root.path(), &worker.branch).await);

        let merged = team.merge(&worker.id).await.expect("merge");

        assert_eq!(merged.status, WorkerStatus::Merged);
        assert_eq!(merged.error, None);
        assert!(!worker.worktree.exists());
        assert!(
            !branch_exists(git.as_git(), root.path(), &worker.branch).await,
            "the merge deletes the worker branch"
        );
        let commit = merged
            .merge
            .as_ref()
            .expect("the merge record")
            .commit
            .clone();
        assert_eq!(
            git.resolve(root.path(), &format!("{commit}^2")),
            tip,
            "the merge commit keeps the reviewed tip as its second parent"
        );
        assert!(git.as_git().is_ancestor(root.path(), &tip, "HEAD").await.expect("is-ancestor"));
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn delete_merged_branch_deletes_a_fully_merged_branch() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let worker = worker(root.path(), "00000001000000000001");
    run_git(root.path(), &["branch", &worker.branch, "main"]);

    assert_eq!(delete_merged_branch(&CliGit, root.path(), &worker).await, Ok(true));
    assert!(!branch_exists(&CliGit, root.path(), &worker.branch).await);
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn delete_merged_branch_refuses_a_branch_that_is_not_fully_merged() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let worker = worker(root.path(), "00000001000000000001");
    run_git(root.path(), &["checkout", "-b", &worker.branch]);
    std::fs::write(root.path().join("unmerged.txt"), "unmerged\n").expect("worker file");
    run_git(root.path(), &["add", "unmerged.txt"]);
    run_git(root.path(), &["commit", "-m", "unmerged work"]);
    run_git(root.path(), &["checkout", "wt/mnemo"]);

    let deleted = delete_merged_branch(&CliGit, root.path(), &worker).await;

    assert!(
        deleted.is_err(),
        "Git refuses to delete an unmerged branch: {deleted:?}"
    );
    assert!(branch_exists(&CliGit, root.path(), &worker.branch).await);
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn delete_merged_branch_skips_a_branch_the_worker_does_not_own() {
    let root = tempfile::tempdir().expect("workspace");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut other = worker(root.path(), "00000001000000000001");
    other.branch = "wt/other".to_string();
    run_git(root.path(), &["branch", "wt/other", "main"]);

    assert_eq!(delete_merged_branch(&CliGit, root.path(), &other).await, Ok(false));
    assert!(branch_exists(&CliGit, root.path(), "wt/other").await);

    let missing = worker(root.path(), "00000002000000000002");
    assert_eq!(delete_merged_branch(&CliGit, root.path(), &missing).await, Ok(false));
}

/// The leftover branch of an earlier merged worker — its checkout already
/// gone — is deleted by the next merge's sweep.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_later_merge_sweeps_an_earlier_merged_workers_leftover_branch() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let early = merged_worker(root.path(), "00000001000000000001");
    run_git(root.path(), &["branch", &early.branch, "main"]);
    let mut worker = worker(root.path(), "00000002000000000002");
    worker.status = WorkerStatus::InReview;
    provision_agent_worktree(
        &CliGit,
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&CliGit, &worker.worktree).await.expect("worker tip");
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
        open_test_team(&TestGit::Real, root.path(), state.path(), vec![early.clone(), worker.clone()]).await;

    let merged = team.merge(&worker.id).await.expect("merge");

    assert_eq!(merged.status, WorkerStatus::Merged);
    assert!(!branch_exists(&CliGit, root.path(), &worker.branch).await);
    assert!(
        !branch_exists(&CliGit, root.path(), &early.branch).await,
        "the sweep deletes the earlier merged worker's leftover branch"
    );
    assert_eq!(team.worker(&early.id).await.expect("early worker").error, None);
    team.shutdown().await;
}

/// The sweep keeps every branch it must not touch: a reverted merge, an
/// unreleased checkout, and a branch with commits that never reached the
/// lead branch.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn the_sweep_keeps_reverted_held_and_unmerged_branches() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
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
        &CliGit,
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
    run_git(&worker.worktree, &["add", "merged.txt"]);
    run_git(&worker.worktree, &["commit", "-m", "worker change"]);
    let tip = phase3::tip(&CliGit, &worker.worktree).await.expect("worker tip");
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
        &TestGit::Real,
        root.path(),
        state.path(),
        vec![reverted.clone(), held.clone(), unmerged.clone(), worker.clone()],
    )
    .await;

    let merged = team.merge(&worker.id).await.expect("merge");

    assert_eq!(merged.status, WorkerStatus::Merged);
    assert!(!branch_exists(&CliGit, root.path(), &worker.branch).await);
    assert!(
        branch_exists(&CliGit, root.path(), &reverted.branch).await,
        "a reverted merge keeps its branch"
    );
    assert!(
        branch_exists(&CliGit, root.path(), &held.branch).await,
        "a checkout that is still there keeps its branch"
    );
    assert!(
        branch_exists(&CliGit, root.path(), &unmerged.branch).await,
        "commits outside the lead branch keep the branch"
    );
    team.shutdown().await;
}

/// A worker parked in review at one exact, reviewed tip, ready to merge.
async fn ready_to_merge(git: &TestGit, root: &std::path::Path, id: &str) -> WorkerRecord {
    let mut worker = worker(root, id);
    worker.status = WorkerStatus::InReview;
    provision_agent_worktree(
        git.as_git(),
        root.to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision worker");
    let tip = git.commit_files(&worker.worktree, "worker change", &[("merged.txt", "merged\n")]);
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
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_later_merge_retries_an_earlier_merged_workers_stuck_checkout() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let outside = tempfile::tempdir().expect("outside");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut early = merged_worker(root.path(), "00000001000000000001");
    let note = format!("{WORKTREE_CLEANUP_ERROR}: could not remove leftover checkout: held");
    early.error = Some(note.clone());
    run_git(root.path(), &["branch", &early.branch, "main"]);
    let worker = ready_to_merge(&TestGit::Real, root.path(), "00000002000000000002").await;
    // A link at the checkout path is refused by the cleanup, so the note
    // survives the open-time retry exactly like a checkout something held
    // on an earlier run. The worker above was provisioned first, so
    // `.worktrees` exists.
    create_directory_link(&early.worktree, outside.path());
    let team =
        open_test_team(&TestGit::Real, root.path(), state.path(), vec![early.clone(), worker.clone()]).await;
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
        !branch_exists(&CliGit, root.path(), &early.branch).await,
        "the sweep deletes the branch the stuck checkout was blocking"
    );
    assert!(!branch_exists(&CliGit, root.path(), &worker.branch).await);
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
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_stuck_checkout_that_still_cannot_be_removed_keeps_its_note_and_branch() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    let outside = tempfile::tempdir().expect("outside");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut early = merged_worker(root.path(), "00000001000000000001");
    let note = format!("{WORKTREE_CLEANUP_ERROR}: could not remove leftover checkout: held");
    early.error = Some(note.clone());
    run_git(root.path(), &["branch", &early.branch, "main"]);
    let worker = ready_to_merge(&TestGit::Real, root.path(), "00000002000000000002").await;
    std::fs::write(outside.path().join("keep.txt"), "outside\n").expect("outside file");
    create_directory_link(&early.worktree, outside.path());
    let team =
        open_test_team(&TestGit::Real, root.path(), state.path(), vec![early.clone(), worker.clone()]).await;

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
        branch_exists(&CliGit, root.path(), &early.branch).await,
        "the stuck checkout keeps its branch"
    );
    team.shutdown().await;
}

/// The retry only touches merged workers whose error is one of the
/// checkout-cleanup notes; any other error leaves the checkout alone.
#[tokio::test]
async fn the_retry_ignores_a_merged_worker_whose_error_is_not_a_checkout_note() {
    crate::mnemo2::test_budget::within_budget("the_retry_ignores_a_merged_worker_whose_error_is_not_a_checkout_note", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let mut early = merged_worker(root.path(), "00000001000000000001");
        early.error = Some("something else needs attention".to_string());
        git.branch(root.path(), &early.branch, Some("main"));
        let worker = ready_to_merge(&git, root.path(), "00000002000000000002").await;
        let team =
            open_test_team(&git, root.path(), state.path(), vec![early.clone(), worker.clone()]).await;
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
    })
    .await;
}

/// App start retries a checkout a previous run could not remove, clears the
/// note and sweeps the branch the stuck checkout was blocking.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn open_retries_a_stuck_checkout_left_by_an_earlier_run() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut early = merged_worker(root.path(), "00000001000000000001");
    early.error = Some(format!(
        "{WORKTREE_CLEANUP_ERROR}: could not remove leftover checkout: held"
    ));
    run_git(root.path(), &["branch", &early.branch, "main"]);
    std::fs::create_dir_all(&early.worktree).expect("leftover checkout");
    std::fs::write(early.worktree.join("fragment.txt"), "leftover\n")
        .expect("leftover file");

    let team = open_test_team(&TestGit::Real, root.path(), state.path(), vec![early.clone()]).await;

    assert!(
        !early.worktree.exists(),
        "the open-time retry removes the leftover checkout"
    );
    assert_eq!(team.worker(&early.id).await.expect("early worker").error, None);
    assert!(
        !branch_exists(&CliGit, root.path(), &early.branch).await,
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
    crate::mnemo2::test_budget::within_budget("audit_merge_is_refused_even_while_the_audit_is_busy", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let mut audit = worker(root.path(), "00000001000000000002");
        audit.kind = "audit".to_string();
        audit.audit_target = Some("00000001000000000001".to_string());
        audit.status = WorkerStatus::Working;
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            audit.id.clone(),
            "wt/mnemo".to_string(),
        )
        .await
        .expect("provision the audit checkout");
        let team = open_test_team(&git, root.path(), state.path(), vec![audit.clone()]).await;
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
    })
    .await;
}

#[test]
fn porcelain_worktree_paths_are_nul_delimited_and_fail_closed() {
    crate::mnemo2::test_budget::within_budget_sync("porcelain_worktree_paths_are_nul_delimited_and_fail_closed", move || {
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
    });
}

/// The retired Mnemo1 app (deleted 2026-11-11) left `runall-*` worktrees and
/// `wt/runall-*` branches in the same `.worktrees/` directory; Mnemo2's cleanup
/// only ever acts on its own `agent-*` records and refuses anything else, even
/// a forged record. The legacy checkout is built with plain git — no Mnemo2
/// code path may recreate it.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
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
        &CliGit,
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


/// The lead's `team_delete` preview lists what deleting a worker would remove
/// — branch, checkout, unmerged commits, uncommitted work — and deletes
/// nothing (plan 9d256baa step 4).
#[tokio::test]
async fn team_delete_previews_without_deleting() {
    crate::mnemo2::test_budget::within_budget(
        "team_delete_previews_without_deleting",
        async move {
            let git = TestGit::fake();
            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            init_git(&git, root.path());
            let record = worker(root.path(), "00000001000000000001");
            provision_agent_worktree(
                git.as_git(),
                root.path().to_path_buf(),
                record.id.clone(),
                "main".to_string(),
            )
            .await
            .expect("provision the worker checkout");
            let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;

            let answer = team
                .handle_lead_host_tool(
                    "team_delete",
                    json!({"worker_ids": [record.id.clone()], "preview": true}),
                )
                .await;

            assert!(answer.success, "{}", answer.output);
            let line = answer.output.lines().next().expect("one line").to_string();
            assert!(
                line.starts_with(&format!("{}: branch {}", record.id, record.branch)),
                "{line}"
            );
            assert!(line.contains("0 unmerged commit(s)"), "{line}");
            assert!(line.contains("uncommitted work no"), "{line}");
            assert!(line.ends_with("can be deleted"), "{line}");
            let rows = answer.data.expect("the rows");
            assert_eq!(rows[0]["worker_id"], json!(record.id));
            assert_eq!(rows[0]["unmerged_commits"], json!(0));
            // The preview deleted nothing.
            assert!(team.worker(&record.id).await.is_ok());
            assert!(record.worktree.exists());
            assert!(branch_exists(git.as_git(), root.path(), &record.branch).await);
            team.shutdown().await;
        },
    )
    .await;
}

/// Unmerged work is refused without `discard_work`, and the same call with it
/// deletes the worker and its branch (plan 9d256baa step 4).
#[tokio::test]
async fn team_delete_refuses_unmerged_work_without_discard() {
    crate::mnemo2::test_budget::within_budget(
        "team_delete_refuses_unmerged_work_without_discard",
        async move {
            let git = TestGit::fake();
            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            init_git(&git, root.path());
            let record = worker(root.path(), "00000001000000000001");
            provision_agent_worktree(
                git.as_git(),
                root.path().to_path_buf(),
                record.id.clone(),
                "main".to_string(),
            )
            .await
            .expect("provision the worker checkout");
            std::fs::write(record.worktree.join("change.txt"), "change\n").expect("worker change");
            git.as_git()
                .stage(&record.worktree, &["change.txt"])
                .await
                .expect("stage the worker change");
            git.as_git()
                .commit(&record.worktree, "worker change")
                .await
                .expect("commit the worker change");
            let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;

            let refused = team
                .handle_lead_host_tool("team_delete", json!({"worker_ids": [record.id.clone()]}))
                .await;

            assert!(!refused.success, "{}", refused.output);
            assert!(
                refused.output.contains("confirm discarding it"),
                "{}",
                refused.output
            );
            assert!(team.worker(&record.id).await.is_ok());
            assert!(branch_exists(git.as_git(), root.path(), &record.branch).await);

            let deleted = team
                .handle_lead_host_tool(
                    "team_delete",
                    json!({"worker_ids": [record.id.clone()], "discard_work": true}),
                )
                .await;

            assert!(deleted.success, "{}", deleted.output);
            assert_eq!(deleted.output, format!("deleted {}", record.id));
            assert!(team.worker(&record.id).await.is_err());
            assert!(!branch_exists(git.as_git(), root.path(), &record.branch).await);
            team.shutdown().await;
        },
    )
    .await;
}

/// A stopped worker with no unmerged work and no uncommitted file loses its
/// record, checkout and branch through the lead tool (plan 9d256baa step 4).
#[tokio::test]
async fn team_delete_removes_a_stopped_worker_and_its_branch() {
    crate::mnemo2::test_budget::within_budget(
        "team_delete_removes_a_stopped_worker_and_its_branch",
        async move {
            let git = TestGit::fake();
            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            init_git(&git, root.path());
            let record = worker(root.path(), "00000001000000000001");
            provision_agent_worktree(
                git.as_git(),
                root.path().to_path_buf(),
                record.id.clone(),
                "main".to_string(),
            )
            .await
            .expect("provision the worker checkout");
            let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;

            let answer = team
                .handle_lead_host_tool("team_delete", json!({"worker_ids": [record.id.clone()]}))
                .await;

            assert!(answer.success, "{}", answer.output);
            assert_eq!(answer.output, format!("deleted {}", record.id));
            assert!(team.worker(&record.id).await.is_err());
            assert!(!record.worktree.exists());
            assert!(!branch_exists(git.as_git(), root.path(), &record.branch).await);
            team.shutdown().await;
        },
    )
    .await;
}

/// An id with no worker is reported on its own and does not keep the rest of
/// the batch from being deleted (plan 9d256baa step 4).
#[tokio::test]
async fn team_delete_reports_an_unknown_id_without_failing_the_rest() {
    crate::mnemo2::test_budget::within_budget(
        "team_delete_reports_an_unknown_id_without_failing_the_rest",
        async move {
            let git = TestGit::fake();
            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            init_git(&git, root.path());
            let record = worker(root.path(), "00000001000000000001");
            provision_agent_worktree(
                git.as_git(),
                root.path().to_path_buf(),
                record.id.clone(),
                "main".to_string(),
            )
            .await
            .expect("provision the worker checkout");
            let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;
            let unknown = "00000002000000000002";

            let answer = team
                .handle_lead_host_tool(
                    "team_delete",
                    json!({"worker_ids": [record.id.clone(), unknown]}),
                )
                .await;

            assert!(!answer.success, "{}", answer.output);
            assert!(
                answer.output.contains(&format!("deleted {}", record.id)),
                "{}",
                answer.output
            );
            assert!(
                answer
                    .output
                    .contains(&format!("{unknown}: no worker {unknown}")),
                "{}",
                answer.output
            );
            assert!(team.worker(&record.id).await.is_err());
            assert!(!branch_exists(git.as_git(), root.path(), &record.branch).await);
            team.shutdown().await;
        },
    )
    .await;
}

/// One legacy checkout on a detached HEAD fails only its own worker: the rest
/// of the batch is still deleted (plan 9d256baa step 4).
#[tokio::test]
async fn a_detached_legacy_checkout_fails_only_its_own_worker() {
    crate::mnemo2::test_budget::within_budget(
        "a_detached_legacy_checkout_fails_only_its_own_worker",
        async move {
            let git = TestGit::fake();
            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            init_git(&git, root.path());
            let detached = worker(root.path(), "00000001000000000001");
            let fine = worker(root.path(), "00000002000000000002");
            for record in [&detached, &fine] {
                provision_agent_worktree(
                    git.as_git(),
                    root.path().to_path_buf(),
                    record.id.clone(),
                    "main".to_string(),
                )
                .await
                .expect("provision the worker checkout");
            }
            git.as_git()
                .switch_detach(&detached.worktree, Some("main"))
                .await
                .expect("detach the legacy checkout");
            let team = open_test_team(
                &git,
                root.path(),
                state.path(),
                vec![detached.clone(), fine.clone()],
            )
            .await;

            let answer = team
                .handle_lead_host_tool(
                    "team_delete",
                    json!({"worker_ids": [detached.id.clone(), fine.id.clone()]}),
                )
                .await;

            assert!(!answer.success, "{}", answer.output);
            let lines: Vec<&str> = answer.output.lines().collect();
            assert_eq!(lines.len(), 2, "{}", answer.output);
            assert!(lines[0].contains("detached HEAD"), "{}", answer.output);
            assert_eq!(lines[1], format!("deleted {}", fine.id));
            // Only the detached worker survives, with its branch.
            assert!(team.worker(&detached.id).await.is_ok());
            assert!(branch_exists(git.as_git(), root.path(), &detached.branch).await);
            assert!(team.worker(&fine.id).await.is_err());
            team.shutdown().await;
        },
    )
    .await;
}

/// A worker deleted with a queued check run cancels it, so nothing later runs
/// against a checkout that is gone (plan 9d256baa step 4).
#[tokio::test]
async fn deleting_a_worker_cancels_its_queued_check_run() {
    crate::mnemo2::test_budget::within_budget(
        "deleting_a_worker_cancels_its_queued_check_run",
        async move {
            let git = TestGit::fake();
            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            init_git(&git, root.path());
            let record = worker(root.path(), "00000001000000000001");
            provision_agent_worktree(
                git.as_git(),
                root.path().to_path_buf(),
                record.id.clone(),
                "main".to_string(),
            )
            .await
            .expect("provision the worker checkout");
            let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;
            assert!(
                team.check_runs.hold_for_test(&record.id),
                "the check run claims the worker"
            );

            let outcome = team
                .delete_workers(std::slice::from_ref(&record.id), false)
                .await
                .expect("delete the worker");

            assert!(outcome.results[0].error.is_none(), "{:?}", outcome.results);
            assert!(
                team.check_runs.is_cancelled(&record.id),
                "the worker's check run is cancelled, not left behind"
            );
            assert!(team.worker(&record.id).await.is_err());
            team.shutdown().await;
        },
    )
    .await;
}
