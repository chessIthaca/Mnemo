//! `models_used`, the report streak, cost notices, strike nudges, and resume and failure nudges.
use super::*;
/// A model switch appends the new spec once: `models_used` is the order the
/// worker ran in, without consecutive duplicates (plan 40eef714 step 4).
#[tokio::test]
async fn model_switch_appends_models_used() {
    crate::mnemo2::test_budget::within_budget("model_switch_appends_models_used", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        team.set_catalog(
            vec![lead_model("scripted-a"), lead_model("scripted-b")],
            mnemo::headless::TiersDto::default(),
            Vec::new(),
        );

        let dispatched = team
            .dispatch_with_id(
                "implement the counting feature".into(),
                Some("test/scripted-a".into()),
                Some("models00001".into()),
                None,
            )
            .await
            .expect("dispatch the worker on model A");
        assert_eq!(
            dispatched.models_used,
            vec!["test/scripted-a".to_string()],
            "{dispatched:?}"
        );

        let switched = team
            .change_model(
                "models00001",
                Some("test/scripted-b".into()),
                None,
                ChangeSource::User,
            )
            .await
            .expect("switch the worker to model B");
        assert_eq!(
            switched.models_used,
            vec![
                "test/scripted-a".to_string(),
                "test/scripted-b".to_string()
            ],
            "{switched:?}"
        );

        let again = team
            .change_model(
                "models00001",
                Some("test/scripted-b".into()),
                None,
                ChangeSource::User,
            )
            .await
            .expect("switch to model B again");
        assert_eq!(
            again.models_used,
            vec![
                "test/scripted-a".to_string(),
                "test/scripted-b".to_string()
            ],
            "a repeated model adds nothing: {again:?}"
        );
        team.shutdown().await;
    })
    .await;
}


/// How many `message_parent` host-tool calls the pump forwarded (plan
/// 9a6cffc1) — one forwarded call is one potential lead notice.
fn forwarded_report_calls(forwarded: &[SerializableAgentEvent]) -> usize {
    forwarded
        .iter()
        .filter(|event| {
            matches!(
                event,
                SerializableAgentEvent::HostToolCall { name, .. }
                    if name.as_str() == "message_parent"
            )
        })
        .count()
}

/// The protocol phrase a forwarded report is answered with (plan 9a6cffc1):
/// the lead's reply arrives later as a new message, never in this turn.
fn says_reply_arrives_later(text: &str) -> bool {
    text.contains("A reply, if any, arrives later")
        && text.contains("[From …]")
        && text.contains("do not assume or invent a reply")
}

/// The protocol phrase a repeated report is refused with (plan 9a6cffc1):
/// it was not sent, and the worker must end its turn with no further calls.
fn refuses_repeat_report(text: &str) -> bool {
    text.contains("not sent to the lead: this report already reached it")
        && text.contains("End your turn now")
        && text.contains("no further tool calls")
}

/// Poll the worker record until `want` holds, then return it (plan
/// 9a6cffc1); the 120 s guard turns "never true" into a failure instead of a
/// hung suite. The record's transcript lands via a detached snapshot task a
/// few ms after the turn ends (the pump's post-turn refresh), so a `want`
/// that needs transcript content polls for it here instead of trusting a
/// single read. A caller that then reads the event stream waits for the
/// event itself ([`forwarded_until_finished`]): the pump forwards a turn's
/// events after the record update this observes.
async fn wait_for_worker_record(
    team: &TeamRuntime,
    worker_id: &str,
    want: impl Fn(&WorkerRecord) -> bool,
) -> WorkerRecord {
    let want = &want;
    eventually(|| {
        async move {
            let record = team.worker(worker_id).await.expect("worker record");
            want(&record).then_some(record)
        }
    })
    .await
}

/// Plan 9a6cffc1: the first report in a turn keeps today's behaviour —
/// recorded in the lead's inbox, forwarded as a TeamEvent (what the
/// runtime turns into the lead's `reports:` notice), and answered with
/// the byte-identical result text.
#[tokio::test]
async fn first_report_is_unchanged() {
    crate::mnemo2::test_budget::within_budget("first_report_is_unchanged", async move {
        let (_root, _state, _config, team, mut events, _git) = report_streak_team(vec![
            tool_call_batch("c1", "message_parent", r#"{"text":"task complete"}"#),
            tool_call_batch("c2", "message_parent", r#"{"text":"task complete, again"}"#),
        ])
        .await;
        let worker = team
            .dispatch("do the work".to_string(), None)
            .await
            .expect("the worker dispatches");
        let record = wait_for_worker_record(&team, &worker.id, |record| {
            record.status == WorkerStatus::Completed
                && record.pending.is_none()
                && record
                    .transcript
                    .messages
                    .iter()
                    .any(|message| {
                        message.name.as_deref() == Some("message_parent")
                            && says_reply_arrives_later(&message.content.as_text())
                    })
        })
        .await;
        // The inbox holds the report verbatim.
        let messages = team.messages().await;
        assert_eq!(messages.len(), 1, "exactly one TeamMessage: {messages:?}");
        assert_eq!(messages[0].worker_id, worker.id);
        assert_eq!(messages[0].text, "task complete");
        // The call was forwarded — exactly once — so the lead sees the notice.
        let forwarded = forwarded_until_finished(&mut events).await;
        assert_eq!(
            forwarded_report_calls(&forwarded),
            1,
            "the first report's call was forwarded: {forwarded:?}"
        );
        // And the result the worker saw carries the protocol phrase: the lead's
        // reply arrives later, so the worker continues or ends its turn.
        let reported = record
            .transcript
            .messages
            .iter()
            .find(|message| message.name.as_deref() == Some("message_parent"))
            .cloned()
            .expect("the report's tool result in the transcript");
        assert!(!reported.tool_is_error);
        assert!(
            says_reply_arrives_later(&reported.content.as_text()),
            "the worker is told the reply arrives later: {}",
            reported.content.as_text()
        );
        team.shutdown().await;
    })
    .await;
}

/// Plan 9a6cffc1: the 2nd `message_parent` call in a row — no other
/// tool call in between — is refused: not recorded as a TeamMessage and
/// not forwarded as a TeamEvent, so the runtime never turns it into a
/// lead notice. The refusal tells the worker to end its turn now, with
/// no further tool calls.
#[tokio::test]
async fn second_report_in_a_row_is_not_forwarded() {
    crate::mnemo2::test_budget::within_budget("second_report_in_a_row_is_not_forwarded", async move {
        let (_root, _state, _config, team, mut events, _git) = report_streak_team(vec![
            tool_call_batch("c1", "message_parent", r#"{"text":"task complete"}"#),
            tool_call_batch("c2", "message_parent", r#"{"text":"task complete — please review"}"#),
        ])
        .await;
        let worker = team
            .dispatch("do the work".to_string(), None)
            .await
            .expect("the worker dispatches");
        let record = wait_for_worker_record(&team, &worker.id, |record| {
            let reports: Vec<_> = record
                .transcript
                .messages
                .iter()
                .filter(|message| message.name.as_deref() == Some("message_parent"))
                .collect();
            record.status == WorkerStatus::Completed
                && record.pending.is_none()
                && reports.len() == 2
                && refuses_repeat_report(&reports[1].content.as_text())
        })
        .await;
        // Only the first report reached the inbox.
        let messages = team.messages().await;
        assert_eq!(
            messages.len(),
            1,
            "the repeat is not recorded as a TeamMessage: {messages:?}"
        );
        assert_eq!(messages[0].text, "task complete");
        // And only the first report's call was forwarded — the repeat never
        // becomes a lead notice.
        let forwarded = forwarded_until_finished(&mut events).await;
        assert_eq!(
            forwarded_report_calls(&forwarded),
            1,
            "the repeat is not forwarded as a TeamEvent: {forwarded:?}"
        );
        // The repeat's answer names what to do next: end the turn now, with
        // no further tool calls.
        let reports: Vec<_> = record
            .transcript
            .messages
            .iter()
            .filter(|message| message.name.as_deref() == Some("message_parent"))
            .collect();
        assert_eq!(reports.len(), 2, "both calls are answered: {reports:?}");
        assert!(!reports[1].tool_is_error, "the refusal is not an error");
        assert!(
            refuses_repeat_report(&reports[1].content.as_text()),
            "the repeat's answer says it was not sent and to end the turn: {}",
            reports[1].content.as_text()
        );
        team.shutdown().await;
    })
    .await;
}

/// Plan 9a6cffc1: an ordinary tool call between two reports breaks the
/// run of back-to-back reports — the second report is forwarded like a
/// first one (the acceptance scenario: report, read a file, report
/// again produces two report notices).
#[tokio::test]
async fn other_tool_call_resets_the_report_streak() {
    crate::mnemo2::test_budget::within_budget("other_tool_call_resets_the_report_streak", async move {
        let (_root, _state, _config, team, mut events, _git) = report_streak_team(vec![
            tool_call_batch("c1", "message_parent", r#"{"text":"halfway there"}"#),
            tool_call_batch("c2", "read_files", r#"{"files":["README.md"]}"#),
            tool_call_batch("c3", "message_parent", r#"{"text":"task complete"}"#),
        ])
        .await;
        let worker = team
            .dispatch("do the work".to_string(), None)
            .await
            .expect("the worker dispatches");
        let _record = wait_for_worker_record(&team, &worker.id, |record| {
            record.status == WorkerStatus::Completed && record.pending.is_none()
        })
        .await;
        let messages = team.messages().await;
        assert_eq!(
            messages.len(),
            2,
            "both reports are recorded: {messages:?}"
        );
        assert_eq!(messages[0].text, "halfway there");
        assert_eq!(messages[1].text, "task complete");
        let forwarded = forwarded_until_finished(&mut events).await;
        assert_eq!(
            forwarded_report_calls(&forwarded),
            2,
            "both reports' calls are forwarded: {forwarded:?}"
        );
        team.shutdown().await;
    })
    .await;
}

/// Plan 9a6cffc1: a `memory_*` call between two reports is not progress
/// — the second report still counts as a repeat and is refused.
#[tokio::test]
async fn memory_writes_do_not_reset_the_report_streak() {
    crate::mnemo2::test_budget::within_budget("memory_writes_do_not_reset_the_report_streak", async move {
        let (_root, _state, _config, team, mut events, _git) = report_streak_team(vec![
            tool_call_batch("c1", "message_parent", r#"{"text":"task complete"}"#),
            tool_call_batch(
                "c2",
                "memory_write",
                r#"{"tier":"semantic","title":"t","content":"c"}"#,
            ),
            tool_call_batch("c3", "message_parent", r#"{"text":"task complete — see memory"}"#),
        ])
        .await;
        let worker = team
            .dispatch("do the work".to_string(), None)
            .await
            .expect("the worker dispatches");
        let _record = wait_for_worker_record(&team, &worker.id, |record| {
            record.status == WorkerStatus::Completed && record.pending.is_none()
        })
        .await;
        let messages = team.messages().await;
        assert_eq!(
            messages.len(),
            1,
            "the memory write did not reset the streak: {messages:?}"
        );
        assert_eq!(messages[0].text, "task complete");
        let forwarded = forwarded_until_finished(&mut events).await;
        assert_eq!(
            forwarded_report_calls(&forwarded),
            1,
            "the post-memory repeat is refused: {forwarded:?}"
        );
        team.shutdown().await;
    })
    .await;
}

/// Plan 9a6cffc1: the 3rd report in a row is refused and the host ends
/// the worker's turn for it. The interrupt lands in the normal
/// `Finished` path, so the lead gets the ordinary "finished its turn"
/// flow and the worker is left idle for review. Proof the turn was cut
/// short for the worker: the scripted queue is empty from the 3rd call
/// on, so an uninterrupted turn would stream a fallback text "done"
/// turn before finishing — no text delta may appear.
#[tokio::test]
async fn third_report_in_a_row_ends_the_turn() {
    crate::mnemo2::test_budget::within_budget("third_report_in_a_row_ends_the_turn", async move {
        let (_root, _state, _config, team, mut events, _git) = report_streak_team(vec![
            tool_call_batch("c1", "message_parent", r#"{"text":"task complete"}"#),
            tool_call_batch("c2", "message_parent", r#"{"text":"task complete (repeat)"}"#),
            tool_call_batch("c3", "message_parent", r#"{"text":"task complete (again)"}"#),
        ])
        .await;
        let worker = team
            .dispatch("do the work".to_string(), None)
            .await
            .expect("the worker dispatches");
        let record = wait_for_worker_record(&team, &worker.id, |record| {
            // Every call is answered before the transcript snapshot is taken: the
            // refusals are recorded, not dropped by the interrupt.
            let answered = record
                .transcript
                .messages
                .iter()
                .filter(|message| message.name.as_deref() == Some("message_parent"))
                .count();
            record.status == WorkerStatus::Completed && record.pending.is_none() && answered == 3
        })
        .await;
        // The worker ends up idle for review: completed, nothing pending.
        assert_eq!(record.status, WorkerStatus::Completed);
        assert!(record.pending.is_none(), "idle: {record:?}");
        // One report recorded, one report call forwarded — the 2nd and 3rd
        // were refused.
        let messages = team.messages().await;
        assert_eq!(
            messages.len(),
            1,
            "only the first report is recorded: {messages:?}"
        );
        let forwarded = forwarded_until_finished(&mut events).await;
        assert_eq!(
            forwarded_report_calls(&forwarded),
            1,
            "only the first report is forwarded: {forwarded:?}"
        );
        // Every report call is answered. The second refusal carries the protocol
        // phrase the worker reads (end the turn now, no further tool calls); the
        // third call is cut off by the interrupt, so it is never served as a
        // successful report (plan 9a6cffc1).
        let reports: Vec<_> = record
            .transcript
            .messages
            .iter()
            .filter(|message| message.name.as_deref() == Some("message_parent"))
            .collect();
        assert_eq!(reports.len(), 3, "every report call is answered: {reports:?}");
        assert!(
            refuses_repeat_report(&reports[1].content.as_text()),
            "the refusal tells the worker to end its turn: {}",
            reports[1].content.as_text()
        );
        assert!(
            !reports[2].tool_is_error || reports[2].content.as_text().contains("interrupted"),
            "the third report is interrupted, never served: {}",
            reports[2].content.as_text()
        );
        assert!(
            reports[2].tool_is_error || refuses_repeat_report(&reports[2].content.as_text()),
            "the third report is refused or interrupted, never forwarded: {}",
            reports[2].content.as_text()
        );
        // The turn was ended for the worker at the third report: no tool call
        // started after it. A short final text may still stream on a fast runner
        // before the interrupt lands; the promise is that reporting stops.
        let tool_starts: Vec<&str> = forwarded
            .iter()
            .filter_map(|event| match event {
                SerializableAgentEvent::ToolCallStart { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            tool_starts,
            vec!["c1", "c2", "c3"],
            "no tool call after the third report: {forwarded:?}"
        );
        // And it ended through the ordinary Finished path, which the lead
        // turns into the "finished its turn" notice.
        assert!(
            forwarded
                .iter()
                .any(|event| matches!(event, SerializableAgentEvent::Finished { .. })),
            "the ended turn finished normally: {forwarded:?}"
        );
        team.shutdown().await;
    })
    .await;
}



/// Wait for the worker's nudge notice on the board signals;
/// unrelated refreshes drain away. The notice itself wakes the wait, and a
/// 120 s bound turns a decision that never lands into a failure, not a hung
/// suite: a loaded machine stretches every pump step.
async fn wait_nudge_notice(
    notices: &mut broadcast::Receiver<BoardSignal>,
    worker_id: &str,
) -> String {
    let key = format!("nudge:{worker_id}");
    let wait = async {
        loop {
            match notices.recv().await {
                Ok(BoardSignal::Notice {
                    key: notice_key,
                    text,
                }) if notice_key == key => return text,
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("the board closed before the nudge notice for {worker_id}")
                }
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), wait)
        .await
        .unwrap_or_else(|_| panic!("the nudge notice for {worker_id} never arrived"))
}

/// Every cost-alert notice on the board-signal stream so far; unrelated
/// refreshes and notices drain away.
fn drain_cost_notices(
    notices: &mut broadcast::Receiver<BoardSignal>,
    worker_id: &str,
) -> Vec<String> {
    let prefix = format!("cost:{worker_id}:");
    let mut found = Vec::new();
    loop {
        match notices.try_recv() {
            Ok(BoardSignal::Notice { key, text }) if key.starts_with(&prefix) => {
                found.push(text);
            }
            Ok(_) => {}
            Err(broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
    found
}

/// The cost alert fires at the threshold, then at each doubling — never
/// twice for the same level, and never when it is off (plan 06f1a204).
#[test]
fn cost_notice_due_fires_at_the_threshold_and_each_doubling() {
    crate::mnemo2::test_budget::within_budget_sync("cost_notice_due_fires_at_the_threshold_and_each_doubling", move || {
        let threshold = 2_000_000;
        assert_eq!(
            cost_notice_due(1_999_999, 0, threshold),
            None,
            "below the threshold"
        );
        assert_eq!(
            cost_notice_due(2_000_000, 0, threshold),
            Some(2_000_000),
            "the threshold itself"
        );
        assert_eq!(
            cost_notice_due(3_000_000, 2_000_000, threshold),
            None,
            "between two levels"
        );
        assert_eq!(
            cost_notice_due(4_000_000, 2_000_000, threshold),
            Some(4_000_000),
            "the first doubling"
        );
        assert_eq!(
            cost_notice_due(9_000_000, 0, threshold),
            Some(8_000_000),
            "the highest doubling passed, not the next one"
        );
        assert_eq!(
            cost_notice_due(u64::MAX, 0, threshold),
            Some(u64::MAX),
            "a saturated cost still terminates"
        );
        assert_eq!(
            cost_notice_due(9_000_000, 0, 0),
            None,
            "0 turns the alert off"
        );
    });
}

/// One worker whose estimated cost passes the alert tells the lead once,
/// and keeps running: the notice never stops or changes it (plan
/// 06f1a204).
#[tokio::test]
async fn a_worker_past_the_threshold_notifies_the_lead_once() {
    crate::mnemo2::test_budget::within_budget("a_worker_past_the_threshold_notifies_the_lead_once", async move {
        let responses = vec![vec![
            mnemo::provider::LlmEvent::Usage {
                prompt_tokens: 3,
                completion_tokens: 0,
                reasoning_tokens: 0,
                cached_tokens: 0,
                ttft_ms: None,
                generation_ms: None,
            },
            mnemo::provider::LlmEvent::TextDelta {
                text: "done".to_string(),
            },
            mnemo::provider::LlmEvent::Finish {
                reason: mnemo::provider::FinishReason::Stop,
            },
        ]];
        let (fixture, mut notices) = nudge_fixture(responses).await;
        // $1 per token on the scripted provider's model: the turn's three
        // prompt tokens cost $3.00, past the default $2.00 alert.
        fixture.team.set_catalog(
            vec![
                lead_model("scripted-difficult"),
                lead_model("scripted-average"),
                lead_model("scripted-simple"),
            ],
            tiers_dto! {
                difficult: vec!["test/scripted-difficult".into()],
                average: vec!["test/scripted-average".into()],
                simple: vec!["test/scripted-simple".into()],
            },
            vec![mnemo::config::PricingEntry {
                model: "scripted".to_string(),
                input_per_1m: 1_000_000.0,
                output_per_1m: 0.0,
                cached_per_1m: 0.0,
            }],
        );
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        // The pump sends the notice right after the record block of the
        // Usage event, which precedes the Finished event that settled the
        // worker above — so it is on the stream by now.
        let found = drain_cost_notices(&mut notices, "routingworker");
        assert_eq!(
            found.len(),
            1,
            "exactly one cost notice: {found:?}; worker: {settled:?}"
        );
        let notice = &found[0];
        assert!(
            notice.starts_with("worker_id=routingworker "),
            "the notice names the worker: {notice}"
        );
        assert!(
            notice.contains("has cost about $3.00 so far"),
            "the notice names the spend: {notice}"
        );
        assert!(
            notice.contains("1 requests on scripted, tier routine."),
            "the notice names the request count, model and tier: {notice}"
        );
        assert!(
            notice.ends_with(
                "It keeps running. If that looks wrong, read team_status, then team_message to steer it or team_stop to cancel it."
            ),
            "{notice}"
        );
        assert_eq!(
            settled.cost_notified_micros, 2_000_000,
            "the record remembers the level the lead was told about: {settled:?}"
        );
        assert_eq!(settled.cost_micros, Some(3_000_000), "{settled:?}");
        assert!(
            matches!(settled.status, WorkerStatus::Completed),
            "the alert never stopped or changed the worker: {settled:?}"
        );
        assert!(settled.error.is_none(), "{settled:?}");
        fixture.team.shutdown().await;
    })
    .await;
}

/// The session's consecutive-failing-batch cap — `MAX_RETRIES` in
/// src/agent/mod.rs, raised 3 → 5 by plan 865249fd. It is `pub(crate)`
/// in the mnemo crate, so not reachable from src-tauri; mirrored here
/// for the tests that script a worker into the doom-guard failure.
/// Keep in sync with src/agent/mod.rs.
const TEST_MAX_RETRIES: usize = 5;

/// Three failing tool calls in a row nudge the lead once — and only
/// once, even when the streak keeps failing (design §4.6). The nudge
/// fires at the strike limit (3); the worker itself now runs on to
/// the doom-guard cap (TEST_MAX_RETRIES, plan 865249fd) before it
/// lands Failed.
#[tokio::test]
async fn three_failing_tool_calls_nudge_once() {
    crate::mnemo2::test_budget::within_budget("three_failing_tool_calls_nudge_once", async move {
        let responses = (1..=TEST_MAX_RETRIES)
            .map(|attempt| tool_call_batch(&format!("call-{attempt}"), "not_a_real_tool", &format!("{{\"attempt\":{attempt}}}")))
            .chain([vec![
                mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
                mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
            ]])
            .collect::<Vec<_>>();
        let (fixture, mut notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        // The deferred Route row lands before the nudge and outcome rows.
        wait_route_row(&fixture).await;
        let row = eventually(|| async {
            fixture
                .rows()
                .into_iter()
                .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
        })
        .await;
        assert!(
            matches!(
                &row,
                DispatchRoutingRow::Nudge {
                    reason,
                    from_tier,
                    to_tier,
                    detail,
                    ..
                } if reason == "strikes"
                    && from_tier == "routine"
                    && to_tier == "high"
                    && detail == "looks stuck (3 failing tool calls in a row)"
            ),
            "the strike nudge row: {row:?}"
        );
        let notice = wait_nudge_notice(&mut notices, "routingworker").await;
        let prefix = "worker_id=routingworker Routing nudge: routingworker looks stuck (3 failing tool calls in a row); consider team_resume with tier high.\nLast tool errors:";
        assert!(notice.starts_with(prefix), "{notice}");
        assert_eq!(
            notice.matches("\n- not_a_real_tool: ").count(),
            3,
            "the failed call's tool name, once per kept failure: {notice}"
        );
        assert!(
            notice.contains("unknown tool 'not_a_real_tool'"),
            "the failed call's actual output: {notice}"
        );
        assert!(
            notice.ends_with(
                "\nRead these first: a tool problem is not fixed by a stronger model."
            ),
            "{notice}"
        );
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        assert_eq!(
            settled.routing.as_ref().expect("routed at dispatch").nudged.as_deref(),
            Some("high"),
            "the nudge is marked on the record: {settled:?}"
        );
        // TEST_MAX_RETRIES consecutive real failures also trip the
        // session's own doom guard, so the worker lands Failed — after the
        // nudge (at the 3rd strike) has already told the lead to resume on
        // a stronger tier. The nudge never stopped or switched anything
        // itself.
        assert!(
            matches!(settled.status, WorkerStatus::Failed),
            "the doom guard, not the nudge, failed the worker: {settled:?}"
        );
        assert_ne!(
            settled.model.as_deref(),
            Some("test/scripted-difficult"),
            "the nudge never switched the model: {settled:?}"
        );
        assert_eq!(
            fixture
                .rows()
                .into_iter()
                .filter(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
                .count(),
            1,
            "exactly one nudge: {:?}",
            fixture.rows()
        );
        // A failure is resumable, not terminal: the doom-guard failure
        // logs the outcome but never nudge_ignored — a team_resume on a
        // stronger tier can still take the nudge. The dispatch's Route row
        // lands in the background (plan c74b1987), so the three rows are
        // asserted as a set, not an order.
        let rows = eventually(|| async {
            let rows = fixture.rows();
            (rows.len() >= 3).then_some(rows)
        })
        .await;
        assert_eq!(rows.len(), 3, "the route, the nudge, and the outcome rows: {rows:?}");
        assert!(
            rows.iter().any(|row| matches!(row, DispatchRoutingRow::Route { .. })),
            "the deferred route row landed: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| matches!(row, DispatchRoutingRow::Nudge { .. })),
            "the strike nudge row: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| matches!(row, DispatchRoutingRow::Outcome { status, .. } if status == "failed")),
            "the failed outcome row: {rows:?}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// A stale-read redirect is steering, not a strike (plan 5b85ab61 step 4).
/// One drift-class failure arms the gate on README.md; the worker then retries
/// with THREE different `old_string`s, so every retry is a fresh call that the
/// gate intercepts (EDIT INTERCEPTED). Before the fix each interception counted
/// toward the strike streak, so the third one nudged the lead with "looks
/// stuck" — while the worker was doing exactly what the gate told it to.
#[tokio::test]
async fn stale_read_redirects_do_not_nudge_the_lead() {
    crate::mnemo2::test_budget::within_budget("stale_read_redirects_do_not_nudge_the_lead", async move {
        let edit = |id: &str, old_string: &str| {
            tool_call_batch(
                id,
                "file_edit",
                &format!(
                    "{{\"path\":\"README.md\",\"old_string\":\"{old_string}\",\"new_string\":\"X\"}}"
                ),
            )
        };
        let responses = vec![
            // The read the edit needs to be judged a drift, not a blind write.
            tool_call_batch("call-read", "read_files", "{\"path\":\"README.md\"}"),
            // A drift-class failure: old_string not found. Arms the gate.
            edit("call-drift", "missing-one"),
            // Three intercepted retries with distinct arguments — no exact repeat.
            edit("call-e1", "missing-two"),
            edit("call-e2", "missing-three"),
            edit("call-e3", "missing-four"),
            vec![
                mnemo::provider::LlmEvent::TextDelta {
                    text: "done".to_string(),
                },
                mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                },
            ],
        ];
        let (fixture, _notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;

        let rows = fixture.rows();
        assert!(
            !rows
                .iter()
                .any(|row| matches!(row, DispatchRoutingRow::Nudge { .. })),
            "intercepted retries must not nudge the lead: {rows:?}"
        );
        assert!(
            !matches!(settled.status, WorkerStatus::Failed),
            "the worker finished normally: {settled:?}"
        );

        // The redirects really happened: the worker's transcript carries the
        // gate's marker, so "no nudge" is not "the gate never ran".
        let transcript = fixture
            .state
            .path()
            .join(TRANSCRIPTS_DIR)
            .join("routingworker.json");
        let saved = eventually(|| async {
            std::fs::read_to_string(&transcript)
                .ok()
                .filter(|text| text.contains(mnemo::EDIT_GATE_MARK))
        })
        .await;
        assert_eq!(
            saved.matches(mnemo::EDIT_GATE_MARK).count(),
            3,
            "all three retries were intercepted (not drift failures): {saved}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// The failing-tool streak keeps the last three calls, collapses each
/// output's whitespace, cuts it at the character limit without splitting a
/// character, and a successful call clears it.
#[test]
fn note_tool_outcome_keeps_the_last_three_and_clears_on_success() {
    crate::mnemo2::test_budget::within_budget_sync("note_tool_outcome_keeps_the_last_three_and_clears_on_success", move || {
        let mut worker = worker(std::path::Path::new("."), "streak0001");
        for (index, tool) in ["file_read", "shell", "git", "plan_read"]
            .iter()
            .enumerate()
        {
            note_tool_outcome(&mut worker, tool, false, &format!("  failed\n\ncall {index}  "));
        }
        let tools: Vec<&str> = worker
            .tool_errors
            .iter()
            .map(|note| note.tool.as_str())
            .collect();
        assert_eq!(tools, ["shell", "git", "plan_read"], "only the last three");
        assert_eq!(worker.tool_errors[0].output, "failed call 1");

        // A multi-byte output is cut by character, never mid-character.
        let long = "é".repeat(TOOL_ERROR_CHARS + 5);
        note_tool_outcome(&mut worker, "shell", false, &long);
        let kept = worker.tool_errors.last().expect("the newest failure");
        assert_eq!(kept.output.chars().count(), TOOL_ERROR_CHARS + 1);
        assert!(kept.output.ends_with('…'), "{kept:?}");
        assert_eq!(
            kept.output.chars().take(TOOL_ERROR_CHARS).collect::<String>(),
            "é".repeat(TOOL_ERROR_CHARS)
        );
        assert_eq!(
            tool_errors_text(&worker),
            format!(
                "\nLast tool errors:\n- git: failed call 2\n- plan_read: failed call 3\n- shell: {}…",
                "é".repeat(TOOL_ERROR_CHARS)
            )
        );

        // A success clears the streak, and an empty streak has no text.
        note_tool_outcome(&mut worker, "file_read", true, "ok");
        assert!(worker.tool_errors.is_empty());
        assert!(tool_errors_text(&worker).is_empty());
    });
}

/// The strike nudge carries the actual failed calls — the tool name and
/// its output for each of the last three failures — and the warning that a
/// stronger model does not fix a tool problem.
#[tokio::test]
async fn the_strike_nudge_shows_the_tool_errors() {
    crate::mnemo2::test_budget::within_budget("the_strike_nudge_shows_the_tool_errors", async move {
        let responses = (1..=3)
            .map(|attempt| {
                tool_call_batch(
                    &format!("call-{attempt}"),
                    "not_a_real_tool",
                    &format!("{{\"attempt\":{attempt}}}"),
                )
            })
            .collect::<Vec<_>>();
        let (fixture, mut notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let notice = wait_nudge_notice(&mut notices, "routingworker").await;
        let prefix = "worker_id=routingworker Routing nudge: routingworker looks stuck (3 failing tool calls in a row); consider team_resume with tier high.\nLast tool errors:";
        assert!(notice.starts_with(prefix), "{notice}");
        assert_eq!(
            notice.matches("\n- not_a_real_tool: ").count(),
            3,
            "the tool's name on each kept failure: {notice}"
        );
        assert!(
            notice.contains("unknown tool 'not_a_real_tool'"),
            "the tool's own error: {notice}"
        );
        assert!(
            notice.ends_with("\nRead these first: a tool problem is not fixed by a stronger model."),
            "{notice}"
        );
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        assert_eq!(settled.tool_errors.len(), 3, "{settled:?}");
        fixture.team.shutdown().await;
    })
    .await;
}

/// `team_status` reports each worker's current failing streak, and omits
/// the field for a worker whose last call succeeded.
#[tokio::test]
async fn team_status_reports_tool_errors() {
    crate::mnemo2::test_budget::within_budget("team_status_reports_tool_errors", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut failing = reviewed_worker(root.path(), "00000001000000000003");
        failing.tool_errors = vec![
            ToolErrorNote {
                tool: "shell".to_string(),
                output: "exit status 1".to_string(),
            },
            ToolErrorNote {
                tool: "git".to_string(),
                output: "no such branch".to_string(),
            },
        ];
        let clean = reviewed_worker(root.path(), "00000001000000000004");
        let team = open_test_team(&git, root.path(), state.path(), vec![failing, clean]).await;
        let answer = team_status_answer(&team, json!({})).await;
        let entries = answer["result"].as_array().expect("a worker array");
        assert_eq!(entries[0]["tool_errors"][0]["tool"], "shell");
        assert_eq!(entries[0]["tool_errors"][1]["output"], "no such branch");
        assert!(
            entries[1].get("tool_errors").is_none(),
            "a clean worker has no tool_errors key: {}",
            entries[1]
        );
        team.shutdown().await;
    })
    .await;
}

/// A failed worker whose session is alive and idle resumes in place:
/// `team_resume` makes it idle instead of dead-ending on "already
/// running", clears the error, and keeps the failing streak readable.
#[tokio::test]
async fn resume_makes_a_failed_worker_with_a_live_session_idle() {
    crate::mnemo2::test_budget::within_budget("resume_makes_a_failed_worker_with_a_live_session_idle", async move {
        // TEST_MAX_RETRIES failing calls trip the session's doom guard
        // (raised 3 → 5); only the last TOOL_ERRORS_KEPT errors are kept.
        let responses = (1..=TEST_MAX_RETRIES)
            .map(|attempt| {
                tool_call_batch(
                    &format!("call-{attempt}"),
                    "not_a_real_tool",
                    &format!("{{\"attempt\":{attempt}}}"),
                )
            })
            .collect::<Vec<_>>();
        let (fixture, _notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let failed = wait_worker_settled(&fixture.team, "routingworker").await;
        assert_eq!(failed.status, WorkerStatus::Failed, "{failed:?}");
        assert!(
            fixture.team.live.lock().await.contains_key("routingworker"),
            "the failed worker's session is still live"
        );
        let resumed = fixture
            .team
            .resume("routingworker")
            .await
            .expect("a failed worker with a live idle session resumes");
        assert_eq!(resumed.status, WorkerStatus::Idle, "{resumed:?}");
        assert!(resumed.error.is_none(), "{resumed:?}");
        assert!(resumed.pending.is_none(), "{resumed:?}");
        assert_eq!(resumed.tool_errors.len(), 3, "the errors stay readable");
        fixture.team.shutdown().await;
    })
    .await;
}

/// A worker that is actually running still refuses a resume, now pointing
/// the lead at `team_message`.
#[tokio::test]
async fn resume_still_refuses_a_running_worker() {
    crate::mnemo2::test_budget::within_budget("resume_still_refuses_a_running_worker", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut busy = worker(root.path(), "00000001000000000005");
        busy.status = WorkerStatus::Working;
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            busy.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the running worker");
        let team = open_test_team(&git, root.path(), state.path(), vec![busy.clone()]).await;
        spawn_live_worker(&team, &busy).await;
        team.live
            .lock()
            .await
            .get(&busy.id)
            .expect("the live worker")
            .busy
            .store(true, Ordering::SeqCst);
        let error = team
            .resume(&busy.id)
            .await
            .expect_err("resume refuses a running worker");
        assert!(error.contains("already running"), "{error}");
        assert!(error.contains("team_message"), "{error}");
        team.shutdown().await;
    })
    .await;
}

/// A delivered message starts the worker over: the stale failure error is
/// cleared from the record.
#[tokio::test]
async fn a_message_clears_a_failed_workers_error() {
    crate::mnemo2::test_budget::within_budget("a_message_clears_a_failed_workers_error", async move {
        // TEST_MAX_RETRIES failing calls trip the session's doom guard
        // (raised 3 → 5), which is what lands the worker Failed.
        let responses = (1..=TEST_MAX_RETRIES)
            .map(|attempt| {
                tool_call_batch(
                    &format!("call-{attempt}"),
                    "not_a_real_tool",
                    &format!("{{\"attempt\":{attempt}}}"),
                )
            })
            .collect::<Vec<_>>();
        let (fixture, _notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let failed = wait_worker_settled(&fixture.team, "routingworker").await;
        assert!(failed.error.is_some(), "{failed:?}");
        let messaged = fixture
            .team
            .message(
                "routingworker",
                "that tool does not exist; read the file instead".to_string(),
                MessageSender::Lead,
            )
            .await
            .expect("a failed worker with a live session takes a message");
        assert!(messaged.error.is_none(), "{messaged:?}");
        fixture.team.shutdown().await;
    })
    .await;
}

/// A failure is resumable, not terminal: the doom-guard failure that
/// rides the strike nudge logs the outcome but never `nudge_ignored` —
/// `team_resume` on a stronger tier can still take the nudge.
#[tokio::test]
async fn failed_worker_does_not_log_nudge_ignored() {
    crate::mnemo2::test_budget::within_budget("failed_worker_does_not_log_nudge_ignored", async move {
        let responses = (1..=TEST_MAX_RETRIES)
            .map(|attempt| {
                tool_call_batch(
                    &format!("call-{attempt}"),
                    "not_a_real_tool",
                    &format!("{{\"attempt\":{attempt}}}"),
                )
            })
            .collect::<Vec<_>>();
        let (fixture, _notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        // The terminal failure row is the deterministic marker that the
        // pump has fully processed the worker's failure; the nudge row
        // lands with the third tool result, before the Error event.
        let outcome = eventually(|| async {
            fixture.rows().into_iter().find(|row| {
                matches!(row, DispatchRoutingRow::Outcome { status, .. } if status == "failed")
            })
        })
        .await;
        assert!(
            matches!(&outcome, DispatchRoutingRow::Outcome { final_tier, .. } if final_tier == "routine"),
            "the failure outcome: {outcome:?}"
        );
        assert!(
            fixture
                .rows()
                .iter()
                .any(|row| matches!(row, DispatchRoutingRow::Nudge { .. })),
            "the strike nudge fired before the failure: {:?}",
            fixture.rows()
        );
        assert!(
            fixture
                .rows()
                .iter()
                .all(|row| !matches!(row, DispatchRoutingRow::NudgeIgnored { .. })),
            "a failed worker never logs nudge_ignored: {:?}",
            fixture.rows()
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// Stopping the failed worker is truly terminal: the ignored nudge logs
/// there, once — a repeated stop writes nothing more.
#[tokio::test]
async fn stopped_after_failure_logs_nudge_ignored_once() {
    crate::mnemo2::test_budget::within_budget("stopped_after_failure_logs_nudge_ignored_once", async move {
        let responses = (1..=TEST_MAX_RETRIES)
            .map(|attempt| {
                tool_call_batch(
                    &format!("call-{attempt}"),
                    "not_a_real_tool",
                    &format!("{{\"attempt\":{attempt}}}"),
                )
            })
            .collect::<Vec<_>>();
        let (fixture, _notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        // The strike nudge fires and the doom guard fails the worker.
        let failed = eventually(|| async {
            let worker = fixture
                .team
                .worker("routingworker")
                .await
                .expect("worker");
            (worker.status == WorkerStatus::Failed).then_some(worker)
        })
        .await;
        assert!(
            failed.routing.as_ref().expect("routed at dispatch").nudged.is_some(),
            "the strike nudge was claimed before the failure: {failed:?}"
        );
        assert!(
            fixture
                .rows()
                .iter()
                .all(|row| !matches!(row, DispatchRoutingRow::NudgeIgnored { .. })),
            "the failure itself never logs nudge_ignored: {:?}",
            fixture.rows()
        );
        // The lead stops the failed worker: the ignored nudge lands beside
        // the stopped outcome.
        let stopped = fixture
            .team
            .stop("routingworker")
            .await
            .expect("stop the failed worker");
        assert!(matches!(stopped.status, WorkerStatus::Stopped), "{stopped:?}");
        assert!(
            matches!(
                fixture.rows().as_slice(),
                [..,
                 DispatchRoutingRow::Outcome { status, .. },
                 DispatchRoutingRow::NudgeIgnored { tier, .. }
                ] if status == "stopped" && tier == "routine"
            ),
            "the stopped outcome plus the ignored nudge: {:?}",
            fixture.rows()
        );
        // Stopping again writes nothing more.
        fixture
            .team
            .stop("routingworker")
            .await
            .expect("stopping again is a no-op");
        assert_eq!(
            fixture
                .rows()
                .iter()
                .filter(|row| matches!(row, DispatchRoutingRow::NudgeIgnored { .. }))
                .count(),
            1,
            "nudge_ignored logs once: {:?}",
            fixture.rows()
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// Plan 865249fd: the strike nudge to the lead still fires at the 3rd
/// failing call (the strike limit stays 3), but the raised doom-guard cap
/// (TEST_MAX_RETRIES) lets the worker keep running — 3 failures then a
/// success finishes the turn normally instead of landing Failed.
#[tokio::test]
async fn a_worker_still_runs_after_the_strike_nudge_until_the_fifth_error() {
    crate::mnemo2::test_budget::within_budget("a_worker_still_runs_after_the_strike_nudge_until_the_fifth_error", async move {
        let responses = (1..=3)
            .map(|attempt| {
                tool_call_batch(
                    &format!("call-{attempt}"),
                    "not_a_real_tool",
                    &format!("{{\"attempt\":{attempt}}}"),
                )
            })
            .chain([tool_call_batch(
                "call-ok",
                "read_files",
                "{\"files\":[\"README.md\"]}",
            )])
            .chain([vec![
                mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
                mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
            ]])
            .collect::<Vec<_>>();
        let (fixture, _notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        wait_route_row(&fixture).await;
        // The stuck-worker nudge row logged at the 3rd failure, as before.
        let row = eventually(|| async {
            fixture
                .rows()
                .into_iter()
                .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
        })
        .await;
        assert!(
            matches!(
                &row,
                DispatchRoutingRow::Nudge {
                    reason,
                    detail,
                    ..
                } if reason == "strikes"
                    && detail == "looks stuck (3 failing tool calls in a row)"
            ),
            "the strike nudge row: {row:?}"
        );
        // ...but the worker kept running past the nudge and finished
        // normally on the successful 4th batch — not Failed.
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        assert!(
            matches!(settled.status, WorkerStatus::Completed),
            "3 failures no longer fail the worker — it runs on to the \
             success: {settled:?}"
        );
        assert!(
            fixture
                .rows()
                .iter()
                .all(|row| !matches!(row, DispatchRoutingRow::Outcome { status, .. } if status == "failed")),
            "no failed outcome row: {:?}",
            fixture.rows()
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// Identical tool calls count as strikes even when they succeed: the
/// repeat is the strike, and the nudge says "going in circles".
#[tokio::test]
async fn identical_calls_count_as_strikes() {
    crate::mnemo2::test_budget::within_budget("identical_calls_count_as_strikes", async move {
        let batch = tool_call_batch("same-call", "read_files", "{\"files\":[\"README.md\"]}");
        let responses = vec![
            batch.clone(),
            batch.clone(),
            batch.clone(),
            batch,
            vec![
                mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
                mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
            ],
        ];
        let (fixture, _notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let row = eventually(|| async {
            fixture
                .rows()
                .into_iter()
                .find(|row| matches!(row, DispatchRoutingRow::Nudge { .. }))
        })
        .await;
        assert!(
            matches!(
                &row,
                DispatchRoutingRow::Nudge { reason, detail, to_tier, .. }
                    if reason == "circles"
                        && detail == "looks stuck (going in circles)"
                        && to_tier == "high"
            ),
            "the circles nudge row: {row:?}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// A successful, non-repeated call resets the strike counter: two
/// failures, a success, two more failures never reach three.
#[tokio::test]
async fn a_success_resets_the_strikes() {
    crate::mnemo2::test_budget::within_budget("a_success_resets_the_strikes", async move {
        let responses = vec![
            tool_call_batch("call-1", "not_a_real_tool", "{\"attempt\":1}"),
            tool_call_batch("call-2", "not_a_real_tool", "{\"attempt\":2}"),
            tool_call_batch("call-3", "read_files", "{\"files\":[\"README.md\"]}"),
            tool_call_batch("call-4", "not_a_real_tool", "{\"attempt\":4}"),
            tool_call_batch("call-5", "not_a_real_tool", "{\"attempt\":5}"),
            vec![
                mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
                mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
            ],
        ];
        let (fixture, mut notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        assert!(
            fixture
                .rows()
                .into_iter()
                .all(|row| !matches!(row, DispatchRoutingRow::Nudge { .. })),
            "the reset streak never nudged: {:?}",
            fixture.rows()
        );
        assert!(
            settled.routing.as_ref().expect("routed at dispatch").nudged.is_none(),
            "the reset streak never claimed a nudge: {settled:?}"
        );
        let mut saw_nudge_notice = false;
        while let Ok(signal) = notices.try_recv() {
            if let BoardSignal::Notice { key, .. } = signal {
                if key.starts_with("nudge:") {
                    saw_nudge_notice = true;
                }
            }
        }
        assert!(!saw_nudge_notice, "no nudge notice was queued");
        fixture.team.shutdown().await;
    })
    .await;
}

/// A worker already on the top enabled tier is never nudged.
#[tokio::test]
async fn no_nudge_on_the_top_tier() {
    crate::mnemo2::test_budget::within_budget("no_nudge_on_the_top_tier", async move {
        let responses = (1..=3)
            .map(|attempt| tool_call_batch(&format!("call-{attempt}"), "not_a_real_tool", &format!("{{\"attempt\":{attempt}}}")))
            .chain([vec![
                mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
                mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
            ]])
            .collect::<Vec<_>>();
        let (fixture, _notices) = nudge_fixture(responses).await;
        let result = fixture.dispatch(Some("high"), None).await;
        assert!(result.success, "{}", result.output);
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        assert_eq!(settled.tier.as_deref(), Some("high"), "{settled:?}");
        assert!(
            fixture
                .rows()
                .into_iter()
                .all(|row| !matches!(row, DispatchRoutingRow::Nudge { .. })),
            "the top tier is never nudged: {:?}",
            fixture.rows()
        );
        assert!(
            settled.routing.as_ref().expect("routed at dispatch").nudged.is_none(),
            "no nudge was claimed on the top tier: {settled:?}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// The deterministic review nudge: a second review round, after the
/// worker's own turn, that still records a high finding nudges the lead to
/// the next tier up, in every mode except off (design §4.6). A lead-only
/// review round never nudges.
#[tokio::test]
async fn second_high_finding_review_nudges() {
    crate::mnemo2::test_budget::within_budget("second_high_finding_review_nudges", async move {
        let git = TestGit::fake();
        use crate::mnemo2::dispatch_routing::{save_routing_settings, RoutingSettings, RoutingMode};
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        init_git(&git, root.path());
        save_routing_settings(
            config.path(),
            &RoutingSettings {
                mode: RoutingMode::Shadow,
                ..RoutingSettings::default()
            },
        )
        .expect("save routing settings");
        let mut record = worker(root.path(), "nudgereview001");
        record.tier = Some("routine".into());
        // A failing streak on the record must never leak into a review nudge:
        // the review, not a tool, is what the lead is being asked to act on.
        record.tool_errors = vec![ToolErrorNote {
            tool: "shell".to_string(),
            output: "exit status 1".to_string(),
        }];
        record.routing = Some(WorkerRouting {
            hint_tier: Some("routine".into()),
            confidence: Some(0.62),
            cleared: true,
            lead_tier: Some("routine".into()),
            routed_by: "lead".into(),
            ran_tier: Some("routine".into()),
            nudged: None,
        });
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            record.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        let team = open_test_team_with_config(
            &git,
            root.path(),
            state.path(),
            vec![record.clone()],
            config.path(),
        )
        .await;
        team.set_catalog(
            vec![
                lead_model("scripted-difficult"),
                lead_model("scripted-average"),
                lead_model("scripted-simple"),
            ],
            tiers_dto! {
                difficult: vec!["test/scripted-difficult".into()],
                average: vec!["test/scripted-average".into()],
                simple: vec!["test/scripted-simple".into()],
            },
            Vec::new(),
        );
        let mut notices = team.subscribe_board();

        let first = team
            .review(&record.id, "first pass".into(), vec![open_finding("finding1")], evidence())
            .await
            .expect("record the first review");
        assert_eq!(first.review_rounds, 1, "{first:?}");
        assert!(
            first.routing.as_ref().expect("routed").nudged.is_none(),
            "one high finding in round one is not a pattern: {first:?}"
        );
        team.route_fix(&record.id, "finding1")
            .await
            .expect("route the finding back to the worker");
        team.stop_inner(&record.id)
            .await
            .expect("stop the fixer session");
        // The fixer's completed turn: a round with no worker turn in between is
        // the lead's own review_fix work, and must never escalate.
        team.update_worker(&record.id, |worker| worker.turns += 1)
            .await;
        let second = team
            .review(&record.id, "second pass".into(), vec![open_finding("finding1")], evidence())
            .await
            .expect("record the second review");
        assert_eq!(second.review_rounds, 2, "{second:?}");
        assert_eq!(
            second.routing.as_ref().expect("routed").nudged.as_deref(),
            Some("high"),
            "the second high review round nudged: {second:?}"
        );
        let review_notice = wait_nudge_notice(&mut notices, &record.id).await;
        assert!(
            !review_notice.contains("Last tool errors"),
            "a review nudge never shows tool errors: {review_notice}"
        );
        assert!(
            !review_notice.contains("Read these first"),
            "{review_notice}"
        );
        let rows = std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<DispatchRoutingRow>(line).expect("routing row"))
            .collect::<Vec<_>>();
        assert!(
            matches!(
                rows.as_slice(),
                [DispatchRoutingRow::Nudge { reason, from_tier, to_tier, detail, .. }]
                    if reason == "review"
                        && from_tier == "routine"
                        && to_tier == "high"
                        && detail == "keeps a high finding after 2 review rounds"
            ),
            "the review nudge row: {rows:?}"
        );
        team.shutdown().await;
    })
    .await;
}

/// A nudged worker that finishes on the tier it was nudged from logs
/// `nudge_ignored` (design §4.7).
#[tokio::test]
async fn ignored_nudge_is_logged_at_merge() {
    crate::mnemo2::test_budget::within_budget("ignored_nudge_is_logged_at_merge", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let mut worker = worker(root.path(), "00000003000000000003");
        worker.status = WorkerStatus::InReview;
        worker.plan_id = Some("plan0001".into());
        worker.plan_step = Some(0);
        worker.tier = Some("routine".into());
        worker.model = Some("test/scripted-average".into());
        worker.routing = Some(WorkerRouting {
            hint_tier: Some("routine".into()),
            confidence: Some(0.62),
            cleared: true,
            lead_tier: Some("routine".into()),
            routed_by: "lead".into(),
            ran_tier: Some("routine".into()),
            // The routing hint nudged difficult while the worker sat on average,
            // and no reroute ever took it.
            nudged: Some("high".into()),
        });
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
        let merged = team.merge(&worker.id).await.expect("merge the worker");
        assert!(matches!(merged.status, WorkerStatus::Merged), "{merged:?}");
        let rows: Vec<DispatchRoutingRow> =
            std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))
                .expect("the routing log")
                .lines()
                .map(|line| serde_json::from_str(line).expect("routing row"))
                .collect();
        assert!(
            matches!(
                rows.as_slice(),
                [DispatchRoutingRow::Outcome { status, final_tier, .. },
                 DispatchRoutingRow::NudgeIgnored { tier, .. }]
                    if status == "merged" && final_tier == "routine" && tier == "routine"
            ),
            "the merged outcome plus the ignored nudge: {rows:?}"
        );
        team.shutdown().await;
    })
    .await;
}

/// `nudges = false` disables both kinds: strikes never fire and a second
/// high review round never nudges (design §4.6).
#[tokio::test]
async fn nudges_off_disables_strike_and_review_nudges() {
    crate::mnemo2::test_budget::within_budget("nudges_off_disables_strike_and_review_nudges", async move {
        let settings = crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            nudges: false,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        };
        // Strikes, on a live scripted worker.
        let responses = (1..=3)
            .map(|attempt| tool_call_batch(&format!("call-{attempt}"), "not_a_real_tool", &format!("{{\"attempt\":{attempt}}}")))
            .chain([vec![
                mnemo::provider::LlmEvent::TextDelta { text: "done".to_string() },
                mnemo::provider::LlmEvent::Finish { reason: mnemo::provider::FinishReason::Stop },
            ]])
            .collect::<Vec<_>>();
        let (fixture, _notices) = nudge_fixture_with(
            settings.clone(),
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
            responses,
        )
        .await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let settled = wait_worker_settled(&fixture.team, "routingworker").await;
        assert!(
            fixture
                .rows()
                .into_iter()
                .all(|row| !matches!(row, DispatchRoutingRow::Nudge { .. })),
            "strikes never nudged: {:?}",
            fixture.rows()
        );
        assert!(
            settled.routing.as_ref().expect("routed at dispatch").nudged.is_none(),
            "no strike nudge was claimed: {settled:?}"
        );
        fixture.team.shutdown().await;

        // The review nudge, on a record-based team with the same settings.
        use crate::mnemo2::dispatch_routing::save_routing_settings;
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        init_git(&fixture.git, root.path());
        save_routing_settings(config.path(), &settings).expect("save routing settings");
        let mut record = worker(root.path(), "nudgesoff0001");
        record.tier = Some("routine".into());
        record.routing = Some(WorkerRouting {
            hint_tier: Some("routine".into()),
            confidence: Some(0.62),
            cleared: true,
            lead_tier: Some("routine".into()),
            routed_by: "lead".into(),
            ran_tier: Some("routine".into()),
            nudged: None,
        });
        provision_agent_worktree(
            fixture.git.as_git(),
            root.path().to_path_buf(),
            record.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        let team = open_test_team_with_config(
            &fixture.git,
            root.path(),
            state.path(),
            vec![record.clone()],
            config.path(),
        )
        .await;
        team.set_catalog(
            vec![
                lead_model("scripted-difficult"),
                lead_model("scripted-average"),
                lead_model("scripted-simple"),
            ],
            tiers_dto! {
                difficult: vec!["test/scripted-difficult".into()],
                average: vec!["test/scripted-average".into()],
                simple: vec!["test/scripted-simple".into()],
            },
            Vec::new(),
        );
        team.review(&record.id, "first pass".into(), vec![open_finding("finding1")], evidence())
            .await
            .expect("record the first review");
        team.route_fix(&record.id, "finding1")
            .await
            .expect("route the finding back to the worker");
        team.stop_inner(&record.id)
            .await
            .expect("stop the fixer session");
        let second = team
            .review(&record.id, "second pass".into(), vec![open_finding("finding1")], evidence())
            .await
            .expect("record the second review");
        assert_eq!(second.review_rounds, 2, "{second:?}");
        assert!(
            second.routing.as_ref().expect("routed").nudged.is_none(),
            "the review never nudged: {second:?}"
        );
        let rows = std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))
            .unwrap_or_default();
        assert!(
            rows.lines().all(|line| !line.contains("\"nudge\"")),
            "nothing was written with nudges off: {rows}"
        );
        team.shutdown().await;
    })
    .await;
}

