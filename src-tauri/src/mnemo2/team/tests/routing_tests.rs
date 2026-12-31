//! Routing modes, the kNN hint, outcome rows, learnings, the tier ladder, the schema and IPC dispatch routing.
use super::*;
/// Review R1: a routing-settings save must reach a team that is already
/// open. The Tiers page's Save and the eval's Apply share
/// `apply_routing_settings`, which writes the table and then reloads the
/// live team — no restart, no unrelated model-settings save.
#[tokio::test]
async fn saved_routing_mode_reaches_the_open_team() {
    crate::mnemo2::test_budget::within_budget("saved_routing_mode_reaches_the_open_team", async move {
        let git = TestGit::fake();
        use crate::mnemo2::dispatch_routing::{load_routing_settings, RoutingMode, RoutingSettings};

        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let config = tempfile::tempdir().expect("config");
        let team =
            open_test_team_with_config(&git, root.path(), state.path(), Vec::new(), config.path()).await;
        assert_eq!(
            team.routing_mode(),
            RoutingMode::Off,
            "no [routing] table yet: off"
        );

        let shadow = RoutingSettings { mode: RoutingMode::Shadow, ..RoutingSettings::default() };
        crate::mnemo2::routing_settings::apply_routing_settings(config.path(), &shadow, Some(&team))
            .expect("save through the command's core");

        assert_eq!(
            team.routing_mode(),
            RoutingMode::Shadow,
            "the open team reloads the saved mode without a restart"
        );
        assert_eq!(
            load_routing_settings(config.path()).mode,
            RoutingMode::Shadow,
            "and the table is on disk for the next open"
        );
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn off_mode_still_logs_route_and_outcome() {
    crate::mnemo2::test_budget::within_budget("off_mode_still_logs_route_and_outcome", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
            true,
        )
        .await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        // Off mode hides the hint line, never the record or the rows.
        assert!(!result.output.contains("Routing hint"), "{}", result.output);
        assert!(!result.output.contains("Laya"), "{}", result.output);
        let routing = routing_of(&fixture.team, "routingworker").await;
        assert_eq!(routing.routed_by, "lead_override");
        assert_eq!(routing.lead_tier.as_deref(), Some("routine"));
        assert_eq!(routing.ran_tier.as_deref(), Some("routine"));
        assert_eq!(routing.hint_tier.as_deref(), Some("high"));
        let rows = eventually(|| async {
            let rows = fixture.rows();
            (rows.len() == 2).then_some(rows)
        })
        .await;
        assert!(matches!(
            &rows[0],
            crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
                skip: None,
                cleared: true,
                text,
                ..
            } if !text.is_empty()
        ));
        assert!(matches!(
            &rows[1],
            crate::mnemo2::dispatch_routing::DispatchRoutingRow::LeadOverride { .. }
        ));
        fixture.team.stop("routingworker").await.expect("stop");
        eventually(|| async {
            let rows = fixture.rows();
            rows.iter()
                .any(|row| {
                    matches!(
                        row,
                        crate::mnemo2::dispatch_routing::DispatchRoutingRow::Outcome { worker_id, .. }
                            if worker_id == "routingworker"
                    )
                })
                .then_some(())
        })
        .await;
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn shadow_logs_the_hint_and_runs_the_lead_tier() {
    crate::mnemo2::test_budget::within_budget("shadow_logs_the_hint_and_runs_the_lead_tier", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        // The hint agrees with the lead's tier: no routing line at all.
        assert!(!result.output.contains("Routing hint"), "{}", result.output);
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("routine"));
        let routing = routing_of(&fixture.team, "routingworker").await;
        assert_eq!(routing.hint_tier.as_deref(), Some("routine"));
        assert_eq!(routing.lead_tier.as_deref(), Some("routine"));
        assert_eq!(routing.routed_by, "lead");
        assert_eq!(routing.confidence, Some(1.0));
        assert!(routing.cleared);
        let rows = fixture.rows();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(matches!(
            &rows[0],
            crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
                tier: Some(tier),
                ran_tier: Some(ran),
                ..
            } if tier == "routine" && ran == "routine"
        ));
        let status = team_status_answer(&fixture.team, json!({"include": ["routing"]})).await;
        assert_eq!(status["result"][0]["routing"]["hint_tier"], "routine");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn explicit_tier_never_overridden_by_knn() {
    crate::mnemo2::test_budget::within_budget("explicit_tier_never_overridden_by_knn", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.71),
            true,
        )
        .await;
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(result.success, "{}", result.output);
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("routine"));
        assert_eq!(worker.model.as_deref(), Some("test/scripted-average"));
        let rows = eventually(|| async {
            let rows = fixture.rows();
            (rows.len() == 2).then_some(rows)
        })
        .await;

        assert!(matches!(
            &rows[1],
            crate::mnemo2::dispatch_routing::DispatchRoutingRow::LeadOverride {
                laya_tier: Some(laya),
                lead_tier,
                ..
            } if laya == "high" && lead_tier == "routine"
        ));
        let routing = routing_of(&fixture.team, "routingworker").await;
        assert_eq!(routing.routed_by, "lead_override");
        assert_eq!(routing.hint_tier.as_deref(), Some("high"));
        assert!(
            result.output.contains(
                "Routing hint: past similar steps finished at high (share 1.00); you chose routine."
            ),
            "{}",
            result.output
        );
        fixture.team.shutdown().await;
    })
    .await;
}

/// The hint line appears only when a cleared kNN vote disagrees with the
/// lead's tier — never otherwise, and never in off mode.
#[tokio::test]
async fn hint_line_only_when_knn_disagrees() {
    crate::mnemo2::test_budget::within_budget("hint_line_only_when_knn_disagrees", async move {
        // (a) Shadow, hint high, dispatch routine: exactly one hint line.
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
            true,
        )
        .await;
        let answered = fixture.dispatch(Some("routine"), None).await;
        assert!(answered.success, "{}", answered.output);
        assert_eq!(
            answered.output.matches("Routing hint:").count(),
            1,
            "{}",
            answered.output
        );
        assert!(
            answered.output.contains(
                "Routing hint: past similar steps finished at high (share 1.00); you chose routine."
            ),
            "{}",
            answered.output
        );
        fixture.team.shutdown().await;
        // (b) Shadow, hint routine, dispatch routine: no hint line.
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        let agreeing = fixture.dispatch(Some("routine"), None).await;
        assert!(agreeing.success, "{}", agreeing.output);
        assert!(!agreeing.output.contains("Routing hint"), "{}", agreeing.output);
        fixture.team.shutdown().await;
        // (c) Off hides the line but still logs the override.
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
            true,
        )
        .await;
        let quiet = fixture.dispatch(Some("routine"), None).await;
        assert!(quiet.success, "{}", quiet.output);
        assert!(!quiet.output.contains("Routing hint"), "{}", quiet.output);
        let rows = eventually(|| async {
            let rows = fixture.rows();
            (rows.len() == 2).then_some(rows)
        })
        .await;
        assert!(matches!(
            &rows[1],
            crate::mnemo2::dispatch_routing::DispatchRoutingRow::LeadOverride { .. }
        ));
        fixture.team.shutdown().await;
        // (d) Shadow, no kNN: no hint line.
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            None,
            false,
        )
        .await;
        let cold = fixture.dispatch(Some("routine"), None).await;
        assert!(cold.success, "{}", cold.output);
        assert!(!cold.output.contains("Routing hint"), "{}", cold.output);
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn auto_tier_uses_knn_when_it_clears() {
    crate::mnemo2::test_budget::within_budget("auto_tier_uses_knn_when_it_clears", async move {
        // Off mode proves the hint runs the tier in every mode.
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.71),
            true,
        )
        .await;
        let result = fixture.dispatch(Some("auto"), None).await;
        assert!(result.success, "{}", result.output);
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("high"));
        assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
        let routing = routing_of(&fixture.team, "routingworker").await;
        assert_eq!(routing.routed_by, "knn");
        assert_eq!(routing.lead_tier, None);
        assert!(
            result
                .output
                .contains("Tier auto: ran on high (learned from past work, share 1.00)."),
            "{}",
            result.output
        );
        let rows = fixture.rows();
        assert!(matches!(
            &rows[0],
            crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
                source: Some(source),
                cleared: true,
                skip: None,
                ..
            } if source == "knn"
        ));
        fixture.team.shutdown().await;
    })
    .await;
}


#[tokio::test]
async fn auto_tier_falls_back_without_knn() {
    crate::mnemo2::test_budget::within_budget("auto_tier_falls_back_without_knn", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Suggest,
            None,
            false,
        )
        .await;
        let result = fixture.dispatch(Some("auto"), None).await;
        assert!(result.success, "{}", result.output);
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("routine"));
        let routing = routing_of(&fixture.team, "routingworker").await;
        assert_eq!(routing.routed_by, "fallback");
        assert_eq!(routing.lead_tier.as_deref(), Some("routine"));
        assert!(
            result
                .output
                .contains("Tier auto: no clear routing hint; ran on the routine tier (fallback)."),
            "{}",
            result.output
        );
        assert!(matches!(
            fixture.rows().as_slice(),
            [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
                skip: None,
                source: None,
                ran_tier: Some(ran),
                ..
            }] if ran == "routine"
        ));
        fixture.team.shutdown().await;
    })
    .await;
}


#[tokio::test]
async fn auto_mode_falls_back_when_the_hint_is_under_the_gate() {
    crate::mnemo2::test_budget::within_budget("auto_mode_falls_back_when_the_hint_is_under_the_gate", async move {
        let fixture = routing_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
                knn_min_share: 1.01,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.9),
            true,
        )
        .await;
        let result = fixture.dispatch(None, None).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result
                .output
                .contains("Tier auto: no clear routing hint; ran on the routine tier (fallback)."),
            "{}",
            result.output
        );
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("routine"));
        assert_eq!(worker.routing.expect("routing").routed_by, "fallback");
        assert!(matches!(
            fixture.rows().as_slice(),
            [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
                skip: None,
                cleared: false,
                ran_tier: Some(ran),
                ..
            }] if ran == "routine"
        ));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn explicit_model_wins_in_auto_mode() {
    crate::mnemo2::test_budget::within_budget("explicit_model_wins_in_auto_mode", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.71),
            true,
        )
        .await;
        let result = fixture.dispatch(None, Some("test/scripted-simple")).await;
        assert!(result.success, "{}", result.output);
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.model.as_deref(), Some("test/scripted-simple"));
        assert_eq!(worker.tier.as_deref(), Some("trivial"));
        // A cleared hint that disagrees with the explicit model is an
        // override: the lead's model runs and the record says so.
        assert_eq!(
            routing_of(&fixture.team, "routingworker").await.routed_by,
            "lead_override"
        );
        eventually(|| async {
            let rows = fixture.rows();
            (rows.len() == 2).then_some(rows)
        })
        .await;
        fixture.team.shutdown().await;
    })
    .await;
}



#[tokio::test]
async fn a_high_risk_auto_dispatch_without_a_hint_runs_on_high() {
    crate::mnemo2::test_budget::within_budget("a_high_risk_auto_dispatch_without_a_hint_runs_on_high", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            None,
            false,
        )
        .await;
        let plan_id = fixture.add_plan(
            mnemo::memory::plan_format::PlanKind::Implementation,
            vec!["A high-risk dispatch with no routing hint runs on the high tier".into()],
        );
        let result = fixture.dispatch_on(&plan_id, Some("high")).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result
                .output
                .contains("Tier auto: no clear routing hint; ran on the high tier (fallback)."),
            "{}",
            result.output
        );
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("high"));
        assert_eq!(worker.routing.expect("routing").routed_by, "fallback");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_standard_auto_dispatch_without_a_hint_runs_on_the_fallback() {
    crate::mnemo2::test_budget::within_budget("a_standard_auto_dispatch_without_a_hint_runs_on_the_fallback", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            None,
            false,
        )
        .await;
        let result = fixture.dispatch(None, None).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result
                .output
                .contains("Tier auto: no clear routing hint; ran on the routine tier (fallback)."),
            "{}",
            result.output
        );
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("routine"));
        let routing = worker.routing.expect("routing");
        assert_eq!(routing.routed_by, "fallback");
        assert_eq!(routing.ran_tier.as_deref(), Some("routine"));
        fixture.team.shutdown().await;
    })
    .await;
}



#[tokio::test]
async fn an_uncleared_hint_on_a_bug_fixing_plan_runs_on_high() {
    crate::mnemo2::test_budget::within_budget("an_uncleared_hint_on_a_bug_fixing_plan_runs_on_high", async move {
        let fixture = routing_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
                knn_min_share: 1.01,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.39),
            true,
        )
        .await;
        let plan_id =
            fixture.add_plan(mnemo::memory::plan_format::PlanKind::BugFixing, Vec::new());
        let result = fixture.dispatch_on(&plan_id, None).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result
                .output
                .contains("Tier auto: no clear routing hint; ran on the high tier (fallback)."),
            "{}",
            result.output
        );
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("high"));
        assert_eq!(worker.routing.expect("routing").routed_by, "fallback");
        fixture.team.shutdown().await;
    })
    .await;
}



#[tokio::test]
async fn user_model_change_logs_a_user_reroute() {
    crate::mnemo2::test_budget::within_budget("user_model_change_logs_a_user_reroute", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        assert!(fixture.dispatch(Some("routine"), None).await.success);
        // The deferred Route row lands before the reroute rows below.
        wait_route_row(&fixture).await;
        // A pending nudge travels with the reroute row and leaves the record.
        fixture
            .team
            .update_worker("routingworker", |worker| {
                if let Some(routing) = worker.routing.as_mut() {
                    routing.nudged = Some("high".into());
                }
            })
            .await;
        fixture
            .team
            .change_model(
                "routingworker",
                Some("test/scripted-difficult".into()),
                None,
                ChangeSource::User,
            )
            .await
            .expect("the user moves the worker onto difficult");
        let rows = fixture.rows();
        assert_eq!(rows.len(), 2, "{rows:?}");
        match &rows[1] {
            DispatchRoutingRow::UserReroute {
                worker_id,
                from_tier,
                to_tier,
                from_model,
                to_model,
                nudged,
                ..
            } => {
                assert_eq!(worker_id, "routingworker");
                assert_eq!(from_tier, "routine");
                assert_eq!(to_tier, "high");
                assert_eq!(from_model.as_deref(), Some("test/scripted-average"));
                assert_eq!(to_model.as_deref(), Some("test/scripted-difficult"));
                assert!(*nudged, "the pending nudge rides the row");
            }
            other => panic!("a user reroute row is logged: {other:?}"),
        }
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.reroutes.len(), 1);
        assert!(
            worker
                .routing
                .as_ref()
                .is_some_and(|routing| routing.nudged.is_none()),
            "the nudge leaves the record: {worker:?}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn lead_resume_onto_another_tier_logs_a_lead_reroute() {
    crate::mnemo2::test_budget::within_budget("lead_resume_onto_another_tier_logs_a_lead_reroute", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        assert!(fixture.dispatch(Some("routine"), None).await.success);
        // The deferred Route row lands before the reroute rows below.
        wait_route_row(&fixture).await;
        let resumed = fixture
            .team
            .handle_lead_host_tool(
                "team_resume",
                json!({"worker_id": "routingworker", "tier": "high"}),
            )
            .await;
        assert!(resumed.success, "{}", resumed.output);
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("high"), "{worker:?}");
        let rows = fixture.rows();
        assert_eq!(rows.len(), 2, "{rows:?}");
        match &rows[1] {
            DispatchRoutingRow::LeadReroute {
                worker_id,
                from_tier,
                to_tier,
                nudged,
                ..
            } => {
                assert_eq!(worker_id, "routingworker");
                assert_eq!(from_tier, "routine");
                assert_eq!(to_tier, "high");
                assert!(!*nudged);
            }
            other => panic!("a lead reroute row is logged: {other:?}"),
        }
        assert_eq!(worker.reroutes.len(), 1);
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn same_tier_switch_logs_without_counting_as_override() {
    crate::mnemo2::test_budget::within_budget("same_tier_switch_logs_without_counting_as_override", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        fixture.team.set_catalog(
            vec![
                lead_model("scripted-difficult"),
                lead_model("scripted-average"),
                lead_model("scripted-average2"),
                lead_model("scripted-simple"),
            ],
            tiers_dto! {
                difficult: vec!["test/scripted-difficult".into()],
                average: vec![
                    "test/scripted-average".into(),
                    "test/scripted-average2".into(),
                ],
                simple: vec!["test/scripted-simple".into()],
            },
            Vec::new(),
        );
        assert!(fixture.dispatch(Some("routine"), None).await.success);
        // The deferred Route row lands before the reroute rows below.
        wait_route_row(&fixture).await;
        fixture
            .team
            .change_model(
                "routingworker",
                Some("test/scripted-average2".into()),
                None,
                ChangeSource::User,
            )
            .await
            .expect("the user picks another model inside the average tier");
        let rows = fixture.rows();
        match &rows[1] {
            DispatchRoutingRow::UserReroute { from_tier, to_tier, .. } => {
                assert_eq!(from_tier, "routine");
                assert_eq!(
                    to_tier, "routine",
                    "a same-tier switch logs equal tiers"
                );
            }
            other => panic!("a reroute row is still logged: {other:?}"),
        }
        // Equal tiers never count as an override: there is no effective
        // reroute, so with two fix rounds the merged label follows the
        // no-reroute rule (the tier above, weak) instead of the reroute
        // rule (average, strong).
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        let (label, weak) = outcome_label(&worker.reroutes, "merged", "routine", 2, 0)
            .expect("a label still derives");
        assert_eq!(label, "medium");
        assert!(weak);
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn merge_appends_an_outcome_with_the_derived_label() {
    crate::mnemo2::test_budget::within_budget("merge_appends_an_outcome_with_the_derived_label", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let mut worker = worker(root.path(), "00000002000000000002");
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
            nudged: None,
        });
        // The worker was rerouted up to difficult before its review closed.
        worker.reroutes = vec![DispatchRoutingRow::LeadReroute {
            ts: 1,
            worker_id: worker.id.clone(),
            plan_id: "plan0001".into(),
            step: 1,
            from_tier: "routine".into(),
            to_tier: "high".into(),
            from_model: Some("test/scripted-average".into()),
            to_model: Some("test/scripted-difficult".into()),
            status: "idle".into(),
            review_rounds: 0,
            fix_rounds: 0,
            nudged: false,
        }];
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
        // The reroute up to difficult, merged with no fix rounds and no high
        // findings, derives the strong difficult label (design §4.8 rule 2).
        assert!(
            matches!(
                rows.as_slice(),
                [DispatchRoutingRow::Outcome {
                    worker_id,
                    plan_id,
                    status,
                    final_tier,
                    label: Some(label),
                    review_rounds,
                    fix_rounds,
                    ..
                }]
                    if worker_id == "00000002000000000002"
                        && plan_id == "plan0001"
                        && status == "merged"
                        && final_tier == "high"
                        && label == "high"
                        && *review_rounds == 0
                        && *fix_rounds == 0
            ),
            "the merged outcome row: {rows:?}"
        );
        team.shutdown().await;
    })
    .await;
}

/// A revert appends a `reverted` row that pairs with the merge's `outcome`
/// row, which carries the merge commit (plan dac2028d).
#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn revert_merge_appends_a_reverted_row() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    run_git(root.path(), &["checkout", "-b", "wt/mnemo"]);
    let mut worker = worker(root.path(), "00000002000000000003");
    worker.status = WorkerStatus::InReview;
    worker.plan_id = Some("plan0001".into());
    worker.plan_step = Some(0);
    worker.tier = Some("routine".into());
    worker.model = Some("test/scripted-average".into());
    // A reroute keeps the terminal outcome row logged in the default mode.
    worker.reroutes = vec![DispatchRoutingRow::LeadReroute {
        ts: 1,
        worker_id: worker.id.clone(),
        plan_id: "plan0001".into(),
        step: 1,
        from_tier: "routine".into(),
        to_tier: "high".into(),
        from_model: Some("test/scripted-average".into()),
        to_model: Some("test/scripted-difficult".into()),
        status: "idle".into(),
        review_rounds: 0,
        fix_rounds: 0,
        nudged: false,
    }];
    provision_agent_worktree(
        &CliGit,
        root.path().to_path_buf(),
        worker.id.clone(),
        "wt/mnemo".to_string(),
    )
    .await
    .expect("provision the worker checkout");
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
    let merged = team.merge(&worker.id).await.expect("merge the worker");
    let merge_commit = merged
        .merge
        .as_ref()
        .expect("merge record")
        .commit
        .clone();
    let reverted = team
        .revert_merge(&worker.id)
        .await
        .expect("revert the merge");
    let revert_commit = reverted
        .merge
        .as_ref()
        .and_then(|merge| merge.revert_commit.clone())
        .expect("the revert commit is recorded");
    let rows: Vec<DispatchRoutingRow> =
        std::fs::read_to_string(state.path().join("dispatch_routing.jsonl"))
            .expect("the routing log")
            .lines()
            .map(|line| serde_json::from_str(line).expect("routing row"))
            .collect();
    assert!(
        matches!(
            rows.as_slice(),
            [
                DispatchRoutingRow::Outcome {
                    merge_commit: Some(row_merge),
                    step: 1,
                    ..
                },
                DispatchRoutingRow::Reverted {
                    worker_id,
                    plan_id,
                    step,
                    revert_commit: row_revert,
                    ..
                }
            ] if worker_id == &worker.id
                && plan_id == "plan0001"
                && *step == 1
                && row_merge == &merge_commit
                && row_revert == &revert_commit
        ),
        "the merge outcome then its revert: {rows:?}"
    );
    team.shutdown().await;
}

/// A project that keeps `.coding/laya` carries its decisions in git: the
/// merge refreshes the bundle with the outcome row it just appended.
#[tokio::test]
async fn a_merge_refreshes_the_project_learnings() {
    crate::mnemo2::test_budget::within_budget("a_merge_refreshes_the_project_learnings", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        std::fs::create_dir_all(root.path().join(".coding/laya")).expect("the learnings folder");
        std::fs::create_dir_all(root.path().join(".coding/plans")).expect("the plans folder");
        std::fs::write(root.path().join(".coding/plans/plan0001.md"), "# Plan\n").expect("plan file");
        let mut worker = worker(root.path(), "00000002000000000002");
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
            nudged: None,
        });
        worker.reroutes = vec![DispatchRoutingRow::LeadReroute {
            ts: 1,
            worker_id: worker.id.clone(),
            plan_id: "plan0001".into(),
            step: 1,
            from_tier: "routine".into(),
            to_tier: "high".into(),
            from_model: Some("test/scripted-average".into()),
            to_model: Some("test/scripted-difficult".into()),
            status: "idle".into(),
            review_rounds: 0,
            fix_rounds: 0,
            nudged: false,
        }];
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
        // The export is best effort and off the merge path; `eventually` polls it
        // under the file's 120 s guard, so a loaded machine cannot flake the wait.
        let bundle_path = root.path().join(".coding/laya/dispatch_routing.jsonl");
        eventually(|| {
            let bundle_path = &bundle_path;
            async move {
                let bundle = std::fs::read_to_string(bundle_path).unwrap_or_default();
                let exported: Vec<DispatchRoutingRow> = bundle
                    .lines()
                    .map(|line| serde_json::from_str(line).expect("a bundle row"))
                    .collect();
                exported
                    .iter()
                    .any(|row| {
                        matches!(
                            row,
                            DispatchRoutingRow::Outcome {
                                worker_id,
                                plan_id,
                                status,
                                label: Some(label),
                                ..
                            }
                                if worker_id == "00000002000000000002"
                                    && plan_id == "plan0001"
                                    && status == "merged"
                                    && label == "high"
                        )
                    })
                    .then_some(bundle)
            }
        })
        .await;
        team.shutdown().await;
    })
    .await;
}

/// A project without `.coding/laya` exports nothing: its decisions stay on
/// this machine.
#[tokio::test]
async fn a_merge_without_the_folder_writes_no_learnings() {
    crate::mnemo2::test_budget::within_budget("a_merge_without_the_folder_writes_no_learnings", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let mut worker = worker(root.path(), "00000002000000000002");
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
            nudged: None,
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
        // shutdown() folds the merge's saves and the team's detached work, so a
        // stray export would have landed before the assertion.
        team.shutdown().await;
        assert!(
            !root.path().join(".coding/laya").exists(),
            "a project without the folder exports nothing"
        );
    })
    .await;
}

/// A conflicting merge halts cleanly: the diagnostic names the conflicted
/// file, the lead's branch is left exactly as it was (the merge is aborted),
/// and the worker's branch keeps its commit for the manual resolution.
#[tokio::test]
async fn a_merge_conflict_halts_with_the_conflicted_files_named() {
    crate::mnemo2::test_budget::within_budget("a_merge_conflict_halts_with_the_conflicted_files_named", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        std::fs::create_dir_all(root.path().join(".coding/plans")).expect("the plans folder");
        std::fs::write(root.path().join(".coding/plans/plan0001.md"), "# Plan\n").expect("plan file");
        std::fs::write(root.path().join("shared.txt"), "base\n").expect("the shared file");
        git.commit_paths(root.path(), "the shared file", &["shared.txt"]);
        let mut worker = worker(root.path(), "00000002000000000009");
        worker.status = WorkerStatus::InReview;
        worker.plan_id = Some("plan0001".into());
        worker.plan_step = Some(0);
        worker.tier = Some("routine".into());
        worker.model = Some("test/scripted-average".into());
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            worker.id.clone(),
            "wt/mnemo".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        std::fs::write(worker.worktree.join("shared.txt"), "worker side\n").expect("worker change");
        git.commit_paths(&worker.worktree, "worker change", &["shared.txt"]);
        // The lead's own commit moves the same file the other way.
        std::fs::write(root.path().join("shared.txt"), "lead side\n").expect("lead change");
        git.commit_paths(root.path(), "lead change", &["shared.txt"]);
        let worker_tip = phase3::tip(git.as_git(), &worker.worktree).await.expect("worker tip");
        worker.checks = vec![WorkerCheck {
            name: "cargo test --workspace".into(),
            status: "passed".into(),
            detail: None,
            tip: worker_tip.clone(),
        }];
        worker.review = Some(ReviewRecord {
            summary: "reviewed".into(),
            tip: worker_tip.clone(),
            reviewed_at_ms: 1,
            evidence: Some(evidence()),
            lane: None,
        });
        let team = open_test_team(&git, root.path(), state.path(), vec![worker.clone()]).await;

        let error = team
            .merge(&worker.id)
            .await
            .expect_err("a conflicting merge halts");
        assert!(
            error.to_lowercase().contains("conflict"),
            "the diagnostic says the merge conflicted: {error}"
        );
        assert!(
            error.contains("shared.txt"),
            "the diagnostic names the conflicted file: {error}"
        );
        let stored = team.worker(&worker.id).await.expect("the worker record");
        assert_eq!(stored.status, WorkerStatus::Conflict, "{stored:?}");
        assert!(
            stored
                .error
                .as_deref()
                .is_some_and(|text| text.contains("shared.txt")),
            "the record carries the conflicted file: {:?}",
            stored.error
        );
        // The lead's tree is exactly as it was: no half-applied merge and no
        // conflict markers; the lead's own side is the file's content.
        assert!(
            git.status_text(root.path()).is_empty(),
            "the aborted merge leaves the lead tree clean"
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("shared.txt"))
                .expect("the lead file")
                .replace("\r\n", "\n"),
            "lead side\n"
        );
        // The worker's branch keeps the commit the lead must resolve by hand.
        let branch_tip = git.resolve(&worker.worktree, &worker.branch);
        assert_eq!(
            branch_tip.trim(),
            worker_tip,
            "the worker branch is untouched"
        );
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn failed_worker_outcome_has_no_label() {
    crate::mnemo2::test_budget::within_budget("failed_worker_outcome_has_no_label", async move {
        // Routing on, so the worker carries a decision and its terminal
        // failure is logged (with routing off nothing is written at all).
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        // A forced spec the engine cannot resolve to an endpoint: the
        // dispatch records the worker, its session fails to spawn, and the
        // worker lands Failed (the same path as a real host failure).
        fixture.team.set_catalog(
            vec![LeadModel {
                endpoint: "broken".into(),
                model: "broken".into(),
                spec: "broken".into(),
                is_default: false,
                reasoning_efforts: Vec::new(),
                default_effort: None,
            }],
            mnemo::headless::TiersDto::default(),
            Vec::new(),
        );
        let result = fixture.dispatch(Some("routine"), Some("broken")).await;
        assert!(!result.success, "{result:?}");
        let worker = fixture
            .team
            .worker("routingworker")
            .await
            .expect("the failed worker is tracked");
        assert!(
            matches!(worker.status, WorkerStatus::Failed),
            "{worker:?}"
        );
        // Failed-and-stopped is terminal (design §4.7): the dispatch's
        // deferred route row is followed by one outcome row, and no label —
        // the worker never merged.
        wait_route_row(&fixture).await;
        let rows = eventually(|| async {
            let rows = fixture.rows();
            matches!(rows.last(), Some(DispatchRoutingRow::Outcome { .. })).then_some(rows)
        })
        .await;
        assert!(
            matches!(
                rows.last(),
                Some(DispatchRoutingRow::Outcome {
                    worker_id,
                    status,
                    label: None,
                    ..
                })
                    if worker_id == "routingworker" && status == "failed"
            ),
            "one unlabeled outcome row: {rows:?}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn reused_dispatch_line_keeps_the_dispatch_time_tier() {
    crate::mnemo2::test_budget::within_budget("reused_dispatch_line_keeps_the_dispatch_time_tier", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
            true,
        )
        .await;
        // The hint clears high, the lead passes routine: one hint line, and
        // the lead's tier runs.
        let first = fixture.dispatch(Some("routine"), None).await;
        assert!(first.success, "{}", first.output);
        let hint_line =
            "Routing hint: past similar steps finished at high (share 1.00); you chose routine.";
        assert!(first.output.contains(hint_line), "{}", first.output);
        let routing = routing_of(&fixture.team, "routingworker").await;
        assert_eq!(routing.hint_tier.as_deref(), Some("high"));
        assert_eq!(routing.routed_by, "lead_override");
        // The worker's tier changes afterwards, on the same model: the
        // record's mutable tier now reads 'difficult' while the dispatch ran
        // average. (A switch that also moved the model is refused by the
        // reuse guard, correctly — only the tier moved here.)
        fixture
            .team
            .record_tier("routingworker", "high")
            .await;
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("high"), "{worker:?}");
        // An idempotent re-dispatch reports the dispatch-time ran tier, not
        // the tier the worker was rerouted onto (audit finding M1).
        let reused = fixture.dispatch(Some("routine"), None).await;
        assert!(reused.success, "{}", reused.output);
        assert!(
            reused.output.contains(hint_line),
            "the reused dispatch keeps the dispatch-time tier: {}",
            reused.output
        );
        assert!(
            !reused.output.contains("you chose high"),
            "{}",
            reused.output
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn off_mode_model_change_logs_the_user_reroute() {
    crate::mnemo2::test_budget::within_budget("off_mode_model_change_logs_the_user_reroute", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            false,
        )
        .await;
        assert!(fixture.dispatch(Some("routine"), None).await.success);
        // The dispatch itself is logged even in off mode: one Route row.
        assert_eq!(fixture.rows().len(), 1);
        fixture
            .team
            .change_model(
                "routingworker",
                Some("test/scripted-difficult".into()),
                None,
                ChangeSource::User,
            )
            .await
            .expect("the user moves the worker");
        // A hand-moved model is a learning even with routing off (decided
        // 2026-11-04): exactly one user reroute row lands in the log, and
        // the record's tier is the destination tier — final_tier and
        // team_status agree instead of showing null.
        let rows = fixture.rows();
        assert_eq!(rows.len(), 2, "{rows:?}");
        match &rows[1] {
            DispatchRoutingRow::UserReroute {
                worker_id,
                from_tier,
                to_tier,
                from_model,
                to_model,
                ..
            } => {
                assert_eq!(worker_id, "routingworker");
                assert_eq!(from_tier, "routine");
                assert_eq!(to_tier, "high");
                assert_eq!(from_model.as_deref(), Some("test/scripted-average"));
                assert_eq!(to_model.as_deref(), Some("test/scripted-difficult"));
            }
            other => panic!("a user reroute row is logged: {other:?}"),
        }
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.reroutes.len(), 1, "{worker:?}");
        assert_eq!(worker.tier.as_deref(), Some("high"), "{worker:?}");
        assert_eq!(final_tier(&worker), "high");
        let status = team_status_answer(&fixture.team, json!({})).await;
        assert_eq!(status["result"][0]["tier"], "high");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn legacy_unrouted_merge_writes_no_outcome_row() {
    crate::mnemo2::test_budget::within_budget("legacy_unrouted_merge_writes_no_outcome_row", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let mut worker = worker(root.path(), "00000002000000000003");
        worker.status = WorkerStatus::InReview;
        worker.plan_id = Some("plan0001".into());
        worker.plan_step = Some(0);
        worker.tier = Some("routine".into());
        worker.model = Some("test/scripted-average".into());
        // No dispatch decision and no hand reroute: a legacy record from
        // before routing was recorded, so it stays off the calibration log.
        worker.routing = None;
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
        assert!(
            !state.path().join("dispatch_routing.jsonl").exists(),
            "an unrouted worker writes no outcome row"
        );
        team.shutdown().await;
    })
    .await;
}

/// The routing gates go by the worker record, never the routing mode: an
/// unrouted legacy worker logs nothing, a routed one logs both label and nudge
/// rows, and a hand reroute alone is a label (plan d834ee41 step 1c).
#[test]
fn logs_gates_follow_the_record_not_the_mode() {
    crate::mnemo2::test_budget::within_budget_sync("logs_gates_follow_the_record_not_the_mode", move || {

            let root = tempfile::tempdir().expect("workspace");
            let mut record = worker(root.path(), "00000002000000000006");
            assert!(
                !logs_routing(&record),
                "an unrouted worker logs no nudge row"
            );
            assert!(
                !logs_label(&record),
                "an unrouted worker logs no label row"
            );
            record.routing = Some(WorkerRouting {
                hint_tier: None,
                confidence: None,
                cleared: false,
                lead_tier: Some("routine".into()),
                routed_by: "lead".into(),
                ran_tier: Some("routine".into()),
                nudged: None,
            });
            assert!(logs_routing(&record), "a routed worker logs its nudge rows");
            assert!(logs_label(&record), "a routed worker logs its label rows");
            record.routing = None;
            record.reroutes = vec![DispatchRoutingRow::UserReroute {
                ts: 1,
                worker_id: "00000002000000000006".into(),
                plan_id: "plan0001".into(),
                step: 1,
                from_tier: "routine".into(),
                to_tier: "high".into(),
                from_model: None,
                to_model: None,
                status: "running".into(),
                review_rounds: 0,
                fix_rounds: 0,
                nudged: false,
            }];
            assert!(logs_label(&record), "a hand reroute is a label");
            assert!(
                !logs_routing(&record),
                "a hand reroute alone logs no nudge row"
            );
        },
    );
}

#[tokio::test]
async fn off_mode_rerouted_merge_writes_the_outcome_row() {
    crate::mnemo2::test_budget::within_budget("off_mode_rerouted_merge_writes_the_outcome_row", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        git.create_branch(root.path(), "wt/mnemo");
        let mut worker = worker(root.path(), "00000002000000000004");
        worker.status = WorkerStatus::InReview;
        worker.plan_id = Some("plan0001".into());
        worker.plan_step = Some(0);
        worker.tier = Some("routine".into());
        worker.model = Some("test/scripted-average".into());
        // No dispatch decision: this worker ran with routing off — but the
        // user moved it to difficult by hand, and a hand reroute is a
        // learning in every mode (decided 2026-11-04), so its terminal
        // outcome row is calibration data.
        worker.routing = None;
        worker.reroutes = vec![DispatchRoutingRow::UserReroute {
            ts: 1,
            worker_id: worker.id.clone(),
            plan_id: "plan0001".into(),
            step: 1,
            from_tier: "routine".into(),
            to_tier: "high".into(),
            from_model: Some("test/scripted-average".into()),
            to_model: Some("test/scripted-difficult".into()),
            status: "idle".into(),
            review_rounds: 0,
            fix_rounds: 0,
            nudged: false,
        }];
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
        // The hand reroute makes the off-mode worker calibration data: its
        // merged outcome row is written, labelled difficult by the reroute
        // rule (design §4.8 rule 2).
        assert!(
            matches!(
                rows.as_slice(),
                [DispatchRoutingRow::Outcome {
                    worker_id,
                    status,
                    final_tier,
                    label: Some(label),
                    ..
                }]
                    if worker_id == "00000002000000000004"
                        && status == "merged"
                        && final_tier == "high"
                        && label == "high"
            ),
            "the rerouted worker's outcome row: {rows:?}"
        );
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn routed_worker_still_logs_after_routing_is_turned_off() {
    crate::mnemo2::test_budget::within_budget("routed_worker_still_logs_after_routing_is_turned_off", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        assert!(fixture.dispatch(Some("routine"), None).await.success);
        // The deferred Route row lands before the reroute row below.
        wait_route_row(&fixture).await;
        // Routing is switched off after the worker was routed: the worker's
        // own decision still makes it calibration data.
        *fixture.team.routing.write().unwrap_or_else(|e| e.into_inner()) =
            crate::mnemo2::dispatch_routing::RoutingSettings::default();
        fixture
            .team
            .change_model(
                "routingworker",
                Some("test/scripted-difficult".into()),
                None,
                ChangeSource::User,
            )
            .await
            .expect("the user moves the routed worker");
        let rows = fixture.rows();
        assert!(
            matches!(
                rows.as_slice(),
                [_, DispatchRoutingRow::UserReroute { worker_id, .. }]
                    if worker_id == "routingworker"
            ),
            "a routed worker still logs its reroute: {rows:?}"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn audit_dispatch_writes_no_routing_row() {
    crate::mnemo2::test_budget::within_budget("audit_dispatch_writes_no_routing_row", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
            true,
        )
        .await;
        assert!(fixture.dispatch(Some("routine"), None).await.success);
        fixture
            .team
            .stop("routingworker")
            .await
            .expect("stop the audit target");
        // The dispatch and the stop are logged like any other dispatch now.
        let before = fixture.rows().len();
        assert!(before >= 1, "the dispatch itself is logged");
        *fixture.team.routing.write().unwrap_or_else(|e| e.into_inner()) =
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            };
        let result = fixture
            .team
            .handle_lead_host_tool(
                "team_audit_dispatch",
                json!({
                    "worker_id": "routingworker",
                    "reviewer_id": "routingaudit",
                    "plan_id": fixture.plan_id,
                    "step": 1,
                    "brief": "Audit the implementation independently against the complete step specification.",
                }),
            )
            .await;
        assert!(result.success, "{}", result.output);

        assert_eq!(
            fixture.rows().len(),
            before,
            "an audit dispatch adds no routing row"
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn schema_offers_auto_in_every_mode() {
    crate::mnemo2::test_budget::within_budget("schema_offers_auto_in_every_mode", async move {
        let git = TestGit::fake();
        for mode in [
            crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            crate::mnemo2::dispatch_routing::RoutingMode::Suggest,
        ] {
            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            init_git(&git, root.path());
            let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
            team.set_catalog(
                vec![lead_model("scripted-model")],
                tiers_dto! {
                    simple: vec!["test/scripted-model".into()],
                    average: vec!["test/scripted-model".into()],
                    difficult: vec!["test/scripted-model".into()],
                },
                Vec::new(),
            );
            *team.routing.write().unwrap_or_else(|e| e.into_inner()) =
                crate::mnemo2::dispatch_routing::RoutingSettings {
                    mode,
                    ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
                };
            let tools = team.lead_host_tools();
            let dispatch = tools.iter().find(|tool| tool.name == "team_dispatch").expect("dispatch");
            let tiers = dispatch.parameters["properties"]["tier"]["enum"]
                .as_array()
                .expect("tier enum");
            assert!(tiers.contains(&json!("auto")), "{mode:?}");
            team.shutdown().await;
        }
    })
    .await;
}

#[tokio::test]
async fn tier_is_optional_only_in_auto_mode() {
    crate::mnemo2::test_budget::within_budget("tier_is_optional_only_in_auto_mode", async move {
        let git = TestGit::fake();
        for (mode, required) in [
            (crate::mnemo2::dispatch_routing::RoutingMode::Off, true),
            (crate::mnemo2::dispatch_routing::RoutingMode::Shadow, true),
            (crate::mnemo2::dispatch_routing::RoutingMode::Suggest, true),
            (crate::mnemo2::dispatch_routing::RoutingMode::Auto, false),
        ] {
            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            init_git(&git, root.path());
            let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
            team.set_catalog(
                vec![lead_model("scripted-model")],
                tiers_dto! {
                    simple: vec!["test/scripted-model".into()],
                    average: vec!["test/scripted-model".into()],
                    difficult: vec!["test/scripted-model".into()],
                },
                Vec::new(),
            );
            *team.routing.write().unwrap_or_else(|e| e.into_inner()) =
                crate::mnemo2::dispatch_routing::RoutingSettings {
                    mode,
                    ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
                };
            let tools = team.lead_host_tools();
            let dispatch = tools.iter().find(|tool| tool.name == "team_dispatch").expect("dispatch");
            let required_fields = dispatch.parameters["required"]
                .as_array()
                .expect("required fields");
            assert_eq!(required_fields.contains(&json!("tier")), required, "{mode:?}");
            team.shutdown().await;
        }
    })
    .await;
}

/// The lead's `team_review` schema offers a finding category and its
/// enforcement home, both optional (plan 3c2ec71c step 1).
#[tokio::test]
async fn team_review_schema_offers_finding_category_and_enforce() {
    crate::mnemo2::test_budget::within_budget("team_review_schema_offers_finding_category_and_enforce", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let review = team
            .lead_host_tools()
            .into_iter()
            .find(|tool| tool.name == "team_review")
            .expect("team_review");
        let finding = &review.parameters["properties"]["findings"]["items"];
        let properties = &finding["properties"];
        let category = &properties["category"];
        assert_eq!(category["type"], json!("string"), "{category}");
        assert!(
            category["description"]
                .as_str()
                .is_some_and(|text| text.contains("kebab-case")),
            "{category}"
        );
        let enforce = &properties["enforce"];
        assert_eq!(
            enforce["enum"],
            json!(["code", "build", "test", "review"]),
            "{enforce}"
        );
        let required = finding["required"].as_array().expect("required fields");
        assert!(!required.contains(&json!("category")), "category stays optional");
        assert!(!required.contains(&json!("enforce")), "enforce stays optional");
        team.shutdown().await;
    })
    .await;
}

/// `team_dispatch` offers `review_risk`: a lead that follows the schema can
/// only request the high-risk audit gate if the parameter is declared.
#[tokio::test]
async fn team_dispatch_schema_offers_review_risk() {
    crate::mnemo2::test_budget::within_budget("team_dispatch_schema_offers_review_risk", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let tools = team.lead_host_tools();
        let dispatch = tools.iter().find(|tool| tool.name == "team_dispatch").expect("dispatch");
        let review_risk = &dispatch.parameters["properties"]["review_risk"];
        assert_eq!(review_risk["type"], json!("string"), "{review_risk}");
        assert_eq!(review_risk["enum"], json!(["standard", "high"]), "{review_risk}");
        assert!(
            review_risk["description"].as_str().is_some_and(|text| !text.is_empty()),
            "{review_risk}"
        );
        let required = dispatch.parameters["required"].as_array().expect("required fields");
        assert!(!required.contains(&json!("review_risk")), "review_risk stays optional");
        team.shutdown().await;
    })
    .await;
}





#[tokio::test]
async fn shadow_without_tiers_keeps_the_default_model() {
    crate::mnemo2::test_budget::within_budget("shadow_without_tiers_keeps_the_default_model", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.91),
            true,
        )
        .await;
        fixture.team.set_catalog(
            vec![lead_model("scripted-model")],
            mnemo::headless::TiersDto::default(),
            Vec::new(),
        );
        let result = fixture.dispatch(None, None).await;
        assert!(result.success, "{}", result.output);
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.model, None);
        assert_eq!(worker.tier, None);
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn team_status_omits_routing_when_none() {
    crate::mnemo2::test_budget::within_budget("team_status_omits_routing_when_none", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            None,
            false,
        )
        .await;
        // A plan-free dispatch carries no routing record at all.
        fixture
            .team
            .dispatch_with_id(
                "A plan-free dispatch with no routing record".into(),
                None,
                Some("routingworker".into()),
                None,
            )
            .await
            .expect("dispatch");
        let compact = team_status_answer(&fixture.team, json!({})).await;
        assert!(compact["result"][0].get("routing").is_none());
        let detailed = team_status_answer(&fixture.team, json!({"detail": true})).await;
        assert!(detailed["result"][0].get("routing").is_none());
        fixture.team.shutdown().await;
    })
    .await;
}


#[tokio::test]
async fn auto_fallback_without_that_tier_folds_down() {
    crate::mnemo2::test_budget::within_budget("auto_fallback_without_that_tier_folds_down", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Auto,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.39),
            false,
        )
        .await;
        fixture.team.set_catalog(
            vec![lead_model("scripted-model")],
            tiers_dto! {
                simple: vec!["test/scripted-model".into()],
                average: Vec::new(),
                difficult: vec!["test/scripted-model".into()],
            },
            Vec::new(),
        );
        let result = fixture.dispatch(None, None).await;
        assert!(result.success, "{}", result.output);
        assert!(result.output.contains("routine has no model; ran on trivial"));
        assert!(
            result
                .output
                .contains("Tier auto: no clear routing hint; ran on the trivial tier (fallback)."),
            "{}",
            result.output
        );
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.model.as_deref(), Some("test/scripted-model"));
        assert_eq!(worker.tier.as_deref(), Some("trivial"));
        let routing = worker.routing.expect("routing");
        assert_eq!(routing.routed_by, "fallback");
        assert_eq!(routing.lead_tier.as_deref(), Some("routine"));
        assert_eq!(routing.ran_tier.as_deref(), Some("trivial"));
        assert!(matches!(
            fixture.rows().as_slice(),
            [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
                skip: None,
                lead_tier: Some(lead_tier),
                ran_tier: Some(ran_tier),
                ..
            }] if lead_tier == "routine" && ran_tier == "trivial"
        ));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn racing_duplicate_dispatch_logs_one_route_row() {
    crate::mnemo2::test_budget::within_budget("racing_duplicate_dispatch_logs_one_route_row", async move {
        let fixture = routing_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,

        )
        .await;
        let (first, second) = tokio::join!(
            fixture.dispatch(Some("routine"), None),
            fixture.dispatch(Some("routine"), None)
        );
        assert!(first.success, "{}", first.output);
        assert!(second.success, "{}", second.output);
        // Only the provisioning dispatch classifies — in the background;
        // the idempotent reuse drops its deferred classification.
        wait_route_row(&fixture).await;
        assert_eq!(fixture.rows().len(), 1, "exactly one Route row is committed");
        fixture.team.shutdown().await;
    })
    .await;
}


#[tokio::test]
async fn no_free_slot_writes_no_route_row() {
    crate::mnemo2::test_budget::within_budget("no_free_slot_writes_no_route_row", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        fixture
            .team
            .persistence
            .slots
            .store(0, Ordering::SeqCst);
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(!result.success);
        assert_eq!(result.output, "all 0 worker slots are busy");
        // The deferred classification is dropped: no worker was provisioned,
        // so nothing classifies and no row is written.
        assert!(!fixture.log_path().exists());
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn provisioning_failure_writes_no_route_row() {
    crate::mnemo2::test_budget::within_budget("provisioning_failure_writes_no_route_row", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        // The lead checkout stops being a repository for the next branch lookup.
        fixture.git.as_fake().fail_next(
            "current_branch",
            fixture._root.path(),
            mnemo::project::git_seam::GitError::Failed {
                args: vec!["symbolic-ref".into(), "--short".into(), "HEAD".into()],
                code: Some(128),
                stderr: "fatal: not a git repository".into(),
                stdout: String::new(),
            },
        );
        let result = fixture.dispatch(Some("routine"), None).await;
        assert!(!result.success);
        assert!(result.output.contains("not a usable Git checkout"));
        // The deferred classification is dropped: provisioning failed, so
        // nothing classifies and no row is written.
        assert!(!fixture.log_path().exists());
        fixture.team.shutdown().await;
    })
    .await;
}


#[test]
fn dispatch_routing_line_truth_table() {
    crate::mnemo2::test_budget::within_budget_sync("dispatch_routing_line_truth_table", move || {
        let routing = WorkerRouting {
            hint_tier: Some("high".into()),
            confidence: Some(0.71),
            cleared: true,
            lead_tier: Some("routine".into()),
            routed_by: "lead_override".into(),
            ran_tier: Some("routine".into()),
            nudged: None,
        };
        assert_eq!(
            dispatch_routing_line(RoutingMode::Shadow, Some(&routing)).as_deref(),
            Some(
                "Routing hint: past similar steps finished at high (share 0.71); you chose routine."
            )
        );
        // Off hides the hint line.
        assert_eq!(dispatch_routing_line(RoutingMode::Off, Some(&routing)), None);
        // A legacy "laya" record prints nothing.
        let legacy = WorkerRouting {
            routed_by: "laya".into(),
            lead_tier: None,
            ..routing.clone()
        };
        assert_eq!(dispatch_routing_line(RoutingMode::Auto, Some(&legacy)), None);
        // A lead tier the hint agreed with prints nothing, in any mode.
        let agreed = WorkerRouting {
            hint_tier: Some("routine".into()),
            confidence: Some(0.62),
            cleared: true,
            lead_tier: Some("routine".into()),
            routed_by: "lead".into(),
            ..legacy.clone()
        };
        for mode in [
            RoutingMode::Off,
            RoutingMode::Shadow,
            RoutingMode::Suggest,
            RoutingMode::Auto,
        ] {
            assert_eq!(dispatch_routing_line(mode, Some(&agreed)), None, "{mode:?}");
        }
        // Auto's own choices always name the tier that ran, in every mode.
        let knn = WorkerRouting {
            hint_tier: Some("routine".into()),
            confidence: Some(0.62),
            routed_by: "knn".into(),
            lead_tier: None,
            ..agreed.clone()
        };
        for mode in [
            RoutingMode::Off,
            RoutingMode::Shadow,
            RoutingMode::Suggest,
            RoutingMode::Auto,
        ] {
            assert_eq!(
                dispatch_routing_line(mode, Some(&knn)).as_deref(),
                Some("Tier auto: ran on routine (learned from past work, share 0.62)."),
                "{mode:?}"
            );
        }
        // A reroute after dispatch never rewrites what the line reports.
        let rerouted = WorkerRouting {
            ran_tier: Some("high".into()),
            ..knn.clone()
        };
        assert_eq!(
            dispatch_routing_line(RoutingMode::Off, Some(&rerouted)).as_deref(),
            Some("Tier auto: ran on high (learned from past work, share 0.62).")
        );
        let fallback = WorkerRouting {
            hint_tier: Some("high".into()),
            confidence: Some(0.39),
            cleared: false,
            routed_by: "fallback".into(),
            lead_tier: Some("routine".into()),
            ..knn.clone()
        };
        assert_eq!(
            dispatch_routing_line(RoutingMode::Auto, Some(&fallback)).as_deref(),
            Some("Tier auto: no clear routing hint; ran on the routine tier (fallback).")
        );
    });
}

#[tokio::test]
async fn suggest_non_auto_without_tiers_uses_default_model() {
    crate::mnemo2::test_budget::within_budget("suggest_non_auto_without_tiers_uses_default_model", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Suggest,
            None,
            false,
        )
        .await;
        fixture.team.set_catalog(
            vec![lead_model("scripted-model")],
            mnemo::headless::TiersDto::default(),
            Vec::new(),
        );
        let result = fixture.dispatch(None, None).await;
        assert!(result.success, "{}", result.output);
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.model, None);
        assert_eq!(worker.tier, None);
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn gated_answer_has_no_skip_reason() {
    crate::mnemo2::test_budget::within_budget("gated_answer_has_no_skip_reason", async move {
        let fixture = routing_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
                knn_min_share: 1.01,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.9),
            true,
        )
        .await;
        assert!(fixture.dispatch(None, None).await.success);
        assert!(matches!(
            fixture.rows().as_slice(),
            [crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
                skip: None,
                cleared: false,
                confidence,
                ..
            }] if (*confidence - 1.0).abs() < 1e-9
        ));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn every_mode_schema_offers_the_ladder_and_auto() {
    crate::mnemo2::test_budget::within_budget("every_mode_schema_offers_the_ladder_and_auto", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        team.set_catalog(
            vec![lead_model("scripted-model")],
            tiers_dto! {
                simple: vec!["test/scripted-model".into()],
                average: vec!["test/scripted-model".into()],
                difficult: vec!["test/scripted-model".into()],
            },
            Vec::new(),
        );
        let tools = team.lead_host_tools();
        let dispatch = tools.iter().find(|tool| tool.name == "team_dispatch").expect("dispatch");
        let tier = &dispatch.parameters["properties"]["tier"];
        assert_eq!(
            tier["enum"],
            json!(["trivial", "routine", "medium", "high", "escalate", "auto"])
        );
        let description = tier["description"].as_str().expect("tier description");
        assert!(description.contains("trivial (Trivial)"));
        assert!(description.contains("routine (Routine)"));
        assert!(description.contains("medium (Medium)"));
        assert!(description.contains("no model; folds down to routine"));
        assert!(description.contains("high (High)"));
        assert!(description.contains("escalation only, never a first pick"));
        assert!(description.contains(
            "\nauto - pick from similar finished steps, else the fallback tier (never escalate)"
        ));
        assert_eq!(
            dispatch.parameters["properties"]["model"]["enum"],
            json!(["test/scripted-model"])
        );
        assert!(dispatch.parameters["required"]
            .as_array()
            .is_some_and(|required| required.contains(&json!("tier"))));
        team.shutdown().await;
    })
    .await;
}


#[tokio::test]
async fn ipc_dispatch_on_plan_logs_a_shadow_route_row() {
    crate::mnemo2::test_budget::within_budget("ipc_dispatch_on_plan_logs_a_shadow_route_row", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        let (_, reused) = fixture
            .team
            .dispatch_on_plan(
                "Implement the IPC-dispatched step and run its regression tests".into(),
                Some("test/scripted-average".into()),
                None,
                Some("ipcworker".into()),
                None,
                false,
                &fixture.plan_id,
                1,
            )
            .await
            .expect("IPC dispatch");
        assert!(!reused);
        // The explicit model choice defers the classification: the label
        // and its Route row land in the background.
        let routing = routing_of(&fixture.team, "ipcworker").await;
        assert_eq!(fixture.rows().len(), 1);
        assert_eq!(routing.hint_tier.as_deref(), Some("routine"));
        assert_eq!(routing.lead_tier.as_deref(), Some("routine"));
        assert_eq!(routing.routed_by, "lead");
        fixture.team.shutdown().await;
    })
    .await;
}


/// One ladder tier dispatched with routing off: the worker runs on `model`
/// at `ran_tier`, and a folded tier says so in the answer.
async fn assert_dispatch_runs_on_tier(
    tier: &str,
    model: &str,
    ran_tier: &str,
    fold_note: Option<&str>,
) {
    let fixture = routing_fixture(
        crate::mnemo2::dispatch_routing::RoutingMode::Off,
        None,
        false,
    )
    .await;
    let result = fixture.dispatch(Some(tier), None).await;
    assert!(result.success, "tier {tier}: {}", result.output);
    if let Some(note) = fold_note {
        assert!(result.output.contains(note), "{}", result.output);
    }
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert_eq!(worker.model.as_deref(), Some(model), "tier {tier}");
    assert_eq!(worker.tier.as_deref(), Some(ran_tier), "tier {tier}");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn dispatch_uses_the_trivial_ladder_tier() {
    crate::mnemo2::test_budget::within_budget("dispatch_uses_the_trivial_ladder_tier", async move {
        assert_dispatch_runs_on_tier("trivial", "test/scripted-simple", "trivial", None).await;
    })
    .await;
}

#[tokio::test]
async fn dispatch_uses_the_routine_ladder_tier() {
    crate::mnemo2::test_budget::within_budget("dispatch_uses_the_routine_ladder_tier", async move {
        assert_dispatch_runs_on_tier("routine", "test/scripted-average", "routine", None).await;
    })
    .await;
}

#[tokio::test]
async fn dispatch_folds_the_empty_medium_tier_onto_routine() {
    crate::mnemo2::test_budget::within_budget("dispatch_folds_the_empty_medium_tier_onto_routine", async move {
        assert_dispatch_runs_on_tier(
            "medium",
            "test/scripted-average",
            "routine",
            Some("medium has no model; ran on routine"),
        )
        .await;
    })
    .await;
}

#[tokio::test]
async fn dispatch_uses_the_high_ladder_tier() {
    crate::mnemo2::test_budget::within_budget("dispatch_uses_the_high_ladder_tier", async move {
        assert_dispatch_runs_on_tier("high", "test/scripted-difficult", "high", None).await;
    })
    .await;
}

#[tokio::test]
async fn dispatch_refuses_legacy_tier_ids_and_escalate_as_a_first_pick() {
    crate::mnemo2::test_budget::within_budget("dispatch_refuses_legacy_tier_ids_and_escalate_as_a_first_pick", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            None,
            false,
        )
        .await;
        for old_id in ["simple", "average", "difficult"] {
            let result = fixture.dispatch(Some(old_id), None).await;
            assert!(!result.success, "legacy tier {old_id} was accepted");
            assert!(result.output.contains(old_id), "{}", result.output);
            assert!(
                result
                    .output
                    .contains("trivial, routine, medium, high, escalate"),
                "{}",
                result.output
            );
        }
        let result = fixture.dispatch(Some("escalate"), None).await;
        assert!(!result.success, "tier escalate was accepted as a first pick");
        assert!(
            result.output.contains("escalation only, never a first pick"),
            "{}",
            result.output
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn lead_dispatch_refuses_escalate_in_every_routing_mode() {
    crate::mnemo2::test_budget::within_budget("lead_dispatch_refuses_escalate_in_every_routing_mode", async move {
        for mode in [
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            crate::mnemo2::dispatch_routing::RoutingMode::Suggest,
            crate::mnemo2::dispatch_routing::RoutingMode::Auto,
        ] {
            let fixture = routing_fixture(mode, None, false).await;
            let result = fixture.dispatch(Some("escalate"), None).await;
            assert!(
                !result.success,
                "routing mode {mode:?}: escalate was accepted as a first pick"
            );
            assert!(
                result.output.contains("escalation only, never a first pick"),
                "routing mode {mode:?}: {}",
                result.output
            );
            assert!(
                fixture.team.worker("routingworker").await.is_err(),
                "routing mode {mode:?}: the refused dispatch provisioned a worker"
            );
            fixture.team.shutdown().await;
        }
    })
    .await;
}

#[test]
fn legacy_team_tier_ids_convert_once_with_a_preserved_backup() {
    crate::mnemo2::test_budget::within_budget_sync("legacy_team_tier_ids_convert_once_with_a_preserved_backup", move || {
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let mut legacy = worker(root.path(), "legacyworker1");
        legacy.tier = Some("simple".into());
        legacy.routing = Some(WorkerRouting {
            hint_tier: Some("average".into()),
            confidence: Some(0.9),
            cleared: true,
            lead_tier: Some("simple".into()),
            routed_by: "lead_override".into(),
            ran_tier: Some("difficult".into()),
            nudged: Some("average".into()),
        });
        legacy.reroutes = vec![DispatchRoutingRow::UserReroute {
            ts: 1,
            worker_id: legacy.id.clone(),
            plan_id: "plan0001".into(),
            step: 1,
            from_tier: "simple".into(),
            to_tier: "difficult".into(),
            from_model: None,
            to_model: None,
            status: "idle".into(),
            review_rounds: 0,
            fix_rounds: 0,
            nudged: false,
        }];
        let persisted = PersistedTeam {
            workers: vec![legacy],
            ..PersistedTeam::default()
        };
        let original = serde_json::to_vec_pretty(&persisted).expect("legacy JSON");
        let path = state.path().join(TEAM_STATE_FILE);
        std::fs::write(&path, &original).expect("write legacy team");
        let persistence = TeamPersistence::new(state.path());

        let converted = persistence
            .load()
            .expect("load legacy team")
            .expect("legacy team exists");
        let converted_worker = &converted.workers[0];
        assert_eq!(converted_worker.tier.as_deref(), Some("trivial"));
        let routing = converted_worker.routing.as_ref().expect("routing");
        assert_eq!(routing.hint_tier.as_deref(), Some("routine"));
        assert_eq!(routing.lead_tier.as_deref(), Some("trivial"));
        assert_eq!(routing.ran_tier.as_deref(), Some("high"));
        assert_eq!(routing.nudged.as_deref(), Some("routine"));
        assert!(matches!(
            &converted_worker.reroutes[0],
            DispatchRoutingRow::UserReroute { from_tier, to_tier, .. }
                if from_tier == "trivial" && to_tier == "high"
        ));
        let backup = state.path().join(TEAM_PRE_TIERS_BACKUP);
        assert_eq!(std::fs::read(&backup).expect("pre-tier backup"), original);

        // A second legacy load converts the live file but never replaces the
        // first backup's original bytes.
        std::fs::write(&path, &original).expect("write legacy team again");
        persistence.load().expect("second conversion").expect("team");
        assert_eq!(std::fs::read(&backup).expect("backup remains"), original);
    });
}

#[tokio::test]
async fn audit_defaults_to_high_and_unreported_audits_switch_tiers() {
    crate::mnemo2::test_budget::within_budget("audit_defaults_to_high_and_unreported_audits_switch_tiers", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Off,
            None,
            false,
        )
        .await;
        let team = &fixture.team;
        let mut target = worker(fixture._root.path(), "audittarget1");
        target.plan_id = Some(fixture.plan_id.clone());
        target.plan_step = Some(1);
        provision_agent_worktree(
            fixture.git.as_git(),
            fixture._root.path().to_path_buf(),
            target.id.clone(),
            "main".to_string(),
        )
        .await
        .expect("provision audit target");
        team.records.lock().await.push(target.clone());

        let (audit, reused) = team
            .audit_dispatch(&target.id, "auditdefault1", None, None, None)
            .await
            .expect("default-tier audit");
        assert!(!reused);
        assert_eq!(audit.tier.as_deref(), Some("high"));
        assert_eq!(audit.model.as_deref(), Some("test/scripted-difficult"));
        let immediate = worker_status_view(&audit, false);
        assert_eq!(immediate["tier"], json!("high"));
        assert_eq!(immediate["model"], json!("test/scripted-difficult"));

        let switched = team
            .change_model(
                &audit.id,
                Some("test/scripted-average".into()),
                None,
                ChangeSource::User,
            )
            .await
            .expect("unreported audit model switch");
        assert_eq!(switched.tier.as_deref(), Some("routine"));
        assert_eq!(switched.model.as_deref(), Some("test/scripted-average"));

        let resumed = team
            .handle_lead_host_tool(
                "team_resume",
                json!({"worker_id": audit.id, "tier": "high"}),
            )
            .await;
        assert!(resumed.success, "{}", resumed.output);
        let switched = team.worker(&audit.id).await.expect("switched audit");
        assert_eq!(switched.tier.as_deref(), Some("high"));
        assert_eq!(switched.model.as_deref(), Some("test/scripted-difficult"));
        assert!(!switched.report_delivered);
        assert!(switched.reroutes.len() >= 2, "audit switches stay in its ledger");
        assert!(fixture.rows().is_empty(), "audit switches are not training labels");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn tier_plus_cross_tier_model_logs_the_ran_tier() {
    crate::mnemo2::test_budget::within_budget("tier_plus_cross_tier_model_logs_the_ran_tier", async move {
        for (requested, ran, laya_label, expected_effort) in [
            ("trivial", "high", mnemo::agent::route_question::LABEL_TRIVIAL, "high"),
            ("high", "trivial", mnemo::agent::route_question::LABEL_HARD, "low"),
        ] {
            let fixture = routing_fixture_with(
                crate::mnemo2::dispatch_routing::RoutingSettings {
                    mode: crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
                    ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
                },
                routing_answer(laya_label, 0.91),
                true,
            )
            .await;
            let mut tiers = tiers_dto! {
                difficult: vec!["test/scripted-high".into()],
                average: vec!["test/scripted-routine".into()],
                simple: vec!["test/scripted-trivial".into()],
            };
            tiers.tiers[0].effort = Some("low".into());
            tiers.tiers[3].effort = Some("high".into());
            fixture.team.set_catalog(
                ["high", "routine", "trivial"]
                    .into_iter()
                    .map(|tier| LeadModel {
                        reasoning_efforts: vec!["low".into(), "high".into()],
                        ..lead_model(&format!("scripted-{tier}"))
                    })
                    .collect(),
                tiers,
                Vec::new(),
            );
            let model = format!("test/scripted-{ran}");
            let result = fixture.dispatch(Some(requested), Some(&model)).await;
            assert!(result.success, "{requested} -> {ran}: {}", result.output);
            // The cleared hint disagreed with the model's tier: one hint line,
            // and the lead's model still runs.
            let hint_tier =
                crate::mnemo2::dispatch_routing::label_tier(laya_label).expect("ladder tier");
            assert!(
                result.output.contains(&format!(
                    "Routing hint: past similar steps finished at {hint_tier} (share 1.00); you chose {requested}."
                )),
                "{}",
                result.output
            );
            let worker = fixture.team.worker("routingworker").await.expect("worker");
            assert_eq!(worker.tier.as_deref(), Some(ran));
            assert_eq!(worker.model.as_deref(), Some(model.as_str()));
            assert_eq!(worker.reasoning_effort.as_deref(), Some(expected_effort));
            let routing = routing_of(&fixture.team, "routingworker").await;
            // The lead named the tier; the model came from another one.
            assert_eq!(routing.lead_tier.as_deref(), Some(requested));
            assert_eq!(routing.hint_tier.as_deref(), Some(hint_tier));
            assert_eq!(routing.routed_by, "lead_override");
            let rows = eventually(|| async {
                let rows = fixture.rows();
                (rows.len() == 2).then_some(rows)
            })
            .await;
            assert!(matches!(
                &rows[0],
                crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route {
                    lead_tier: Some(lead),
                    ran_tier: Some(actual),
                    ..
                } if lead == requested && actual == ran
            ));
            assert!(matches!(
                &rows[1],
                crate::mnemo2::dispatch_routing::DispatchRoutingRow::LeadOverride {
                    lead_tier,
                    requested_tier,
                    ..
                } if lead_tier == ran && requested_tier.as_deref() == Some(requested)
            ));
            fixture.team.shutdown().await;
        }
    })
    .await;
}

#[tokio::test]
async fn auto_below_gate_with_a_different_fallback_reports_unsure() {
    crate::mnemo2::test_budget::within_budget("auto_below_gate_with_a_different_fallback_reports_unsure", async move {
        let fixture = routing_fixture_with(
            crate::mnemo2::dispatch_routing::RoutingSettings {
                mode: crate::mnemo2::dispatch_routing::RoutingMode::Auto,
                fallback_tier: "high".into(),
                knn_min_share: 1.01,
                ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
            },
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.39),
            true,
        )
        .await;
        let result = fixture.dispatch(None, None).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result
                .output
                .contains("Tier auto: no clear routing hint; ran on the high tier (fallback)."),
            "{}",
            result.output
        );
        assert!(!result.output.contains("routed to difficult"));
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.tier.as_deref(), Some("high"));
        fixture.team.shutdown().await;
    })
    .await;
}


#[tokio::test]
async fn ipc_auto_id_dispatch_row_carries_the_real_worker_id() {
    crate::mnemo2::test_budget::within_budget("ipc_auto_id_dispatch_row_carries_the_real_worker_id", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_ROUTINE, 0.62),
            true,
        )
        .await;
        let (worker, reused) = fixture
            .team
            .dispatch_on_plan(
                "Implement the auto-id IPC step and verify its routing log".into(),
                Some("test/scripted-average".into()),
                None,
                None,
                None,
                false,
                &fixture.plan_id,
                1,
            )
            .await
            .expect("auto-id IPC dispatch");
        assert!(!reused);
        // The explicit model choice defers the classification: the Route
        // row lands in the background, stamped with the real worker id.
        let rows = eventually(|| async {
            let rows = fixture.rows();
            (rows.len() == 1).then_some(rows)
        })
        .await;
        assert!(matches!(
            &rows[0],
            crate::mnemo2::dispatch_routing::DispatchRoutingRow::Route { worker_id, .. }
                if worker_id == &worker.id
        ));
        assert!(!worker.id.is_empty());


        fixture.team.shutdown().await;
    })
    .await;
}


#[tokio::test]
async fn ipc_shadow_dispatch_without_model_classifies_and_uses_the_default() {
    crate::mnemo2::test_budget::within_budget("ipc_shadow_dispatch_without_model_classifies_and_uses_the_default", async move {
        let fixture = routing_fixture(
            crate::mnemo2::dispatch_routing::RoutingMode::Shadow,
            routing_answer(mnemo::agent::route_question::LABEL_HARD, 0.71),
            true,
        )
        .await;
        let (worker, reused) = fixture
            .team
            .dispatch_on_plan(
                "Implement the IPC default-model step and verify its routing metadata".into(),
                None,
                None,
                Some("ipcdefault".into()),
                None,
                false,
                &fixture.plan_id,
                1,
            )
            .await
            .expect("IPC default-model dispatch");
        assert!(!reused);
        assert_eq!(worker.model, None);
        assert_eq!(worker.tier, None);
        assert_eq!(fixture.rows().len(), 1);
        let routing = worker.routing.expect("routing");
        assert_eq!(routing.hint_tier.as_deref(), Some("high"));
        assert_eq!(routing.routed_by, "lead");

        let lead_tool = fixture.dispatch(None, None).await;
        assert!(!lead_tool.success);
        assert!(lead_tool.output.contains("choose a `tier` for this worker"));
        fixture.team.shutdown().await;
    })
    .await;
}

