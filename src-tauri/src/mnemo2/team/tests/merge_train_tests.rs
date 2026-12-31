//! The nested `merge_train` module: several reviewed workers checked in one run.
use super::*;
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
        phase3::tip(&CliGit, &worker.worktree).await.expect("worker tip")
    }

    /// Collect lead notices until, for each `(worker id, needle)`, one notice for
    /// that worker contains the needle. Returns every notice seen, in order.
    /// The 300 s bound only turns a run that never notifies into a failure; a
    /// loaded machine running the whole suite must never fail a correct run.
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        while !complete(&texts) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match tokio::time::timeout(left, receiver.recv()).await {
                Ok(Ok(BoardSignal::Notice { text, .. })) => texts.push(text),
                Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    panic!("the board closed; notices so far: {texts:#?}")
                }
                Err(_) => panic!("not every notice of {wanted:?} came within 300 s: {texts:#?}"),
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

    /// Two reviewed workers waiting behind a held machine are checked together:
    /// each one's checks carry its own tip and the train detail, and team_merge
    /// accepts both.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn two_waiting_workers_pass_as_one_train_and_both_can_merge() {
        let (root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "train01", &["git --version", "git status"]).await;
        let second = add_checked_worker(&team, "train02").await;
        let first = team.worker(&first).await.expect("worker");
        let first_tip = phase3::tip(&CliGit, &first.worktree).await.expect("tip");
        let second_tip = phase3::tip(&CliGit, &second.worktree).await.expect("tip");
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
            let view = team.reconcile_view().await;
            let member = view["workers"]
                .as_array()
                .and_then(|workers| {
                    workers.iter().find(|member| member["id"] == worker.id.as_str())
                })
                .expect("the member in the view");
            assert_eq!(
                member["check_run"]["tip"].as_str(),
                Some(tip.as_str()),
                "its check_run names its own tip: {member}"
            );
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
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_conflicting_worker_leaves_the_train_and_runs_alone() {
        let (root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "train03", &["git --version"]).await;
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

    /// Two reviewed workers re-queued with team_run_checks behind a held
    /// machine are checked together, as their missing-check runs would be.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn explicit_runs_for_two_reviewed_workers_form_one_train() {
        let (_root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "trainX01", &["git --version"]).await;
        let first = team.worker(&first).await.expect("worker");
        let second = add_checked_worker(&team, "trainX02").await;
        // Reviewed at their tips without a team_review, so no missing-check
        // run starts on its own: only the explicit runs below queue.
        for worker in [&first, &second] {
            let tip = phase3::tip(&CliGit, &worker.worktree).await.expect("tip");
            team.update_worker(&worker.id, |current| {
                current.review = Some(ReviewRecord {
                    summary: "reviewed".into(),
                    tip,
                    reviewed_at_ms: 1,
                    evidence: Some(evidence()),
                    lane: None,
                });
            })
            .await;
        }
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        for worker in [&first, &second] {
            let answer = team
                .handle_lead_host_tool("team_run_checks", json!({"worker_id": worker.id}))
                .await;
            assert!(answer.success, "{answer:?}");
        }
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
        for worker in [&first, &second] {
            let notice = &texts[find_notice_in(&texts, &worker.id, "on merge train").expect("notice")];
            assert!(notice.contains("1 passed, 0 failed"), "{notice}");
        }
        team.shutdown().await;
    }

    /// A train that fails records nothing on its members, names the train sha and
    /// the failed command, and every member then runs alone, in queue order.
    ///
    /// The command is one fast git call that fails only in the train checkout:
    /// the train is a detached HEAD, every worker checkout is on its branch. No
    /// script interpreter starts, so a loaded machine does not stretch the
    /// three runs past the notice budget.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_failed_train_records_nothing_and_falls_back_to_single_runs() {
        let command = "git symbolic-ref -q HEAD".to_string();
        let (root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "train06", &[command.as_str()]).await;
        let first = team.worker(&first).await.expect("worker");
        let second = add_checked_worker(&team, "train07").await;
        // The single runs wait at a gate until the train's notices are checked.
        let open = team.check_runs.train.gate_lone_runs_for_test();
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        for worker in [&first, &second] {
            review_clean(&team, &worker.id).await;
        }
        drop(lock);
        let mut texts = gather_notices(
            &mut notices,
            &[(&first.id, "Merge train "), (&second.id, "Merge train ")],
        )
        .await;
        // A wrongly recorded train check would be overwritten by the single
        // run's same-name record, so look before the single runs start.
        for worker in [&first, &second] {
            let current = team.worker(&worker.id).await.expect("worker");
            assert!(current.checks.is_empty(), "{:?}", current.checks);
        }
        open.send(()).expect("the single runs wait at the gate");
        let single = |worker: &WorkerRecord| format!("Mnemo ran the checks for {} at", worker.id);
        let (first_single, second_single) = (single(&first), single(&second));
        texts.extend(
            gather_notices(
                &mut notices,
                &[(&first.id, &first_single), (&second.id, &second_single)],
            )
            .await,
        );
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
            let tip = phase3::tip(&CliGit, &worker.worktree).await.expect("tip");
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
        // The train ran first, then the single runs in queue order.
        let index = |worker: &WorkerRecord, needle: &str| {
            find_notice_in(&texts, &worker.id, needle).expect("notice")
        };
        let last_train = index(&first, "Merge train ").max(index(&second, "Merge train "));
        let (first_ran, second_ran) = (index(&first, &first_single), index(&second, &second_single));
        assert!(last_train < first_ran && first_ran < second_ran, "{texts:#?}");
        team.shutdown().await;
    }

    /// Stopping a member while its train runs cancels the train's commands
    /// (plan f8088ffd step 25): nothing is recorded on the stopped worker, and
    /// the other member hears why and runs its own checks.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn stopping_a_train_member_cancels_the_train_and_the_rest_run_alone() {
        let marks = tempfile::tempdir().expect("marks dir");
        let command = recording_check(marks.path());
        let (_root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "train20", &[command.as_str()]).await;
        let first = team.worker(&first).await.expect("worker");
        let second = add_checked_worker(&team, "train21").await;
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        for worker in [&first, &second] {
            review_clean(&team, &worker.id).await;
        }
        drop(lock);
        let running = marks.path().join("check-train.running");
        eventually(|| async { running.exists().then_some(()) }).await;
        let stopped = team
            .handle_lead_host_tool("team_stop", json!({"worker_id": second.id}))
            .await;
        assert!(stopped.success, "{stopped:?}");
        assert!(
            stopped.output.contains("Mnemo cancelled its running check run"),
            "{}",
            stopped.output
        );
        let own = format!("Mnemo ran the checks for {} at", first.id);
        let texts = gather_notices(&mut notices, &[(&first.id, "Merge train "), (&first.id, &own)]).await;
        let cancelled = &texts[find_notice_in(&texts, &first.id, "Merge train ").expect("train notice")];
        assert!(
            cancelled.contains(&format!("was cancelled because {} was stopped", second.id)),
            "{cancelled}"
        );
        let ran = &texts[find_notice_in(&texts, &first.id, &own).expect("single run")];
        assert!(ran.contains("1 passed, 0 failed"), "{ran}");
        assert!(
            !texts.iter().any(|text| text.starts_with(&format!("worker_id={}\n", second.id))),
            "the stopped worker gets no check notice: {texts:#?}"
        );
        assert!(team.worker(&second.id).await.expect("worker").checks.is_empty());
        assert!(!team.check_runs.is_active(&second.id));
        team.shutdown().await;
    }

    /// A remote worker's checks run on its node: its run takes no seat, never
    /// joins the train, and the local workers' train names only them.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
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
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_worker_that_changes_while_queued_leaves_the_train() {
        let (_root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "train08", &["git --version"]).await;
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
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn workers_with_different_command_lists_are_not_trained_together() {
        let (root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "train11", &["git --version"]).await;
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

    /// A train member whose notice went out is free again: re-reviewed at a new
    /// tip while the train's turn still runs a worker alone, its new run keeps
    /// its seat (the head's old handle never takes it), runs and notifies.
    ///
    /// The third worker's lone run waits on a test gate, so the re-seat always
    /// happens while the train's turn (and the head's old handle) is alive.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_worker_reseated_during_a_train_still_runs_and_notifies() {
        let (_root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "train13", &["git --version"]).await;
        let first = team.worker(&first).await.expect("worker");
        let second = add_checked_worker(&team, "train14").await;
        let third = add_checked_worker(&team, "train15").await;
        commit_in(&second, "conflict.txt", "second\n").await;
        commit_in(&third, "conflict.txt", "third\n").await;
        let open = team.check_runs.train.gate_lone_runs_for_test();
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        for worker in [&first, &second, &third] {
            review_clean(&team, &worker.id).await;
        }
        drop(lock);
        gather_notices(&mut notices, &[(&first.id, "on merge train")]).await;
        // The head's train notice freed it; the third worker's lone run waits
        // at the gate under the same turn while the head is reviewed again.
        let new_tip = commit_in(&first, "again.txt", "again\n").await;
        let answer = review_clean(&team, &first.id).await;
        assert!(answer.contains("Mnemo is running the missing checks"), "{answer}");
        assert!(answer.contains(", queued behind 1 check run(s)"), "{answer}");
        assert_eq!(team.check_runs.train.waiting_for_test(), vec![first.id.clone()]);
        open.send(()).expect("the third worker's lone run waits at the gate");
        let again = format!("Mnemo ran the checks for {} at {}", first.id, &new_tip[..8]);
        let alone = format!("Mnemo ran the checks for {} at", third.id);
        let texts = gather_notices(&mut notices, &[(&third.id, &alone), (&first.id, &again)]).await;
        let notice = &texts[find_notice_in(&texts, &first.id, &again).expect("again")];
        assert!(notice.contains("1 passed, 0 failed"), "{notice}");
        let current = team.worker(&first.id).await.expect("worker");
        assert!(
            current
                .checks
                .iter()
                .any(|check| check.tip == new_tip && check.status == "passed"),
            "{:?}",
            current.checks
        );
        team.shutdown().await;
    }

    /// The `worktree add` failure the fake injects once.
    fn injected_add_failure() -> mnemo::project::git_seam::GitError {
        mnemo::project::git_seam::GitError::Failed {
            args: vec!["worktree".into(), "add".into()],
            code: Some(128),
            stderr: "fatal: injected add failure".into(),
            stdout: String::new(),
        }
    }

    /// A repair whose re-created checkout cannot be added leaves the train's
    /// parked target/ in place, and the next fresh checkout adopts it.
    #[tokio::test]
    async fn a_failed_repair_keeps_the_parked_target_for_the_next_train() {
        crate::mnemo2::test_budget::within_budget("a_failed_repair_keeps_the_parked_target_for_the_next_train", async move {
            use crate::mnemo2::team::merge_train::{prepare_checkout, train_checkout};
            let git = TestGit::fake();
            let root = tempfile::tempdir().expect("root");
            init_git(&git, root.path());
            let tip = git.tip(root.path());
            let checkout = train_checkout(root.path());
            let parked = root.path().join(".worktrees/check-train-target");
            prepare_checkout(git.as_git(), root.path(), "check-train", &tip)
                .await
                .expect("the first train checkout");
            std::fs::create_dir_all(checkout.join("target")).expect("target dir");
            std::fs::write(checkout.join("target/warm.txt"), "warm\n").expect("warm cache");
            // The fake cannot reuse a checkout (its `run` is unstubbed), so
            // the next prepare repairs it, and the repair's add fails once.
            git.as_fake().fail_next("worktree_add", root.path(), injected_add_failure());
            let error = prepare_checkout(git.as_git(), root.path(), "check-train", &tip)
                .await
                .expect_err("the repair's add fails");
            assert!(error.contains("injected add failure"), "{error}");
            assert!(!checkout.exists(), "the broken checkout was removed");
            assert_eq!(
                std::fs::read_to_string(parked.join("warm.txt")).expect("the cache stays parked"),
                "warm\n"
            );
            // The next train's plain add takes the parked cache in.
            prepare_checkout(git.as_git(), root.path(), "check-train", &tip)
                .await
                .expect("the next train checkout");
            assert_eq!(
                std::fs::read_to_string(checkout.join("target/warm.txt"))
                    .expect("the cache moved in"),
                "warm\n"
            );
            assert!(!parked.exists(), "nothing stays parked");
            // A stale parked folder beside a checkout with its own target/
            // is the one deleted: the checkout's cache is the newer one.
            std::fs::create_dir_all(parked.join("stale")).expect("a stale parked cache");
            prepare_checkout(git.as_git(), root.path(), "check-train", &tip)
                .await
                .expect("the repaired checkout");
            assert!(checkout.join("target/warm.txt").is_file(), "the own cache stays");
            assert!(!checkout.join("target/stale").exists(), "the stale one is gone");
            assert!(!parked.exists(), "nothing stays parked");
        })
        .await;
    }

    /// A train checkout whose registration broke is re-created once, keeping
    /// its target/ folder, and the next train still forms.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_broken_train_checkout_is_repaired_and_the_next_train_forms() {
        let (root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "train16", &["git --version"]).await;
        let first = team.worker(&first).await.expect("worker");
        let second = add_checked_worker(&team, "train17").await;
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        for worker in [&first, &second] {
            review_clean(&team, &worker.id).await;
        }
        drop(lock);
        gather_notices(
            &mut notices,
            &[(&first.id, "on merge train"), (&second.id, "on merge train")],
        )
        .await;
        let checkout = crate::mnemo2::team::merge_train::train_checkout(root.path());
        std::fs::create_dir_all(checkout.join("target")).expect("target dir");
        std::fs::write(checkout.join("target/warm.txt"), "warm\n").expect("warm cache");
        // The checkout's link to the repository breaks.
        std::fs::write(checkout.join(".git"), "gitdir: nowhere\n").expect("break .git");
        let third = add_checked_worker(&team, "train18").await;
        let fourth = add_checked_worker(&team, "train19").await;
        let lock = hold_check_run_lock(config.path());
        for worker in [&third, &fourth] {
            review_clean(&team, &worker.id).await;
        }
        drop(lock);
        let texts = gather_notices(
            &mut notices,
            &[(&third.id, "on merge train"), (&fourth.id, "on merge train")],
        )
        .await;
        let notice = &texts[find_notice_in(&texts, &third.id, "on merge train").expect("train")];
        assert!(notice.contains(&format!("with {}", fourth.id)), "{notice}");
        assert_eq!(
            std::fs::read_to_string(checkout.join("target/warm.txt")).expect("the cache stayed"),
            "warm\n"
        );
        let head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&checkout)
            .output()
            .expect("git rev-parse");
        assert!(head.status.success(), "{}", String::from_utf8_lossy(&head.stderr));
        assert!(!root.path().join(".worktrees/check-train-target").exists());
        team.shutdown().await;
    }

    /// A merge train shows as the running run with its members, train sha and
    /// lead tip, and lands in the recent runs the same way.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn check_activity_shows_a_merge_train_with_its_members() {
        use crate::mnemo2::team::check_run::activity::CheckRunKind;
        let marks = tempfile::tempdir().expect("marks dir");
        let slow = recording_check(marks.path());
        let (root, _state, config, team, first, _git) =
            check_run_fixture_on(TestGit::Real, "trnView1", &[slow.as_str()]).await;
        let second = add_checked_worker(&team, "trnView2").await;
        let lead_tip = phase3::tip(&CliGit, root.path()).await.expect("lead tip");
        let lock = hold_check_run_lock(config.path());
        let mut notices = team.subscribe_board();
        review_clean(&team, &first).await;
        review_clean(&team, &second.id).await;
        let queue = team.check_activity().queue;
        assert_eq!(
            queue.iter().map(|queued| queued.worker_id.clone()).collect::<Vec<_>>(),
            vec![Some(first.clone()), Some(second.id.clone())]
        );
        drop(lock);
        let running = eventually(|| async {
            team.check_activity()
                .running
                .filter(|running| running.kind == CheckRunKind::Train)
        })
        .await;
        assert_eq!(running.worker_ids, vec![first.clone(), second.id.clone()]);
        assert_eq!(running.lead_tip.as_deref(), Some(lead_tip.as_str()));
        let train_sha = running.train_sha.clone().expect("the train sha");
        assert!(team.check_activity().queue.is_empty());
        gather_notices(
            &mut notices,
            &[(&first, "on merge train"), (&second.id, "on merge train")],
        )
        .await;
        let done = team.check_activity();
        assert!(done.running.is_none(), "{done:?}");
        let run = done
            .recent
            .iter()
            .find(|run| run.kind == CheckRunKind::Train)
            .unwrap_or_else(|| panic!("the train in the recent runs: {done:?}"));
        assert_eq!(run.worker_ids, vec![first.clone(), second.id.clone()]);
        assert_eq!(run.train_sha.as_deref(), Some(train_sha.as_str()));
        assert_eq!(run.result, "passed");
        assert_eq!(run.commands.len(), 1, "{run:?}");
        assert_eq!(run.commands[0].status, "passed");
        team.shutdown().await;
    }
}
