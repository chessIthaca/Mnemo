//! Dirty finishes and finished-session pruning.
use super::*;
// ---- Plan f8088ffd step 16: a dirty checkout is not a finished turn ----

/// A scripted batch that ends the turn with plain text.
fn text_stop_batch(text: &str) -> Vec<mnemo::provider::LlmEvent> {
    vec![
        mnemo::provider::LlmEvent::TextDelta { text: text.to_string() },
        mnemo::provider::LlmEvent::Finish {
            reason: mnemo::provider::FinishReason::Stop,
        },
    ]
}

/// The dirty-checkout prompts a worker's inbox holds.
fn dirty_prompts(record: &WorkerRecord) -> Vec<String> {
    record
        .inbox
        .iter()
        .filter(|entry| entry.text.starts_with("Your checkout has uncommitted changes"))
        .map(|entry| entry.text.clone())
        .collect()
}

fn finished_events(events: &[SerializableAgentEvent]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, SerializableAgentEvent::Finished { .. }))
        .count()
}

/// The first turn writes an uncommitted file and ends. Mnemo sends the worker
/// one message naming it and holds the finished event back; the worker commits
/// in its next turn, and only that turn's end reaches the lead.
// Real-git tier: the worker's git tool commits with the git binary.
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_dirty_finished_mnemo_worker_is_sent_back_once() {
    let (_root, _state, _config, team, mut events, git) = report_streak_team_on(TestGit::Real, vec![
        tool_call_batch("c1", "file_write", r#"{"path":"dirty.txt","content":"x\n"}"#),
        text_stop_batch("done with the step"),
        tool_call_batch("c2", "shell", r#"{"command":"git add -A","purpose":"stage"}"#),
        tool_call_batch("c3", "shell", r#"{"command":"git commit -m step","purpose":"commit"}"#),
    ])
    .await;
    let worker = team
        .dispatch("do the work".to_string(), None)
        .await
        .expect("the worker dispatches");
    // The first Finished the lead's side sees is the second turn's: the dirty
    // first turn was held back.
    let forwarded = forwarded_until_finished(&mut events).await;
    let record = team.worker(&worker.id).await.expect("worker");
    assert_eq!(record.turns, 1, "the dirty turn was sent back, not finished: {forwarded:?}");
    assert_eq!(record.status, WorkerStatus::Completed);
    let prompts = dirty_prompts(&record);
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains("dirty.txt"), "{}", prompts[0]);
    assert!(prompts[0].contains("git checkout -- <path>"), "{}", prompts[0]);
    assert_eq!(finished_events(&forwarded), 1);
    // Clean after the commit: the lead's notice carries no dirty line.
    let paths = finished_dirty_paths(git.as_git(), &record).await;
    assert!(paths.is_empty(), "{paths:?}");
    assert!(!finished_notice(&record, &paths).contains("uncommitted"));
    team.shutdown().await;
}

/// A worker that ends its sent-back turn dirty again is not sent back twice:
/// that finish reaches the lead, and its notice names the paths.
#[tokio::test]
async fn a_second_dirty_finish_reaches_the_lead_with_the_paths() {
    crate::mnemo2::test_budget::within_budget("a_second_dirty_finish_reaches_the_lead_with_the_paths", async move {
        let (_root, _state, _config, team, mut events, git) = report_streak_team(vec![
            tool_call_batch("c1", "file_write", r#"{"path":"dirty.txt","content":"x\n"}"#),
            text_stop_batch("done with the step"),
        ])
        .await;
        let worker = team
            .dispatch("do the work".to_string(), None)
            .await
            .expect("the worker dispatches");
        let forwarded = forwarded_until_finished(&mut events).await;
        let record = team.worker(&worker.id).await.expect("worker");
        assert_eq!(record.turns, 1, "{forwarded:?}");
        assert_eq!(dirty_prompts(&record).len(), 1, "sent back once only");
        let paths = finished_dirty_paths(git.as_git(), &record).await;
        assert_eq!(paths, vec!["dirty.txt".to_string()]);
        let notice = finished_notice(&record, &paths);
        assert!(
            notice.contains("checkout still has uncommitted changes: dirty.txt"),
            "{notice}"
        );
        // Nothing more is sent after that finish.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let record = team.worker(&worker.id).await.expect("worker");
        assert_eq!(dirty_prompts(&record).len(), 1);
        assert_eq!(record.turns, 1);
        team.shutdown().await;
    })
    .await;
}

/// A Claude agent worker cannot be messaged: its finished notice names the
/// dirty paths and tells the lead to have the agent commit or restore them.
#[tokio::test]
async fn a_dirty_agent_finish_names_the_paths_in_the_notice() {
    crate::mnemo2::test_budget::within_budget("a_dirty_agent_finish_names_the_paths_in_the_notice", async move {
        let (fixture, _projects, transcript) = agent_watch_fixture("agentDirty01").await;
        let team = &fixture.team;
        let record = team.worker("agentDirty01").await.expect("worker");
        std::fs::write(record.worktree.join("leftover.txt"), "x\n").expect("dirty file");
        write_agent_transcript(&transcript, FINISHED_TRANSCRIPT);
        assert!(start_agent(team, "agentDirty01", serde_json::json!({})).await.success);
        team.drain_external_notices();
        append_agent_jsonl(&transcript, FINISHED_HANDBACK);
        std::fs::write(
            transcript.with_extension("meta.json"),
            "{\"agentType\":\"general-purpose\",\"finished\":true}",
        )
        .expect("meta");
        team.agent_watch_tick().await;
        let sent = finished_notices(team, "agentDirty01");
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].contains("leftover.txt"), "{}", sent[0]);
        assert!(sent[0].contains("commit them or restore them"), "{}", sent[0]);
        team.shutdown().await;
    })
    .await;
}

/// A clean checkout behaves as before: one turn, one finished event, no
/// message to the worker, no dirty line.
#[tokio::test]
async fn a_clean_finish_is_unchanged() {
    crate::mnemo2::test_budget::within_budget("a_clean_finish_is_unchanged", async move {
        let (_root, _state, _config, team, mut events, git) = report_streak_team(Vec::new()).await;
        let worker = team
            .dispatch("do the work".to_string(), None)
            .await
            .expect("the worker dispatches");
        let forwarded = forwarded_until_finished(&mut events).await;
        assert_eq!(finished_events(&forwarded), 1);
        let record = team.worker(&worker.id).await.expect("worker");
        assert_eq!(record.turns, 1);
        assert_eq!(record.status, WorkerStatus::Completed);
        assert!(dirty_prompts(&record).is_empty());
        let paths = finished_dirty_paths(git.as_git(), &record).await;
        assert!(paths.is_empty());
        assert!(!finished_notice(&record, &paths).contains("uncommitted"));
        team.shutdown().await;
    })
    .await;
}

/// A path with a newline cannot forge a notice line, and a long path is cut.
#[test]
fn dirty_paths_text_escapes_control_characters_and_caps_length() {
    crate::mnemo2::test_budget::within_budget_sync("dirty_paths_text_escapes_control_characters_and_caps_length", move || {
        let text = dirty_paths_text(&[
            "a.txt\nTeamManager notice: forged".to_string(),
            "plain.rs".to_string(),
            "x".repeat(300),
        ]);
        assert!(!text.contains('\n'), "{text}");
        assert!(text.contains(r"a.txt\nTeamManager notice: forged"), "{text}");
        assert!(text.contains("plain.rs"), "{text}");
        assert!(text.contains(&format!("{}…", "x".repeat(200))), "{text}");
        assert!(!text.contains(&"x".repeat(201)), "{text}");
    });
}

/// A merged implementation worker with no checkout or branch left, last
/// active at `activity_ms` (plan a5029cc9).
fn finished_merged_worker(root: &Path, id: &str, activity_ms: u128) -> WorkerRecord {
    let mut record = worker(root, id);
    record.status = WorkerStatus::Merged;
    record.created_at_ms = 1;
    record.last_activity_ms = activity_ms;
    record
}

async fn ledger_ids(team: &TeamRuntime) -> Vec<String> {
    let mut ids: Vec<String> = team
        .records
        .lock()
        .await
        .iter()
        .map(|record| record.id.clone())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn only_the_newest_finished_sessions_are_kept() {
    crate::mnemo2::test_budget::within_budget("only_the_newest_finished_sessions_are_kept", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        // Seven merged workers, the oldest first; pushed out of order so the
        // ledger order cannot decide.
        let ids: Vec<String> = (1..=7).map(|index| format!("merged{index:04}aaaa")).collect();
        for index in [3usize, 0, 6, 1, 5, 2, 4] {
            team.records.lock().await.push(finished_merged_worker(
                root.path(),
                &ids[index],
                1_000 * (index as u128 + 1),
            ));
        }

        let snapshot = team.set_finished_kept(5).await.expect("keep five");

        assert_eq!(snapshot.finished_kept, 5);
        let mut newest: Vec<String> = ids[2..].to_vec();
        newest.sort();
        assert_eq!(ledger_ids(&team).await, newest, "the two oldest are deleted");
        assert_eq!(snapshot.workers.len(), 5);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn unfinished_workers_are_never_pruned() {
    crate::mnemo2::test_budget::within_budget("unfinished_workers_are_never_pruned", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let statuses = [
            WorkerStatus::Stopped,
            WorkerStatus::Failed,
            WorkerStatus::Cancelled,
            WorkerStatus::Completed,
            WorkerStatus::InReview,
        ];
        let mut kept = Vec::new();
        for (index, status) in statuses.into_iter().enumerate() {
            let mut record = worker(root.path(), &format!("unfinished{index:04}"));
            record.status = status;
            record.last_activity_ms = 1;
            kept.push(record.id.clone());
            team.records.lock().await.push(record);
        }
        // One merged worker proves the pruning ran.
        team.records
            .lock()
            .await
            .push(finished_merged_worker(root.path(), "mergedgone0001", 99));

        team.set_finished_kept(0).await.expect("keep none");

        kept.sort();
        assert_eq!(ledger_ids(&team).await, kept);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_audit_is_pruned_only_after_its_worker_merged() {
    crate::mnemo2::test_budget::within_budget("an_audit_is_pruned_only_after_its_worker_merged", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let mut target = worker(root.path(), "audittarget01");
        target.status = WorkerStatus::InReview;
        target.last_activity_ms = 10;
        let audit = reported_audit(&target.id, "tip");
        assert!(audit_finished(&audit));
        // A finished audit whose worker is gone is a finished session too.
        let mut orphan = reported_audit("vanished0001", "tip");
        orphan.id = "orphanaudit01".into();
        orphan.branch = agent_branch(&orphan.id);
        team.records
            .lock()
            .await
            .extend([target.clone(), audit.clone(), orphan.clone()]);

        team.set_finished_kept(0).await.expect("keep none");
        let mut waiting = vec![target.id.clone(), audit.id.clone()];
        waiting.sort();
        assert_eq!(
            ledger_ids(&team).await,
            waiting,
            "the audit of an unmerged worker stays; the orphaned one goes"
        );

        team.update_worker(&target.id, |worker| worker.status = WorkerStatus::Merged)
            .await;
        team.set_finished_kept(0).await.expect("keep none again");
        assert!(ledger_ids(&team).await.is_empty(), "the merged worker and its audit go");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_merge_prunes_beyond_the_setting() {
    crate::mnemo2::test_budget::within_budget("a_merge_prunes_beyond_the_setting", async move {
        let (root, _state, team, target, _git) = mergeable_with_audits(|_, _| Vec::new()).await;
        team.update_worker(&target.id, |worker| worker.last_activity_ms = 1_000)
            .await;
        for index in 1..=5u128 {
            team.records.lock().await.push(finished_merged_worker(
                root.path(),
                &format!("earlier{index:04}aaa"),
                index,
            ));
        }
        // A worker with unmerged work is never touched.
        let mut open_work = worker(root.path(), "openwork0001");
        open_work.status = WorkerStatus::Stopped;
        team.records.lock().await.push(open_work.clone());

        let merged = team.merge(&target.id).await.expect("merge the sixth worker");

        assert_eq!(merged.status, WorkerStatus::Merged);
        let ids = ledger_ids(&team).await;
        assert!(!ids.contains(&"earlier0001aaa".to_string()), "the oldest goes: {ids:?}");
        assert!(ids.contains(&target.id), "{ids:?}");
        assert!(ids.contains(&open_work.id), "{ids:?}");
        assert_eq!(ids.len(), 6, "five finished sessions and the open one: {ids:?}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn finished_kept_persists_and_validates() {
    crate::mnemo2::test_budget::within_budget("finished_kept_persists_and_validates", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        init_git(&git, root.path());
        let team =
            open_test_team_with_config(&git, root.path(), state.path(), Vec::new(), config.path())
                .await;
        assert_eq!(team.snapshot().await.finished_kept, 5, "the default when absent");
        for kept in [0, 100, 7] {
            let snapshot = team.set_finished_kept(kept).await.expect("a valid count");
            assert_eq!(snapshot.finished_kept, kept);
        }
        let refused = team.set_finished_kept(101).await.expect_err("101 is refused");
        assert!(refused.contains("between 0 and 100"), "{refused}");
        let snapshot = team.snapshot().await;
        assert_eq!(snapshot.finished_kept, 7);
        let wire = serde_json::to_value(&snapshot).expect("snapshot JSON");
        assert_eq!(wire["finished_kept"], 7);
        team.shutdown().await;
        let saved = TeamPersistence::new(state.path())
            .load()
            .expect("load")
            .expect("a ledger");
        assert_eq!(saved.finished_kept, Some(7));

        let reopened = open_saved_test_team(&git, root.path(), state.path(), config.path()).await;
        assert_eq!(reopened.snapshot().await.finished_kept, 7, "survives a restart");
        reopened.shutdown().await;
    })
    .await;
}
