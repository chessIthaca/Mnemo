//! Route fix, downshift, usage limits and auto-resume, notices, plan_read/plan_edit, session_search and review_fix.
use super::*;
#[test]
fn route_fix_prompt_contains_every_open_finding_detail() {
    crate::mnemo2::test_budget::within_budget_sync("route_fix_prompt_contains_every_open_finding_detail", move || {
        let root = tempfile::tempdir().expect("workspace");
        let mut record = worker(root.path(), "fixprompt001");
        let routed = open_finding("finding1");
        let mut other = open_finding("finding2");
        other.severity = "medium".into();
        other.title = "the second unchecked path".into();
        other.detail = "EVERY OTHER OPEN FINDING DETAIL".into();
        other.file = "src/other.rs".into();
        record.findings = vec![routed.clone(), other];
        let mut closed = open_finding("finding3");
        closed.status = "fixed".into();
        closed.detail = "CLOSED DETAIL MUST NOT BE SENT".into();
        record.findings.push(closed);
        let brief = route_fix_brief(&record, &routed);
        assert!(brief.contains(&routed.detail), "{brief}");
        assert!(brief.contains("EVERY OTHER OPEN FINDING DETAIL"), "{brief}");
        assert!(brief.contains("src/other.rs"), "{brief}");
        assert!(!brief.contains("CLOSED DETAIL MUST NOT BE SENT"), "{brief}");
    });
}

#[tokio::test]
async fn failed_downshift_restores_prior_tier_and_logs_both_outcomes() {
    crate::mnemo2::test_budget::within_budget("failed_downshift_restores_prior_tier_and_logs_both_outcomes", async move {
        let fixture = review_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            "downshift001",
        )
        .await;
        let routed = open_finding("finding1");
        fixture
            .team
            .review(&fixture.record.id, "first".into(), vec![routed.clone()], evidence())
            .await
            .expect("first review");
        let down = fixture
            .team
            .route_fix_with_tier(&fixture.record.id, "finding1", Some("routine"))
            .await
            .expect("explicit downshift is allowed even for a high finding");
        assert_eq!(down.tier.as_deref(), Some("routine"));
        assert_eq!(down.model.as_deref(), Some("test/scripted-average"));
        fixture.team.stop_inner(&fixture.record.id).await.expect("stop fixer");
        let restored = fixture
            .team
            .review(&fixture.record.id, "still open".into(), vec![routed.clone()], evidence())
            .await
            .expect("failed downshift review");
        assert_eq!(restored.tier.as_deref(), Some("high"));
        assert_eq!(restored.model.as_deref(), Some("test/scripted-difficult"));
        let raw = std::fs::read_to_string(fixture.state.path().join("dispatch_routing.jsonl"))
            .expect("routing log");
        assert!(raw.lines().any(|line| {
            serde_json::from_str::<Value>(line).is_ok_and(|row| {
                row["source"] == "fix_downshift" && row["finding_closed"] == false
            })
        }), "{raw}");

        fixture
            .team
            .route_fix_with_tier(&fixture.record.id, "finding1", Some("routine"))
            .await
            .expect("second deliberate downshift");
        fixture.team.stop_inner(&fixture.record.id).await.expect("stop second fixer");
        let mut closed = routed;
        closed.status = "fixed".into();
        closed.evidence = Some("fixed and checked".into());
        let stayed = fixture
            .team
            .review(&fixture.record.id, "closed".into(), vec![closed], evidence())
            .await
            .expect("closed downshift review");
        assert_eq!(stayed.tier.as_deref(), Some("routine"));
        let raw = std::fs::read_to_string(fixture.state.path().join("dispatch_routing.jsonl"))
            .expect("routing log");
        assert!(raw.lines().any(|line| {
            serde_json::from_str::<Value>(line).is_ok_and(|row| {
                row["source"] == "fix_downshift" && row["finding_closed"] == true
            })
        }), "{raw}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn route_fix_auto_keeps_the_current_tier() {
    crate::mnemo2::test_budget::within_budget("route_fix_auto_keeps_the_current_tier", async move {
        let fixture = review_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            "protected001",
        )
        .await;
        fixture
            .team
            .review(
                &fixture.record.id,
                "first".into(),
                vec![open_finding("finding1")],
                evidence(),
            )
            .await
            .expect("first review");
        let unchanged = fixture
            .team
            .route_fix_with_tier(&fixture.record.id, "finding1", Some("auto"))
            .await
            .expect("auto fix on the current tier");
        assert_eq!(unchanged.tier.as_deref(), Some("high"));
        assert_eq!(unchanged.model.as_deref(), Some("test/scripted-difficult"));
        assert!(
            !fixture.rows().iter().any(|row| matches!(
                row,
                DispatchRoutingRow::Route { skip: Some(skip), .. }
                    if skip.starts_with("fix_downshift")
            )),
            "auto never wrote a downshift row: {:?}",
            fixture.rows()
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn high_audit_finding_after_fix_nudges_to_escalate() {
    crate::mnemo2::test_budget::within_budget("high_audit_finding_after_fix_nudges_to_escalate", async move {
        let fixture = review_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            "auditnudge001",
        )
        .await;
        fixture
            .team
            .review(
                &fixture.record.id,
                "first".into(),
                vec![open_finding("finding1")],
                evidence(),
            )
            .await
            .expect("first review");
        fixture
            .team
            .route_fix(&fixture.record.id, "finding1")
            .await
            .expect("route fix");
        fixture.team.stop_inner(&fixture.record.id).await.expect("stop fixer");
        let tip = fixture.team.worker_tip(&fixture.record).await.expect("tip");
        let audit = audit_worker(WorkerStatus::Completed, &fixture.record.id, &tip);
        fixture.team.records.lock().await.push(audit);
        fixture.team.persist().await.expect("save audit");
        let mut audit_evidence = evidence();
        audit_evidence.independent_reviewer_id = Some("auditor0001".into());
        audit_evidence.audit_adjudication = Some("accepted the high finding".into());
        let reviewed = fixture
            .team
            .review(
                &fixture.record.id,
                "audit still open".into(),
                vec![open_finding("finding1")],
                audit_evidence,
            )
            .await
            .expect("audited review");
        assert_eq!(
            reviewed.routing.as_ref().and_then(|routing| routing.nudged.as_deref()),
            Some("escalate")
        );
        assert!(fixture.rows().iter().any(|row| matches!(
            row,
            DispatchRoutingRow::Nudge { to_tier, .. } if to_tier == "escalate"
        )));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn auto_mode_switches_an_idle_nudged_worker_and_notifies_the_lead() {
    crate::mnemo2::test_budget::within_budget("auto_mode_switches_an_idle_nudged_worker_and_notifies_the_lead", async move {
        let (fixture, mut notices) = nudge_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.8),
            vec![vec![
                mnemo::provider::LlmEvent::TextDelta { text: "done".into() },
                mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                },
            ]],
        )
        .await;
        let dispatched = fixture.dispatch(Some("routine"), None).await;
        assert!(dispatched.success, "{}", dispatched.output);
        wait_worker_settled(&fixture.team, "routingworker").await;
        fixture
            .team
            .update_worker("routingworker", |worker| {
                if let Some(routing) = worker.routing.as_mut() {
                    routing.nudged = Some("high".into());
                }
            })
            .await;
        fixture.team.persist().await.expect("save pending nudge");
        // Auto mode applies a pending nudge on the first idle event, so the pump
        // may claim it while the ledger save yields; either pass performs the same
        // switch, so assert the outcome rather than which caller ran it.
        let _ = fixture
            .team
            .auto_escalate_worker("routingworker")
            .await
            .expect("auto escalation");
        let switched = eventually(|| async {
            let worker = fixture.team.worker("routingworker").await.expect("worker");
            (worker.model.as_deref() == Some("test/scripted-difficult")).then_some(worker)
        })
        .await;
        assert_eq!(switched.model.as_deref(), Some("test/scripted-difficult"));
        assert_eq!(switched.tier.as_deref(), Some("high"));
        assert!(switched.routing.expect("routing").nudged.is_none());
        let _ = eventually(|| async {
            let raw = std::fs::read_to_string(fixture.log_path()).expect("routing log");
            raw.lines()
                .any(|line| {
                    serde_json::from_str::<Value>(line).is_ok_and(|row| {
                        row["event"] == "lead_reroute" && row["source"] == "escalation"
                    })
                })
                .then_some(raw)
        })
        .await;
        let mut notice = None;
        for _ in 0..800 {
            while let Ok(signal) = notices.try_recv() {
                if let BoardSignal::Notice { key, text } = signal {
                    if key == "escalation:auto:routingworker" {
                        notice = Some(text);
                    }
                }
            }
            if notice.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let notice = notice.expect("auto escalation notice");
        assert!(notice.contains("session and transcript were kept"), "{notice}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn auto_strike_streak_escalates_when_the_worker_becomes_idle() {
    crate::mnemo2::test_budget::within_budget("auto_strike_streak_escalates_when_the_worker_becomes_idle", async move {
        let responses = (1..=3)
            .map(|attempt| {
                tool_call_batch(
                    &format!("auto-call-{attempt}"),
                    "not_a_real_tool",
                    &format!("{{\"attempt\":{attempt}}}"),
                )
            })
            .chain([vec![
                mnemo::provider::LlmEvent::TextDelta { text: "done".into() },
                mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                },
            ]])
            .collect::<Vec<_>>();
        let (fixture, _notices) = nudge_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.8),
            responses,
        )
        .await;
        let dispatched = fixture.dispatch(Some("routine"), None).await;
        assert!(dispatched.success, "{}", dispatched.output);
        let switched = eventually(|| async {
            let worker = fixture.team.worker("routingworker").await.expect("worker");
            (worker.model.as_deref() == Some("test/scripted-difficult")).then_some(worker)
        })
        .await;
        assert_eq!(switched.tier.as_deref(), Some("high"));
        assert!(switched.routing.expect("routing").nudged.is_none());
        // The row is appended after the ledger save, so poll for it: the
        // in-memory switch can be visible before the file write lands.
        eventually(|| async {
            let raw = std::fs::read_to_string(fixture.log_path()).ok()?;
            raw.lines()
                .any(|line| {
                    serde_json::from_str::<Value>(line).is_ok_and(|row| {
                        row["source"] == "escalation" && row["nudged"] == true
                    })
                })
                .then_some(())
        })
        .await;
        fixture.team.shutdown().await;
    })
    .await;
}

/// The Ollama Cloud glm weekly limit as the provider streams it: a 429 whose
/// body says the account's usage is spent (plan e5d93df3 decision 8).
const GLM_WEEKLY_LIMIT: &str = "stream request: HTTP 429 from https://ollama.com/v1/chat/completions — {\"error\":\"you (x) have reached your weekly usage limit, add usage credits\"}";

/// The scripted turn that fails a worker on the glm weekly limit: the stream
/// errors before any output, so the session fails the turn at once (a 429
/// with no alternate endpoint is never retried).
fn glm_weekly_limit_turn() -> Vec<mnemo::provider::LlmEvent> {
    vec![mnemo::provider::LlmEvent::Error {
        error: GLM_WEEKLY_LIMIT.to_string(),
    }]
}

/// `Mnemo marked <spec> unavailable until <HH:MM>; ...`, with the local time
/// read from the team's own mark, formatted independently of the code under
/// test. Also checks the mark lasts six hours.
fn usage_limit_marked_sentence(team: &TeamRuntime, spec: &str, tail: &str) -> String {
    let now = unix_ms();
    let until = team
        .usage_limits
        .until(spec, now)
        .unwrap_or_else(|| panic!("{spec} is marked unavailable"));
    let six_hours = 6 * 60 * 60 * 1000;
    assert!(
        until > now + six_hours - 120_000 && until <= now + six_hours,
        "the mark lasts six hours: until {until}, now {now}"
    );
    let local = chrono::DateTime::from_timestamp_millis(until as i64)
        .expect("a valid instant")
        .with_timezone(&chrono::Local)
        .format("%H:%M");
    format!("Mnemo marked {spec} unavailable until {local}; {tail}")
}

#[tokio::test]
async fn a_usage_limit_marks_the_model_and_folds_the_tier() {
    crate::mnemo2::test_budget::within_budget("a_usage_limit_marks_the_model_and_folds_the_tier", async move {
        // Shadow mode: Mnemo marks the model, but only auto mode resumes.
        let (fixture, mut notices) = nudge_fixture(vec![glm_weekly_limit_turn()]).await;
        let (tier, model) = fixture.team.resolve_tier_choice("high").expect("high resolves");
        assert_eq!(
            (tier.as_str(), model.spec.as_str()),
            ("high", "test/scripted-difficult")
        );
        let dispatched = fixture.dispatch(Some("high"), None).await;
        assert!(dispatched.success, "{}", dispatched.output);
        let failed = eventually(|| async {
            let worker = fixture.team.worker("routingworker").await.expect("worker");
            (worker.status == WorkerStatus::Failed).then_some(worker)
        })
        .await;
        let error = failed.error.clone().expect("the failure is recorded");
        assert!(error.contains("weekly usage limit"), "{error}");
        // The next dispatch on high folds past the limited model.
        let (tier, model) = fixture.team.resolve_tier_choice("high").expect("high still resolves");
        assert_eq!(
            (tier.as_str(), model.spec.as_str()),
            ("routine", "test/scripted-average")
        );
        let guidance = fixture.team.tier_guidance().expect("tier guidance");
        assert!(
            guidance.contains("high (") && guidance.contains("no model; folds down to routine"),
            "{guidance}"
        );
        // The failure notice says what Mnemo marked and ends with the call.
        let notice = fixture
            .team
            .usage_limit_notice(&failed, &error)
            .expect("a usage-limit failure notice");
        let marked = usage_limit_marked_sentence(
            &fixture.team,
            "test/scripted-difficult",
            "the high tier now runs on test/scripted-average.",
        );
        assert_eq!(
            notice,
            format!(
                "{marked}\nMove it there, then team_message it to continue: team_resume worker_id=routingworker tier=high"
            )
        );
        // Any other failure keeps the generic lines.
        assert!(fixture
            .team
            .usage_limit_notice(&failed, "provider error: HTTP 500 from gateway")
            .is_none());
        // Outside auto mode nothing resumes the worker.
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Failed);
        assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
        while let Ok(signal) = notices.try_recv() {
            if let BoardSignal::Notice { key, text } = signal {
                assert!(!key.starts_with("usage-limit:"), "no resume notice: {text}");
            }
        }
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn auto_mode_resumes_a_usage_limited_worker_on_the_fold_target() {
    crate::mnemo2::test_budget::within_budget("auto_mode_resumes_a_usage_limited_worker_on_the_fold_target", async move {
        let (fixture, mut notices) = nudge_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.8),
            vec![glm_weekly_limit_turn()],
        )
        .await;
        let dispatched = fixture.dispatch(Some("high"), None).await;
        assert!(dispatched.success, "{}", dispatched.output);
        let message = "Your previous model test/scripted-difficult hit its usage limit; you are now on test/scripted-average. Run git status and git diff --stat to see where you were, then continue your task.";
        let resumed = eventually(|| async {
            let worker = fixture.team.worker("routingworker").await.expect("worker");
            worker
                .inbox
                .iter()
                .any(|entry| entry.sender == MessageSender::Mnemo && entry.text == message)
                .then_some(worker)
        })
        .await;
        assert_eq!(resumed.model.as_deref(), Some("test/scripted-average"));
        assert_eq!(resumed.tier.as_deref(), Some("routine"));
        assert_ne!(resumed.status, WorkerStatus::Failed);
        assert!(
            !resumed.transcript.messages.is_empty(),
            "the failed turn's transcript was kept"
        );
        assert_eq!(
            resumed.models_used,
            vec![
                "test/scripted-difficult".to_string(),
                "test/scripted-average".to_string()
            ]
        );
        // The lead hears what Mnemo marked and that it resumed the worker.
        let marked = usage_limit_marked_sentence(
            &fixture.team,
            "test/scripted-difficult",
            "the high tier now runs on test/scripted-average.",
        );
        let mut notice = None;
        for _ in 0..800 {
            while let Ok(signal) = notices.try_recv() {
                if let BoardSignal::Notice { key, text } = signal {
                    if key.starts_with("usage-limit:routingworker:") {
                        notice = Some(text);
                    }
                }
            }
            if notice.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(
            notice.expect("the usage-limit notice"),
            format!("{marked} Mnemo resumed routingworker on test/scripted-average with its transcript.")
        );
        // Outside auto mode the same failure's notice ends with the resume call
        // instead.
        crate::mnemo2::dispatch_routing::save_routing_settings(
            fixture._config.path(),
            &crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
        )
        .expect("save shadow mode");
        fixture.team.reload_routing_settings();
        let mut failed = resumed.clone();
        failed.status = WorkerStatus::Failed;
        failed.model = Some("test/scripted-difficult".into());
        failed.tier = Some("high".into());
        let notice = fixture
            .team
            .usage_limit_notice(&failed, &format!("provider error: {GLM_WEEKLY_LIMIT}"))
            .expect("a usage-limit failure notice");
        assert!(
            notice.ends_with("team_resume worker_id=routingworker tier=high"),
            "{notice}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn unavailable_models_return_after_their_window() {
    crate::mnemo2::test_budget::within_budget("unavailable_models_return_after_their_window", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            None,
            false,
        )
        .await;
        fixture
            .team
            .usage_limits
            .mark_model_unavailable("test/scripted-difficult", unix_ms() + 60_000);
        let (tier, model) = fixture.team.resolve_tier_choice("high").expect("high folds");
        assert_eq!(
            (tier.as_str(), model.spec.as_str()),
            ("routine", "test/scripted-average")
        );
        // A window that has passed leaves the model available again.
        fixture
            .team
            .usage_limits
            .mark_model_unavailable("test/scripted-difficult", unix_ms().saturating_sub(1));
        let (tier, model) = fixture.team.resolve_tier_choice("high").expect("high resolves");
        assert_eq!(
            (tier.as_str(), model.spec.as_str()),
            ("high", "test/scripted-difficult")
        );
        assert!(fixture
            .team
            .current_models()
            .iter()
            .any(|model| model.spec == "test/scripted-difficult"));
        fixture.team.shutdown().await;
    })
    .await;
}

/// The local `HH:MM` of an epoch-milliseconds instant, formatted
/// independently of the code under test.
fn local_hh_mm_for_test(epoch_ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(epoch_ms as i64)
        .expect("a valid instant")
        .with_timezone(&chrono::Local)
        .format("%H:%M")
        .to_string()
}

#[tokio::test]
async fn auto_escalation_skips_an_unavailable_model() {
    crate::mnemo2::test_budget::within_budget("auto_escalation_skips_an_unavailable_model", async move {
        let responses = (1..=3)
            .map(|attempt| {
                tool_call_batch(
                    &format!("limited-call-{attempt}"),
                    "not_a_real_tool",
                    &format!("{{\"attempt\":{attempt}}}"),
                )
            })
            .chain([vec![
                mnemo::provider::LlmEvent::TextDelta { text: "done".into() },
                mnemo::provider::LlmEvent::Finish {
                    reason: mnemo::provider::FinishReason::Stop,
                },
            ]])
            .collect::<Vec<_>>();
        let (fixture, _notices) = nudge_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.8),
            responses,
        )
        .await;
        // High's only model is out of its usage limit.
        fixture
            .team
            .usage_limits
            .mark_model_unavailable("test/scripted-difficult", unix_ms() + 600_000);
        let dispatched = fixture.dispatch(Some("routine"), None).await;
        assert!(dispatched.success, "{}", dispatched.output);
        eventually(|| async {
            let worker = fixture.team.worker("routingworker").await.expect("worker");
            (worker.status == WorkerStatus::Completed).then_some(())
        })
        .await;
        // The strike nudge offers no tier whose model is out: with medium empty
        // and high limited, nothing above routine is a candidate.
        assert!(
            !fixture.team.direct_nudge_tiers(Some("test/scripted-average")).high,
            "high is no nudge candidate while its model is out"
        );
        assert!(
            fixture
                .rows()
                .iter()
                .all(|row| !matches!(row, DispatchRoutingRow::Nudge { .. })),
            "the strikes nudged nobody onto the limited model: {:?}",
            fixture.rows()
        );
        // Settle any escalation still owed, then check the worker stayed put.
        let _ = fixture.team.auto_escalate_worker("routingworker").await;
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.model.as_deref(), Some("test/scripted-average"));
        assert!(worker.routing.as_ref().expect("routing").nudged.is_none());
        // A nudge already pending for high folds past the limited model instead
        // of switching onto it.
        fixture
            .team
            .update_worker("routingworker", |worker| {
                if let Some(routing) = worker.routing.as_mut() {
                    routing.nudged = Some("high".into());
                }
            })
            .await;
        let _ = fixture
            .team
            .auto_escalate_worker("routingworker")
            .await
            .expect("auto escalation");
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_ne!(worker.model.as_deref(), Some("test/scripted-difficult"));
        assert_eq!(worker.model.as_deref(), Some("test/scripted-average"));
        fixture.team.shutdown().await;
    })
    .await;
}

/// The worker a usage-limited failure left Failed (shadow mode, so nothing
/// resumed it), with its failed generation.
async fn usage_limited_failed_worker() -> (RoutingFixture, broadcast::Receiver<BoardSignal>, u64) {
    // nudge_fixture's shadow settings and routing answer, on the fake.
    let (fixture, notices) = nudge_fixture_on(
        TestGit::fake(),
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: RoutingMode::Shadow,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        NUDGE_STEP_TEXT,
        routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
        vec![glm_weekly_limit_turn()],
    )
    .await;
    let dispatched = fixture.dispatch(Some("high"), None).await;
    assert!(dispatched.success, "{}", dispatched.output);
    let failed = eventually(|| async {
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        (worker.status == WorkerStatus::Failed).then_some(worker)
    })
    .await;
    let generation = failed.generation;
    (fixture, notices, generation)
}

/// No usage-limit resume reached the worker: no Mnemo message, no notice.
fn assert_no_usage_limit_resume(
    worker: &WorkerRecord,
    notices: &mut broadcast::Receiver<BoardSignal>,
) {
    assert!(
        worker
            .inbox
            .iter()
            .all(|entry| entry.sender != MessageSender::Mnemo),
        "Mnemo never told the worker it moved: {:?}",
        worker.inbox
    );
    while let Ok(signal) = notices.try_recv() {
        if let BoardSignal::Notice { key, text } = signal {
            assert!(!key.starts_with("usage-limit:"), "no resume notice: {text}");
        }
    }
}

#[tokio::test]
async fn auto_resume_yields_to_a_lead_resume_or_stop() {
    crate::mnemo2::test_budget::within_budget("auto_resume_yields_to_a_lead_resume_or_stop", async move {
        let (fixture, mut notices, generation) = usage_limited_failed_worker().await;
        // The lead's stop first: the automatic resume for the failed generation
        // then finds a worker that left that generation's Failed state and leaves
        // it alone. The stale-generation check is the invariant, so ordering the
        // two calls needs no spawned race against a held merge lock.
        fixture
            .team
            .stop_inner("routingworker")
            .await
            .expect("the lead stops the worker");
        fixture
            .team
            .resume_usage_limited("routingworker", generation, "test/scripted-difficult")
            .await;
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Stopped);
        assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
        assert_no_usage_limit_resume(&worker, &mut notices);
        // Failed again at the same generation, the lead's own resume moves the
        // worker to a new generation first; the stale automatic resume then does
        // nothing.
        fixture
            .team
            .update_worker("routingworker", |worker| worker.status = WorkerStatus::Failed)
            .await;
        let led = fixture
            .team
            .resume_on_tier_locked(
                "routingworker",
                Some("routine"),
                Some("test/scripted-average".into()),
                None,
                ChangeSource::Lead,
            )
            .await
            .expect("the lead resumes the worker");
        fixture
            .team
            .resume_usage_limited("routingworker", generation, "test/scripted-difficult")
            .await;
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_ne!(led.generation, generation);
        assert_eq!(worker.generation, led.generation, "no second resume followed");
        assert_no_usage_limit_resume(&worker, &mut notices);
        // Failed once more, now at the lead's generation: the stale automatic
        // resume still carries the old generation, so the generation check alone
        // (not the worker's status) must make it lose.
        fixture
            .team
            .update_worker("routingworker", |worker| worker.status = WorkerStatus::Failed)
            .await;
        fixture
            .team
            .resume_usage_limited("routingworker", generation, "test/scripted-difficult")
            .await;
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Failed, "the stale resume did nothing");
        assert_eq!(worker.generation, led.generation);
        assert_no_usage_limit_resume(&worker, &mut notices);
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn auto_resume_does_nothing_after_shutdown() {
    crate::mnemo2::test_budget::within_budget("auto_resume_does_nothing_after_shutdown", async move {
        let (fixture, mut notices, generation) = usage_limited_failed_worker().await;
        fixture.team.shutdown().await;
        // The detached task acting late finds Mnemo closed.
        fixture
            .team
            .resume_usage_limited("routingworker", generation, "test/scripted-difficult")
            .await;
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Failed);
        assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
        assert_eq!(worker.generation, generation);
        assert_no_usage_limit_resume(&worker, &mut notices);
        // And the resume path itself refuses while closing.
        let refused = fixture
            .team
            .resume("routingworker")
            .await
            .expect_err("no resume after shutdown");
        assert!(refused.contains("closing"), "{refused}");
    })
    .await;
}

// The current-thread runtime is load-bearing: the spawned resume runs only
// while this test awaits, and runs on to its next pending lock each time.
#[tokio::test(flavor = "current_thread")]
async fn resume_refuses_an_idle_live_worker_once_closing() {
    crate::mnemo2::test_budget::within_budget("resume_refuses_an_idle_live_worker_once_closing", async move {
        // A failed worker whose session is still alive and idle: the resume fast
        // path recovers it in place.
        let (fixture, _notices, _generation) = usage_limited_failed_worker().await;
        // The fixture saw Failed in memory, but the pump marks the record before
        // its save lands (that write runs on the blocking pool). Persisting here
        // waits out every earlier save under the save lock and writes the
        // failed record itself, so the ledger on disk reads Failed from now on.
        fixture.team.persist().await.expect("persist the failed worker");
        let persisted_status = || {
            TeamPersistence::new(fixture.state.path())
                .load()
                .expect("load the ledger")
                .expect("a saved ledger")
                .workers
                .into_iter()
                .find(|worker| worker.id == "routingworker")
                .map(|worker| (worker.status, worker.error.is_some()))
                .expect("the saved worker")
        };
        let before = persisted_status();
        assert_eq!(before, (WorkerStatus::Failed, true));
        // Shutdown marks the runtime closed while the resume is past its entry
        // check and waits on the live map.
        let live = fixture.team.live.lock().await;
        assert!(live.contains_key("routingworker"), "the session is still live");
        assert!(
            fixture.team.merge_lock.try_lock().is_ok(),
            "nothing else holds the merge lock"
        );
        let resume = tokio::spawn({
            let team = fixture.team.clone();
            async move { team.resume("routingworker").await }
        });
        // Wait until the resume holds the merge lock: its first step.
        while fixture.team.merge_lock.try_lock().is_ok() {
            assert!(!resume.is_finished(), "the resume ended before its entry check");
            tokio::task::yield_now().await;
        }
        // Between the merge lock and the live map the resume awaits only the
        // records lock (reading the worker). That lock is fair: once this test
        // gets it, the resume has read the record, passed the closed check while
        // Mnemo was still open, and parked on the live map this test holds.
        drop(fixture.team.records.lock().await);
        assert!(!resume.is_finished(), "the resume waits on the live map");
        fixture.team.persistence.closed.store(true, Ordering::SeqCst);
        drop(live);
        let refused = resume
            .await
            .expect("the resume task")
            .expect_err("no resume once closing");
        assert_eq!(refused, "Mnemo2 is closing; the worker cannot be resumed now");
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Failed);
        assert_eq!(persisted_status(), before);
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn naming_an_unavailable_model_says_why() {
    crate::mnemo2::test_budget::within_budget("naming_an_unavailable_model_says_why", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            None,
            false,
        )
        .await;
        fixture
            .team
            .usage_limits
            .mark_model_unavailable("test/scripted-difficult", unix_ms() + 600_000);
        let until = fixture
            .team
            .usage_limits
            .until("test/scripted-difficult", unix_ms())
            .expect("marked");
        let expected = format!(
            "'test/scripted-difficult' is unavailable until {} after a usage limit; choose another model or dispatch by tier.",
            local_hh_mm_for_test(until)
        );
        assert_eq!(
            fixture
                .team
                .lead_model_choice(None, Some("test/scripted-difficult".into())),
            Err(expected.clone())
        );
        assert_eq!(
            fixture
                .team
                .lead_model_choice(Some("high"), Some("test/scripted-difficult".into())),
            Err(expected.clone())
        );
        assert_eq!(
            fixture
                .team
                .validate_model(&Some("test/scripted-difficult".into()), &None),
            Err(expected.clone())
        );
        let dispatched = fixture.dispatch(None, Some("test/scripted-difficult")).await;
        assert!(!dispatched.success);
        assert!(dispatched.output.contains(&expected), "{}", dispatched.output);
        // Another model is still refused for what it is.
        let unknown = fixture
            .team
            .validate_model(&Some("test/not-configured".into()), &None)
            .expect_err("an unknown model");
        assert!(unknown.contains("is not a configured model"), "{unknown}");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn worker_host_tools_offer_plan_read() {
    crate::mnemo2::test_budget::within_budget("worker_host_tools_offer_plan_read", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let tools = team.worker_host_tools();
        let plan_read = tools
            .iter()
            .find(|tool| tool.name == "plan_read")
            .expect("plan_read is offered");
        assert!(matches!(plan_read.safety, SafetyLevel::AutoRun));
        assert_eq!(plan_read.timeout_ms, Some(10_000));
        assert_eq!(
            plan_read.parameters["properties"]["capability"]["type"],
            "string"
        );
        assert!(plan_read.parameters.get("required").is_none());
        team.shutdown().await;
    })
    .await;
}

/// A tagged notice describes one turn of one worker: a notice whose worker
/// moved on, or no longer exists, is dropped at delivery. An untagged
/// notice (a report, a plan change) always stays.
#[tokio::test]
async fn current_notices_drop_a_moved_on_worker() {
    crate::mnemo2::test_budget::within_budget("current_notices_drop_a_moved_on_worker", async move {
        let git = TestGit::fake();
        use crate::mnemo2::notice_tag::{NoticeState, TurnTag};
        use crate::mnemo2::runtime::TEAM_NOTICE_PREFIX;

        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut completed = worker(root.path(), "00000001000000000001");
        completed.status = WorkerStatus::Completed;
        completed.turns = 2;
        let mut working = worker(root.path(), "00000001000000000002");
        working.status = WorkerStatus::Working;
        let team = open_test_team(
            &git,
            root.path(),
            state.path(),
            vec![completed.clone(), working.clone()],
        )
        .await;

        let tagged = |worker: &WorkerRecord, state| {
            format!(
                "{TEAM_NOTICE_PREFIX} worker_id={}{}\nthe detail",
                worker.id,
                TurnTag::of(worker, 1, state).suffix()
            )
        };
        let current_finished = tagged(&completed, NoticeState::Finished);
        let stale_finished = tagged(&working, NoticeState::Finished);
        let unknown = tagged(
            &worker(root.path(), "00000001000000000009"),
            NoticeState::Finished,
        );
        let untagged = format!("{TEAM_NOTICE_PREFIX}\nplan changed");
        let plain = "worker alpha finished its turn".to_string();

        let kept = team
            .current_notices(vec![
                current_finished.clone(),
                stale_finished,
                unknown,
                untagged.clone(),
                plain.clone(),
            ])
            .await;
        assert_eq!(kept, vec![current_finished, untagged, plain]);
        team.shutdown().await;
    })
    .await;
}

/// A stale notice drained from the queue must not end the wait: the lead
/// keeps waiting for a notice that still describes its worker.
#[tokio::test]
async fn waiting_skips_stale_notices() {
    crate::mnemo2::test_budget::within_budget("waiting_skips_stale_notices", async move {
        let git = TestGit::fake();
        use crate::mnemo2::notice_tag::{NoticeState, TurnTag};
        use crate::mnemo2::runtime::TEAM_NOTICE_PREFIX;

        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let mut working = worker(root.path(), "00000001000000000002");
        working.status = WorkerStatus::Working;
        let team = open_test_team(&git, root.path(), state.path(), vec![working.clone()]).await;
        assert!(team.attach_external_lead(), "the external lead attaches");
        let stale = format!(
            "{TEAM_NOTICE_PREFIX} worker_id={}{}\nstale detail",
            working.id,
            TurnTag::of(&working, 1, NoticeState::Finished).suffix()
        );
        assert!(team.push_external_notice(stale), "the notice is queued");

        let outcome = team.wait_external(std::time::Duration::from_millis(150)).await;
        assert_eq!(outcome.status, ExternalWaitStatus::Timeout, "{outcome:?}");
        assert!(outcome.notices.is_empty(), "{:?}", outcome.notices);
        team.shutdown().await;
    })
    .await;
}


#[tokio::test]
async fn plan_read_returns_the_current_plan() {
    crate::mnemo2::test_budget::within_budget("plan_read_returns_the_current_plan", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        init_git(&git, root.path());
        let plans_dir = root.path().join(".coding/plans");
        let board = PlanBoard::new(&plans_dir, root.path().join(".coding/reviews"));
        let plan = board
            .create(mnemo::app::plan_board::PlanDraft {
                title: "Plan reading".into(),
                goal: "Let a worker re-read its plan".into(),
                context: "A worker re-reads src-tauri/src/mnemo2/team.rs after dispatch and verifies with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team.".into(),
                steps: vec![
                    "Implement plan_read in src-tauri/src/mnemo2/team.rs and verify with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team".into(),
                    "Handle notices in src-tauri/src/mnemo2/team.rs and verify with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team".into(),
                ],
                ..Default::default()
            })
            .expect("create plan");
        board
            .update(
                &plan.id,
                mnemo::app::plan_board::PlanEdit {
                    decision: Some("Use the shared capability reader".into()),
                    ..Default::default()
                },
            )
            .expect("record the decision");
        let board = Arc::new(board);
        let messages = Arc::new(Mutex::new(Vec::new()));
        let stamp = Some((plan.id.clone(), 1usize));
        let result = worker_host_tool_result(
            &messages,
            "planreader",
            "plan_read",
            &json!({}),
            Some(&board),
            stamp.as_ref(),
            None,
        )
        .await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("Use the shared capability reader"),
            "{}",
            result.output
        );
        assert!(
            result.output.contains("Re-read this plan at any time"),
            "{}",
            result.output
        );
        assert!(result.output.contains("## Your step (2)"), "{}", result.output);

        let no_plan = worker_host_tool_result(
            &messages,
            "planreader",
            "plan_read",
            &json!({}),
            Some(&board),
            None,
            None,
        )
        .await;
        assert!(!no_plan.success);
        assert!(no_plan.output.contains("no plan"), "{}", no_plan.output);
    })
    .await;
}

#[tokio::test]
async fn plan_read_reads_a_capability_spec() {
    crate::mnemo2::test_budget::within_budget("plan_read_reads_a_capability_spec", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        init_git(&git, root.path());
        let spec_dir = root
            .path()
            .join(".coding/openspec/specs/tier-ladder");
        std::fs::create_dir_all(&spec_dir).expect("spec dir");
        std::fs::write(spec_dir.join("spec.md"), "# Tier ladder\n").expect("spec file");
        let board = Arc::new(PlanBoard::new(
            root.path().join(".coding/plans"),
            root.path().join(".coding/reviews"),
        ));
        let messages = Arc::new(Mutex::new(Vec::new()));
        let current = worker_host_tool_result(
            &messages,
            "planreader",
            "plan_read",
            &json!({"capability": "tier-ladder"}),
            Some(&board),
            None,
            None,
        )
        .await;
        assert!(current.success, "{}", current.output);
        assert_eq!(current.output, "# Tier ladder\n");

        // An unknown name is an error naming the real capabilities, never a
        // success that reads as "nothing to see".
        let missing = worker_host_tool_result(
            &messages,
            "planreader",
            "plan_read",
            &json!({"capability": "not-a-capability"}),
            Some(&board),
            None,
            None,
        )
        .await;
        assert!(!missing.success, "{}", missing.output);
        assert_eq!(
            missing.output,
            "There is no OpenSpec capability named 'not-a-capability'. Known capabilities: tier-ladder. To re-read your plan, call plan_read with no arguments."
        );

        let invalid = worker_host_tool_result(
            &messages,
            "planreader",
            "plan_read",
            &json!({"capability": "../x"}),
            Some(&board),
            None,
            None,
        )
        .await;
        assert!(!invalid.success);
        assert!(invalid.output.contains("invalid capability"), "{}", invalid.output);
    })
    .await;
}

/// Regression: an unknown capability name must fail with the list of real
/// capabilities and directions to call plan_read without a capability.
/// Bug root cause: PlanBoard::capability_spec returns success("No current
/// spec for '<x>' yet.") even when '<x>' is not a known capability, so
/// workers loop indefinitely on invented names (2026-11-16, oneRun01).
#[tokio::test]
async fn plan_read_with_an_unknown_capability_names_the_real_ones() {
    crate::mnemo2::test_budget::within_budget("plan_read_with_an_unknown_capability_names_the_real_ones", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        init_git(&git, root.path());

        // Create a known capability so we have real names to list.
        std::fs::create_dir_all(root.path().join(".coding/openspec/specs/tier-ladder"))
            .expect("create tier-ladder dir");
        std::fs::write(
            root.path().join(".coding/openspec/specs/tier-ladder/spec.md"),
            "# Tier ladder\n",
        )
        .expect("spec file");

        let board = PlanBoard::new(
            root.path().join(".coding/plans"),
            root.path().join(".coding/reviews"),
        );
        let board = Arc::new(board);
        let messages = Arc::new(Mutex::new(Vec::new()));

        // Calling with an unknown capability MUST return failure, listing the
        // real capabilities and telling the worker to call plan_read without args.
        let unknown = worker_host_tool_result(
            &messages,
            "planreader",
            "plan_read",
            &json!({"capability": "worker-checks-current-plan"}),
            Some(&board),
            None,
            None,
        )
        .await;

        // THIS FAILS ON TODAY'S CODE: it returns success == true with
        // "No current spec for 'worker-checks-current-plan' yet."
        assert!(
            !unknown.success,
            "expected failure for unknown capability, got success: {}",
            unknown.output
        );
        assert!(
            unknown.output.contains("Known capabilities: tier-ladder"),
            "expected 'Known capabilities: tier-ladder', got: {}",
            unknown.output
        );
        assert!(
            unknown.output.contains("call plan_read with no arguments"),
            "expected direction to call plan_read without args, got: {}",
            unknown.output
        );
    })
    .await;
}

/// A real capability folder whose spec.md does not exist yet stays a success
/// answer, and it too points the worker back at its plan.
#[tokio::test]
async fn plan_read_known_capability_without_a_spec_points_back_at_the_plan() {
    crate::mnemo2::test_budget::within_budget("plan_read_known_capability_without_a_spec_points_back_at_the_plan", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        init_git(&git, root.path());
        std::fs::create_dir_all(root.path().join(".coding/openspec/specs/empty-capability"))
            .expect("capability dir");
        let board = Arc::new(PlanBoard::new(
            root.path().join(".coding/plans"),
            root.path().join(".coding/reviews"),
        ));
        let messages = Arc::new(Mutex::new(Vec::new()));
        let current = worker_host_tool_result(
            &messages,
            "planreader",
            "plan_read",
            &json!({"capability": "empty-capability"}),
            Some(&board),
            None,
            None,
        )
        .await;
        assert!(current.success, "{}", current.output);
        assert_eq!(
            current.output,
            "No current spec for 'empty-capability' yet. To re-read your plan, call plan_read with no arguments."
        );

        // No capability folders at all: the error says "none" rather than an
        // empty list.
        let bare_root = tempfile::tempdir().expect("bare workspace");
        init_git(&git, bare_root.path());
        let bare_board = Arc::new(PlanBoard::new(
            bare_root.path().join(".coding/plans"),
            bare_root.path().join(".coding/reviews"),
        ));
        let none = worker_host_tool_result(
            &messages,
            "planreader",
            "plan_read",
            &json!({"capability": "invented"}),
            Some(&bare_board),
            None,
            None,
        )
        .await;
        assert!(!none.success, "{}", none.output);
        assert_eq!(
            none.output,
            "There is no OpenSpec capability named 'invented'. Known capabilities: none. To re-read your plan, call plan_read with no arguments."
        );
    })
    .await;
}

#[tokio::test]
async fn plan_edit_notifies_only_working_workers() {
    crate::mnemo2::test_budget::within_budget("plan_edit_notifies_only_working_workers", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let board = PlanBoard::new(
            root.path().join(".coding/plans"),
            root.path().join(".coding/reviews"),
        );
        let plan = board
            .create(mnemo::app::plan_board::PlanDraft {
                title: "Plan change notices".into(),
                goal: "Tell only the workers still working".into(),
                context: "One worker is editing src-tauri/src/mnemo2/team.rs while another waits for review; the working one verifies with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team.".into(),
                steps: vec![
                    "Send notices in src-tauri/src/mnemo2/team.rs and verify with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team".into(),
                    "Review the notice in src-tauri/src/mnemo2/team.rs and verify with cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team".into(),
                ],
                ..Default::default()
            })
            .expect("create plan");
        let working_id = "00000001000000000001";
        let completed_id = "00000002000000000002";
        let mut working = worker(root.path(), working_id);
        working.status = WorkerStatus::Working;
        working.plan_id = Some(plan.id.clone());
        working.plan_step = Some(0);
        let mut completed = worker(root.path(), completed_id);
        completed.status = WorkerStatus::Completed;
        completed.plan_id = Some(plan.id.clone());
        completed.plan_step = Some(1);
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            working.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision the working worker");
        let team = open_test_team(&git, root.path(), state.path(), vec![working.clone(), completed.clone()]).await;
        team.update_worker(working_id, |record| {
            record.status = WorkerStatus::Working;
        })
        .await;
        team.update_worker(completed_id, |record| {
            record.status = WorkerStatus::Completed;
        })
        .await;
        spawn_live_worker(&team, &working).await;
        let team = Arc::new(team);
        let board = Arc::new(board);
        team.attach_board(board.clone());
        board
            .update(
                &plan.id,
                mnemo::app::plan_board::PlanEdit {
                    decision: Some("A decision recorded after dispatch".into()),
                    ..Default::default()
                },
            )
            .expect("record the decision");
        let expected = format!(
            "Plan {} changed: new decision. Call plan_read to re-read it before you continue.",
            plan.id
        );
        let notice = eventually(|| async {
            let worker = team.worker(working_id).await.expect("working worker");
            worker.inbox.first().cloned()
        })
        .await;
        assert_eq!(notice.text, expected);
        assert_eq!(notice.sender, MessageSender::Mnemo);
        assert_eq!(
            team.worker(completed_id)
                .await
                .expect("completed worker")
                .inbox,
            Vec::new()
        );

        board
            .update(
                &plan.id,
                mnemo::app::plan_board::PlanEdit {
                    progress_note: Some("Only a progress note".into()),
                    ..Default::default()
                },
            )
            .expect("record the progress note");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            team.worker(working_id).await.expect("working worker").inbox.len(),
            1
        );
        team.shutdown().await;
    })
    .await;
}

/// A refresh reads the worker tip outside the ledger lock, so the lead can
/// commit and review inside that window: the review then postdates the
/// probe and covers the current tip. Clearing it made the merge fail with
/// "the current worker tip has not been reviewed" (plan 0d8a1112, macOS CI
/// run 42071163294).
#[test]
fn a_refresh_that_read_the_tip_before_the_review_keeps_that_review() {
    crate::mnemo2::test_budget::within_budget_sync("a_refresh_that_read_the_tip_before_the_review_keeps_that_review", move || {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        init_git(&git, root.path());
        let mut worker = reviewed_worker(root.path(), "00000001000000000001");
        {
            let review = worker.review.as_mut().expect("review");
            review.tip = "reviewed-tip".to_string();
            review.reviewed_at_ms = 200;
        }
        worker.checks[0].tip = "reviewed-tip".to_string();

        // The probe ran at 100 ms, the lead's commit and review landed at 200.
        clear_review_for_a_newer_tip(&mut worker, Some("older-tip"), 100);
        assert!(
            worker.review.is_some(),
            "a review recorded after the tip probe is not stale"
        );
        assert_eq!(worker.checks.len(), 1, "its check survives with it");

        // A probe that ran after the review, but on the reviewed commit.
        clear_review_for_a_newer_tip(&mut worker, Some("reviewed-tip"), 300);
        assert!(worker.review.is_some(), "the reviewed tip is never stale");

        // A probe that ran after the review and saw a newer commit is a real
        // verdict: the review no longer covers the worker's tip.
        clear_review_for_a_newer_tip(&mut worker, Some("newer-tip"), 300);
        assert!(worker.review.is_none(), "an older review is cleared");
        assert!(worker.checks.is_empty(), "and so are its checks");
    });
}

/// `session_search` is offered to the lead only and answers from the real
/// per-worker transcript files under the state directory.
#[tokio::test]
async fn session_search_is_a_lead_tool_and_answers() {
    crate::mnemo2::test_budget::within_budget("session_search_is_a_lead_tool_and_answers", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;

        assert!(
            team.lead_host_tools()
                .iter()
                .any(|tool| tool.name == "session_search"),
            "the lead is offered session_search"
        );
        assert!(
            !team
                .worker_host_tools()
                .iter()
                .any(|tool| tool.name == "session_search"),
            "the base worker tool set does not offer session_search"
        );
        // The rollout is the routine tier only (plan 5d3e19ac).
        assert!(
            team.worker_host_tools_for_tier(Some("routine"))
                .iter()
                .any(|tool| tool.name == "session_search"),
            "a routine worker is offered session_search"
        );
        for tier in [Some("high"), Some("trivial"), None] {
            assert!(
                !team
                    .worker_host_tools_for_tier(tier)
                    .iter()
                    .any(|tool| tool.name == "session_search"),
                "tier {tier:?} is not offered session_search"
            );
        }
        // An audit never gets a searching tier, whatever its record says.
        assert_eq!(worker_tool_tier("audit", Some("routine")), None);
        assert!(
            !team
                .worker_host_tools_for_tier(worker_tool_tier("audit", Some("routine")))
                .iter()
                .any(|tool| tool.name == "session_search"),
            "an audit worker is not offered session_search"
        );

        std::fs::create_dir_all(state.path().join("transcripts")).expect("transcripts dir");
        std::fs::write(
            state.path().join("transcripts").join("agent-abc.json"),
            json!({
                "messages": [
                    {"role": "system", "content": "You are a coding agent."},
                    {"role": "user", "content": "the flux capacitor test flaked twice"}
                ]
            })
            .to_string(),
        )
        .expect("write the transcript");

        let found = team
            .handle_lead_host_tool("session_search", json!({"query": "flux capacitor"}))
            .await;
        assert!(found.success, "{}", found.output);
        assert!(found.output.starts_with("1 matches"), "{}", found.output);
        assert!(found.output.contains("agent-abc #1 user:"), "{}", found.output);
        assert!(found.output.contains("flaked"), "{}", found.output);

        let one = team
            .handle_lead_host_tool("session_search", json!({"worker": "agent-abc", "seq": 1}))
            .await;
        assert!(one.success, "{}", one.output);
        assert!(one.output.starts_with("agent-abc #1 user"), "{}", one.output);
        assert!(one.output.contains("flaked"), "{}", one.output);

        team.shutdown().await;
    })
    .await;
}

/// A routine worker answers `session_search` from the state directory it is
/// handed, over the same real transcript files the lead searches
/// (plan 5d3e19ac).
#[tokio::test]
async fn a_routine_worker_searches_past_sessions() {
    crate::mnemo2::test_budget::within_budget("a_routine_worker_searches_past_sessions", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;

        std::fs::create_dir_all(state.path().join("transcripts")).expect("transcripts dir");
        std::fs::write(
            state.path().join("transcripts").join("agent-abc.json"),
            json!({
                "messages": [
                    {"role": "system", "content": "You are a coding agent."},
                    {"role": "user", "content": "the flux capacitor test flaked twice"},
                    {"role": "assistant", "content": "I reran it with --test-threads=1"}
                ]
            })
            .to_string(),
        )
        .expect("write the transcript");

        let messages = Arc::new(Mutex::new(Vec::new()));
        let found = worker_host_tool_result(
            &messages,
            "searcher01",
            "session_search",
            &json!({"query": "flux capacitor"}),
            None,
            None,
            Some(state.path()),
        )
        .await;
        assert!(found.success, "{}", found.output);
        assert!(found.output.starts_with("1 matches"), "{}", found.output);
        assert!(found.output.contains("agent-abc #1 user:"), "{}", found.output);
        assert!(found.output.contains("flaked"), "{}", found.output);

        team.shutdown().await;
    })
    .await;
}

/// A worker's hit count stops at ten even when it asks for thirty
/// (plan 5d3e19ac).
#[tokio::test]
async fn a_worker_search_limit_is_capped_at_ten() {
    crate::mnemo2::test_budget::within_budget("a_worker_search_limit_is_capped_at_ten", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;

        let mut messages = vec![json!({"role": "system", "content": "You are a coding agent."})];
        for number in 0..12 {
            messages.push(json!({
                "role": "user",
                "content": format!("the flaky test failed again ({number})")
            }));
        }
        std::fs::create_dir_all(state.path().join("transcripts")).expect("transcripts dir");
        std::fs::write(
            state.path().join("transcripts").join("agent-abc.json"),
            json!({"messages": messages}).to_string(),
        )
        .expect("write the transcript");

        let messages = Arc::new(Mutex::new(Vec::new()));
        let found = worker_host_tool_result(
            &messages,
            "searcher02",
            "session_search",
            &json!({"query": "flaky test", "limit": 30}),
            None,
            None,
            Some(state.path()),
        )
        .await;
        assert!(found.success, "{}", found.output);
        assert!(found.output.starts_with("10 matches"), "{}", found.output);

        team.shutdown().await;
    })
    .await;
}

/// Every worker `session_search` call is counted on its saved record, so the
/// lead can measure the tool with `history_query` (plan 5d3e19ac).
#[tokio::test]
async fn worker_session_searches_are_counted() {
    crate::mnemo2::test_budget::within_budget("worker_session_searches_are_counted", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let record = worker(root.path(), "counter001");
        let team = open_test_team(&git, root.path(), state.path(), vec![record.clone()]).await;

        count_session_search(&team.records, &record.id, record.generation).await;
        count_session_search(&team.records, &record.id, record.generation).await;
        assert_eq!(
            team.worker(&record.id).await.expect("worker").session_searches,
            2
        );

        save_workers_now(&team.records, &team.usage, &team.save_lock, &team.persistence, None)
            .await
            .expect("save the ledger");
        let ledger: Value = serde_json::from_str(
            &std::fs::read_to_string(state.path().join(TEAM_STATE_FILE)).expect("team.json"),
        )
        .expect("read the ledger");
        assert_eq!(ledger["workers"][0]["session_searches"], 2);

        team.shutdown().await;
    })
    .await;
}

/// A ledger written before the counter existed loads with 0, and a worker that
/// never searched keeps the old shape when saved (plan 5d3e19ac).
#[test]
fn an_old_worker_record_loads_with_no_searches() {
    crate::mnemo2::test_budget::within_budget_sync("an_old_worker_record_loads_with_no_searches", move || {
        let root = tempfile::tempdir().expect("workspace");
        let record = worker(root.path(), "oldledger1");
        let value = serde_json::to_value(&record).expect("serialize");
        assert!(
            value.get("session_searches").is_none(),
            "a zero count is omitted: {value}"
        );
        let loaded: WorkerRecord = serde_json::from_value(value).expect("deserialize");
        assert_eq!(loaded.session_searches, 0);
    });
}

/// An open high finding on the file the test worker checkout seeds, so a
/// `review_fix` can edit exactly the finding's source file.
fn readme_finding(id: &str) -> Finding {
    Finding {
        file: "README.md".to_string(),
        line: 1,
        ..open_finding(id)
    }
}

/// A review fixture whose worker checkout holds `content` as a committed,
/// clean `README.md`, with the review of that tip already recorded — the
/// state `review_fix` needs before it may edit.
async fn review_fix_fixture(id: &str, content: &str) -> ReviewFixture {
    let fixture = review_fixture(RoutingMode::Off, id).await;
    fixture
        .git
        .commit_files(&fixture.record.worktree, "seed README", &[("README.md", content)]);
    fixture
        .team
        .review(
            &fixture.record.id,
            "first pass".into(),
            vec![readme_finding("finding1")],
            evidence(),
        )
        .await
        .expect("review of the seeded tip");
    fixture
}

/// A lead `review_fix` round is the lead's own edit, not a failed worker
/// round: with no worker turn between the two reviews, a finding that is
/// still open must not escalate, and Auto mode must leave the worker's tier
/// and model alone (bug report 2026-11-15 on worker lightDocs01).
#[tokio::test]
async fn lead_review_fix_rounds_do_not_escalate() {
    crate::mnemo2::test_budget::within_budget("lead_review_fix_rounds_do_not_escalate", async move {
        let fixture = repeated_finding_fixture(RoutingMode::Auto, "reviewfix001").await;
        let team = &fixture.team;
        let first = team
            .review(
                &fixture.record.id,
                "first pass".into(),
                vec![readme_finding("finding1"), open_finding("finding2")],
                evidence(),
            )
            .await
            .expect("first review");
        assert_eq!(first.review_rounds, 1, "{first:?}");
        let fixed = team
            .review_fix(&fixture.record.id, "finding1", "README.md", "seed", "fixed")
            .await
            .expect("the lead fixes the wording finding itself");
        assert_eq!(fixed.fix_rounds, 1, "{fixed:?}");
        assert_eq!(fixed.turns, 0, "review_fix never runs a worker turn");
        let second = team
            .review(
                &fixture.record.id,
                "second pass".into(),
                vec![open_finding("finding2")],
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
            "a lead-only review round never nudges: {second:?}"
        );
        assert_eq!(second.tier.as_deref(), Some("routine"), "{second:?}");
        assert_eq!(
            second.model.as_deref(),
            Some("test/scripted-simple"),
            "{second:?}"
        );
        assert!(
            !fixture
                .rows()
                .iter()
                .any(|row| matches!(row, DispatchRoutingRow::Nudge { .. })),
            "no nudge row: {:?}",
            fixture.rows()
        );
        assert!(
            !fixture
                .rows()
                .iter()
                .any(|row| matches!(row, DispatchRoutingRow::LeadReroute { .. })),
            "no auto switch: {:?}",
            fixture.rows()
        );
        team.shutdown().await;
    })
    .await;
}

/// Regression (plan f89fd63d step 1): `review_fix` matched `old_string`
/// byte-exactly, so an LF old_string missed in a CRLF file. It now matches
/// through the worker edit tool's matcher and writes the replacement in the
/// file's own ending style.
#[tokio::test]
async fn review_fix_matches_lf_old_string_in_crlf_file() {
    crate::mnemo2::test_budget::within_budget("review_fix_matches_lf_old_string_in_crlf_file", async move {
        let fixture = review_fix_fixture("crlffix00001", "a\r\nb\r\nc\r\n").await;
        let fixed = fixture
            .team
            .review_fix(&fixture.record.id, "finding1", "README.md", "a\nb", "x\ny")
            .await
            .expect("an LF old_string matches the CRLF file");
        assert_eq!(fixed.fix_rounds, 1, "{fixed:?}");
        assert_eq!(
            std::fs::read_to_string(fixture.record.worktree.join("README.md")).expect("README"),
            "x\r\ny\r\nc\r\n"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// The replacement is re-emitted in the file's own endings: lines the
/// new_string adds stay CRLF in a CRLF file.
#[tokio::test]
async fn review_fix_keeps_crlf_endings_in_new_lines() {
    crate::mnemo2::test_budget::within_budget("review_fix_keeps_crlf_endings_in_new_lines", async move {
        let fixture = review_fix_fixture("crlfkeep0001", "a\r\nb\r\nc\r\n").await;
        fixture
            .team
            .review_fix(
                &fixture.record.id,
                "finding1",
                "README.md",
                "a\nb",
                "x\ny\nz",
            )
            .await
            .expect("the CRLF file takes the LF replacement");
        let text = std::fs::read_to_string(fixture.record.worktree.join("README.md")).expect("README");
        assert_eq!(text, "x\r\ny\r\nz\r\nc\r\n");
        assert!(
            text.match_indices('\n')
                .all(|(i, _)| i > 0 && text.as_bytes()[i - 1] == b'\r'),
            "no bare LF may survive: {text:?}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// An ambiguous anchor is still refused, with the historical message and no
/// write.
#[tokio::test]
async fn review_fix_still_refuses_ambiguous_old_string() {
    crate::mnemo2::test_budget::within_budget("review_fix_still_refuses_ambiguous_old_string", async move {
        let fixture = review_fix_fixture("crlfambig001", "a\r\nb\r\na\r\nb\r\nc\r\n").await;
        let err = fixture
            .team
            .review_fix(&fixture.record.id, "finding1", "README.md", "a\nb", "x")
            .await
            .expect_err("two occurrences must be refused");
        assert_eq!(err, "review_fix old_string must occur exactly once");
        assert_eq!(
            std::fs::read_to_string(fixture.record.worktree.join("README.md")).expect("README"),
            "a\r\nb\r\na\r\nb\r\nc\r\n"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// An LF file keeps its historical behaviour: the LF replacement lands
/// verbatim and the fix round is recorded.
#[tokio::test]
async fn review_fix_lf_file_unchanged_behavior() {
    crate::mnemo2::test_budget::within_budget("review_fix_lf_file_unchanged_behavior", async move {
        let fixture = review_fix_fixture("crlflf000001", "a\nb\nc\n").await;
        let fixed = fixture
            .team
            .review_fix(&fixture.record.id, "finding1", "README.md", "a\nb", "x\ny")
            .await
            .expect("the LF file edits as before");
        assert_eq!(fixed.fix_rounds, 1, "{fixed:?}");
        assert_eq!(
            std::fs::read_to_string(fixture.record.worktree.join("README.md")).expect("README"),
            "x\ny\nc\n"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// A miss keeps the historical message and appends the matcher's near-miss
/// detail — without the worker-facing fresh-read nudge, which steers a worker
/// turn, not the lead.
#[tokio::test]
async fn review_fix_reports_near_miss_without_the_read_nudge() {
    crate::mnemo2::test_budget::within_budget("review_fix_reports_near_miss_without_the_read_nudge", async move {
        let fixture =
            review_fix_fixture("crlfmiss0001", "alpha\r\nbeta\r\ngamma\r\ndelta\r\n").await;
        let err = fixture
            .team
            .review_fix(
                &fixture.record.id,
                "finding1",
                "README.md",
                "alpha\nbeta\ngamma\ndelto",
                "x",
            )
            .await
            .expect_err("an absent anchor must be refused");
        assert!(
            err.starts_with("review_fix old_string must occur exactly once — near-miss"),
            "{err}"
        );
        assert!(!err.contains("Re-read the file"), "{err}");
        assert_eq!(
            std::fs::read_to_string(fixture.record.worktree.join("README.md")).expect("README"),
            "alpha\r\nbeta\r\ngamma\r\ndelta\r\n"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// The repeated-finding escalation still fires when the worker really did
/// take a turn between the two reviews and left the high finding open.
#[tokio::test]
async fn finding_open_after_a_worker_turn_still_escalates() {
    crate::mnemo2::test_budget::within_budget("finding_open_after_a_worker_turn_still_escalates", async move {
        let fixture = repeated_finding_fixture(RoutingMode::Shadow, "reviewturn01").await;
        let team = &fixture.team;
        team.review(
            &fixture.record.id,
            "first pass".into(),
            vec![open_finding("finding1")],
            evidence(),
        )
        .await
        .expect("first review");
        // A finished worker turn, exactly as the pump records one.
        team.update_worker(&fixture.record.id, |worker| worker.turns += 1)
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
        assert_eq!(second.turns, 1, "{second:?}");
        assert_eq!(
            second
                .routing
                .as_ref()
                .and_then(|routing| routing.nudged.as_deref()),
            Some("high"),
            "{second:?}"
        );
        assert!(
            fixture.rows().iter().any(|row| matches!(
                row,
                DispatchRoutingRow::Nudge { reason, to_tier, .. }
                    if reason == "review" && to_tier == "high"
            )),
            "a review nudge row: {:?}",
            fixture.rows()
        );
        team.shutdown().await;
    })
    .await;
}

