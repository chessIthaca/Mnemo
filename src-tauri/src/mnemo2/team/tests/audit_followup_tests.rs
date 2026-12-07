//! Follow-up audits (plan cda8cd3c step 1): a second audit of a worker
//! continues the first — only its own report and the delta since the tip it
//! inspected — seeds its session from the earlier transcript, and starts blank
//! when the earlier audit is unusable, its report is gone, or the lead asks
//! with `fresh: true`.
use super::*;

/// The first audit's report: the follow-up brief must carry it.
const FIRST_REPORT: &str = "FIRST-AUDIT-REPORT src/lib.rs:1 has no doc comment.";
/// The implementation worker's own texts: no audit brief may carry either.
const IMPLEMENTER_BRIEF: &str = "IMPLEMENTER-INTENT-SECRET";
const IMPLEMENTER_REPORT: &str = "IMPLEMENTER-REPORT-SECRET";
/// The delta's diff, the only diff a follow-up audits.
const DELTA_HUNK: &str = "@@ -1 +1 @@\n-fixed the finding\n+fix the finding\n";
/// The first commit's diff: a follow-up brief must never show it again.
const FIRST_COMMIT_CHANGE: &str = "@@ -0,0 +1 @@\n+first commit content\n";

/// A worker audited once at [`FollowUp::first_tip`], its report delivered.
struct FollowUp {
    fixture: RoutingFixture,
    target: WorkerRecord,
    first: WorkerRecord,
    /// The tip the first audit inspected.
    first_tip: String,
    /// The lead branch the audit's diff base resolves to.
    main_tip: String,
}

impl FollowUp {
    /// Move the worker's tip with one commit, as a fix round does.
    fn fix_round(&self) -> String {
        self.fixture.git.commit_files(
            &self.target.worktree,
            "fix the finding",
            &[("first.txt", "fixed\n")],
        )
    }

    /// Serve the follow-up's whole change and only its delta as two distinct
    /// diffs, on the fake git: the delta carries [`DELTA_HUNK`], the full
    /// change against the lead branch carries [`FIRST_COMMIT_CHANGE`], so a
    /// brief that shows the whole change instead of the delta is visible.
    fn stub_delta(&self, old: &str, new: &str) {
        let fake = self.fixture.git.as_fake();
        fake.stub_run(
            &["log", "--oneline", &format!("{old}..{new}")],
            "abc1234 fix the finding\n",
        );
        fake.stub_run(
            &["diff", "--stat", old, new],
            " first.txt | 2 +-\n 1 file changed\n",
        );
        fake.stub_run(&["diff", old, new], DELTA_HUNK);
        // The whole change since the lead branch: the blank-audit brief's diff.
        fake.stub_run(
            &["diff", &self.main_tip, new],
            &format!("{FIRST_COMMIT_CHANGE}{DELTA_HUNK}"),
        );
    }
}

/// Open the fixture, provision the target, and run the first audit until its
/// scripted report is delivered.
async fn first_audit_fixture() -> FollowUp {
    let (fixture, _notices) = nudge_fixture_with(
        crate::mnemo2::dispatch_routing::RoutingSettings::default(),
        None,
        vec![
            vec![
                mnemo::provider::LlmEvent::TextDelta {
                    text: FIRST_REPORT.to_string(),
                },
                mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                },
            ],
            vec![
                mnemo::provider::LlmEvent::TextDelta {
                    text: "FOLLOW-UP-REPORT".to_string(),
                },
                mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                },
            ],
        ],
    )
    .await;
    let main_tip = fixture.git.resolve(fixture._root.path(), "main");
    let mut target = worker(fixture._root.path(), "audittarget1");
    target.plan_id = Some(fixture.plan_id.clone());
    target.plan_step = Some(0);
    target.brief = IMPLEMENTER_BRIEF.to_string();
    target.report = Some(IMPLEMENTER_REPORT.to_string());
    provision_agent_worktree(
        fixture.git.as_git(),
        fixture._root.path().to_path_buf(),
        target.id.clone(),
        "main".to_string(),
    )
    .await
    .expect("provision the audited worker's checkout");
    fixture.git.commit_files(
        &target.worktree,
        "the first change",
        &[("first.txt", "first\n")],
    );
    fixture.team.records.lock().await.push(target.clone());
    let (first, reused) = fixture
        .team
        .audit_dispatch(&target.id, "auditfirst01", None, None, None)
        .await
        .expect("dispatch the first audit");
    assert!(!reused, "the first audit is not a reuse");
    let first_id = first.id.clone();
    let first_tip = first
        .audit_tip
        .clone()
        .expect("the first audit records its tip");
    // The release of a finished audit folds the session's transcript into the
    // record just after the report; wait for it, since the follow-up seeds its
    // own transcript from it.
    let first = eventually(|| async {
        let record = fixture.team.worker(&first_id).await.ok()?;
        (record.report_delivered
            && record.status == WorkerStatus::Completed
            && !record.transcript.messages.is_empty())
            .then_some(record)
    })
    .await;
    FollowUp {
        fixture,
        target,
        first,
        first_tip,
        main_tip,
    }
}

/// The audit record a `team_audit_dispatch` answer created.
async fn answer_audit(team: &TeamRuntime, answer: &ToolResult) -> WorkerRecord {
    let id = answer
        .data
        .as_ref()
        .and_then(|data| data.pointer("/worker/id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("the answer carries the audit record: {}", answer.output));
    team.worker(id).await.expect("the dispatched audit's record")
}

/// What the audit dispatch answer says about continuation.
fn continuation(answer: &ToolResult) -> String {
    answer
        .data
        .as_ref()
        .and_then(|data| data.get("continuation"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("the answer says which audit it got: {}", answer.output))
        .to_string()
}

fn audit_args(worker_id: &str, reviewer_id: &str, fresh: Option<bool>) -> serde_json::Value {
    let mut args = serde_json::json!({"worker_id": worker_id, "reviewer_id": reviewer_id});
    if let Some(fresh) = fresh {
        args["fresh"] = serde_json::Value::Bool(fresh);
    }
    args
}

/// A second audit of a worker whose fix moved its tip continues the first one:
/// its record names the earlier audit and its brief carries that audit's own
/// report and only the delta since the tip it inspected.
#[tokio::test]
async fn a_second_audit_continues_the_first_with_a_delta_brief() {
    crate::mnemo2::test_budget::within_budget("a_second_audit_continues_the_first_with_a_delta_brief", async move {
        let follow = first_audit_fixture().await;
        let new_tip = follow.fix_round();
        assert_ne!(new_tip, follow.first_tip, "the fix moved the tip");
        follow.stub_delta(&follow.first_tip, &new_tip);
        let answer = follow
            .fixture
            .team
            .handle_lead_host_tool(
                "team_audit_dispatch",
                audit_args(&follow.target.id, "auditsecond2", None),
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let said = continuation(&answer);
        assert_eq!(
            said,
            format!("continues audit {}", follow.first.id),
            "the answer names the audit it continues"
        );
        // The lead reads the JSON receipt.
        let receipt: serde_json::Value =
            serde_json::from_str(&answer.output).expect("the audit answer is a JSON receipt");
        assert_eq!(
            receipt
                .pointer("/result/continuation")
                .and_then(serde_json::Value::as_str),
            Some(said.as_str()),
            "the receipt states which audit the new one continues"
        );
        let second = answer_audit(&follow.fixture.team, &answer).await;
        assert_eq!(
            second.audit_previous.as_deref(),
            Some(follow.first.id.as_str()),
            "the follow-up names the audit it continues: {second:?}"
        );
        assert_eq!(second.audit_tip.as_deref(), Some(new_tip.as_str()));
        let brief = &second.brief;
        assert!(
            brief.contains(FIRST_REPORT),
            "the earlier audit's own report is in the brief: {brief}"
        );
        assert!(
            brief.contains(&format!("{}..{new_tip}", follow.first_tip)),
            "the delta section is taken from the earlier tip: {brief}"
        );
        assert!(
            brief.contains("fix the finding"),
            "the commit since the earlier tip is in the brief: {brief}"
        );
        assert!(
            brief.contains("+fix the finding"),
            "the delta's diff hunk is in the brief: {brief}"
        );
        assert!(
            !brief.contains(FIRST_COMMIT_CHANGE),
            "the first commit's diff is not audited again: {brief}"
        );
        assert!(
            !brief.contains(IMPLEMENTER_BRIEF) && !brief.contains(IMPLEMENTER_REPORT),
            "the implementer's brief and report never reach the audit: {brief}"
        );
        assert!(
            !brief.contains("## Plan context") && !brief.contains("## The lead's brief"),
            "the continued context already holds the plan and the intent: {brief}"
        );
        follow.fixture.team.shutdown().await;
    })
    .await;
}

/// The follow-up's session starts from the earlier audit's saved transcript:
/// its report's `message_parent` call and the whole earlier conversation are
/// the conversation the new session resumes.
#[tokio::test]
async fn a_follow_up_audit_session_starts_from_the_earlier_transcript() {
    crate::mnemo2::test_budget::within_budget("a_follow_up_audit_session_starts_from_the_earlier_transcript", async move {
        let follow = first_audit_fixture().await;
        assert!(
            !follow.first.transcript.messages.is_empty(),
            "the first audit's transcript is saved: {:?}",
            follow.first
        );
        let new_tip = follow.fix_round();
        follow.stub_delta(&follow.first_tip, &new_tip);
        let answer = follow
            .fixture
            .team
            .handle_lead_host_tool(
                "team_audit_dispatch",
                audit_args(&follow.target.id, "auditsecond2", None),
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let second = answer_audit(&follow.fixture.team, &answer).await;
        let earlier = &follow.first.transcript.messages;
        let resumed = &second.transcript.messages;
        assert!(
            resumed.len() >= earlier.len(),
            "the follow-up keeps the earlier audit's {} messages, has {}: {:?}",
            earlier.len(),
            resumed.len(),
            second
        );
        for (index, (before, after)) in earlier.iter().zip(resumed.iter()).enumerate() {
            assert_eq!(
                serde_json::to_string(before).expect("serialize the earlier message"),
                serde_json::to_string(after).expect("serialize the resumed message"),
                "message {index} of the follow-up is the earlier audit's own"
            );
        }
        assert!(
            serde_json::to_string(resumed)
                .expect("serialize the transcript")
                .contains("FIRST-AUDIT-REPORT"),
            "the earlier report is in the continued conversation: {:?}",
            second
        );
        follow.fixture.team.shutdown().await;
    })
    .await;
}

/// `fresh: true` starts a blank audit, as before: the full plan and diff, no
/// earlier audit named.
#[tokio::test]
async fn fresh_true_starts_a_blank_audit() {
    crate::mnemo2::test_budget::within_budget("fresh_true_starts_a_blank_audit", async move {
        let follow = first_audit_fixture().await;
        let new_tip = follow.fix_round();
        follow.stub_delta(&follow.first_tip, &new_tip);
        let answer = follow
            .fixture
            .team
            .handle_lead_host_tool(
                "team_audit_dispatch",
                audit_args(&follow.target.id, "auditsecond2", Some(true)),
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        assert!(
            continuation(&answer).starts_with("fresh audit (a blank audit was requested"),
            "the answer says it is a blank audit: {}",
            answer.output
        );
        let second = answer_audit(&follow.fixture.team, &answer).await;
        assert_eq!(second.audit_previous, None, "{second:?}");
        assert!(
            second.brief.contains(FIRST_COMMIT_CHANGE),
            "the blank audit's brief shows the whole change: {}",
            second.brief
        );
        assert!(
            !second.brief.contains(FIRST_REPORT),
            "the blank audit does not carry the earlier report: {}",
            second.brief
        );
        assert!(
            second.brief.contains(IMPLEMENTER_BRIEF) && second.brief.contains("## Plan context"),
            "the blank audit keeps today's plan and intent sections: {}",
            second.brief
        );
        follow.fixture.team.shutdown().await;
    })
    .await;
}

/// An earlier audit that broke its read-only checkout is never continued: it
/// ended without a report the lead can use.
#[tokio::test]
async fn an_unusable_earlier_audit_is_not_continued() {
    crate::mnemo2::test_budget::within_budget("an_unusable_earlier_audit_is_not_continued", async move {
        let follow = first_audit_fixture().await;
        let new_tip = follow.fix_round();
        follow.stub_delta(&follow.first_tip, &new_tip);
        // The earlier audit changed files in its read-only checkout.
        {
            let mut records = follow.fixture.team.records.lock().await;
            let earlier = records
                .iter_mut()
                .find(|record| record.id == follow.first.id)
                .expect("the earlier audit's record");
            earlier.audit_violation = Some("it changed files in its read-only checkout".to_string());
        }
        let answer = follow
            .fixture
            .team
            .handle_lead_host_tool(
                "team_audit_dispatch",
                audit_args(&follow.target.id, "auditsecond2", None),
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let second = answer_audit(&follow.fixture.team, &answer).await;
        assert_eq!(second.audit_previous, None, "{second:?}");
        assert!(
            continuation(&answer)
                .starts_with("fresh audit (no earlier audit of this worker can be continued"),
            "the answer says why nothing continued: {}",
            answer.output
        );
        assert!(
            second.brief.contains(FIRST_COMMIT_CHANGE) && !second.brief.contains(FIRST_REPORT),
            "the fallback is today's blank brief: {}",
            second.brief
        );
        follow.fixture.team.shutdown().await;
    })
    .await;
}

/// When the earlier audit's report is not where the ledger keeps it (team
/// messages do not survive a restart) the continuation still happens on the
/// saved transcript, and its brief says the report is in the conversation
/// above instead of failing the dispatch.
#[tokio::test]
async fn a_follow_up_without_its_earlier_report_points_at_the_transcript() {
    crate::mnemo2::test_budget::within_budget("a_follow_up_without_its_earlier_report_points_at_the_transcript", async move {
        let (fixture, _notices) = nudge_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings::default(),
            None,
            vec![vec![
                mnemo::provider::LlmEvent::TextDelta {
                    text: "FOLLOW-UP-REPORT".to_string(),
                },
                mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                },
            ]],
        )
        .await;
        let main_tip = fixture.git.resolve(fixture._root.path(), "main");
        let mut target = worker(fixture._root.path(), "audittarget1");
        target.plan_id = Some(fixture.plan_id.clone());
        target.plan_step = Some(0);
        provision_agent_worktree(
            fixture.git.as_git(),
            fixture._root.path().to_path_buf(),
            target.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the audited worker's checkout");
        let earlier_tip = fixture.git.commit_files(
            &target.worktree,
            "the first change",
            &[("first.txt", "first\n")],
        );
        fixture.git.commit_files(
            &target.worktree,
            "fix the finding",
            &[("first.txt", "fixed\n")],
        );
        // An audit that reported in an earlier run: its report text is not on
        // the record and its team messages are gone, but its transcript was
        // saved with the report's message_parent call.
        let mut earlier = worker(fixture._root.path(), "auditfirst01");
        earlier.kind = "audit".to_string();
        earlier.audit_target = Some(target.id.clone());
        earlier.audit_tip = Some(earlier_tip.clone());
        earlier.report_delivered = true;
        earlier.status = WorkerStatus::Stopped;
        earlier.transcript = Arc::new(Transcript {
            messages: vec![mnemo::provider::Message::user_text(
                "the earlier audit's conversation".to_string(),
            )],
        });
        let earlier_id = earlier.id.clone();
        {
            let mut records = fixture.team.records.lock().await;
            records.push(target.clone());
            records.push(earlier);
        }
        let new_tip = fixture.git.commit_files(
            &target.worktree,
            "another fix",
            &[("first.txt", "fixed again\n")],
        );
        let fake = fixture.git.as_fake();
        fake.stub_run(
            &["log", "--oneline", &format!("{earlier_tip}..{new_tip}")],
            "abc1234 another fix\n",
        );
        fake.stub_run(&["diff", "--stat", &earlier_tip, &new_tip], " first.txt |\n");
        fake.stub_run(&["diff", &earlier_tip, &new_tip], DELTA_HUNK);
        fake.stub_run(&["diff", &main_tip, &new_tip], FIRST_COMMIT_CHANGE);
        let answer = fixture
            .team
            .handle_lead_host_tool(
                "team_audit_dispatch",
                audit_args(&target.id, "auditsecond2", None),
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        assert_eq!(
            continuation(&answer),
            format!("continues audit {earlier_id}"),
            "the answer names the audit it continues"
        );
        let second = answer_audit(&fixture.team, &answer).await;
        assert_eq!(second.audit_previous.as_deref(), Some(earlier_id.as_str()));
        assert!(
            second
                .brief
                .contains("your own earlier report is in your conversation above"),
            "the brief points at the seeded transcript: {}",
            second.brief
        );
        assert!(
            second.brief.contains("+fix the finding"),
            "the delta is still audited: {}",
            second.brief
        );
        fixture.team.shutdown().await;
    })
    .await;
}
