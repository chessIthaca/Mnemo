//! Agent transcript watch, hand-back, finishing and restart.
use super::*;

#[tokio::test]
async fn team_agent_started_records_the_agent_and_its_transcript() {
    crate::mnemo2::test_budget::within_budget("team_agent_started_records_the_agent_and_its_transcript", async move {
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
    })
    .await;
}

#[tokio::test]
async fn agent_image_reads_a_registered_agent_workers_transcript_image() {
    crate::mnemo2::test_budget::within_budget("agent_image_reads_a_registered_agent_workers_transcript_image", async move {
        let (fixture, _projects, transcript) = agent_watch_fixture("agentImage01").await;
        let team = &fixture.team;
        let before_start = team
            .agent_image("agentImage01", "agent-image:shot/0")
            .await
            .expect_err("an unregistered agent has no transcript image");
        assert!(
            before_start.contains("has no registered agent"),
            "{before_start}"
        );

        write_agent_transcript(
            &transcript,
            concat!(
                "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"shot\",\"name\":\"Read\",\"input\":{}}]}}\n",
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"shot\",\"content\":[{\"type\":\"image\",\"source\":{\"type\":\"base64\",\"media_type\":\"image/png\",\"data\":\"iVBORw0KGgo=\"}}]}]}}\n",
            ),
        );
        let started = start_agent(team, "agentImage01", serde_json::json!({})).await;
        assert!(started.success, "{}", started.output);

        assert_eq!(
            team.agent_image("agentImage01", "agent-image:shot/0")
                .await
                .as_deref(),
            Ok("data:image/png;base64,iVBORw0KGgo=")
        );
        let missing = team
            .agent_image("agentImage01", "agent-image:shot/1")
            .await
            .expect_err("only one image exists");
        assert!(missing.contains("has no image 1"), "{missing}");
        team.shutdown().await;
    })
    .await;
}


/// Bug 471525a2: an agent worker whose agent Claude Code started in a
/// worktree of its own (`<repo>/.claude/worktrees/agent-<id>` on
/// `worktree-agent-<id>`, from the pool's tip) instead of the worker's pool.
/// The agent commits `commits` files there; its transcript records that
/// folder as its `cwd`. Returns the fixture, its projects folder, the pool
/// and the stray folder.
async fn fallback_agent(
    worker_id: &str,
    commits: &[&str],
) -> (RoutingFixture, tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let (fixture, projects, transcript) = agent_watch_fixture_on(TestGit::Real, worker_id).await;
    let pool = fixture.team.worker(worker_id).await.expect("worker").worktree;
    let repo = fixture._root.path().to_path_buf();
    let stray = repo.join(".claude").join("worktrees").join("agent-a1b2c3");
    let pool_tip = git_stdout(&pool, &["rev-parse", "HEAD"]);
    run_git(
        &repo,
        &["worktree", "add", "-q", "-b", "worktree-agent-a1b2c3", &stray.to_string_lossy(), &pool_tip],
    );
    for name in commits {
        std::fs::write(stray.join(name), "agent work\n").expect("write in the stray worktree");
        run_git(&stray, &["add", "."]);
        run_git(&stray, &["commit", "-q", "-m", name]);
    }
    let first = serde_json::json!({
        "type": "user",
        "cwd": stray.to_string_lossy(),
        "message": {"role": "user", "content": "do the step"},
    });
    write_agent_transcript(&transcript, &format!("{first}\n{AGENT_TRANSCRIPT}"));
    (fixture, projects, pool, stray)
}

// Real-git tier: folding drives a real Claude Code worktree (rev-parse --git-common-dir, merge --ff-only, worktree remove) through the run passthrough, which the fake does not model.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_fallback_agent_worktree_is_folded_into_the_worker_branch() {
    let (fixture, _projects, pool, stray) = fallback_agent("agentFold01", &["fold-a.txt", "fold-b.txt"]).await;
    let team = &fixture.team;
    let stray_tip = git_stdout(&stray, &["rev-parse", "HEAD"]);
    // team_agent_started says the agent runs outside the pool.
    let started = start_agent(team, "agentFold01", serde_json::json!({})).await;
    assert!(started.success, "{}", started.output);
    for needed in [
        format!("runs in {}", stray.display()),
        format!("not in agentFold01's pool {}", pool.display()),
        "fast-forwards its commits onto".to_string(),
    ] {
        assert!(started.output.contains(&needed), "missing {needed:?} in {}", started.output);
    }
    // When it finishes, its commits land on the worker's branch and the
    // stray worktree and its branch are gone.
    let mut notices = team.subscribe_board();
    let done = team
        .agent_done("agentFold01", "done".to_string(), false)
        .await
        .expect("finish the agent worker");
    assert_eq!(done.status, WorkerStatus::Completed);
    assert_eq!(git_stdout(&pool, &["rev-parse", "HEAD"]), stray_tip);
    assert!(pool.join("fold-b.txt").exists());
    assert!(!stray.exists(), "the stray worktree is removed");
    assert_eq!(
        git_stdout(fixture._root.path(), &["branch", "--list", "worktree-agent-a1b2c3"]),
        ""
    );
    let found = count_notices(&mut notices, "fast-forwarded");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("worker_id=agentFold01\n"), "{}", found[0]);
    assert!(found[0].contains("removed that worktree and its branch worktree-agent-a1b2c3"), "{}", found[0]);
    team.shutdown().await;
}

// Real-git tier: folding drives a real Claude Code worktree (rev-parse --git-common-dir, merge --ff-only, worktree remove) through the run passthrough, which the fake does not model.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_non_fast_forward_fallback_is_reported_not_forced() {
    let (fixture, _projects, pool, stray) = fallback_agent("agentFold02", &["fold-c.txt"]).await;
    let team = &fixture.team;
    // The worker's branch moved on meanwhile: the stray tip no longer
    // fast-forwards it.
    std::fs::write(pool.join("pool-side.txt"), "pool\n").expect("write in the pool");
    run_git(&pool, &["add", "."]);
    run_git(&pool, &["commit", "-q", "-m", "pool side"]);
    let pool_tip = git_stdout(&pool, &["rev-parse", "HEAD"]);
    let stray_tip = git_stdout(&stray, &["rev-parse", "HEAD"]);
    assert!(start_agent(team, "agentFold02", serde_json::json!({})).await.success);
    let mut notices = team.subscribe_board();
    team.agent_done("agentFold02", "done".to_string(), false)
        .await
        .expect("finish the agent worker");
    // Nothing forced, nothing removed.
    assert_eq!(git_stdout(&pool, &["rev-parse", "HEAD"]), pool_tip);
    assert!(stray.exists(), "the stray worktree stays");
    assert_eq!(git_stdout(&stray, &["rev-parse", "HEAD"]), stray_tip);
    let found = count_notices(&mut notices, "is not a fast-forward");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("worker_id=agentFold02\n"), "{}", found[0]);
    assert!(found[0].contains("by hand"), "{}", found[0]);
    team.shutdown().await;
}

/// Bug 428191c9: an agent worker whose agent the lead launched without
/// isolation from its own checkout (the fixture's root) and told to work in
/// the pool. Its transcript's first `cwd` is the lead checkout, never a
/// `.claude/worktrees` folder. Returns the fixture, its projects folder, the
/// pool and the lead checkout.
async fn lead_started_agent(
    worker_id: &str,
) -> (RoutingFixture, tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let (fixture, projects, transcript) = agent_watch_fixture(worker_id).await;
    let pool = fixture.team.worker(worker_id).await.expect("worker").worktree;
    let lead = fixture._root.path().to_path_buf();
    let first = serde_json::json!({
        "type": "user",
        "cwd": lead.to_string_lossy(),
        "message": {"role": "user", "content": "do the step"},
    });
    write_agent_transcript(&transcript, &format!("{first}\n{AGENT_TRANSCRIPT}"));
    (fixture, projects, pool, lead)
}

#[tokio::test]
async fn an_agent_started_in_the_lead_checkout_gets_no_stray_note() {
    crate::mnemo2::test_budget::within_budget("an_agent_started_in_the_lead_checkout_gets_no_stray_note", async move {
        let (fixture, _projects, _pool, _lead) = lead_started_agent("agentStray01").await;
        let team = &fixture.team;
        let started = start_agent(team, "agentStray01", serde_json::json!({})).await;
        assert!(started.success, "{}", started.output);
        assert!(started.output.contains("follows its transcript"), "{}", started.output);
        assert!(!started.output.contains("runs in"), "{}", started.output);
        assert!(!started.output.contains("not in agentStray01's pool"), "{}", started.output);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_finished_agent_with_pool_commits_gets_no_bring_commits_notice() {
    crate::mnemo2::test_budget::within_budget("a_finished_agent_with_pool_commits_gets_no_bring_commits_notice", async move {
        let (fixture, _projects, pool, lead) = lead_started_agent("agentStray02").await;
        let team = &fixture.team;
        assert!(start_agent(team, "agentStray02", serde_json::json!({})).await.success);
        // The agent committed in its pool; the lead checkout is dirty with
        // the lead's own edits, which say nothing about the agent.
        fixture.git.commit_files(&pool, "the step", &[("stray-pool.txt", "agent work\n")]);
        std::fs::write(lead.join("lead-edit.txt"), "lead\n").expect("dirty the lead checkout");
        let mut notices = team.subscribe_board();
        let done = team
            .agent_done("agentStray02", "done".to_string(), false)
            .await
            .expect("finish the agent worker");
        assert_eq!(done.status, WorkerStatus::Completed);
        assert!(count_notices(&mut notices, "worker_id=agentStray02\n").iter().all(|text| {
            !text.contains("by hand") && !text.contains("made no commits") && !text.contains("not in its pool")
        }));
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_agent_with_no_commits_and_a_dirty_lead_checkout_is_reported() {
    crate::mnemo2::test_budget::within_budget("an_agent_with_no_commits_and_a_dirty_lead_checkout_is_reported", async move {
        let (fixture, _projects, _pool, lead) = lead_started_agent("agentStray03").await;
        let team = &fixture.team;
        let branch = team.worker("agentStray03").await.expect("worker").branch;
        assert!(start_agent(team, "agentStray03", serde_json::json!({})).await.success);
        // No commit on the worker's branch, but the lead checkout has changes.
        std::fs::write(lead.join("agent-edit.txt"), "wrong folder\n").expect("dirty the lead checkout");
        let mut notices = team.subscribe_board();
        team.agent_done("agentStray03", "done".to_string(), false)
            .await
            .expect("finish the agent worker");
        let found = count_notices(&mut notices, "made no commits");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with("worker_id=agentStray03\n"), "{}", found[0]);
        let wanted = format!(
            "made no commits on {branch}; the lead checkout {} has uncommitted changes it may have made.",
            lead.display()
        );
        assert!(found[0].contains(&wanted), "missing {wanted:?} in {}", found[0]);
        assert!(!found[0].contains("by hand"), "{}", found[0]);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn team_status_shows_agent_activity_from_the_transcript() {
    crate::mnemo2::test_budget::within_budget("team_status_shows_agent_activity_from_the_transcript", async move {
        let (fixture, _projects, transcript) = agent_watch_fixture("agentWatch02").await;
        let team = &fixture.team;
        write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
        assert!(start_agent(team, "agentWatch02", serde_json::json!({})).await.success);
        let agent = status_agent(team, "agentWatch02").await;
        assert_eq!(agent["id"], "a1b2c3");
        assert_eq!(agent["tool_calls"], 2, "{agent}");
        assert_eq!(agent["tokens"], 1125, "{agent}");
        assert_eq!(agent["input_tokens"], 11, "{agent}");
        assert_eq!(agent["output_tokens"], 7, "{agent}");
        assert_eq!(agent["cache_read_tokens"], 103, "{agent}");
        assert_eq!(agent["cache_write_tokens"], 1004, "{agent}");
        // The lines name no model, so nothing prices them: unknown, never zero.
        assert!(agent["cost_micros"].is_null(), "{agent}");
        assert_eq!(agent["cost_note"], "unknown not priced", "{agent}");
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
    })
    .await;
}

#[tokio::test]
async fn agent_watch_prices_an_opus_agent_in_team_status() {
    crate::mnemo2::test_budget::within_budget("agent_watch_prices_an_opus_agent_in_team_status", async move {
        let (fixture, _projects, transcript) = agent_watch_fixture("agentCost01").await;
        let team = &fixture.team;
        write_agent_transcript(
            &transcript,
            concat!(
                "{\"type\":\"user\",\"timestamp\":\"2026-11-27T09:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":\"do the step\"}}\n",
                "{\"type\":\"assistant\",\"timestamp\":\"2026-11-27T09:00:04.000Z\",\"message\":{\"id\":\"m1\",\"model\":\"claude-opus-5-5\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"ok\"}],\"usage\":{\"input_tokens\":1000,\"output_tokens\":2000,\"cache_read_input_tokens\":30000,\"cache_creation_input_tokens\":4000}}}\n",
            ),
        );
        assert!(start_agent(team, "agentCost01", serde_json::json!({})).await.success);
        // Spend from a Mnemo session before the worker ran as an agent.
        if let Some(record) = team.records.lock().await.iter_mut().find(|r| r.id == "agentCost01") {
            record.cost_micros = Some(5_000);
        }
        // Looked at twice: the agent's part never counts twice.
        for _ in 0..2 {
            let result = team
                .handle_lead_host_tool("team_status", serde_json::json!({"worker_id": "agentCost01", "include": ["agent"]}))
                .await;
            assert!(result.success, "{}", result.output);
            let parsed: serde_json::Value = serde_json::from_str(&result.output).expect("status json");
            let worker = &parsed["result"][0];
            let agent = &worker["agent"];
            // 1000 x 4 + 2000 x 20 + 30000 x 0.20 + 4000 x 5 micro-USD.
            assert_eq!(agent["cost_micros"], 70_000, "{agent}");
            assert!(agent["cost_note"].is_null(), "{agent}");
            // The session's spend plus the agent's.
            assert_eq!(worker["cost_micros"], 75_000, "{worker}");
            assert_eq!(agent["started_ms"], 1_795_770_000_000_u64, "{agent}");
        }
        let record = team.worker("agentCost01").await.expect("the worker");
        assert_eq!(record.cost_micros, Some(5_000), "the session's spend is kept");
        assert_eq!(record.agent_cost_micros, Some(70_000));
        assert_eq!(record.total_cost_micros(), Some(75_000));
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_agent_workers_elapsed_follows_its_transcript() {
    crate::mnemo2::test_budget::within_budget("an_agent_workers_elapsed_follows_its_transcript", async move {
        let (fixture, _projects, transcript) = agent_watch_fixture("agentElapsed01").await;
        let team = &fixture.team;
        write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
        assert!(start_agent(team, "agentElapsed01", serde_json::json!({})).await.success);
        // Created 30 minutes ago, nothing seen since; the agent last wrote
        // its transcript 12 minutes after the worker was created.
        let created_at_ms = crate::mnemo2::phase3::now_ms() - 30 * 60_000;
        if let Some(record) = team.records.lock().await.iter_mut().find(|r| r.id == "agentElapsed01") {
            record.created_at_ms = created_at_ms;
            record.last_activity_ms = created_at_ms;
            record.elapsed_ms = 0;
        }
        age_transcript(&transcript, 18 * 60);
        team.agent_watch_tick().await;
        let record = team.worker("agentElapsed01").await.expect("the worker");
        assert!(record.last_activity_ms > created_at_ms, "{}", record.last_activity_ms);
        assert_eq!(record.elapsed_ms, record.last_activity_ms - created_at_ms);
        let twelve_minutes: u128 = 12 * 60_000;
        assert!(
            record.elapsed_ms.abs_diff(twelve_minutes) < 5_000,
            "elapsed {} ms, expected about 12 minutes",
            record.elapsed_ms
        );
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_silent_agent_is_flagged_stalled() {
    crate::mnemo2::test_budget::within_budget("a_silent_agent_is_flagged_stalled", async move {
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
    })
    .await;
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

#[tokio::test]
async fn a_finished_agent_transcript_finishes_the_worker_without_team_agent_done() {
    crate::mnemo2::test_budget::within_budget("a_finished_agent_transcript_finishes_the_worker_without_team_agent_done", async move {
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
    })
    .await;
}

#[tokio::test]
async fn an_agent_without_a_final_message_finishes_with_the_fallback_report() {
    crate::mnemo2::test_budget::within_budget("an_agent_without_a_final_message_finishes_with_the_fallback_report", async move {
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
    })
    .await;
}

#[tokio::test]
async fn team_agent_done_after_an_auto_finish_keeps_one_notice_and_takes_the_leads_report() {
    crate::mnemo2::test_budget::within_budget("team_agent_done_after_an_auto_finish_keeps_one_notice_and_takes_the_leads_report", async move {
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
    })
    .await;
}

#[tokio::test]
async fn team_agent_done_failed_after_an_auto_finish_marks_it_failed() {
    crate::mnemo2::test_budget::within_budget("team_agent_done_failed_after_an_auto_finish_marks_it_failed", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_lead_team_agent_done_before_the_watcher_leaves_nothing_to_finish() {
    crate::mnemo2::test_budget::within_budget("a_lead_team_agent_done_before_the_watcher_leaves_nothing_to_finish", async move {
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
    })
    .await;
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
    crate::mnemo2::test_budget::within_budget("a_handback_finishes_the_worker_with_its_message", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_finished_flag_without_a_handback_does_not_finish_early() {
    crate::mnemo2::test_budget::within_budget("a_finished_flag_without_a_handback_does_not_finish_early", async move {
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
    })
    .await;
}

#[tokio::test]
async fn an_agent_that_never_hands_back_finishes_after_the_stall_window() {
    crate::mnemo2::test_budget::within_budget("an_agent_that_never_hands_back_finishes_after_the_stall_window", async move {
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
    })
    .await;
}

#[tokio::test]
async fn an_agent_waiting_on_its_background_command_is_not_finished_by_silence() {
    crate::mnemo2::test_budget::within_budget("an_agent_waiting_on_its_background_command_is_not_finished_by_silence", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_lost_background_notification_stops_blocking_after_the_cap() {
    crate::mnemo2::test_budget::within_budget("a_lost_background_notification_stops_blocking_after_the_cap", async move {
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
    })
    .await;
}

#[tokio::test]
async fn an_old_runs_handback_does_not_finish_a_resumed_run() {
    crate::mnemo2::test_budget::within_budget("an_old_runs_handback_does_not_finish_a_resumed_run", async move {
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
    })
    .await;
}

#[tokio::test]
async fn team_progress_lands_in_the_log_and_notifies() {
    crate::mnemo2::test_budget::within_budget("team_progress_lands_in_the_log_and_notifies", async move {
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
    })
    .await;
}

#[test]
fn the_agent_prompt_names_the_read_tools_and_no_cd_rule() {
    crate::mnemo2::test_budget::within_budget_sync("the_agent_prompt_names_the_read_tools_and_no_cd_rule", move || {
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
        assert!(
            prompt.contains("ToolSearch query \"select:mcp__plugin_mnemo_mnemo__memory_search,mcp__plugin_mnemo_mnemo__search,mcp__plugin_mnemo_mnemo__search_read,mcp__plugin_mnemo_mnemo__graph_context,mcp__plugin_mnemo_mnemo__graph_impact\""),
            "{prompt}"
        );
        assert!(prompt.contains("memory_search (pass worker_id \"agentWatch06\")"), "{prompt}");
        assert!(
            prompt.contains("- Use no other Mnemo tool: no team_*, plan_*, memory_write or other writing tool."),
            "{prompt}"
        );
        assert!(!prompt.contains("Do not use Mnemo's team_* or plan_* tools."), "{prompt}");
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
    });
}

/// The agent rule names the route to the lead branch's newer commits, which
/// the agent can never merge itself (plan 55ffe93e step 8).
#[test]
fn agent_prompt_names_team_integrate() {
    crate::mnemo2::test_budget::within_budget_sync("agent_prompt_names_team_integrate", move || {
        let mut record = worker(std::path::Path::new("D:/proj"), "agentWatch07");
        record.claude_agent = Some("opus".into());
        let prompt = super::record::agent_prompt(&record);
        assert!(
            prompt.contains(
                "end your turn asking the lead to run team_integrate for your worker id; it merges them into your checkout."
            ),
            "{prompt}"
        );
    });
}

#[test]
fn the_audit_agent_prompt_names_the_read_tools_and_forbids_writing_ones() {
    crate::mnemo2::test_budget::within_budget_sync("the_audit_agent_prompt_names_the_read_tools_and_forbids_writing_ones", move || {
        let mut record = worker(std::path::Path::new("D:/proj"), "auditRead01");
        record.claude_agent = Some("opus".into());
        let prompt = super::record::audit_agent_prompt(&record);
        assert!(
            prompt.contains("ToolSearch query \"select:mcp__plugin_mnemo_mnemo__memory_search,mcp__plugin_mnemo_mnemo__search,mcp__plugin_mnemo_mnemo__search_read,mcp__plugin_mnemo_mnemo__graph_context,mcp__plugin_mnemo_mnemo__graph_impact\""),
            "{prompt}"
        );
        assert!(prompt.contains("memory_search (pass worker_id \"auditRead01\")"), "{prompt}");
        assert!(prompt.contains("- Use no other Mnemo tool: no team_*, plan_*, memory_write or other writing tool"), "{prompt}");
        assert!(prompt.contains("- You are read-only: change no file"), "{prompt}");
        assert!(!prompt.contains("Do not use Mnemo's team_* or plan_* tools."), "{prompt}");
    });
}

#[test]
fn the_audit_agent_definition_lists_the_read_tools_and_no_writing_tool() {
    crate::mnemo2::test_budget::within_budget_sync("the_audit_agent_definition_lists_the_read_tools_and_no_writing_tool", move || {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../mnemo2/plugin/agents/mnemo-audit.md");
        let text = std::fs::read_to_string(&file).expect("mnemo-audit.md");
        let tools = text
            .lines()
            .find_map(|line| line.strip_prefix("tools:"))
            .expect("a tools line");
        let listed: Vec<&str> = tools.split(',').map(str::trim).collect();
        for name in crate::mnemo2::mcp_server::READ_ONLY_TOOLS {
            let full = format!("mcp__plugin_mnemo_mnemo__{name}");
            assert!(listed.contains(&full.as_str()), "{full} in {listed:?}");
        }
        for tool in &listed {
            let allowed = ["Read", "Grep", "Glob", "ToolSearch"].contains(tool)
                || crate::mnemo2::mcp_server::READ_ONLY_TOOLS
                    .iter()
                    .any(|name| *tool == format!("mcp__plugin_mnemo_mnemo__{name}"));
            assert!(allowed, "{tool} is not a read tool");
        }
    });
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
    crate::mnemo2::test_budget::within_budget("team_agent_started_ignores_a_path_outside_claude_projects", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_replaced_transcript_resets_the_counts() {
    crate::mnemo2::test_budget::within_budget("a_replaced_transcript_resets_the_counts", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_partial_line_is_read_once() {
    crate::mnemo2::test_budget::within_budget("a_partial_line_is_read_once", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_second_finish_notifies_again() {
    crate::mnemo2::test_budget::within_budget("a_second_finish_notifies_again", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_short_continuation_between_ticks_is_still_finished() {
    crate::mnemo2::test_budget::within_budget("a_short_continuation_between_ticks_is_still_finished", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_tick_during_a_continuation_start_does_not_finish_the_new_run() {
    crate::mnemo2::test_budget::within_budget("a_tick_during_a_continuation_start_does_not_finish_the_new_run", async move {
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
    })
    .await;
}

#[tokio::test]
async fn an_auto_finish_closes_a_fix_round() {
    crate::mnemo2::test_budget::within_budget("an_auto_finish_closes_a_fix_round", async move {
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
    })
    .await;
}

// --- Following an agent worker the lead resumes (plan e9cc916d, step 1) -----

/// The question a read-back agent hands back at the end of its first turn.
const READ_BACK_QUESTIONS: &str = "Before I start: 1. Which module owns the wiring? 2. May I touch the tests?";

/// A read-back agent worker whose agent ended its first turn with questions,
/// after one watcher pass finished it.
async fn read_back_asked(
    worker_id: &str,
) -> (RoutingFixture, tempfile::TempDir, std::path::PathBuf) {
    let (fixture, projects, transcript) =
        agent_watch_fixture_with(TestGit::fake(), worker_id, true).await;
    write_agent_transcript(&transcript, FINISHED_TRANSCRIPT);
    assert!(start_agent(&fixture.team, worker_id, serde_json::json!({})).await.success);
    fixture.team.drain_external_notices();
    append_agent_jsonl(&transcript, &handback_line("toolu_q1", READ_BACK_QUESTIONS));
    fixture.team.agent_watch_tick().await;
    (fixture, projects, transcript)
}

#[tokio::test]
async fn a_resumed_read_back_agent_goes_back_to_working() {
    crate::mnemo2::test_budget::within_budget("a_resumed_read_back_agent_goes_back_to_working", async move {
        let (fixture, _projects, transcript) = read_back_asked("agentResume01").await;
        let team = &fixture.team;
        let worker = team.worker("agentResume01").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Completed);
        assert_eq!(worker.turns, 1);
        assert_eq!(status_entry(team, "agentResume01").await["agent_phase"], "waiting_on_lead");
        // Its notice asks the lead to answer, not to review.
        let notices = team.drain_external_notices();
        let asked: Vec<_> = notices.iter().filter(|notice| notice.contains("agentResume01")).collect();
        assert_eq!(asked.len(), 1, "{notices:?}");
        assert!(asked[0].contains("agentResume01 asked its read-back questions (below). Answer them: team_message agentResume01, then SendMessage to its agent."), "{}", asked[0]);
        assert!(asked[0].contains(READ_BACK_QUESTIONS), "{}", asked[0]);
        assert!(!asked[0].contains("Review it now"), "{}", asked[0]);
        // The lead answers with SendMessage only: no team_message, no
        // team_agent_started. The agent writes again.
        append_agent_line(&transcript, "Thanks, wiring it now.");
        team.agent_watch_tick().await;
        let worker = team.worker("agentResume01").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working);
        assert_eq!(worker.turns, 1);
        assert_eq!(status_entry(team, "agentResume01").await["agent_phase"], "running");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_stale_finished_notice_is_dropped_after_the_agent_resumes() {
    crate::mnemo2::test_budget::within_budget("a_stale_finished_notice_is_dropped_after_the_agent_resumes", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentResume02").await;
        let team = &fixture.team;
        assert_eq!(team.worker("agentResume02").await.expect("worker").status, WorkerStatus::Completed);
        // The finished notice is queued, not yet delivered; the lead resumes
        // the agent with SendMessage and it writes again.
        append_agent_line(&transcript, "Committing the rest now.");
        team.agent_watch_tick().await;
        let delivered = team.current_notices(team.drain_external_notices()).await;
        let stale: Vec<_> = delivered
            .iter()
            .filter(|notice| notice.contains("agentResume02") && notice.contains("finished its turn"))
            .collect();
        assert!(stale.is_empty(), "a stale finished notice was delivered: {stale:?}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn team_agent_started_continues_a_finished_agent_worker() {
    crate::mnemo2::test_budget::within_budget("team_agent_started_continues_a_finished_agent_worker", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentResume03").await;
        let team = &fixture.team;
        assert_eq!(team.worker("agentResume03").await.expect("worker").status, WorkerStatus::Completed);
        let closed_at = std::fs::metadata(&transcript).expect("transcript").len();
        // The same agent, registered again after its turn ended.
        let same = start_agent(team, "agentResume03", serde_json::json!({})).await;
        assert!(same.success, "{}", same.output);
        assert!(same.output.contains("Continued agentResume03 with agent a1b2c3"), "{}", same.output);
        let worker = team.worker("agentResume03").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working);
        assert_eq!(worker.claude_agent_run_floor, Some(closed_at));
        assert_eq!(worker.claude_agent_transcript.as_deref(), Some(transcript.to_string_lossy().as_ref()));
        // It ends again; then another agent is registered for it.
        append_agent_line(&transcript, "Second run done.");
        append_agent_jsonl(&transcript, &handback_line("toolu_h2", "Second run done."));
        team.agent_watch_tick().await;
        let worker = team.worker("agentResume03").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Completed);
        assert_eq!(worker.turns, 2);
        let other = team
            .handle_lead_host_tool(
                "team_agent_started",
                serde_json::json!({"worker_id": "agentResume03", "agent_id": "d4e5f6"}),
            )
            .await;
        assert!(other.success, "{}", other.output);
        let worker = team.worker("agentResume03").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working);
        assert_eq!(worker.claude_agent_id.as_deref(), Some("d4e5f6"));
        assert_eq!(worker.claude_agent_run_floor, None);
        // A merged worker is still refused.
        team.update_worker("agentResume03", |worker| worker.status = WorkerStatus::Merged).await;
        let refused = start_agent(team, "agentResume03", serde_json::json!({})).await;
        assert!(!refused.success, "{}", refused.output);
        assert_eq!(team.worker("agentResume03").await.expect("worker").status, WorkerStatus::Merged);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_resume_after_a_turn_end_finishes_once_more() {
    crate::mnemo2::test_budget::within_budget("a_resume_after_a_turn_end_finishes_once_more", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentResume04").await;
        let team = &fixture.team;
        assert_eq!(finished_notices(team, "agentResume04").len(), 1);
        let closed = team.worker("agentResume04").await.expect("worker");
        assert_eq!(closed.claude_agent_closed_at, Some(std::fs::metadata(&transcript).expect("transcript").len()));
        // Resumed by SendMessage: the first run's hand-back is still in the
        // transcript and the meta flag still says finished, but neither ends
        // the resumed run.
        append_agent_line(&transcript, "Running the tests again.");
        team.agent_watch_tick().await;
        team.agent_watch_tick().await;
        let worker = team.worker("agentResume04").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working);
        assert_eq!(worker.turns, 1);
        assert_eq!(worker.claude_agent_run_floor, closed.claude_agent_closed_at);
        assert_eq!(worker.claude_agent_closed_at, None);
        assert!(finished_notices(team, "agentResume04").is_empty());
        // Its new turn end finishes it once more, exactly once.
        append_agent_jsonl(&transcript, &handback_line("toolu_h2", "Second run: tests pass."));
        team.agent_watch_tick().await;
        team.agent_watch_tick().await;
        let worker = team.worker("agentResume04").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Completed);
        assert_eq!(worker.turns, 2);
        assert_eq!(worker.report.as_deref(), Some("Second run: tests pass."));
        assert_eq!(finished_notices(team, "agentResume04").len(), 1);
        team.agent_watch_tick().await;
        assert!(finished_notices(team, "agentResume04").is_empty());
        assert_eq!(team.worker("agentResume04").await.expect("worker").turns, 2);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn non_assistant_lines_after_a_turn_end_do_not_resume() {
    crate::mnemo2::test_budget::within_budget("non_assistant_lines_after_a_turn_end_do_not_resume", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentResume05").await;
        let team = &fixture.team;
        // Claude Code's own lines after the turn end: a tool result, a meta
        // entry and a task notification.
        append_agent_jsonl(&transcript, "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_h1\",\"content\":\"ok\"}]}}\n");
        append_agent_jsonl(&transcript, "{\"type\":\"user\",\"isMeta\":true,\"message\":{\"role\":\"user\",\"content\":\"<system-reminder>x</system-reminder>\"}}\n");
        append_agent_jsonl(&transcript, &background_done_notice(BACKGROUND_ID));
        team.agent_watch_tick().await;
        assert_eq!(status_entry(team, "agentResume05").await["status"], "completed");
        assert_eq!(team.worker("agentResume05").await.expect("worker").status, WorkerStatus::Completed);
        // A transcript replaced by a shorter one is no resumed agent either.
        write_agent_transcript(&transcript, FINISHED_TRANSCRIPT);
        team.agent_watch_tick().await;
        assert_eq!(team.worker("agentResume05").await.expect("worker").status, WorkerStatus::Completed);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_agent_writing_during_review_sends_one_notice() {
    crate::mnemo2::test_budget::within_budget("an_agent_writing_during_review_sends_one_notice", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentResume06").await;
        let team = &fixture.team;
        team.update_worker("agentResume06", |worker| worker.status = WorkerStatus::InReview).await;
        let mut notices = team.subscribe_board();
        append_agent_line(&transcript, "One more fix.");
        team.agent_watch_tick().await;
        append_agent_line(&transcript, "And another.");
        team.agent_watch_tick().await;
        let sent = count_notices(&mut notices, "is writing again");
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(
            sent[0],
            "worker_id=agentResume06\nagentResume06's Claude Code agent is writing again while it is in_review; team_message it to continue the run, or stop the agent."
        );
        // A review in progress is never aborted silently.
        assert_eq!(team.worker("agentResume06").await.expect("worker").status, WorkerStatus::InReview);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_resumed_agent_is_detected_after_a_restart() {
    crate::mnemo2::test_budget::within_budget("a_resumed_agent_is_detected_after_a_restart", async move {
        let (fixture, projects, transcript) = auto_finished_agent("agentResume07").await;
        let team = &fixture.team;
        let closed = team.worker("agentResume07").await.expect("worker");
        assert_eq!(closed.status, WorkerStatus::Completed);
        assert!(closed.claude_agent_closed_at.is_some());
        // A Mnemo restart: the team comes back from its saved team.json.
        let state_dir = team.state_dir().to_path_buf();
        let root = team.workspace_root.clone();
        team.shutdown().await;
        let record = TeamPersistence::new(&state_dir)
            .load()
            .expect("load the ledger")
            .expect("a saved ledger")
            .workers
            .into_iter()
            .find(|worker| worker.id == "agentResume07")
            .expect("the saved worker");
        assert_eq!(record.claude_agent_closed_at, closed.claude_agent_closed_at, "the close point is saved");
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        let _projects_root = ThreadProjectsRoot::set(projects.path());
        let reopened = open_test_team_with_config(&fixture.git, &root, state.path(), vec![record], config.path()).await;
        assert!(reopened.attach_external_lead());
        // Nothing new yet: a fresh reading of the whole transcript resumes nothing.
        reopened.agent_watch_tick().await;
        assert_eq!(reopened.worker("agentResume07").await.expect("worker").status, WorkerStatus::Completed);
        append_agent_line(&transcript, "Continuing after the answer.");
        reopened.agent_watch_tick().await;
        let worker = reopened.worker("agentResume07").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working);
        assert_eq!(worker.claude_agent_run_floor, closed.claude_agent_closed_at);
        assert!(finished_notices(&reopened, "agentResume07").is_empty());
        reopened.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn unfinished_agent_error_names_a_background_wait() {
    crate::mnemo2::test_budget::within_budget("unfinished_agent_error_names_a_background_wait", async move {
        let mut record = worker(std::path::Path::new("D:/proj"), "agentBgWait00");
        record.claude_agent = Some("opus".into());
        record.status = WorkerStatus::Working;
        assert_eq!(
            super::record::unfinished_agent_error(&record, false).as_deref(),
            Some("agentBgWait00 runs as a Claude Code agent that has not finished: wait for the agent to end; Mnemo then finishes the worker")
        );
        assert_eq!(
            super::record::unfinished_agent_error(&record, true).as_deref(),
            Some("agentBgWait00 runs as a Claude Code agent that has not finished: its agent is waiting on a background command it started; Mnemo finishes the worker when the agent ends")
        );
        // team_review on an agent worker whose agent waits on its own command.
        let (fixture, _projects, transcript) = agent_watch_fixture("agentBgWait01").await;
        let team = &fixture.team;
        write_agent_transcript(&transcript, &background_transcript());
        assert!(start_agent(team, "agentBgWait01", serde_json::json!({})).await.success);
        assert_eq!(status_agent(team, "agentBgWait01").await["waiting_on_background"], true);
        let evidence: ReviewEvidence = serde_json::from_value(json!({})).expect("evidence");
        let refused = team
            .review("agentBgWait01", "looks fine".into(), Vec::new(), evidence)
            .await
            .expect_err("an unfinished agent worker is not reviewed");
        assert!(refused.ends_with("its agent is waiting on a background command it started; Mnemo finishes the worker when the agent ends"), "{refused}");
        // Its command reports back: the ordinary refusal again.
        append_agent_jsonl(&transcript, &background_done_notice(BACKGROUND_ID));
        assert_eq!(status_agent(team, "agentBgWait01").await["waiting_on_background"], false);
        let evidence: ReviewEvidence = serde_json::from_value(json!({})).expect("evidence");
        let refused = team
            .review("agentBgWait01", "looks fine".into(), Vec::new(), evidence)
            .await
            .expect_err("still unfinished");
        assert!(refused.ends_with("wait for the agent to end; Mnemo then finishes the worker"), "{refused}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn non_assistant_growth_does_not_let_the_old_finish_flag_end_a_continued_run() {
    crate::mnemo2::test_budget::within_budget("non_assistant_growth_does_not_let_the_old_finish_flag_end_a_continued_run", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentResume11").await;
        let team = &fixture.team;
        assert_eq!(finished_notices(team, "agentResume11").len(), 1);
        // Claude Code's own lines after the turn end, no assistant record.
        append_agent_jsonl(&transcript, "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_h1\",\"content\":\"ok\"}]}}\n");
        append_agent_jsonl(&transcript, "{\"type\":\"user\",\"isMeta\":true,\"message\":{\"role\":\"user\",\"content\":\"<system-reminder>x</system-reminder>\"}}\n");
        // The lead continues it, but its SendMessage never reaches the agent;
        // the old meta flag still says finished.
        continue_agent(team, "agentResume11").await;
        std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
        let mut notices = team.subscribe_board();
        // Silent past the stall window.
        age_transcript(&transcript, 11 * 60);
        team.agent_watch.backdate_run_start_for_test("agentResume11", 11 * 60_000);
        team.agent_watch_tick().await;
        let worker = team.worker("agentResume11").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working, "the old finish flag ended the continued run");
        assert_eq!(worker.turns, 1);
        assert!(finished_notices(team, "agentResume11").is_empty());
        assert_eq!(count_notices(&mut notices, "has written nothing").len(), 1);
        let agent = status_agent(team, "agentResume11").await;
        assert_eq!(agent["stalled"], true, "{agent}");
        assert_eq!(agent["finished"], false, "{agent}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn re_registering_a_resumed_agent_keeps_its_run_floor() {
    crate::mnemo2::test_budget::within_budget("re_registering_a_resumed_agent_keeps_its_run_floor", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentResume08").await;
        let team = &fixture.team;
        assert_eq!(finished_notices(team, "agentResume08").len(), 1);
        let closed_at = team.worker("agentResume08").await.expect("worker").claude_agent_closed_at;
        assert!(closed_at.is_some());
        // Resumed by SendMessage and followed by a watcher pass.
        append_agent_line(&transcript, "Working on the answer.");
        team.agent_watch_tick().await;
        assert_eq!(team.worker("agentResume08").await.expect("worker").status, WorkerStatus::Working);
        // The lead then registers the same agent again.
        let again = start_agent(team, "agentResume08", serde_json::json!({})).await;
        assert!(again.success, "{}", again.output);
        let worker = team.worker("agentResume08").await.expect("worker");
        assert_eq!(worker.claude_agent_run_floor, closed_at, "the run floor stays");
        // The first run's hand-back and meta flag do not finish the resumed run.
        team.agent_watch_tick().await;
        team.agent_watch_tick().await;
        let worker = team.worker("agentResume08").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working);
        assert_eq!(worker.turns, 1);
        assert!(finished_notices(team, "agentResume08").is_empty());
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn team_message_after_a_resumed_turn_floors_at_the_close_point() {
    crate::mnemo2::test_budget::within_budget("team_message_after_a_resumed_turn_floors_at_the_close_point", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentResume09").await;
        let team = &fixture.team;
        assert_eq!(finished_notices(team, "agentResume09").len(), 1);
        let closed_at = team.worker("agentResume09").await.expect("worker").claude_agent_closed_at;
        // The agent ran a whole new turn after the close, before any pass.
        append_agent_line(&transcript, "Answered and fixed.");
        append_agent_jsonl(&transcript, &handback_line("toolu_h2", "Answered and fixed."));
        continue_agent(team, "agentResume09").await;
        assert_eq!(team.worker("agentResume09").await.expect("worker").claude_agent_run_floor, closed_at);
        team.agent_watch_tick().await;
        team.agent_watch_tick().await;
        let worker = team.worker("agentResume09").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Completed);
        assert_eq!(worker.turns, 2);
        assert_eq!(worker.report.as_deref(), Some("Answered and fixed."));
        assert_eq!(finished_notices(team, "agentResume09").len(), 1);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_replaced_transcript_does_not_resume_a_closed_run() {
    crate::mnemo2::test_budget::within_budget("a_replaced_transcript_does_not_resume_a_closed_run", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentResume10").await;
        let team = &fixture.team;
        let closed_at = team.worker("agentResume10").await.expect("worker").claude_agent_closed_at.expect("close point");
        // Another file, longer than the close point, with an assistant record
        // past it.
        let mut text = String::from("{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"another prompt\"}}\n");
        while (text.len() as u64) <= closed_at {
            text.push_str("{\"type\":\"user\",\"isMeta\":true,\"message\":{\"role\":\"user\",\"content\":\"<system-reminder>filler</system-reminder>\"}}\n");
        }
        text.push_str("{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Someone else.\"}]}}\n");
        write_agent_transcript(&transcript, &text);
        team.agent_watch_tick().await;
        append_agent_line(&transcript, "Still someone else.");
        team.agent_watch_tick().await;
        assert_eq!(team.worker("agentResume10").await.expect("worker").status, WorkerStatus::Completed);
        // The lead can still continue it explicitly; the stale close point is
        // not its floor, the file's length now is.
        continue_agent(team, "agentResume10").await;
        let length = std::fs::metadata(&transcript).expect("transcript").len();
        assert_eq!(team.worker("agentResume10").await.expect("worker").claude_agent_run_floor, Some(length));
        std::fs::write(transcript.with_extension("meta.json"), "{\"finished\":true}").expect("meta");
        team.agent_watch_tick().await;
        let worker = team.worker("agentResume10").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working, "the continued run is not finished");
        assert_eq!(worker.turns, 1);
        team.shutdown().await;
    })
    .await;
}

// --- The close point and the resume boundary (plan 39074a3f) ---------------

/// The agent object of `team_status`: `AgentView::to_json` names every field,
/// each with its own value, and nothing else.
#[test]
fn agent_view_json_names_every_field() {
    crate::mnemo2::test_budget::within_budget_sync("agent_view_json_names_every_field", || {
        use super::agent_watch::AgentView;
        use crate::mnemo2::pricing::{AgentCost, TokenSums};
        let view = AgentView {
            id: "a1b2c3d4".to_string(),
            transcript: Some("C:/projects/p1/session1/subagents/agent-a1b2c3d4.jsonl".to_string()),
            last_activity_ms: Some(1_700_000_000_001),
            tool_calls: 7,
            tokens: 1125,
            usage: TokenSums {
                input_tokens: 11,
                output_tokens: 5,
                cache_read_tokens: 100,
                cache_write_tokens: 1000,
                cache_write_1h_tokens: 900,
            },
            started_ms: Some(1_700_000_000_002),
            cost: AgentCost {
                micros: Some(4321),
                unpriced: Vec::new(),
            },
            finished: true,
            stalled: true,
            waiting_on_background: true,
        };
        let agent = view.to_json();
        assert_eq!(agent["id"], "a1b2c3d4", "{agent}");
        assert_eq!(
            agent["transcript"], "C:/projects/p1/session1/subagents/agent-a1b2c3d4.jsonl",
            "{agent}"
        );
        assert_eq!(agent["last_activity_ms"], 1_700_000_000_001u64, "{agent}");
        assert_eq!(agent["tool_calls"], 7, "{agent}");
        assert_eq!(agent["tokens"], 1125, "{agent}");
        assert_eq!(agent["input_tokens"], 11, "{agent}");
        assert_eq!(agent["output_tokens"], 5, "{agent}");
        assert_eq!(agent["cache_read_tokens"], 100, "{agent}");
        assert_eq!(agent["cache_write_tokens"], 1000, "{agent}");
        assert_eq!(agent["started_ms"], 1_700_000_000_002u64, "{agent}");
        assert_eq!(agent["cost_micros"], 4321, "{agent}");
        assert_eq!(agent["cost_note"], serde_json::Value::Null, "{agent}");
        assert_eq!(agent["finished"], true, "{agent}");
        assert_eq!(agent["stalled"], true, "{agent}");
        assert_eq!(agent["waiting_on_background"], true, "{agent}");
        assert_eq!(
            agent.as_object().expect("the agent object").len(),
            15,
            "every field once, none dropped: {agent}"
        );
    });
}

#[tokio::test]
async fn close_point_takes_the_larger_of_read_and_file() {
    crate::mnemo2::test_budget::within_budget("close_point_takes_the_larger_of_read_and_file", async move {
        let (fixture, _projects, transcript) = agent_watch_fixture("agentClose01").await;
        let team = &fixture.team;
        write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
        assert!(start_agent(team, "agentClose01", serde_json::json!({})).await.success);
        team.agent_watch_tick().await;
        let read = std::fs::metadata(&transcript).expect("transcript").len();
        assert!(read > 0, "the pass read the transcript");
        // Bytes written after the last look: the file's length wins, so what a
        // closed run had not read yet still counts as its own.
        append_agent_line(&transcript, "Written, not read yet.");
        let grown = std::fs::metadata(&transcript).expect("transcript").len();
        assert!(grown > read);
        let worker = team.worker("agentClose01").await.expect("worker");
        assert_eq!(
            team.agent_watch.close_point(&worker),
            Some(grown),
            "the file's length, not the read offset"
        );
        // A file shorter than the read (replaced at the same path): the read
        // offset wins, never the shorter file.
        write_agent_transcript(
            &transcript,
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"short\"}}\n",
        );
        let shrunk = std::fs::metadata(&transcript).expect("transcript").len();
        assert!(shrunk < read);
        let worker = team.worker("agentClose01").await.expect("worker");
        assert_eq!(
            team.agent_watch.close_point(&worker),
            Some(read),
            "the read offset, not the shorter file"
        );
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn close_point_of_a_remote_worker_ignores_the_local_file() {
    crate::mnemo2::test_budget::within_budget("close_point_of_a_remote_worker_ignores_the_local_file", async move {
        let (fixture, _projects, transcript) = agent_watch_fixture("agentClose02").await;
        let team = &fixture.team;
        write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
        assert!(start_agent(team, "agentClose02", serde_json::json!({})).await.success);
        team.agent_watch_tick().await;
        let read = std::fs::metadata(&transcript).expect("transcript").len();
        append_agent_line(&transcript, "Written on this host, read by nobody.");
        let grown = std::fs::metadata(&transcript).expect("transcript").len();
        assert!(grown > read);
        // A host runs the agent now: its copy of the transcript is the reading,
        // never this machine's file.
        team.update_worker("agentClose02", |worker| {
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
        })
        .await;
        let worker = team.worker("agentClose02").await.expect("worker");
        assert!(worker.claude_agent_transcript.is_some(), "the local transcript is still recorded");
        assert_eq!(
            team.agent_watch.close_point(&worker),
            Some(read),
            "the read offset; the local file is another host's run now"
        );
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn close_point_is_none_without_an_agent() {
    crate::mnemo2::test_budget::within_budget("close_point_is_none_without_an_agent", async move {
        let (fixture, _projects, transcript) = agent_watch_fixture("agentClose03").await;
        let team = &fixture.team;
        write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
        // No agent registered: nothing is known about any transcript.
        let worker = team.worker("agentClose03").await.expect("worker");
        assert_eq!(worker.claude_agent_id, None);
        assert_eq!(team.agent_watch.close_point(&worker), None);
        // A reading exists, but no agent id names it: still nothing.
        assert!(start_agent(team, "agentClose03", serde_json::json!({})).await.success);
        team.agent_watch_tick().await;
        let worker = team.worker("agentClose03").await.expect("worker");
        assert!(worker.claude_agent_id.is_some(), "the agent registered");
        assert!(worker.claude_agent_transcript.is_some(), "and its transcript is recorded");
        team.update_worker("agentClose03", |worker| worker.claude_agent_id = None).await;
        let worker = team.worker("agentClose03").await.expect("worker");
        assert_eq!(
            team.agent_watch.close_point(&worker),
            None,
            "no agent, so no close point even with a file and a reading"
        );
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_reply_past_the_close_point_counts_as_writing_after_close() {
    crate::mnemo2::test_budget::within_budget("a_reply_past_the_close_point_counts_as_writing_after_close", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentClose04").await;
        let team = &fixture.team;
        let closed_at = team.worker("agentClose04").await.expect("worker").claude_agent_closed_at.expect("close point");
        // The agent answers: an assistant record ending past the close point.
        append_agent_line(&transcript, "An answer after the close.");
        let written = std::fs::metadata(&transcript).expect("transcript").len();
        assert!(written > closed_at, "the record ends past the close point");
        // A look reads the record without the watcher following the run.
        let worker = team.worker("agentClose04").await.expect("worker");
        assert!(team.agent_view(&worker).await.is_some(), "the look reads the record");
        assert!(
            team.resume_agent_run_if_active("agentClose04").await,
            "a record past the close point moves the worker back to work"
        );
        let worker = team.worker("agentClose04").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working);
        assert_eq!(worker.claude_agent_run_floor, Some(closed_at), "the resumed run starts at the close point");
        assert_eq!(worker.claude_agent_closed_at, None);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_reply_at_the_close_point_does_not() {
    crate::mnemo2::test_budget::within_budget("a_reply_at_the_close_point_does_not", async move {
        let (fixture, _projects, transcript) = auto_finished_agent("agentClose05").await;
        let team = &fixture.team;
        let before = team.worker("agentClose05").await.expect("worker").claude_agent_closed_at.expect("close point");
        append_agent_line(&transcript, "An answer the close point already covers.");
        let written = std::fs::metadata(&transcript).expect("transcript").len();
        assert!(written > before);
        let worker = team.worker("agentClose05").await.expect("worker");
        assert!(team.agent_view(&worker).await.is_some(), "the look reads the record");
        // The close point is the record's own end: `end > closed_at` is false,
        // so a pass at exactly the close point resumes nothing.
        team.update_worker("agentClose05", |worker| worker.claude_agent_closed_at = Some(written)).await;
        assert!(
            !team.resume_agent_run_if_active("agentClose05").await,
            "a record ending at the close point wrote nothing past it"
        );
        let worker = team.worker("agentClose05").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Completed);
        assert_eq!(worker.claude_agent_closed_at, Some(written));
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn resume_blocked_needs_a_closed_run() {
    crate::mnemo2::test_budget::within_budget("resume_blocked_needs_a_closed_run", async move {
        let (fixture, _projects, transcript) = agent_watch_fixture("agentClose06").await;
        let team = &fixture.team;
        write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
        assert!(start_agent(team, "agentClose06", serde_json::json!({})).await.success);
        team.agent_watch_tick().await;
        let worker = team.worker("agentClose06").await.expect("worker");
        assert_eq!(worker.claude_agent_closed_at, None, "no run of it was closed");
        assert!(
            !team.agent_watch.resume_blocked(&worker),
            "an open run has no resume to block"
        );
        // Close the run, then replace its transcript with a shorter one: the
        // close point describes no file any more, so a resume is blocked at it.
        append_agent_jsonl(&transcript, FINISHED_HANDBACK);
        std::fs::write(
            transcript.with_extension("meta.json"),
            "{\"agentType\":\"general-purpose\",\"finished\":true}",
        )
        .expect("meta");
        team.agent_watch_tick().await;
        let worker = team.worker("agentClose06").await.expect("worker");
        let closed_at = worker.claude_agent_closed_at.expect("the close point");
        assert_eq!(worker.status, WorkerStatus::Completed);
        assert!(
            !team.agent_watch.resume_blocked(&worker),
            "the file still is the closed run's"
        );
        write_agent_transcript(
            &transcript,
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"another file\"}}\n",
        );
        assert!(std::fs::metadata(&transcript).expect("transcript").len() < closed_at);
        team.agent_watch_tick().await;
        let worker = team.worker("agentClose06").await.expect("worker");
        assert!(team.agent_watch.resume_blocked(&worker), "the closed run's transcript is gone");
        assert_eq!(worker.status, WorkerStatus::Completed, "a blocked resume follows nothing");
        team.shutdown().await;
    })
    .await;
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
    _git: TestGit,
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
    let git = TestGit::fake();
    init_git(&git, root.path());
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
    let team = open_test_team_with_config(&git, root.path(), state.path(), vec![record], config.path())
        .await;
    RestartFixture {
        _root: root,
        _state: state,
        _config: config,
        _projects: projects,
        _projects_root: projects_root,
        team,
        transcript,
        _git: git,
    }
}

#[tokio::test]
async fn a_running_agent_worker_survives_a_restart_and_is_finished_by_mnemo() {
    crate::mnemo2::test_budget::within_budget("a_running_agent_worker_survives_a_restart_and_is_finished_by_mnemo", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_stalled_agent_is_handed_back_at_startup() {
    crate::mnemo2::test_budget::within_budget("a_stalled_agent_is_handed_back_at_startup", async move {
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
    })
    .await;
}

#[tokio::test]
async fn an_agent_without_a_transcript_is_handed_back_at_startup() {
    crate::mnemo2::test_budget::within_budget("an_agent_without_a_transcript_is_handed_back_at_startup", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_recent_agent_without_a_transcript_survives_a_restart() {
    crate::mnemo2::test_budget::within_budget("a_recent_agent_without_a_transcript_survives_a_restart", async move {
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
    })
    .await;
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
    crate::mnemo2::test_budget::within_budget("an_unlaunched_agent_worker_reports_awaiting_launch", async move {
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
    })
    .await;
}

#[tokio::test]
async fn agent_phase_is_not_written_to_team_json() {
    crate::mnemo2::test_budget::within_budget("agent_phase_is_not_written_to_team_json", async move {
        let (fixture, _projects, _transcript) = agent_watch_fixture("agentPhase02").await;
        let team = &fixture.team;
        assert_eq!(snapshot_worker(team, "agentPhase02").await["agent_phase"], "awaiting_launch");
        team.persist().await.expect("save the ledger");
        let saved = std::fs::read_to_string(&team.persistence.path).expect("team.json");
        assert!(saved.contains("agentPhase02"), "the worker is saved");
        assert!(!saved.contains("agent_phase"), "{saved}");
        assert!(!saved.contains("awaiting_launch"), "{saved}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_detached_lead_hands_back_an_unlaunched_agent_worker() {
    crate::mnemo2::test_budget::within_budget("a_detached_lead_hands_back_an_unlaunched_agent_worker", async move {
        let (fixture, _projects, _transcript) = agent_watch_fixture_on(TestGit::fake(), "handBack01").await;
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
    })
    .await;
}

fn entry_has_no_phase(entry: &serde_json::Value) -> bool {
    entry.get("agent_phase").is_none()
}

#[tokio::test]
async fn a_stalled_agent_is_handed_back_when_the_lead_leaves() {
    crate::mnemo2::test_budget::within_budget("a_stalled_agent_is_handed_back_when_the_lead_leaves", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_running_agent_is_left_alone_when_the_lead_leaves() {
    crate::mnemo2::test_budget::within_budget("a_running_agent_is_left_alone_when_the_lead_leaves", async move {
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
    })
    .await;
}

#[tokio::test]
async fn a_lead_that_came_back_keeps_its_agent_workers() {
    crate::mnemo2::test_budget::within_budget("a_lead_that_came_back_keeps_its_agent_workers", async move {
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
    })
    .await;
}

#[tokio::test]
async fn mnemo2_start_hands_back_an_unlaunched_agent_worker() {
    crate::mnemo2::test_budget::within_budget("mnemo2_start_hands_back_an_unlaunched_agent_worker", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        init_git(&git, root.path());
        let projects = tempfile::tempdir().expect("projects");
        let _projects_root = ThreadProjectsRoot::set(projects.path());
        let mut waiting = test_worker_record("handBack05");
        waiting.claude_agent = Some("opus".into());
        waiting.status = WorkerStatus::Working;
        waiting.worktree = root.path().join("checkout");
        write_hand_back_grace(config.path(), 0);
        let team = open_test_team_with_config(&git, root.path(), state.path(), vec![waiting], config.path())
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
    })
    .await;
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
    crate::mnemo2::test_budget::within_budget_sync("hand_back_grace_passed_decides_from_the_clock", move || {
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
    });
}

#[tokio::test]
async fn agent_worker_is_not_handed_back_before_the_grace_period() {
    crate::mnemo2::test_budget::within_budget("agent_worker_is_not_handed_back_before_the_grace_period", async move {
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
    })
    .await;
}

/// An idle-released lead counts as present until its hold ends: the release
/// starts no hand-back clock and hands nothing back, however long the agent
/// watch runs. At the ceiling (`agent_hand_back_minutes`) the hold becomes a
/// real release and the hand-back runs then, at once (the grace has passed).
#[tokio::test]
async fn an_idle_hold_turns_into_a_release_after_the_grace() {
    crate::mnemo2::test_budget::within_budget("an_idle_hold_turns_into_a_release_after_the_grace", async move {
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
    })
    .await;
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
    crate::mnemo2::test_budget::within_budget("hand_back_registers_a_launched_agent_transcript_instead", async move {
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
    })
    .await;
}

#[tokio::test]
async fn rediscovery_ignores_a_prompt_that_only_mentions_the_checkout() {
    crate::mnemo2::test_budget::within_budget("rediscovery_ignores_a_prompt_that_only_mentions_the_checkout", async move {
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
    })
    .await;
}

#[tokio::test]
async fn handed_back_worker_with_uncommitted_changes_is_not_resumed_on_a_mnemo_model() {
    crate::mnemo2::test_budget::within_budget("handed_back_worker_with_uncommitted_changes_is_not_resumed_on_a_mnemo_model", async move {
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
    })
    .await;
}

#[tokio::test]
async fn agent_started_reclaims_a_handed_back_worker_no_mnemo_model_ran_on() {
    crate::mnemo2::test_budget::within_budget("agent_started_reclaims_a_handed_back_worker_no_mnemo_model_ran_on", async move {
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
    })
    .await;
}

#[tokio::test]
async fn hand_back_notice_names_the_worker_and_the_recovery_calls() {
    crate::mnemo2::test_budget::within_budget("hand_back_notice_names_the_worker_and_the_recovery_calls", async move {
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
    })
    .await;
}

#[tokio::test]
async fn redispatch_of_a_handed_back_worker_respects_the_dirty_guard() {
    crate::mnemo2::test_budget::within_budget("redispatch_of_a_handed_back_worker_respects_the_dirty_guard", async move {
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
    })
    .await;
}

#[tokio::test]
async fn handed_back_survives_a_restart_and_stays_reclaimable() {
    crate::mnemo2::test_budget::within_budget("handed_back_survives_a_restart_and_stays_reclaimable", async move {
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
        let reopened = open_test_team_with_config(&fixture.git, &root, state.path(), vec![record], config.path()).await;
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
    })
    .await;
}

#[tokio::test]
async fn two_progress_notes_in_one_tick_both_notify() {
    crate::mnemo2::test_budget::within_budget("two_progress_notes_in_one_tick_both_notify", async move {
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
    })
    .await;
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
    crate::mnemo2::test_budget::within_budget("a_link_below_the_projects_root_is_rejected", async move {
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
    })
    .await;
}

#[tokio::test]
async fn an_over_cap_line_is_skipped() {
    crate::mnemo2::test_budget::within_budget("an_over_cap_line_is_skipped", async move {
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
    })
    .await;
}

