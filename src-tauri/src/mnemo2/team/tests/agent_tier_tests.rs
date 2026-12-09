//! Activity counts, agent tiers, team_agent_done, the base commit and stale base, and agent slots.
use super::*;
/// The instances summary's counts-only accessor agrees with the snapshot
/// counts it replaced, and it counts without cloning transcripts.
#[tokio::test]
async fn activity_counts_match_the_snapshot_counts() {
    crate::mnemo2::test_budget::within_budget("activity_counts_match_the_snapshot_counts", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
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
    })
    .await;
}

/// A finished audit is never reviewed or merged, so it stays `Completed`
/// forever: it must not count as waiting on the person (the Mission Control
/// instances list reported eight waiting workers with nothing waiting on the
/// user — all of them completed audits).
#[tokio::test]
async fn completed_audits_do_not_count_as_waiting() {
    crate::mnemo2::test_budget::within_budget("completed_audits_do_not_count_as_waiting", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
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
    })
    .await;
}

#[tokio::test]
async fn agent_tier_dispatch_prepares_the_checkout_without_a_session() {
    crate::mnemo2::test_budget::within_budget("agent_tier_dispatch_prepares_the_checkout_without_a_session", async move {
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
        let (record, reused) = fixture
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
            Ok((record.clone(), false)),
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
        let (again, reused) = fixture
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
    })
    .await;
}

/// The dispatch answer's `claude_agent` block carries a short pointer prompt
/// and the full prompt goes to `.coding/tmp/agent-prompts/<id>.md` (plan
/// 55ffe93e step 5): the launch token stays on the pointer's first line, and
/// a later answer overwrites the file.
#[tokio::test]
async fn claude_agent_prompt_is_a_short_pointer_to_the_prompt_file() {
    crate::mnemo2::test_budget::within_budget("claude_agent_prompt_is_a_short_pointer_to_the_prompt_file", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let brief = "Write the agent prompt to a file. ".repeat(60);
        let (record, _) = fixture
            .team
            .dispatch_request(agent_dispatch_request(&fixture.plan_id, &brief, "shortptr01"))
            .await
            .expect("the agent dispatch prepares the step");
        let full_block = claude_agent_block(&record).expect("the full block");
        let full = full_block["prompt"].as_str().expect("the full prompt");
        assert!(full.chars().count() > 2_000, "the full prompt is long: {}", full.len());

        let root = fixture.team.workspace_root.clone();
        let answer = dispatch_result(
            Ok((record.clone(), false)),
            "team_dispatch",
            RoutingMode::Off,
            Some(&root),
            false,
            Vec::new(),
        );
        let file = super::dispatch::agent_prompt_file(&root, "shortptr01");
        assert!(file.ends_with(".coding/tmp/agent-prompts/shortptr01.md"), "{}", file.display());
        // The file holds the old full prompt, without the launch token line.
        let written = std::fs::read_to_string(&file).expect("the prompt file");
        assert_eq!(written, super::record::agent_prompt(&record));
        assert!(full.ends_with(&written), "the block's full prompt is the file plus its token line");

        let result: Value = serde_json::from_str(answer.output.lines().next().expect("JSON line"))
            .expect("the dispatch answer JSON");
        let block = &result["result"]["claude_agent"];
        let prompt = block["prompt"].as_str().expect("the pointer prompt");
        assert!(prompt.chars().count() <= 1_200, "the pointer is {} chars: {prompt}", prompt.chars().count());
        assert!(prompt.starts_with("Mnemo launch token: mnemo-launch-"), "{prompt}");
        assert_eq!(
            fixture.team.launch_token_owner(prompt).await.map(|(id, _)| id),
            Some("shortptr01".to_string()),
            "the gate still finds the token"
        );
        assert!(
            prompt.contains(&format!("Read {} with the Read tool before anything else", file.display())),
            "{prompt}"
        );
        assert!(prompt.contains("shortptr01"), "{prompt}");
        assert!(prompt.contains(&record.worktree.display().to_string()), "{prompt}");
        assert!(
            super::agent_watch::prompt_names_branch(prompt, &record.branch),
            "the launch sweep still matches the branch: {prompt}"
        );
        assert!(prompt.contains("Never push"), "{prompt}");
        assert!(prompt.contains("team_*"), "{prompt}");
        assert!(!prompt.contains(brief.trim()), "no brief in the pointer: {prompt}");
        // The other fields are unchanged, in the text and in data.
        for key in ["model", "worktree", "branch", "effort", "instruction", "isolation"] {
            assert_eq!(block[key], full_block[key], "{key}");
        }
        assert_eq!(answer.data.as_ref().expect("data")["claude_agent"]["prompt"].as_str(), Some(prompt));
        // Size: the whole answer text is small.
        assert!(answer.output.len() < 4_000, "the answer is {} bytes", answer.output.len());

        // Without a root (no lead root to write to) the block keeps the full prompt.
        let plain = dispatch_result(Ok((record, false)), "team_dispatch", RoutingMode::Off, None, false, Vec::new());
        assert_eq!(plain.data.as_ref().expect("data")["claude_agent"]["prompt"].as_str(), Some(full));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn agent_tier_without_models_is_still_an_agent_tier() {
    crate::mnemo2::test_budget::within_budget("agent_tier_without_models_is_still_an_agent_tier", async move {
        let fixture = agent_fixture(RoutingMode::Off, None, false, "sonnet", vec![]).await;
        assert!(fixture.team.attach_external_lead());
        let (record, _) = fixture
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
    })
    .await;
}

#[tokio::test]
async fn agent_tier_with_an_explicit_model_still_starts_a_mnemo_worker() {
    crate::mnemo2::test_budget::within_budget("agent_tier_with_an_explicit_model_still_starts_a_mnemo_worker", async move {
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
        let (record, _) = fixture
            .team
            .dispatch_request(request)
            .await
            .expect("the explicit-model dispatch");
        assert!(record.claude_agent.is_none());
        assert_eq!(record.model.as_deref(), Some("test/scripted-difficult"));
        assert!(fixture.team.live.lock().await.get("agenttier11").is_some());
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn agent_tier_is_ignored_without_an_external_lead() {
    crate::mnemo2::test_budget::within_budget("agent_tier_is_ignored_without_an_external_lead", async move {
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
        let (record, _) = fixture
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
        let (record, _) = fixture
            .team
            .dispatch_request(request)
            .await
            .expect("the in-app dispatch with the lead attached");
        assert!(record.claude_agent.is_none());
        assert!(fixture.team.live.lock().await.get("agenttier04").is_some());

        // IPC dispatches (the Control Room form) never take the agent path,
        // even when the kNN hint clears the agent tier while a lead is attached.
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
                "the control-room brief with enough implementation detail for the routing hint to classify this step".into(),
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
            "the hint cleared high and the worker runs on its model"
        );
        assert!(fixture.team.live.lock().await.get("agenttier05").is_some());
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn knn_auto_into_an_agent_tier_hands_it_to_the_lead() {
    crate::mnemo2::test_budget::within_budget("knn_auto_into_an_agent_tier_hands_it_to_the_lead", async move {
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
            brief: "auto-routed brief with enough implementation detail for the routing hint to classify this step".into(),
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
        let (record, _) = fixture
            .team
            .dispatch_request(request)
            .await
            .expect("the auto dispatch");
        assert_eq!(
            record.claude_agent.as_deref(),
            Some("opus"),
            "the cleared hint tier hands the step to the lead's agent: {record:?}"
        );
        assert_eq!(record.tier.as_deref(), Some("high"));
        assert!(fixture.team.live.lock().await.get("layaagnt01").is_none());
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn auto_fallback_into_an_agent_tier_hands_it_to_the_lead() {
    crate::mnemo2::test_budget::within_budget("auto_fallback_into_an_agent_tier_hands_it_to_the_lead", async move {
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
            "Auto has no cleared routing decision, so its fallback tier settles the dispatch",
            "agenttier12",
        );
        request.tier = None;
        let (record, _) = fixture
            .team
            .dispatch_request(request)
            .await
            .expect("the Auto fallback dispatch");
        assert_eq!(record.claude_agent.as_deref(), Some("fable"));
        assert_eq!(record.tier.as_deref(), Some("high"));
        assert!(fixture.team.live.lock().await.get("agenttier12").is_none());
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn team_agent_done_finishes_the_worker_and_notifies_the_lead() {
    crate::mnemo2::test_budget::within_budget("team_agent_done_finishes_the_worker_and_notifies_the_lead", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        // The merge lands on the lead branch, not main.
        fixture.git.create_branch(fixture._root.path(), "wt/mnemo");
        assert!(fixture.team.attach_external_lead());
        let (record, _) = fixture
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
        fixture.git.commit_all(&worktree, "the agent's work");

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
    })
    .await;
}

#[tokio::test]
async fn team_agent_done_failed_marks_failed() {
    crate::mnemo2::test_budget::within_budget("team_agent_done_failed_marks_failed", async move {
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
    })
    .await;
}

#[tokio::test]
async fn team_agent_done_refuses_a_mnemo_worker() {
    crate::mnemo2::test_budget::within_budget("team_agent_done_refuses_a_mnemo_worker", async move {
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
    })
    .await;
}

#[tokio::test]
async fn session_tools_refuse_an_agent_worker() {
    crate::mnemo2::test_budget::within_budget("session_tools_refuse_an_agent_worker", async move {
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
    })
    .await;
}

#[tokio::test]
async fn tier_guidance_names_the_claude_agent() {
    crate::mnemo2::test_budget::within_budget("tier_guidance_names_the_claude_agent", async move {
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
    })
    .await;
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
    crate::mnemo2::test_budget::within_budget("agent_dispatch_carries_the_tier_effort", async move {
        let fixture = agent_fixture_with_effort("opus", "xhigh", vec!["test/scripted-difficult".into()])
            .await;
        assert!(fixture.team.attach_external_lead());
        let request = agent_dispatch_request(
            &fixture.plan_id,
            "run the step at the tier's effort",
            "agenttier14",
        );
        let (record, _) = fixture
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
        let (retry, reused) = fixture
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
        let (record, _) = fixture
            .team
            .dispatch_request(request)
            .await
            .expect("the agent dispatch");
        let block = claude_agent_block(&record).expect("the agent block");
        assert!(block["effort"].is_null(), "{block}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn tier_guidance_names_the_agent_effort() {
    crate::mnemo2::test_budget::within_budget("tier_guidance_names_the_agent_effort", async move {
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
    })
    .await;
}


#[tokio::test]
async fn agent_dispatch_read_back_uses_the_updated_record_and_reuses_the_same_block() {
    crate::mnemo2::test_budget::within_budget("agent_dispatch_read_back_uses_the_updated_record_and_reuses_the_same_block", async move {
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
        let (record, _) = fixture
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
        let (retry, reused) = fixture
            .team
            .dispatch_request(retry_request)
            .await
            .expect("the same-id retry");
        assert!(reused);
        assert_eq!(first, claude_agent_block(&retry).expect("the retry block"));

        let answer = dispatch_result(
            Ok((record, false)),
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
    })
    .await;
}

#[tokio::test]
async fn agent_workers_count_against_dispatch_slots() {
    crate::mnemo2::test_budget::within_budget("agent_workers_count_against_dispatch_slots", async move {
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
        let (second, _) = fixture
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
    })
    .await;
}


#[tokio::test]
async fn agent_workers_count_when_reducing_slots() {
    crate::mnemo2::test_budget::within_budget("agent_workers_count_when_reducing_slots", async move {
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
    })
    .await;
}

#[tokio::test]
async fn agent_merge_and_outcome_use_the_claude_code_model() {
    crate::mnemo2::test_budget::within_budget("agent_merge_and_outcome_use_the_claude_code_model", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        fixture.git.create_branch(fixture._root.path(), "wt/mnemo");
        assert!(fixture.team.attach_external_lead());
        let (record, _) = fixture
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
        fixture.git.commit_all(&worktree, "agent attribution");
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
    })
    .await;
}


const FAST_FORWARD_NOTE: &str =
    "[From Mnemo2] The lead branch moved: your checkout was fast-forwarded to";

#[tokio::test]
async fn dispatch_records_and_names_the_base_commit() {
    crate::mnemo2::test_budget::within_budget("dispatch_records_and_names_the_base_commit", async move {
        let (fixture, _notices) = nudge_fixture(Vec::new()).await;
        let root = fixture._root.path();
        let lead_tip = fixture.git.tip(root);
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
    })
    .await;
}

#[tokio::test]
async fn dispatch_after_a_lead_commit_gets_the_new_tip() {
    crate::mnemo2::test_budget::within_budget("dispatch_after_a_lead_commit_gets_the_new_tip", async move {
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
        let first_tip = fixture.git.tip(root);
        let (first, _) = fixture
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
        let second_tip = lead_commit(&fixture.git, root, "lead.txt", "lead moves on");
        let (second, _) = fixture
            .team
            .dispatch_request(agent_dispatch_request(
                &fixture.plan_id,
                "second fresh worker",
                "betabase02",
            ))
            .await
            .expect("second dispatch");
        assert_eq!(second.base_commit.as_deref(), Some(second_tip.as_str()));
        assert_eq!(fixture.git.tip(&second.worktree), second_tip);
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
    })
    .await;
}

#[tokio::test]
async fn idle_worker_without_commits_follows_the_lead() {
    crate::mnemo2::test_budget::within_budget("idle_worker_without_commits_follows_the_lead", async move {
        let (fixture, _notices) = nudge_fixture(Vec::new()).await;
        let root = fixture._root.path();
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        let lead_tip = lead_commit(&fixture.git, root, "lead.txt", "lead moves on");
        assert_ne!(settled.base_commit.as_deref(), Some(lead_tip.as_str()));

        fixture
            .team
            .message("routingworker", "carry on".to_string(), MessageSender::Lead)
            .await
            .expect("message the idle worker");
        assert_eq!(fixture.git.tip(&settled.worktree), lead_tip);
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
    })
    .await;
}

#[tokio::test]
async fn worker_with_commits_is_flagged_stale_not_rewritten() {
    crate::mnemo2::test_budget::within_budget("worker_with_commits_is_flagged_stale_not_rewritten", async move {
        let (fixture, _notices) = nudge_fixture(Vec::new()).await;
        let root = fixture._root.path();
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        std::fs::write(settled.worktree.join("work.txt"), "work\n").expect("worker file");
        fixture.git.commit_paths(&settled.worktree, "worker commit", &["work.txt"]);
        let worker_tip = fixture.git.tip(&settled.worktree);
        lead_commit(&fixture.git, root, "lead.txt", "lead moves on");

        fixture
            .team
            .message("routingworker", "carry on".to_string(), MessageSender::Lead)
            .await
            .expect("message the worker");
        assert_eq!(fixture.git.tip(&settled.worktree), worker_tip);
        assert!(!transcript_text(&fixture.team, "routingworker")
            .await
            .contains(FAST_FORWARD_NOTE));

        let status = fixture
            .team
            .handle_lead_host_tool("team_status", json!({"worker_id": "routingworker"}))
            .await;
        let status: Value = serde_json::from_str(&status.output).expect("status json");
        assert_eq!(status["result"][0]["stale_base"], 1, "{status}");
        assert!(
            status["result"][0].get("hint").is_none(),
            "the lead changed no file of the worker's, so no hint: {status}"
        );

        let check = fixture
            .team
            .handle_lead_host_tool(
                "team_check",
                json!({"worker_id": "routingworker", "name": "cargo test", "status": "passed"}),
            )
            .await;
        assert!(check.success, "{}", check.output);
        assert!(
            !check.output.contains("stale base:"),
            "the lead's file is not the worker's, so no line: {}",
            check.output
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn stale_base_note_names_team_integrate() {
    crate::mnemo2::test_budget::within_budget("stale_base_note_names_team_integrate", async move {
        // Every place a stale base is reported names the call that fixes it,
        // with this worker's id and the current lead branch: team_status as a
        // `hint` next to the count, and team_check in the line it appends.
        let (fixture, _notices) = nudge_fixture(Vec::new()).await;
        let root = fixture._root.path();
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        std::fs::write(settled.worktree.join("work.txt"), "work\n").expect("worker file");
        fixture
            .git
            .commit_paths(&settled.worktree, "worker commit", &["work.txt"]);
        // The lead moves the worker's own file, so a stale-base line is due.
        lead_commit(&fixture.git, root, "work.txt", "lead moves the shared file");
        let lead = fixture
            .git
            .as_git()
            .current_branch(root)
            .await
            .expect("the lead branch reads")
            .expect("a named lead branch");
        let call = format!(
            "team_integrate {{\"worker_id\":\"routingworker\",\"branch\":\"{lead}\"}}"
        );

        let status = fixture
            .team
            .handle_lead_host_tool("team_status", json!({"worker_id": "routingworker"}))
            .await;
        let status: Value = serde_json::from_str(&status.output).expect("status json");
        assert_eq!(status["result"][0]["stale_base"], 1, "{status}");
        assert_eq!(status["result"][0]["hint"], call, "{status}");

        let check = fixture
            .team
            .handle_lead_host_tool(
                "team_check",
                json!({"worker_id": "routingworker", "name": "cargo test", "status": "passed"}),
            )
            .await;
        assert!(check.success, "{}", check.output);
        assert!(check.output.contains(&call), "{}", check.output);
        fixture.team.shutdown().await;
    })
    .await;
}

/// The implementation worker the stale-base tests report on.
const STALE_WORKER: &str = "stalework01";

/// A team with one implementation worker whose branch forked from the lead
/// branch at the seed commit, checked out in its own worktree, so either
/// branch can gain commits afterwards.
struct StaleBaseFixture {
    root: tempfile::TempDir,
    _state: tempfile::TempDir,
    /// The git the fixture's repositories live in.
    git: TestGit,
    team: TeamRuntime,
    /// The worker's checkout, on the worker's branch.
    checkout: std::path::PathBuf,
}

impl StaleBaseFixture {
    /// The `team_status` entry for the worker.
    async fn status(&self) -> Value {
        team_status_answer(&self.team, json!({"worker_id": STALE_WORKER})).await["result"][0]
            .clone()
    }

    /// The worker's stale report: missing lead commits, the lead files they
    /// change, and the files the branch also changes.
    async fn stale(&self) -> Option<(u64, usize, Vec<String>)> {
        let worker = self
            .team
            .worker(STALE_WORKER)
            .await
            .expect("the worker's record");
        self.team
            .stale_base(&worker)
            .await
            .map(|stale| (stale.missing, stale.lead_files, stale.overlap))
    }

    /// What `team_check` answers for the worker at its tip.
    async fn check_line(&self) -> String {
        let check = self
            .team
            .handle_lead_host_tool(
                "team_check",
                json!({"worker_id": STALE_WORKER, "name": "cargo test", "status": "passed"}),
            )
            .await;
        assert!(check.success, "{}", check.output);
        check.output
    }
}

/// The lead checkout (on `main`) and the worker's checkout (`checkout`),
/// with `.coding/` tracked so the lead can commit its own bookkeeping.
async fn stale_base_fixture() -> StaleBaseFixture {
    let git = TestGit::fake();
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&git, root.path());
    git.commit_files(
        root.path(),
        "track .coding",
        &[(".gitignore", ".worktrees/\n")],
    );
    let record = worker(root.path(), STALE_WORKER);
    let checkout = record.worktree.clone();
    git.worktree_add(root.path(), &checkout, &record.branch, "main");
    let team = open_test_team(&git, root.path(), state.path(), vec![record]).await;
    StaleBaseFixture {
        root,
        _state: state,
        git,
        team,
        checkout,
    }
}

#[tokio::test]
async fn stale_base_ignores_bookkeeping_only_lead_commits() {
    crate::mnemo2::test_budget::within_budget("stale_base_ignores_bookkeeping_only_lead_commits", async move {
        let fixture = stale_base_fixture().await;
        fixture.git.commit_files(
            &fixture.checkout,
            "worker change",
            &[("src/worker.rs", "worker\n")],
        );
        lead_commit(
            &fixture.git,
            fixture.root.path(),
            ".coding/plans/plan1.md",
            "coding: bookkeeping",
        );
        lead_commit(
            &fixture.git,
            fixture.root.path(),
            ".coding/reviews/review1.md",
            "coding: bookkeeping",
        );

        assert_eq!(fixture.stale().await, None, "bookkeeping is not a stale base");
        let status = fixture.status().await;
        assert!(status.get("stale_base").is_none(), "{status}");
        assert!(status.get("hint").is_none(), "{status}");
        let line = fixture.check_line().await;
        assert!(!line.contains("stale base:"), "{line}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn stale_base_names_overlapping_files() {
    crate::mnemo2::test_budget::within_budget("stale_base_names_overlapping_files", async move {
        let fixture = stale_base_fixture().await;
        fixture.git.commit_files(
            &fixture.checkout,
            "worker change",
            &[("src/shared.rs", "worker\n"), ("src/only_worker.rs", "worker\n")],
        );
        lead_commit(
            &fixture.git,
            fixture.root.path(),
            "src/shared.rs",
            "lead moves a shared file",
        );
        lead_commit(
            &fixture.git,
            fixture.root.path(),
            "src/only_lead.rs",
            "lead moves its own file",
        );

        let (missing, lead_files, overlap) = fixture.stale().await.expect("a stale report");
        assert_eq!(missing, 2);
        assert_eq!(lead_files, 2, "both lead files count, bookkeeping aside");
        assert_eq!(overlap, vec!["src/shared.rs".to_string()]);

        let status = fixture.status().await;
        assert_eq!(status["stale_base"], 2, "{status}");
        assert_eq!(status["stale_overlap"], json!(["src/shared.rs"]), "{status}");
        assert_eq!(
            status["hint"],
            "team_integrate {\"worker_id\":\"stalework01\",\"branch\":\"main\"}",
            "{status}"
        );

        let line = fixture.check_line().await;
        assert!(
            line.contains(
                "stale base: the lead branch changed 1 file(s) this branch also changes (src/shared.rs) since it branched; the checks ran without those changes."
            ),
            "{line}"
        );
        assert!(
            line.contains("Run team_integrate {\"worker_id\":\"stalework01\",\"branch\":\"main\"}"),
            "{line}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn stale_base_without_overlap_reports_only_the_count() {
    crate::mnemo2::test_budget::within_budget("stale_base_without_overlap_reports_only_the_count", async move {
        let fixture = stale_base_fixture().await;
        fixture.git.commit_files(
            &fixture.checkout,
            "worker change",
            &[("src/worker.rs", "worker\n")],
        );
        lead_commit(
            &fixture.git,
            fixture.root.path(),
            "src/only_lead.rs",
            "lead moves its own file",
        );

        let (missing, lead_files, overlap) = fixture.stale().await.expect("a stale report");
        assert_eq!(missing, 1);
        assert_eq!(lead_files, 1);
        assert!(overlap.is_empty());

        let status = fixture.status().await;
        assert_eq!(status["stale_base"], 1, "{status}");
        assert!(status.get("stale_overlap").is_none(), "{status}");
        assert!(status.get("hint").is_none(), "{status}");

        let line = fixture.check_line().await;
        assert!(!line.contains("stale base:"), "{line}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_stale_base_without_overlap_adds_no_line_and_no_hint() {
    crate::mnemo2::test_budget::within_budget("a_stale_base_without_overlap_adds_no_line_and_no_hint", async move {
        let fixture = stale_base_fixture().await;
        // The lead works on its own branch, as it does for real: `main` is
        // never merged into, so the merge below runs instead of refusing.
        fixture.git.create_branch(fixture.root.path(), "wt/mnemo");
        fixture.git.commit_files(
            &fixture.checkout,
            "worker change",
            &[("src/worker.rs", "worker\n")],
        );
        lead_commit(
            &fixture.git,
            fixture.root.path(),
            "src/only_lead.rs",
            "lead moves its own file",
        );
        let call = "team_integrate {\"worker_id\":\"stalework01\",\"branch\":\"wt/mnemo\"}";

        // The count stays as status data, without the hint that names the call.
        let status = fixture.status().await;
        assert_eq!(status["stale_base"], 1, "{status}");
        assert!(status.get("stale_overlap").is_none(), "{status}");
        assert!(status.get("hint").is_none(), "{status}");

        let line = fixture.check_line().await;
        assert!(!line.contains("stale base:"), "{line}");
        assert!(!line.contains(call), "{line}");

        // A merge that runs is the answer that used to carry the line.
        let tip = fixture.git.tip(&fixture.checkout);
        fixture
            .team
            .update_worker(STALE_WORKER, |worker| {
                worker.status = WorkerStatus::InReview;
                worker.review = Some(ReviewRecord {
                    summary: "reviewed".into(),
                    tip,
                    reviewed_at_ms: 1,
                    evidence: Some(evidence()),
                    lane: None,
                });
            })
            .await;
        let merged = fixture
            .team
            .handle_lead_host_tool("team_merge", json!({"worker_id": STALE_WORKER}))
            .await;
        assert!(merged.success, "{}", merged.output);
        assert!(!merged.output.contains("stale base:"), "{}", merged.output);
        assert!(!merged.output.contains(call), "{}", merged.output);
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_git_error_keeps_the_plain_stale_base_report() {
    crate::mnemo2::test_budget::within_budget("a_git_error_keeps_the_plain_stale_base_report", async move {
        let fixture = stale_base_fixture().await;
        fixture.git.commit_files(
            &fixture.checkout,
            "worker change",
            &[("src/worker.rs", "worker\n")],
        );
        lead_commit(
            &fixture.git,
            fixture.root.path(),
            "src/only_lead.rs",
            "lead moves its own file",
        );
        let fail_merge_base = || {
            fixture.git.as_fake().fail_next(
                "merge_base",
                fixture.root.path(),
                mnemo::project::git_seam::GitError::Failed {
                    args: vec![
                        "merge-base".to_string(),
                        "wt/agent-stalework01".to_string(),
                        "main".to_string(),
                    ],
                    code: Some(128),
                    stderr: "fatal: injected merge-base failure".to_string(),
                    stdout: String::new(),
                },
            );
        };

        // The plain report survives the error instead of hiding it.
        fail_merge_base();
        let (missing, lead_files, overlap) = fixture.stale().await.expect("a stale report");
        assert_eq!(missing, 1);
        assert_eq!(lead_files, 0, "git could not name the files");
        assert!(overlap.is_empty());

        // And the line `team_check` appends keeps its plain text.
        fail_merge_base();
        let line = fixture.check_line().await;
        assert!(
            line.contains(
                "stale base: the lead branch has 1 commit(s) this branch does not; the checks ran without them. If they matter, run team_integrate {\"worker_id\":\"stalework01\",\"branch\":\"main\"}; checks and review then start over."
            ),
            "{line}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn dirty_worker_is_not_fast_forwarded() {
    crate::mnemo2::test_budget::within_budget("dirty_worker_is_not_fast_forwarded", async move {
        let (fixture, _notices) = nudge_fixture(Vec::new()).await;
        let root = fixture._root.path();
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        let base = fixture.git.tip(&settled.worktree);
        std::fs::write(settled.worktree.join("README.md"), "edited by the worker\n")
            .expect("uncommitted change");
        lead_commit(&fixture.git, root, "lead.txt", "lead moves on");

        fixture
            .team
            .message("routingworker", "carry on".to_string(), MessageSender::Lead)
            .await
            .expect("message the dirty worker");
        assert_eq!(fixture.git.tip(&settled.worktree), base);
        let record = fixture.team.worker("routingworker").await.expect("record");
        assert_eq!(record.base_commit.as_deref(), Some(base.as_str()));
        assert!(!transcript_text(&fixture.team, "routingworker")
            .await
            .contains(FAST_FORWARD_NOTE));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn dispatch_warns_about_uncommitted_coding_files() {
    crate::mnemo2::test_budget::within_budget("dispatch_warns_about_uncommitted_coding_files", async move {
        let (fixture, _notices) = nudge_fixture(Vec::new()).await;
        let root = fixture._root.path();
        // Track `.coding/` for this test: the fixture ignores it.
        std::fs::write(root.join(".gitignore"), ".worktrees/\n").expect("gitignore");
        fixture.git.commit_paths(root, "track .coding", &[".gitignore"]);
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
    })
    .await;
}

#[tokio::test]
async fn agent_done_persist_failure_rolls_back_and_can_retry() {
    crate::mnemo2::test_budget::within_budget("agent_done_persist_failure_rolls_back_and_can_retry", async move {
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
    })
    .await;
}


#[tokio::test]
async fn agent_workers_count_against_resume_slots() {
    crate::mnemo2::test_budget::within_budget("agent_workers_count_against_resume_slots", async move {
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
    })
    .await;
}


#[tokio::test]
async fn agent_workers_count_against_audit_slots() {
    crate::mnemo2::test_budget::within_budget("agent_workers_count_against_audit_slots", async move {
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
            fixture.git.as_git(),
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
    })
    .await;
}


#[tokio::test]
async fn agent_prompt_names_only_tools_a_claude_agent_has() {
    crate::mnemo2::test_budget::within_budget("agent_prompt_names_only_tools_a_claude_agent_has", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let (record, _) = fixture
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
        let (record, _) = fixture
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
    })
    .await;
}


#[tokio::test]
async fn team_agent_done_rollback_keeps_a_concurrent_routing_update() {
    crate::mnemo2::test_budget::within_budget("team_agent_done_rollback_keeps_a_concurrent_routing_update", async move {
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
            hint_tier: Some("high".into()),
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
    })
    .await;
}

