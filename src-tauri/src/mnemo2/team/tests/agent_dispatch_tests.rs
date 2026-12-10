//! team_tiers, agent-tier resume and messaging, team_integrate, worktree claim, pool release, audit closing and sessions.
use super::*;
// --- plan e52e0be1 step 1: team_tiers, tier changes and bypass warnings ---

/// A `team_dispatch` from Claude Code (the external lead) on the fixture's
/// plan, with the given tier and model.
async fn external_dispatch(
    fixture: &RoutingFixture,
    worker_id: &str,
    tier: Option<&str>,
    model: Option<&str>,
) -> ToolResult {
    let mut args = json!({
        "worker_id": worker_id,
        "plan_id": fixture.plan_id,
        "step": 1,
        "brief": "Implement the step exactly and run its focused regression tests.",
    });
    if let Some(tier) = tier {
        args["tier"] = json!(tier);
    }
    if let Some(model) = model {
        args["model"] = json!(model);
    }
    fixture
        .team
        .handle_lead_host_tool_from("team_dispatch", args, MessageSender::ExternalLead)
        .await
}

/// The `warnings` of a dispatch result.
fn dispatch_warnings(result: &ToolResult) -> Vec<String> {
    result
        .data
        .as_ref()
        .and_then(|data| data["warnings"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|line| line.as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn team_tiers_reports_models_health_and_run_as() {
    crate::mnemo2::test_budget::within_budget("team_tiers_reports_models_health_and_run_as", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into(), "test/ghost".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let until = unix_ms() + 60 * 60 * 1000;
        fixture
            .team
            .usage_limits()
            .mark_model_unavailable("test/scripted-average", until);

        let answer = fixture
            .team
            .handle_lead_host_tool_from("team_tiers", json!({}), MessageSender::ExternalLead)
            .await;
        assert!(answer.success, "{}", answer.output);
        let view = answer.data.expect("team_tiers data");
        assert_eq!(view["lead"], "claude_code", "{view}");
        assert!(view["tiers_changed_at"].is_string(), "the usage limit is a change: {view}");
        let tiers = view["tiers"].as_array().expect("tiers");
        assert_eq!(
            tiers.iter().map(|tier| tier["id"].as_str().unwrap()).collect::<Vec<_>>(),
            ["trivial", "routine", "medium", "high", "escalate"]
        );

        let high = &tiers[3];
        assert_eq!(
            high["models"],
            json!([
                {"spec": "test/scripted-difficult", "health": "available"},
                {"spec": "test/ghost", "health": "not configured"},
            ])
        );
        assert_eq!(
            high["run_as"],
            json!({"kind": "claude_agent", "model": "opus", "effort": null, "applies": true})
        );
        assert_eq!(high["resolves_to"], json!({"tier": "high", "model": "claude-code/opus"}));
        assert_eq!(
            high["mnemo_resolves_to"],
            json!({"tier": "high", "model": "test/scripted-difficult"})
        );

        let routine = &tiers[1];
        assert_eq!(
            routine["models"],
            json!([{
                "spec": "test/scripted-average",
                "health": format!("unavailable until {} (usage limit)", routing::local_hh_mm(until)),
            }])
        );
        assert_eq!(routine["run_as"], json!({"kind": "mnemo"}));
        // Its only model is out, so a routine dispatch folds down to trivial.
        assert_eq!(
            routine["resolves_to"],
            json!({"tier": "trivial", "model": "test/scripted-simple"})
        );
        assert!(routine.get("mnemo_resolves_to").is_none());

        // With the in-app lead the agent tier still shows how it would run.
        fixture.team.detach_external_lead();
        let view = fixture
            .team
            .handle_lead_host_tool("team_tiers", json!({}))
            .await
            .data
            .expect("team_tiers data");
        assert_eq!(view["lead"], "in_app");
        assert_eq!(view["tiers"][3]["run_as"]["applies"], false);
        assert_eq!(
            view["tiers"][3]["resolves_to"],
            json!({"tier": "high", "model": "test/scripted-difficult"})
        );
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_tier_change_is_flagged_until_the_lead_reads_team_tiers() {
    crate::mnemo2::test_budget::within_budget("a_tier_change_is_flagged_until_the_lead_reads_team_tiers", async move {
        let fixture = routing_fixture(RoutingMode::Off, None, false).await;
        assert!(fixture.team.attach_external_lead());
        let changed = |result: &ToolResult| {
            dispatch_warnings(result).iter().any(|line| {
                line.starts_with("Tiers changed at ")
                    && line.ends_with(" since you last read them; call team_tiers for the live setup.")
            })
        };

        let first = external_dispatch(&fixture, "chgOne01", Some("routine"), None).await;
        assert!(first.success, "{}", first.output);
        assert!(!changed(&first), "nothing changed since the lead attached: {:?}", dispatch_warnings(&first));
        fixture.team.stop("chgOne01").await.expect("stop");

        // The same ladder again is no change.
        fixture
            .team
            .set_tiers(mnemo::headless::TiersDto::from(fixture.team.tier_ladder()));
        let same = external_dispatch(&fixture, "chgTwo01", Some("routine"), None).await;
        assert!(same.success, "{}", same.output);
        assert!(!changed(&same), "{:?}", dispatch_warnings(&same));
        fixture.team.stop("chgTwo01").await.expect("stop");

        // High now runs as a Claude Code agent: the setup changed.
        let mut dto = mnemo::headless::TiersDto::from(fixture.team.tier_ladder());
        dto.tiers[3].claude_agent = Some("opus".into());
        fixture.team.set_tiers(dto);
        let second = external_dispatch(&fixture, "chgThree1", Some("routine"), None).await;
        assert!(second.success, "{}", second.output);
        assert!(changed(&second), "{:?}", dispatch_warnings(&second));
        fixture.team.stop("chgThree1").await.expect("stop");

        // Reading team_tiers clears it.
        let read = fixture
            .team
            .handle_lead_host_tool_from("team_tiers", json!({}), MessageSender::ExternalLead)
            .await;
        assert!(read.success, "{}", read.output);
        let third = external_dispatch(&fixture, "chgFour01", Some("routine"), None).await;
        assert!(third.success, "{}", third.output);
        assert!(!changed(&third), "{:?}", dispatch_warnings(&third));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn pinned_model_on_an_agent_tier_warns() {
    crate::mnemo2::test_budget::within_budget("pinned_model_on_an_agent_tier_warns", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let warning = "model test/scripted-difficult bypasses tier high's Claude Code agent (opus); dispatch by tier to use the agent.";

        // (a) The tier runs as an agent and the lead pins a model on it.
        let pinned = external_dispatch(
            &fixture,
            "bypOne01",
            Some("high"),
            Some("test/scripted-difficult"),
        )
        .await;
        assert!(pinned.success, "{}", pinned.output);
        assert!(
            dispatch_warnings(&pinned).iter().any(|line| line == warning),
            "{:?}",
            dispatch_warnings(&pinned)
        );
        let data = pinned.data.clone().expect("dispatch data");
        assert!(data["claude_agent"].is_null(), "a pinned model starts a Mnemo worker: {data}");
        let worker = fixture.team.worker("bypOne01").await.expect("worker");
        assert!(worker.claude_agent.is_none());
        assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
        fixture.team.stop("bypOne01").await.expect("stop");

        // (b) No tier: the model is listed in a tier that runs as an agent.
        let untiered =
            external_dispatch(&fixture, "bypTwo01", None, Some("test/scripted-difficult")).await;
        assert!(untiered.success, "{}", untiered.output);
        assert!(
            dispatch_warnings(&untiered).iter().any(|line| line == warning),
            "{:?}",
            dispatch_warnings(&untiered)
        );
        assert!(fixture
            .team
            .worker("bypTwo01")
            .await
            .expect("worker")
            .claude_agent
            .is_none());
        fixture.team.stop("bypTwo01").await.expect("stop");

        // A model on a tier without an agent is no bypass.
        let plain = external_dispatch(
            &fixture,
            "bypThree1",
            Some("routine"),
            Some("test/scripted-average"),
        )
        .await;
        assert!(plain.success, "{}", plain.output);
        assert!(
            dispatch_warnings(&plain).iter().all(|line| !line.contains("bypasses tier")),
            "{:?}",
            dispatch_warnings(&plain)
        );
        fixture.team.shutdown().await;
    })
    .await;
}



#[tokio::test]
async fn resume_onto_an_agent_tier_returns_a_claude_agent_block() {
    crate::mnemo2::test_budget::within_budget("resume_onto_an_agent_tier_returns_a_claude_agent_block", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let started = external_dispatch(&fixture, "handOne01", Some("routine"), None).await;
        assert!(started.success, "{}", started.output);
        let before = fixture.team.worker("handOne01").await.expect("worker");
        assert!(before.claude_agent.is_none(), "routine runs a Mnemo worker");
        let previous = super::record::session_model_spec(&before).to_string();
        let base = before.base_commit.clone().expect("the dispatch records its base");

        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_resume",
                json!({"worker_id": "handOne01", "tier": "high", "claude_agent": true}),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let data = answer.data.clone().expect("resume data");
        let block = &data["claude_agent"];
        assert_eq!(block["model"], "opus", "{data}");
        assert_eq!(block["branch"], json!(before.branch));
        // The block points at the prompt file, which holds the continuation.
        let pointer = block["prompt"].as_str().expect("prompt");
        let file = super::dispatch::agent_prompt_file(&fixture.team.workspace_root, "handOne01");
        assert!(pointer.contains(&file.display().to_string()), "{pointer}");
        let prompt = std::fs::read_to_string(&file).expect("the prompt file");
        assert!(prompt.ends_with(&continuation(&previous, &base)), "{prompt}");
        assert!(prompt.contains("This step runs as a Claude Code agent"), "{prompt}");
        let output: Value = serde_json::from_str(answer.output.lines().next().unwrap()).expect("json");
        assert_eq!(output["result"]["claude_agent"], *block);

        let worker = fixture.team.worker("handOne01").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working);
        assert_eq!(worker.claude_agent.as_deref(), Some("opus"));
        assert_eq!(worker.tier.as_deref(), Some("high"));
        assert_eq!(worker.branch, before.branch);
        assert_eq!(worker.worktree, before.worktree);
        assert!(!fixture.team.live.lock().await.contains_key("handOne01"), "no Mnemo session");
        assert!(matches!(
            worker.reroutes.last(),
            Some(DispatchRoutingRow::LeadReroute { to_tier, to_model, nudged: false, .. })
                if to_tier == "high" && to_model.as_deref() == Some("claude-code/opus")
        ));
        fixture.team.shutdown().await;
    })
    .await;
}

/// A lead's `team_resume` of a Mnemo worker onto a tier that runs as a Claude
/// Code agent keeps it a Mnemo worker (user decision 2026-12-06): the hand-off
/// is opt-in through `claude_agent: true`, so a plain resume switches its model
/// instead of spending an agent slot.
#[tokio::test]
async fn team_resume_keeps_a_mnemo_worker_on_its_runtime() {
    crate::mnemo2::test_budget::within_budget("team_resume_keeps_a_mnemo_worker_on_its_runtime", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let started = external_dispatch(&fixture, "keepRun01", Some("routine"), None).await;
        assert!(started.success, "{}", started.output);
        let before = fixture.team.worker("keepRun01").await.expect("worker");
        assert!(before.claude_agent.is_none(), "routine runs a Mnemo worker");

        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_resume",
                json!({"worker_id": "keepRun01", "tier": "high"}),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let data = answer.data.clone().expect("resume data");
        assert!(
            data["claude_agent"].is_null(),
            "a plain resume keeps the worker on Mnemo: {data}"
        );
        let worker = fixture.team.worker("keepRun01").await.expect("worker");
        assert!(worker.claude_agent.is_none(), "no agent took the step");
        assert_eq!(worker.tier.as_deref(), Some("high"));
        assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
        fixture.team.shutdown().await;
    })
    .await;
}

/// `claude_agent: true` runs the step as the lead's Claude Code agent on a
/// tier, so a pinned model — which only a Mnemo session runs — is refused.
#[tokio::test]
async fn team_resume_claude_agent_with_a_model_is_refused() {
    crate::mnemo2::test_budget::within_budget("team_resume_claude_agent_with_a_model_is_refused", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let started = external_dispatch(&fixture, "claModel1", Some("routine"), None).await;
        assert!(started.success, "{}", started.output);

        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_resume",
                json!({
                    "worker_id": "claModel1",
                    "tier": "high",
                    "model": "test/scripted-simple",
                    "claude_agent": true,
                }),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(!answer.success, "{}", answer.output);
        assert_eq!(
            answer.output,
            "claude_agent: true runs the step as a Claude Code agent; pass a tier, not a model."
        );
        let worker = fixture.team.worker("claModel1").await.expect("worker");
        assert!(worker.claude_agent.is_none(), "the refusal changed nothing");
        assert_eq!(worker.tier.as_deref(), Some("routine"));
        assert_eq!(worker.model.as_deref(), Some("test/scripted-average"));
        fixture.team.shutdown().await;
    })
    .await;
}

/// `claude_agent: true` needs a tier that runs as the lead's Claude Code
/// agent: a Mnemo tier is refused instead of silently switching models.
#[tokio::test]
async fn team_resume_claude_agent_on_a_mnemo_tier_is_refused() {
    crate::mnemo2::test_budget::within_budget("team_resume_claude_agent_on_a_mnemo_tier_is_refused", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let started = external_dispatch(&fixture, "claMnemo1", Some("routine"), None).await;
        assert!(started.success, "{}", started.output);

        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_resume",
                json!({"worker_id": "claMnemo1", "tier": "routine", "claude_agent": true}),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(!answer.success, "{}", answer.output);
        assert_eq!(
            answer.output,
            "tier 'routine' does not run as a Claude Code agent while you lead; drop claude_agent or pick an agent tier."
        );
        let worker = fixture.team.worker("claMnemo1").await.expect("worker");
        assert!(worker.claude_agent.is_none(), "the refusal changed nothing");
        assert_eq!(worker.tier.as_deref(), Some("routine"));
        assert_eq!(worker.model.as_deref(), Some("test/scripted-average"));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn auto_escalation_onto_an_agent_tier_notifies_the_lead_with_a_block() {
    crate::mnemo2::test_budget::within_budget("auto_escalation_onto_an_agent_tier_notifies_the_lead_with_a_block", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let started = external_dispatch(&fixture, "handTwo01", Some("routine"), None).await;
        assert!(started.success, "{}", started.output);
        fixture.team.stop("handTwo01").await.expect("stop");
        let before = fixture.team.worker("handTwo01").await.expect("worker");
        let previous = super::record::session_model_spec(&before).to_string();
        let base = before.base_commit.clone().expect("base");
        fixture
            .team
            .update_worker("handTwo01", |worker| {
                worker.routing = Some(WorkerRouting {
                    hint_tier: None,
                    confidence: None,
                    cleared: false,
                    lead_tier: Some("routine".into()),
                    routed_by: "lead".into(),
                    ran_tier: Some("routine".into()),
                    nudged: Some("high".into()),
                });
            })
            .await;
        let mut notices = fixture.team.signals.subscribe();

        assert!(fixture.team.auto_escalate_worker("handTwo01").await.expect("escalate"));
        let notice = drain_notice(
            &mut notices,
            "handTwo01 moved to tier high, which runs as a Claude Code agent: launch your Agent with this block; Mnemo finishes the worker when the agent ends.",
        )
        .await
        .expect("the hand-off notice");
        let block: Value =
            serde_json::from_str(notice.lines().last().expect("block line")).expect("block json");
        assert_eq!(block["model"], "opus");
        let file = super::dispatch::agent_prompt_file(&fixture.team.workspace_root, "handTwo01");
        assert!(block["prompt"].as_str().unwrap().contains(&file.display().to_string()), "{block}");
        let prompt = std::fs::read_to_string(&file).expect("the prompt file");
        assert!(prompt.ends_with(&continuation(&previous, &base)), "{prompt}");

        let worker = fixture.team.worker("handTwo01").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working);
        assert_eq!(worker.claude_agent.as_deref(), Some("opus"));
        assert_eq!(worker.routing.as_ref().and_then(|r| r.nudged.as_deref()), None);
        assert!(matches!(
            worker.reroutes.last(),
            Some(DispatchRoutingRow::LeadReroute { to_tier, nudged: true, .. }) if to_tier == "high"
        ));
        // A second try finds nothing left to hand over.
        assert!(!fixture.team.auto_escalate_worker("handTwo01").await.expect("again"));
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn without_an_external_lead_resume_switches_models() {
    crate::mnemo2::test_budget::within_budget("without_an_external_lead_resume_switches_models", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        let started = fixture
            .team
            .handle_lead_host_tool(
                "team_dispatch",
                json!({
                    "worker_id": "handThree1",
                    "plan_id": fixture.plan_id,
                    "step": 1,
                    "tier": "routine",
                    "brief": "Implement the step exactly and run its focused regression tests.",
                }),
            )
            .await;
        assert!(started.success, "{}", started.output);
        fixture.team.stop("handThree1").await.expect("stop");

        let answer = fixture
            .team
            .handle_lead_host_tool("team_resume", json!({"worker_id": "handThree1", "tier": "high"}))
            .await;
        assert!(answer.success, "{}", answer.output);
        assert!(!answer.data.as_ref().expect("data")["claude_agent"].is_object());
        assert!(!answer.output.contains("runs as a Claude Code agent"), "{}", answer.output);
        let worker = fixture.team.worker("handThree1").await.expect("worker");
        assert!(worker.claude_agent.is_none());
        assert_eq!(worker.model.as_deref(), Some("test/scripted-difficult"));
        assert_eq!(worker.tier.as_deref(), Some("high"));
        fixture.team.shutdown().await;
    })
    .await;
}

/// Escalation never moves an audit to an agent; only the lead's own
/// `team_resume` does, and then as the read-only audit agent (plan c0387e12).
#[tokio::test]
async fn audits_move_to_an_agent_only_on_the_leads_resume() {
    crate::mnemo2::test_budget::within_budget("audits_move_to_an_agent_only_on_the_leads_resume", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        assert!(fixture.team.attach_external_lead());
        let started = external_dispatch(&fixture, "handFour1", Some("routine"), None).await;
        assert!(started.success, "{}", started.output);
        fixture.team.stop("handFour1").await.expect("stop");
        let implementation = fixture.team.worker("handFour1").await.expect("worker");
        assert!(fixture.team.agent_handoff_target(&implementation, "high").is_some());

        fixture
            .team
            .update_worker("handFour1", |worker| worker.kind = "audit".into())
            .await;
        let audit = fixture.team.worker("handFour1").await.expect("worker");
        assert!(fixture.team.agent_handoff_target(&audit, "high").is_none());
        let handed = {
            let _guard = fixture.team.merge_lock.lock().await;
            fixture
                .team
                .hand_to_agent_locked("handFour1", "high", ChangeSource::Escalation)
                .await
                .expect("no error")
        };
        assert!(handed.is_none(), "escalation leaves audits on Mnemo models");
        assert!(fixture.team.worker("handFour1").await.expect("worker").claude_agent.is_none());
        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_resume",
                json!({"worker_id": "handFour1", "tier": "high"}),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let data = answer.data.as_ref().expect("the answer data");
        assert_eq!(
            data["claude_agent"]["subagent_type"],
            json!(super::record::AUDIT_SUBAGENT_TYPE),
            "{}",
            answer.output
        );
        assert_eq!(
            fixture.team.worker("handFour1").await.expect("worker").claude_agent.as_deref(),
            Some("opus")
        );
        fixture.team.shutdown().await;
    })
    .await;
}

// --- plan ca7f2177 step 2: lifecycle tools speak agent ---

/// `team_route_fix` from Claude Code on `finding_id`, after the worker's
/// first run closed and its review left that finding open.
async fn route_agent_fix(team: &TeamRuntime, worker_id: &str, finding_id: &str) -> ToolResult {
    team.agent_done(worker_id, "first run done".into(), false)
        .await
        .expect("the first run closes");
    team.update_worker(worker_id, |worker| {
        worker.status = WorkerStatus::InReview;
        worker.findings.push(open_finding(finding_id));
        worker.review_rounds = 1;
    })
    .await;
    team.handle_lead_host_tool_from(
        "team_route_fix",
        json!({"worker_id": worker_id, "finding_id": finding_id}),
        MessageSender::ExternalLead,
    )
    .await
}

#[tokio::test]
async fn team_message_on_an_agent_worker_returns_the_sendmessage_instruction() {
    crate::mnemo2::test_budget::within_budget("team_message_on_an_agent_worker_returns_the_sendmessage_instruction", async move {
        let (fixture, _projects, _transcript) = agent_watch_fixture("agentMsg01").await;
        let team = &fixture.team;
        team.agent_done("agentMsg01", "first run done".into(), false)
            .await
            .expect("the first run closes");

        // No agent is registered: start a new one with the message.
        let answer = team
            .handle_lead_host_tool_from(
                "team_message",
                json!({"worker_id": "agentMsg01", "text": "Also add the doc comment."}),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let worker = team.worker("agentMsg01").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Working);
        assert!(
            answer.output.contains(
                "No agent is registered for agentMsg01: start a new Agent with isolation \"worktree\" and this message; Mnemo hands it this worker's checkout and registers it."
            ),
            "{}",
            answer.output
        );
        // The message for the new agent carries a fresh one-time launch token on
        // its first line, recorded on the worker for the agent gate.
        let token = worker.launch_token.clone().expect("a fresh launch token");
        assert!(token.starts_with("mnemo-launch-"), "{token}");
        assert_eq!(
            answer.data.expect("data")["continue_agent"],
            json!({
                "agent_id": null,
                "worktree": worker.worktree,
                "message": format!(
                    "Mnemo launch token: {token} (Mnemo's gate starts this agent without a permission prompt once)\n\nAlso add the doc comment."
                ),
            })
        );
        let entry = worker.inbox.last().expect("the inbox entry");
        assert_eq!(entry.sender, MessageSender::ExternalLead);
        assert_eq!(entry.text, "Also add the doc comment.");
        assert!(!team.live.lock().await.contains_key("agentMsg01"), "no session starts");

        // A registered agent: continue it with SendMessage.
        let started = start_agent(team, "agentMsg01", json!({})).await;
        assert!(started.success, "{}", started.output);
        team.agent_done("agentMsg01", "second run done".into(), false)
            .await
            .expect("the second run closes");
        let answer = team
            .handle_lead_host_tool_from(
                "team_message",
                json!({"worker_id": "agentMsg01", "text": "Run the tests again."}),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        assert!(
            answer.output.ends_with(
                "Continue agentMsg01's Claude Code agent with SendMessage to a1b2c3, sending the message below; Mnemo finishes the worker when the agent ends.\n\nRun the tests again."
            ),
            "{}",
            answer.output
        );
        assert_eq!(answer.data.expect("data")["continue_agent"]["agent_id"], "a1b2c3");

        // The in-app lead has no agent to continue: it is still refused.
        let refused = team
            .handle_lead_host_tool(
                "team_message",
                json!({"worker_id": "agentMsg01", "text": "From the in-app lead."}),
            )
            .await;
        assert!(!refused.success, "{}", refused.output);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn team_route_fix_on_an_agent_worker_records_the_round_and_returns_the_fix_text() {
    crate::mnemo2::test_budget::within_budget("team_route_fix_on_an_agent_worker_records_the_round_and_returns_the_fix_text", async move {
        let (fixture, _projects, _transcript) = agent_watch_fixture("agentFix01").await;
        let team = &fixture.team;
        let answer = route_agent_fix(team, "agentFix01", "fixMe01").await;
        assert!(answer.success, "{}", answer.output);

        let worker = team.worker("agentFix01").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Fixing);
        assert_eq!(worker.fixer_finding_id.as_deref(), Some("fixMe01"));
        assert_eq!(worker.fix_rounds, 1);
        assert_eq!(worker.review_rounds, 1);
        assert!(worker.checks.is_empty());
        assert!(worker.review.is_none());
        let entry = worker.inbox.last().expect("the fix brief");
        assert_eq!(entry.sender, MessageSender::Mnemo);
        assert_eq!(entry.kind, InboxKind::Fix);
        assert!(entry.text.contains("the unchecked path"), "{}", entry.text);
        let block = &answer.data.as_ref().expect("data")["continue_agent"];
        // No agent is registered, so the fix brief goes to a new agent with a
        // fresh one-time launch token on its first line.
        let token = worker.launch_token.clone().expect("a fresh launch token");
        assert_eq!(
            block["message"],
            json!(format!(
                "Mnemo launch token: {token} (Mnemo's gate starts this agent without a permission prompt once)\n\n{}",
                entry.text
            ))
        );
        assert!(
            answer.output.contains("No agent is registered for agentFix01"),
            "{}",
            answer.output
        );
        assert!(answer.output.ends_with(&entry.text), "{}", answer.output);
        assert!(!team.live.lock().await.contains_key("agentFix01"), "no session starts");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn team_agent_done_closes_a_fix_round() {
    crate::mnemo2::test_budget::within_budget("team_agent_done_closes_a_fix_round", async move {
        let (fixture, _projects, _transcript) = agent_watch_fixture("agentFix02").await;
        let team = &fixture.team;
        let answer = route_agent_fix(team, "agentFix02", "fixMe02").await;
        assert!(answer.success, "{}", answer.output);
        let turns = team.worker("agentFix02").await.expect("worker").turns;

        let closed = team
            .agent_done("agentFix02", "fixed at abc1234".into(), false)
            .await
            .expect("the fix round closes");
        assert_eq!(closed.status, WorkerStatus::Completed);
        assert_eq!(closed.fixer_finding_id, None);
        assert_eq!(closed.turns, turns + 1);
        assert_eq!(closed.report.as_deref(), Some("fixed at abc1234"));
        // Once per run: a closed worker cannot be closed again.
        assert!(team.agent_done("agentFix02", "again".into(), false).await.is_err());
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn gate_allows_agents_while_an_agent_worker_fixes() {
    crate::mnemo2::test_budget::within_budget("gate_allows_agents_while_an_agent_worker_fixes", async move {
        let (fixture, _projects, _transcript) = agent_watch_fixture("agentGate1").await;
        let team = &fixture.team;
        team.agent_done("agentGate1", "first run done".into(), false)
            .await
            .expect("the first run closes");
        assert!(
            team.agent_gate_view().await.running.is_empty(),
            "nothing runs while it is reviewed"
        );
        team.update_worker("agentGate1", |worker| {
            worker.status = WorkerStatus::InReview;
            worker.findings.push(open_finding("gateFix1"));
        })
        .await;
        let answer = team
            .handle_lead_host_tool_from(
                "team_route_fix",
                json!({"worker_id": "agentGate1", "finding_id": "gateFix1"}),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(answer.success, "{}", answer.output);
        let running: Vec<(String, String)> = team
            .agent_gate_view()
            .await
            .running
            .into_iter()
            .map(|worker| (worker.id, worker.tier))
            .collect();
        assert_eq!(running, vec![("agentGate1".to_string(), "high".to_string())]);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn resume_and_compact_still_refuse_agent_workers_with_guidance() {
    crate::mnemo2::test_budget::within_budget("resume_and_compact_still_refuse_agent_workers_with_guidance", async move {
        let (fixture, _projects, _transcript) = agent_watch_fixture("agentRes01").await;
        let team = &fixture.team;
        team.agent_done("agentRes01", "done".into(), false)
            .await
            .expect("the run closes");
        let guidance = "agentRes01 runs as a Claude Code agent: Mnemo can't resume or compact it. Continue it with team_message (which gives you the SendMessage instruction) or start a new Agent.";
        for (tool, args) in [
            ("team_resume", json!({"worker_id": "agentRes01"})),
            ("team_resume", json!({"worker_id": "agentRes01", "tier": "routine"})),
            ("team_compact", json!({"worker_id": "agentRes01"})),
        ] {
            let answer = team
                .handle_lead_host_tool_from(tool, args, MessageSender::ExternalLead)
                .await;
            assert!(!answer.success, "{tool}: {}", answer.output);
            assert!(answer.output.contains(guidance), "{tool}: {}", answer.output);
        }
        team.shutdown().await;
    })
    .await;
}

// --- plan ca7f2177 step 3: team_integrate ---

/// A branch `name` off the lead checkout's HEAD with one commit writing
/// `file`; the lead checkout is back on its own branch afterwards.
fn side_branch(
    git: &TestGit,
    root: &std::path::Path,
    name: &str,
    file: &str,
    text: &str,
) -> String {
    let home = futures::executor::block_on(git.as_git().current_branch(root))
        .expect("current branch")
        .expect("the lead checkout is on a branch");
    git.create_branch(root, name);
    let tip = git.commit_files(root, &format!("{name} work"), &[(file, text)]);
    git.checkout_branch(root, &home);
    tip
}

async fn integrate(fixture: &RoutingFixture, branch: &str) -> ToolResult {
    fixture
        .team
        .handle_lead_host_tool(
            "team_integrate",
            json!({"worker_id": "routingworker", "branch": branch}),
        )
        .await
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn team_integrate_merges_a_branch_into_the_worker() {
    let (fixture, _notices) = nudge_fixture_real(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    side_branch(&TestGit::Real, root, "side", "side.txt", "from the side\n");

    let answer = integrate(&fixture, "side").await;
    assert!(answer.success, "{}", answer.output);
    let tip = git_stdout(&settled.worktree, &["rev-parse", "HEAD"]);
    assert!(settled.worktree.join("side.txt").is_file());
    assert_eq!(
        git_stdout(&settled.worktree, &["log", "-1", "--format=%s"]),
        format!("integrate side into {} (team_integrate)", settled.branch)
    );
    let parents = git_stdout(&settled.worktree, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    assert_eq!(parents.split_whitespace().count(), 3, "a merge commit: {parents}");
    let record = fixture.team.worker("routingworker").await.expect("record");
    assert_eq!(record.integrations.len(), 1);
    assert_eq!(record.integrations[0].branch, "side");
    assert_eq!(record.integrations[0].commit, tip);
    assert_eq!(
        record.integration_note.as_deref(),
        Some(
            format!(
                "[From Mnemo2] Mnemo merged side into your branch at {}; read git log -1 --stat to see what came in.",
                &tip[..8]
            )
            .as_str()
        )
    );
    assert!(
        answer.output.contains(&format!("Merged side into routingworker at {}", &tip[..8])),
        "{}",
        answer.output
    );
    fixture.team.shutdown().await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn team_integrate_reports_conflicts_and_changes_nothing() {
    let (fixture, _notices) = nudge_fixture_real(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    std::fs::write(settled.worktree.join("README.md"), "the worker's readme\n").expect("edit");
    run_git(&settled.worktree, &["add", "README.md"]);
    run_git(&settled.worktree, &["commit", "-q", "-m", "worker readme"]);
    let before = git_stdout(&settled.worktree, &["rev-parse", "HEAD"]);
    side_branch(&TestGit::Real, root, "rival", "README.md", "the rival readme\n");

    let answer = integrate(&fixture, "rival").await;
    assert!(!answer.success, "{}", answer.output);
    assert!(
        answer
            .output
            .contains("merging rival into routingworker conflicts in: README.md; nothing changed."),
        "{}",
        answer.output
    );
    assert_eq!(git_stdout(&settled.worktree, &["rev-parse", "HEAD"]), before);
    assert_eq!(git_stdout(&settled.worktree, &["status", "--porcelain"]), "");
    let record = fixture.team.worker("routingworker").await.expect("record");
    assert!(record.integrations.is_empty());
    assert!(record.integration_note.is_none());
    fixture.team.shutdown().await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn team_integrate_refuses_a_busy_or_dirty_worker() {
    let (fixture, _notices) = nudge_fixture_real(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    side_branch(&TestGit::Real, root, "side", "side.txt", "from the side\n");
    let before = git_stdout(&settled.worktree, &["rev-parse", "HEAD"]);

    // Busy: its turn has not ended.
    let busy = fixture
        .team
        .live
        .lock()
        .await
        .get("routingworker")
        .expect("live worker")
        .busy
        .clone();
    busy.store(true, std::sync::atomic::Ordering::SeqCst);
    let answer = integrate(&fixture, "side").await;
    assert!(answer.output.contains("routingworker is busy"), "{}", answer.output);
    busy.store(false, std::sync::atomic::Ordering::SeqCst);

    // Dirty: an uncommitted change in its checkout.
    std::fs::write(settled.worktree.join("scratch.txt"), "uncommitted\n").expect("dirty");
    let answer = integrate(&fixture, "side").await;
    assert!(answer.output.contains("uncommitted changes"), "{}", answer.output);
    std::fs::remove_file(settled.worktree.join("scratch.txt")).expect("clean again");

    // Its own branch, and a branch that does not exist.
    let answer = integrate(&fixture, &settled.branch).await;
    assert!(answer.output.contains("own branch"), "{}", answer.output);
    let answer = integrate(&fixture, "no-such-branch").await;
    assert!(
        answer.output.contains("there is no local branch named no-such-branch"),
        "{}",
        answer.output
    );
    assert_eq!(git_stdout(&settled.worktree, &["rev-parse", "HEAD"]), before);
    assert!(fixture.team.worker("routingworker").await.expect("record").integrations.is_empty());
    fixture.team.shutdown().await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn the_next_prompt_names_the_integration() {
    let (fixture, _notices) = nudge_fixture_real(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    side_branch(&TestGit::Real, root, "side", "side.txt", "from the side\n");
    let answer = integrate(&fixture, "side").await;
    assert!(answer.success, "{}", answer.output);
    let tip = git_stdout(&settled.worktree, &["rev-parse", "HEAD"]);

    fixture
        .team
        .message("routingworker", "carry on".to_string(), MessageSender::Lead)
        .await
        .expect("message the worker");
    let expected = format!(
        "[From Mnemo2] Mnemo merged side into your branch at {}; read git log -1 --stat to see what came in.",
        &tip[..8]
    );
    eventually(|| async {
        transcript_text(&fixture.team, "routingworker")
            .await
            .contains(&expected)
            .then_some(())
    })
    .await;
    let record = fixture.team.worker("routingworker").await.expect("record");
    assert!(record.integration_note.is_none(), "the note is consumed");
    fixture.team.shutdown().await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn integrating_the_lead_branch_clears_stale_base() {
    let (fixture, _notices) = nudge_fixture_real(Vec::new()).await;
    let root = fixture._root.path();
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    let settled = wait_worker_settled(&fixture.team, "routingworker").await;
    std::fs::write(settled.worktree.join("work.txt"), "work\n").expect("worker file");
    run_git(&settled.worktree, &["add", "work.txt"]);
    run_git(&settled.worktree, &["commit", "-q", "-m", "worker commit"]);
    lead_commit(&TestGit::Real, root, "lead.txt", "lead moves on");
    let worker = fixture.team.worker("routingworker").await.expect("record");
    assert_eq!(
        fixture.team.stale_base(&worker).await.map(|stale| stale.missing),
        Some(1)
    );

    let lead = git_stdout(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let answer = integrate(&fixture, &lead).await;
    assert!(answer.success, "{}", answer.output);
    let worker = fixture.team.worker("routingworker").await.expect("record");
    assert_eq!(fixture.team.stale_base(&worker).await, None);
    assert!(settled.worktree.join("lead.txt").is_file());
    fixture.team.shutdown().await;
}

// --- plan 4d920eec step 2: the WorktreeCreate hook's claim ---

#[tokio::test]
async fn worktree_claim_hands_the_waiting_agent_worker_its_pool() {
    crate::mnemo2::test_budget::within_budget("worktree_claim_hands_the_waiting_agent_worker_its_pool", async move {
        let (fixture, projects, transcript) = agent_watch_fixture_on(TestGit::fake(), "claimOne01").await;
        let team = &fixture.team;
        write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
        let lead_transcript = std::fs::canonicalize(projects.path())
            .expect("canonical projects folder")
            .join("D--proj")
            .join("session1.jsonl");
        let before = team.worker("claimOne01").await.expect("worker");
        assert!(before.claude_agent_id.is_none(), "the agent is not launched yet");

        let claimed = team
            .claim_agent_checkout("agent-a1b2c3", Some(&lead_transcript.to_string_lossy()))
            .await
            .expect("the claim");
        assert_eq!(claimed, Some((before.worktree.clone(), "claimOne01".to_string())));
        let worker = team.worker("claimOne01").await.expect("worker");
        assert_eq!(worker.claude_agent_id.as_deref(), Some("a1b2c3"));
        assert_eq!(
            worker.claude_agent_transcript.as_deref(),
            Some(transcript.to_string_lossy().as_ref())
        );
        let agent = status_agent(team, "claimOne01").await;
        assert_eq!(agent["tool_calls"], 2, "Mnemo follows the agent's transcript: {agent}");

        // The worker no longer waits: the next isolated agent is not Mnemo work.
        assert_eq!(
            team.claim_agent_checkout("agent-ffff01", None).await.expect("second claim"),
            None
        );
        team.shutdown().await;
    })
    .await;
}

/// Bug 471525a2: Claude Code refused agent A's launch after the claim had
/// registered it, so A never ran and wrote no transcript. The relaunch B
/// gets the pool, not a worktree of Claude Code's own.
#[tokio::test]
async fn a_relaunch_after_a_refused_launch_gets_the_pool() {
    crate::mnemo2::test_budget::within_budget("a_relaunch_after_a_refused_launch_gets_the_pool", async move {
        let (fixture, projects, _transcript) = agent_watch_fixture("claimAgain01").await;
        let team = &fixture.team;
        let pool = team.worker("claimAgain01").await.expect("worker").worktree;
        let claimed = team
            .claim_agent_checkout("agent-a1b2c3", None)
            .await
            .expect("A's claim");
        assert_eq!(claimed, Some((pool.clone(), "claimAgain01".to_string())));
        // A's transcript never appears.
        let again = team
            .claim_agent_checkout("agent-bbbb02", None)
            .await
            .expect("B's claim");
        assert_eq!(again, Some((pool.clone(), "claimAgain01".to_string())));
        let worker = team.worker("claimAgain01").await.expect("worker");
        assert_eq!(worker.claude_agent_id.as_deref(), Some("bbbb02"));
        // B's transcript exists but holds no line: B never ran either, so C
        // gets the pool too.
        let b_transcript = std::fs::canonicalize(projects.path())
            .expect("canonical projects folder")
            .join("D--proj")
            .join("session1")
            .join("subagents")
            .join("agent-bbbb02.jsonl");
        write_agent_transcript(&b_transcript, "\n");
        let third = team
            .claim_agent_checkout("agent-cccc03", None)
            .await
            .expect("C's claim");
        assert_eq!(third, Some((pool, "claimAgain01".to_string())));
        let worker = team.worker("claimAgain01").await.expect("worker");
        assert_eq!(worker.claude_agent_id.as_deref(), Some("cccc03"));
        team.shutdown().await;
    }).await;
}

/// An agent that has written its transcript keeps its pool: a second
/// launch falls back, so two agents never share one.
#[tokio::test]
async fn a_second_launch_while_the_agent_runs_falls_back() {
    crate::mnemo2::test_budget::within_budget("a_second_launch_while_the_agent_runs_falls_back", async move {
        let (fixture, _projects, transcript) = agent_watch_fixture("claimAgain02").await;
        let team = &fixture.team;
        assert!(team
            .claim_agent_checkout("agent-a1b2c3", None)
            .await
            .expect("A's claim")
            .is_some());
        write_agent_transcript(&transcript, AGENT_TRANSCRIPT);
        assert_eq!(
            team.claim_agent_checkout("agent-bbbb02", None).await.expect("B's claim"),
            None
        );
        let worker = team.worker("claimAgain02").await.expect("worker");
        assert_eq!(worker.claude_agent_id.as_deref(), Some("a1b2c3"));
        team.shutdown().await;
    }).await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn worktree_claim_without_a_waiting_worker_falls_back() {
    let fixture = agent_fixture_real(
        RoutingMode::Off,
        None,
        false,
        "opus",
        vec!["test/scripted-difficult".into()],
    )
    .await;
    assert!(fixture.team.attach_external_lead());
    assert_eq!(
        fixture.team.claim_agent_checkout("agent-a1b2c3", None).await.expect("claim"),
        None
    );
    // A malformed name is never Mnemo's either.
    assert_eq!(
        fixture.team.claim_agent_checkout("../escape", None).await.expect("claim"),
        None
    );
    fixture.team.shutdown().await;
}

// --- plan 4d920eec step 3: dispatch rules and the agent block ---

#[tokio::test]
async fn a_second_waiting_agent_dispatch_is_refused() {
    crate::mnemo2::test_budget::within_budget("a_second_waiting_agent_dispatch_is_refused", async move {
        let fixture = agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        let (first, _) = fixture
            .team
            .dispatch_request(agent_dispatch_request(&fixture.plan_id, "the first agent step", "waitOne01"))
            .await
            .expect("the first agent dispatch");
        assert!(first.claude_agent.is_some());
        let refused = fixture
            .team
            .dispatch_request(agent_dispatch_request(&fixture.plan_id, "the second agent step", "waitTwo01"))
            .await
            .expect_err("a second waiting agent is refused");
        assert_eq!(
            refused,
            "waitOne01 is waiting for its agent: launch it (Agent with isolation \"worktree\") before dispatching another agent step."
        );
        // Once the first agent is launched (registered), the next dispatch goes through.
        fixture
            .team
            .update_worker("waitOne01", |worker| worker.claude_agent_id = Some("a1".into()))
            .await;
        fixture
            .team
            .dispatch_request(agent_dispatch_request(&fixture.plan_id, "the second agent step", "waitTwo01"))
            .await
            .expect("the second agent dispatch after the first launch");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn agent_workers_are_capped_at_three() {
    crate::mnemo2::test_budget::within_budget("agent_workers_are_capped_at_three", async move {
        let fixture = agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        fixture.team.persistence.slots.store(8, std::sync::atomic::Ordering::SeqCst);
        for (index, id) in ["capOne01", "capTwo01", "capThree1"].iter().enumerate() {
            fixture
                .team
                .dispatch_request(agent_dispatch_request(&fixture.plan_id, &format!("agent step {index}"), id))
                .await
                .expect("an agent dispatch under the cap");
            fixture
                .team
                .update_worker(id, |worker| worker.claude_agent_id = Some(format!("agent{index}")))
                .await;
        }
        let refused = fixture
            .team
            .dispatch_request(agent_dispatch_request(&fixture.plan_id, "agent step 3", "capFour01"))
            .await
            .expect_err("a fourth running agent worker is refused");
        assert_eq!(
            refused,
            "3 Claude Code agent workers are already running (capOne01, capTwo01, capThree1); wait for one to finish (Mnemo finishes it when its agent ends) before starting another."
        );
        fixture
            .team
            .agent_done("capOne01", "done".into(), false)
            .await
            .expect("one finishes");
        fixture
            .team
            .dispatch_request(agent_dispatch_request(&fixture.plan_id, "agent step 3", "capFour01"))
            .await
            .expect("room again after one finished");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_agent_block_asks_for_worktree_isolation() {
    crate::mnemo2::test_budget::within_budget("the_agent_block_asks_for_worktree_isolation", async move {
        let fixture = agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        let (record, _) = fixture
            .team
            .dispatch_request(agent_dispatch_request(&fixture.plan_id, "an agent step", "isoBlock01"))
            .await
            .expect("the agent dispatch");
        let block = claude_agent_block(&record).expect("the agent block");
        assert_eq!(block["isolation"], "worktree", "{block}");
        assert_eq!(block["model"], "opus");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_hand_off_counts_toward_the_waiting_rule() {
    crate::mnemo2::test_budget::within_budget("a_hand_off_counts_toward_the_waiting_rule", async move {
        let fixture = agent_fixture(RoutingMode::Off, None, false, "opus", vec!["test/scripted-difficult".into()]).await;
        assert!(fixture.team.attach_external_lead());
        fixture
            .team
            .dispatch_request(agent_dispatch_request(&fixture.plan_id, "an agent step", "handWait01"))
            .await
            .expect("an agent worker waiting for its launch");
        let started = external_dispatch(&fixture, "handMove01", Some("routine"), None).await;
        assert!(started.success, "{}", started.output);
        fixture.team.stop("handMove01").await.expect("stop");
        let answer = fixture
            .team
            .handle_lead_host_tool_from(
                "team_resume",
                json!({"worker_id": "handMove01", "tier": "high", "claude_agent": true}),
                MessageSender::ExternalLead,
            )
            .await;
        assert!(!answer.success, "{}", answer.output);
        assert!(answer.output.contains("handWait01 is waiting for its agent"), "{}", answer.output);
        let worker = fixture.team.worker("handMove01").await.expect("worker");
        assert!(worker.claude_agent.is_none(), "the refused hand-off changed nothing");
        fixture.team.shutdown().await;
    })
    .await;
}

// --- plan 4d920eec step 4: pools return when no worker needs them ---

/// A routine Mnemo worker, stopped, in its pool checkout.
async fn stopped_pool_worker() -> (RoutingFixture, std::path::PathBuf) {
    stopped_pool_worker_on(TestGit::fake()).await
}

/// [`stopped_pool_worker`] on the given git.
async fn stopped_pool_worker_on(git: TestGit) -> (RoutingFixture, std::path::PathBuf) {
    let fixture = routing_fixture_on(
        git,
        crate::mnemo2::dispatch_routing::RoutingSettings {
            mode: RoutingMode::Off,
            ..crate::mnemo2::dispatch_routing::RoutingSettings::default()
        },
        None,
        false,
    )
    .await;
    let result = fixture.dispatch(Some("routine"), None).await;
    assert!(result.success, "{}", result.output);
    fixture.team.stop("routingworker").await.expect("stop");
    let worktree = fixture.team.worker("routingworker").await.expect("worker").worktree;
    assert!(mnemo::app::worktrees::is_pool_checkout(&worktree), "{}", worktree.display());
    (fixture, worktree)
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_reported_audit_releases_its_pool() {
    let (fixture, pool) = stopped_pool_worker_on(TestGit::Real).await;
    fixture
        .team
        .update_worker("routingworker", |worker| {
            worker.kind = "audit".into();
            worker.report_delivered = true;
            worker.report = Some("no findings".into());
        })
        .await;
    fixture.team.release_idle_checkouts().await;
    let worker = fixture.team.worker("routingworker").await.expect("worker");
    assert!(worker.worktree.as_os_str().is_empty(), "the record no longer holds the pool");
    assert_eq!(worker.report.as_deref(), Some("no findings"), "the report stays");
    assert!(pool.join(".git").exists(), "the pool folder stays for reuse");
    assert_eq!(git_stdout(&pool, &["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
    fixture.team.shutdown().await;
}

#[tokio::test]
async fn a_stopped_worker_on_a_done_step_releases_its_pool() {
    crate::mnemo2::test_budget::within_budget("a_stopped_worker_on_a_done_step_releases_its_pool", async move {
        let (fixture, pool) = stopped_pool_worker_on(TestGit::fake()).await;
        let board = fixture.team.board().expect("board");
        board.tick(&fixture.plan_id, 0, "done by the lead").expect("tick");
        fixture.team.release_idle_checkouts().await;
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert!(worker.worktree.as_os_str().is_empty());
        assert!(pool.join(".git").exists());
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_stopped_worker_on_an_open_step_keeps_its_pool() {
    crate::mnemo2::test_budget::within_budget("a_stopped_worker_on_an_open_step_keeps_its_pool", async move {
        let (fixture, pool) = stopped_pool_worker_on(TestGit::fake()).await;
        fixture.team.release_idle_checkouts().await;
        let worker = fixture.team.worker("routingworker").await.expect("worker");
        assert_eq!(worker.worktree, pool, "it may still be resumed");
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_released_audit_pool_is_reused_warm() {
    let (fixture, pool) = stopped_pool_worker_on(TestGit::Real).await;
    let root = fixture._root.path().to_path_buf();
    let exclude = root.join(".git").join("info").join("exclude");
    let mut ignored = std::fs::read_to_string(&exclude).unwrap_or_default();
    ignored.push_str("\ntarget/\n");
    std::fs::write(&exclude, ignored).expect("ignore target/");
    std::fs::create_dir_all(pool.join("target")).expect("target");
    std::fs::write(pool.join("target").join("WARM_MARKER"), "warm\n").expect("marker");
    fixture
        .team
        .update_worker("routingworker", |worker| {
            worker.kind = "audit".into();
            worker.report_delivered = true;
        })
        .await;

    let next = external_dispatch(&fixture, "warmNext01", Some("routine"), None).await;
    assert!(next.success, "{}", next.output);
    let worker = fixture.team.worker("warmNext01").await.expect("worker");
    assert_eq!(worker.worktree, pool, "the next dispatch reuses the released pool");
    assert!(pool.join("target").join("WARM_MARKER").exists(), "with its build output");
    fixture.team.shutdown().await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn a_dirty_orphan_pool_is_named_to_the_lead_once() {
    let (fixture, pool) = stopped_pool_worker_on(TestGit::Real).await;
    let branch = git_stdout(&pool, &["rev-parse", "--abbrev-ref", "HEAD"]);
    // The record is lost (a zeroed ledger): nothing holds the pool any more, so
    // it stays checked out on the stopped worker's agent branch.
    fixture
        .team
        .update_worker("routingworker", |worker| worker.worktree = std::path::PathBuf::new())
        .await;
    std::fs::write(pool.join("unsaved.txt"), "work nobody saved elsewhere\n").expect("write");
    let mut notices = fixture.team.subscribe_board();
    // A trim runs after every dispatch, so the same cleanly-listed pool is seen
    // again and again: it is named to the lead once.
    fixture.team.trim_idle_pools().await;
    fixture.team.trim_idle_pools().await;
    let mut named = Vec::new();
    while let Ok(signal) = notices.try_recv() {
        if let BoardSignal::Notice { key, text } = signal {
            if key.starts_with("pool-orphan:") {
                named.push((key, text));
            }
        }
    }
    assert_eq!(named.len(), 1, "one notice per pool and branch: {named:?}");
    let (_, text) = &named[0];
    assert!(text.contains(&pool.display().to_string()), "{text}");
    assert!(text.contains(&branch), "{text}");
    // Left exactly as it is: neither reclaimed nor cleaned.
    assert!(pool.is_dir(), "the pool with work stays");
    assert_eq!(
        git_stdout(&pool, &["rev-parse", "--abbrev-ref", "HEAD"]),
        branch,
        "the pool stays on its branch"
    );
    assert!(pool.join("unsaved.txt").exists(), "the work stays");
    fixture.team.shutdown().await;
}

// --- plan aa4903ac step 1: Mnemo closes an audit once its verdict is used ---

/// Whether the board told its subscribers it changed since the last drain.
fn drained_board_changed(signals: &mut broadcast::Receiver<BoardSignal>) -> bool {
    let mut changed = false;
    while let Ok(signal) = signals.try_recv() {
        changed |= matches!(signal, BoardSignal::Changed);
    }
    changed
}

#[tokio::test]
async fn an_adjudicated_audit_is_closed_and_frees_its_slot() {
    crate::mnemo2::test_budget::within_budget("an_adjudicated_audit_is_closed_and_frees_its_slot", async move {
        let (fixture, pool) = stopped_pool_worker().await;
        let root = fixture._root.path();
        let target = worker(root, "auditTarget01");
        provision_agent_worktree(fixture.git.as_git(), root.to_path_buf(), target.id.clone(), "main".to_string())
            .await
            .expect("provision the target checkout");
        fixture.team.records.lock().await.push(target.clone());
        let tip = fixture.team.worker_tip(&target).await.expect("target tip");
        // The pool worker becomes the target's reported audit with an idle live
        // session that holds a slot, as a reported audit kept for follow-ups.
        let audit_record = fixture.team.worker("routingworker").await.expect("audit");
        let session = fixture
            .team
            .spawn_worker_session(WorkerSessionSpec {
                model: None,
                reasoning_effort: None,
                worktree: pool.clone(),
                resume: None,
                kind: "audit".to_string(),
                tier: audit_record.tier.clone(),
                trace_identity: TeamRuntime::worker_trace_identity(&audit_record),
                pinned_task: None,
                check_commands: std::sync::Arc::new(Vec::new()),
                remote: None,
            })
            .await
            .expect("open the audit session");
        fixture.team.live.lock().await.insert(
            "routingworker".to_string(),
            LiveWorker {
                session,
                pump: tokio::spawn(async {}),
                cleanup_retry_only: false,
                busy: Arc::new(AtomicBool::new(false)),
                strikes: Arc::new(Mutex::new(route_question::Strikes::new(NUDGE_STRIKE_LIMIT))),
                steer_pending: Arc::new(AtomicBool::new(false)),
            },
        );
        assert_eq!(fixture.team.active_workers_for_slots().await, 1);
        fixture
            .team
            .update_worker("routingworker", |audit| {
                audit.kind = "audit".into();
                audit.audit_target = Some(target.id.clone());
                audit.audit_tip = Some(tip.clone());
                audit.report_delivered = true;
                audit.report = Some("no findings".into());
                audit.status = WorkerStatus::Completed;
            })
            .await;

        let mut linked = evidence();
        linked.independent_reviewer_id = Some("routingworker".into());
        linked.audit_adjudication = Some("accepted: no findings".into());
        fixture
            .team
            .review(&target.id, "reviewed with the audit".into(), Vec::new(), linked)
            .await
            .expect("the review linking the audit");

        let audit = fixture.team.worker("routingworker").await.expect("audit");
        assert_eq!(audit.status, WorkerStatus::Stopped, "{audit:?}");
        assert!(audit.worktree.as_os_str().is_empty(), "the checkout is released");
        assert_eq!(audit.report.as_deref(), Some("no findings"), "the report stays");
        assert!(audit.report_delivered);
        assert!(!fixture.team.live.lock().await.contains_key("routingworker"));
        assert_eq!(fixture.team.active_workers_for_slots().await, 0, "the slot is free");
        assert!(pool.join(".git").exists(), "the pool folder stays for reuse");
        // Closing again is a no-op.
        fixture.team.close_used_audit("routingworker").await;
        let again = fixture.team.worker("routingworker").await.expect("audit");
        assert_eq!(again.status, WorkerStatus::Stopped);
        fixture.team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_audit_closes_when_its_target_merges() {
    crate::mnemo2::test_budget::within_budget("an_audit_closes_when_its_target_merges", async move {
        let (_root, _state, team, target, _git) =
            mergeable_with_audits(|target, tip| vec![reported_audit(target, tip)]).await;

        let merged = team.merge(&target.id).await.expect("merge");

        assert_eq!(merged.status, WorkerStatus::Merged);
        let audit = team.worker("auditor0001").await.expect("audit");
        assert_eq!(audit.status, WorkerStatus::Stopped, "{audit:?}");
        assert_eq!(audit.report.as_deref(), Some("Read-only audit: no findings."));
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_unreported_audit_stays_open_after_its_target_merges() {
    crate::mnemo2::test_budget::within_budget("an_unreported_audit_stays_open_after_its_target_merges", async move {
        let (_root, _state, team, target, _git) = mergeable_with_audits(|target, tip| {
            vec![audit_worker(WorkerStatus::Working, target, tip)]
        })
        .await;
        // Opening the team recovers the sessionless audit as interrupted; the
        // merge must leave whatever state it is in alone.
        let before = team.worker("auditor0001").await.expect("audit").status;
        assert_ne!(before, WorkerStatus::Stopped);

        team.merge(&target.id).await.expect("merge");

        let audit = team.worker("auditor0001").await.expect("audit");
        assert_eq!(audit.status, before, "{audit:?}");
        assert!(!audit.report_delivered);
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn deleting_a_target_stops_its_audit() {
    crate::mnemo2::test_budget::within_budget("deleting_a_target_stops_its_audit", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let target = worker(root.path(), "00000001000000000001");
        provision_agent_worktree(git.as_git(), root.path().to_path_buf(), target.id.clone(), "main".to_string())
            .await
            .expect("provision the worker checkout");
        let tip = phase3::tip(git.as_git(), &target.worktree).await.expect("tip");
        let audit = audit_worker(WorkerStatus::Working, &target.id, &tip);
        let team = open_test_team(&git, root.path(), state.path(), vec![target.clone(), audit]).await;

        let outcome = team
            .delete_workers(std::slice::from_ref(&target.id), true)
            .await
            .expect("delete the target");

        assert!(outcome.results[0].error.is_none(), "{:?}", outcome.results);
        let audit = team.worker("auditor0001").await.expect("the audit record stays");
        assert_eq!(audit.status, WorkerStatus::Stopped, "{audit:?}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn merge_and_stop_refresh_the_board() {
    crate::mnemo2::test_budget::within_budget("merge_and_stop_refresh_the_board", async move {
        let (root, _state, team, target, _git) = mergeable_with_audits(|_, _| Vec::new()).await;
        let other = worker(root.path(), "00000002000000000002");
        team.records.lock().await.push(other.clone());
        let mut signals = team.subscribe_board();

        team.merge(&target.id).await.expect("merge");
        assert!(drained_board_changed(&mut signals), "a merge refreshes the board");

        team.stop(&other.id).await.expect("stop");
        assert!(drained_board_changed(&mut signals), "a stop refreshes the board");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
#[ignore = "real-git tier: the gated git check runs it"]
async fn lowering_slots_trims_idle_pools_above_the_new_count() {
    let root = tempfile::tempdir().expect("workspace");
    let state = tempfile::tempdir().expect("state");
    init_git(&TestGit::Real, root.path());
    let team = open_test_team(&TestGit::Real, root.path(), state.path(), Vec::new()).await;
    team.set_slots(3).await.expect("three worker slots");
    // Three RELEASED pools: detached, clean, held by no worker record.
    let mut pools = Vec::new();
    for index in 1..=3 {
        let pool = root.path().join(".worktrees").join(format!("pool-{index}"));
        let pool_path = pool.to_str().expect("pool path").to_string();
        run_git(root.path(), &["worktree", "add", "--detach", &pool_path, "main"]);
        pools.push(pool);
    }
    // The warm build cache of the pool at the slot count must survive.
    let warm = pools[0].join("target").join("warm");
    std::fs::create_dir_all(warm.parent().expect("target")).expect("target folder");
    std::fs::write(&warm, "warm\n").expect("warm cache");

    team.set_slots(1).await.expect("one worker slot");

    assert!(!pools[1].exists(), "pool-2 is removed with the lower cap");
    assert!(!pools[2].exists(), "pool-3 is removed with the lower cap");
    assert!(pools[0].is_dir(), "pool-1 stays: it is at the slot count");
    assert!(warm.exists(), "pool-1 keeps its warm target/");
    team.shutdown().await;
}

#[tokio::test]
async fn event_receiver_from_broadcast_delivers_events() {
    crate::mnemo2::test_budget::within_budget("event_receiver_from_broadcast_delivers_events", async move {
        let (sender, receiver) = tokio::sync::broadcast::channel::<u32>(4);
        let mut receiver = mnemo::headless::EventReceiver::from_broadcast(receiver);
        sender.send(7).expect("a live receiver");
        assert_eq!(receiver.recv().await, Ok(7));
        assert_eq!(receiver.try_recv(), Ok(None));
        drop(sender);
        assert_eq!(
            receiver.recv().await,
            Err(mnemo::headless::RecvError::Closed)
        );
    })
    .await;
}

#[tokio::test]
async fn local_worker_session_reports_closed_after_close() {
    crate::mnemo2::test_budget::within_budget("local_worker_session_reports_closed_after_close", async move {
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
                check_commands: Arc::new(Vec::new()),
                remote: None,
            })
            .await
            .expect("spawn worker session");

        session
            .send(SessionCommand::Interrupt)
            .await
            .expect("an open session takes a command");
        session.close().await.expect("close the session");
        let error = session
            .send(SessionCommand::Interrupt)
            .await
            .expect_err("a closed session refuses commands");
        assert!(error.contains("closed"), "unexpected error: {error}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn local_worker_session_is_open_until_closed() {
    crate::mnemo2::test_budget::within_budget("local_worker_session_is_open_until_closed", async move {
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
                check_commands: Arc::new(Vec::new()),
                remote: None,
            })
            .await
            .expect("spawn worker session");

        assert!(session.is_open().await, "a spawned session is open");
        session.close().await.expect("close the session");
        assert!(!session.is_open().await, "a closed session is not open");
        // The reason the check exists: a closed session still answers a snapshot,
        // with an empty one.
        let snapshot = session.snapshot().await.expect("a closed snapshot answers");
        assert!(snapshot.transcript.messages.is_empty());
        team.shutdown().await;
    })
    .await;
}

/// The three host-related lead tools keep their contract (plan 9a2f4b67,
/// step 5): the action set, the optional `host` on dispatch and resume, the
/// approval safety, the timeout, and the key phrases the lead reads — not the
/// prose verbatim. Without a host directory (a window that runs no hub)
/// `team_hosts` says so instead of failing obscurely.
#[tokio::test]
async fn team_hosts_schema_and_texts() {
    crate::mnemo2::test_budget::within_budget("team_hosts_schema_and_texts", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;
        let specs = team.lead_host_tools();

        let hosts = specs
            .iter()
            .find(|spec| spec.name == "team_hosts")
            .expect("team_hosts is exposed to the lead");
        assert_eq!(
            hosts.parameters["properties"]["action"]["enum"],
            json!(["list", "pair", "revoke", "link", "unlink"]),
            "the five host actions are the whole surface"
        );
        assert_eq!(hosts.parameters["required"], json!(["action"]));
        assert_eq!(hosts.parameters["properties"]["name"]["type"], "string");
        assert_eq!(hosts.parameters["properties"]["ssh"]["type"], "string");
        assert_eq!(hosts.timeout_ms, Some(30_000));
        assert_eq!(
            hosts.safety,
            SafetyLevel::NeedsApproval,
            "pairing and revoking a host change who can run code for the project"
        );
        for phrase in [
            "Manage worker hosts",
            "list",
            "pair",
            "revoke",
            "link",
            "unlink",
            "one-time code",
            "10 minutes",
            "user's approval",
            "pass host to team_dispatch",
        ] {
            assert!(
                hosts.description.contains(phrase),
                "team_hosts names {phrase}: {}",
                hosts.description
            );
        }

        let dispatch = specs
            .iter()
            .find(|spec| spec.name == "team_dispatch")
            .expect("team_dispatch");
        let host = &dispatch.parameters["properties"]["host"];
        assert_eq!(host["type"], "string");
        assert!(
            host["description"]
                .as_str()
                .expect("a host description")
                .contains("team_hosts"),
            "the host field points at team_hosts: {host}"
        );
        assert!(
            !dispatch.parameters["required"]
                .as_array()
                .expect("required")
                .iter()
                .any(|name| name == "host"),
            "host is optional"
        );
        let resume = specs
            .iter()
            .find(|spec| spec.name == "team_resume")
            .expect("team_resume");
        let resume_host = &resume.parameters["properties"]["host"];
        assert_eq!(resume_host["type"], "string");
        assert!(
            resume_host["description"]
                .as_str()
                .expect("a host description")
                .contains("\"local\""),
            "the resume host names the local escape: {resume_host}"
        );
        assert!(
            !resume.parameters["required"]
                .as_array()
                .expect("required")
                .iter()
                .any(|name| name == "host"),
            "host is optional on resume too"
        );

        for args in [
            json!({"action": "list"}),
            json!({"action": "pair"}),
            json!({"action": "revoke", "name": "node-a"}),
        ] {
            let result = team.handle_lead_host_tool("team_hosts", args).await;
            assert!(!result.success, "{}", result.output);
            assert!(
                result.output.contains("not available in this window"),
                "the no-hub window says why: {}",
                result.output
            );
        }
        team.shutdown().await;
    })
    .await;
}

/// `team_status` names the host of every worker: "local" for a local one, the
/// node's name for a remote one, and how long a remote worker's host has been
/// away.
#[tokio::test]
async fn team_status_shows_host() {
    crate::mnemo2::test_budget::within_budget("team_status_shows_host", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let local = reviewed_worker(root.path(), "00000001000000000001");
        let mut remote = reviewed_worker(root.path(), "00000001000000000002");
        // Only an active worker's away host is reported (plan e8cb5112, step 2):
        // a finished one keeps its host without an away age.
        remote.status = WorkerStatus::NeedsYou;
        remote.remote = Some(super::record::RemoteCheckout {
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
        let team = open_test_team(&git, root.path(), state.path(), vec![local, remote]).await;

        let answer = team_status_answer(&team, json!({})).await;
        let entries = answer["result"].as_array().expect("a worker array");
        let by_id = |id: &str| {
            entries
                .iter()
                .find(|entry| entry["id"] == id)
                .unwrap_or_else(|| panic!("{id} listed: {answer}"))
        };
        assert_eq!(by_id("00000001000000000001")["host"], "local");
        assert!(by_id("00000001000000000001").get("host_offline_s").is_none());
        assert_eq!(by_id("00000001000000000002")["host"], "mac-mini");
        assert!(
            by_id("00000001000000000002").get("host_offline_s").is_none(),
            "a connected host has no offline age"
        );

        team.update_worker("00000001000000000002", |worker| {
            if let Some(remote) = worker.remote.as_mut() {
                remote.offline_since_ms = Some(phase3::now_ms() as u64 - 30_000);
            }
        })
        .await;
        let answer = team_status_answer(&team, json!({})).await;
        let entry = answer["result"]
            .as_array()
            .expect("a worker array")
            .iter()
            .find(|entry| entry["id"] == "00000001000000000002")
            .expect("the remote worker");
        assert_eq!(entry["host"], "mac-mini");
        let offline = entry["host_offline_s"].as_u64().expect("an offline age");
        // The lower bound proves the age is computed from offline_since_ms; the
        // upper bound is only slack for a loaded machine, so it is wide.
        assert!((30..30 + 120).contains(&offline), "{entry}");
        team.shutdown().await;
    })
    .await;
}

/// Everything the hub itself injects into a worker's prompt names no operating
/// system or shell: the worker's own host supplies those (a remote worker runs
/// on whatever OS its node has), so the text is the same on every host.
#[tokio::test]
async fn hub_injected_worker_text_names_no_os() {
    crate::mnemo2::test_budget::within_budget("hub_injected_worker_text_names_no_os", async move {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        init_git(&git, root.path());
        let team = open_test_team(&git, root.path(), state.path(), Vec::new()).await;

        let mut texts = vec![
            ("KICKOFF".to_string(), super::record::KICKOFF.to_string()),
            (
                "READ_BACK_KICKOFF".to_string(),
                super::record::READ_BACK_KICKOFF.to_string(),
            ),
            (
                "executor prompt identity".to_string(),
                super::guardrails::executor_prompt().identity,
            ),
        ];
        for spec in team.worker_host_tools() {
            texts.push((format!("{} description", spec.name), spec.description.clone()));
            texts.push((format!("{} schema", spec.name), spec.parameters.to_string()));
        }
        for (label, text) in texts {
            for word in ["PowerShell", "Windows", "bash"] {
                assert!(!text.contains(word), "{label} names {word}: {text}");
            }
        }
        team.shutdown().await;
    })
    .await;
}

// --- plan 55ffe93e step 3: launched agents register themselves ---

/// Write the transcript of an agent the lead launched for `worker`: its
/// first user message says it runs on the worker's branch, as the
/// claude_agent prompt does. Returns the transcript path.
fn write_launched_transcript(
    projects: &tempfile::TempDir,
    worker: &WorkerRecord,
    agent_id: &str,
) -> std::path::PathBuf {
    let path = std::fs::canonicalize(projects.path())
        .expect("canonical projects folder")
        .join("D--proj")
        .join("session1")
        .join("subagents")
        .join(format!("agent-{agent_id}.jsonl"));
    let prompt = format!(
        "Your task is below.\nYou run in your own checkout of this project on branch {}; commit your work there.",
        worker.branch
    );
    let first = json!({"type": "user", "message": {"role": "user", "content": prompt}});
    write_agent_transcript(&path, &format!("{first}\n"));
    path
}

#[tokio::test]
async fn a_launched_agent_is_registered_without_team_agent_started() {
    crate::mnemo2::test_budget::within_budget("a_launched_agent_is_registered_without_team_agent_started", async move {
        let (fixture, projects, _transcript) = agent_watch_fixture("selfReg01").await;
        let team = &fixture.team;
        let mut notices = team.signals.subscribe();
        let worker = team.worker("selfReg01").await.expect("worker");
        assert!(super::agent_watch::waits_for_agent(&worker));
        let block = claude_agent_block(&worker).expect("the agent block");
        assert_eq!(
            block["instruction"],
            "Launch the Agent with this block; Mnemo registers it by itself and follows it to its end. team_agent_done is only for marking a failed run or giving a fuller report."
        );
        // Nothing launched yet: the sweep registers nothing and says nothing.
        team.sweep_launched_agents().await;
        assert!(team.worker("selfReg01").await.expect("worker").claude_agent_id.is_none());
        assert!(count_notices(&mut notices, "selfReg01").is_empty());

        // The lead launches the Agent and never calls team_agent_started.
        let transcript = write_launched_transcript(&projects, &worker, "found77");
        team.sweep_launched_agents().await;
        let worker = team.worker("selfReg01").await.expect("worker");
        assert_eq!(worker.claude_agent_id.as_deref(), Some("found77"));
        assert_eq!(
            worker.claude_agent_transcript.as_deref(),
            Some(transcript.to_string_lossy().as_ref())
        );
        assert_eq!(worker.status, WorkerStatus::Working);
        assert_eq!(
            count_notices(&mut notices, "selfReg01"),
            vec!["worker_id=selfReg01\nselfReg01: its Claude Code agent found77 was found and registered; no team_agent_started needed.".to_string()],
        );
        // Registered, the next sweep leaves it alone.
        team.sweep_launched_agents().await;
        assert!(count_notices(&mut notices, "selfReg01").is_empty());

        // The agent ends: the watcher finishes the worker with its report.
        append_agent_jsonl(&transcript, FINISHED_TRANSCRIPT);
        append_agent_jsonl(&transcript, FINISHED_HANDBACK);
        team.agent_watch_tick().await;
        let worker = team.worker("selfReg01").await.expect("worker");
        assert_eq!(worker.status, WorkerStatus::Completed, "{worker:?}");
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_launch_sweep_waits_for_an_attached_lead() {
    crate::mnemo2::test_budget::within_budget("the_launch_sweep_waits_for_an_attached_lead", async move {
        let (fixture, projects, _transcript) = agent_watch_fixture("selfReg02").await;
        let team = &fixture.team;
        let worker = team.worker("selfReg02").await.expect("worker");
        write_launched_transcript(&projects, &worker, "found78");
        assert!(team.detach_external_lead());
        team.sweep_launched_agents().await;
        assert!(team.worker("selfReg02").await.expect("worker").claude_agent_id.is_none());
        assert!(team.attach_external_lead());
        team.sweep_launched_agents().await;
        assert_eq!(
            team.worker("selfReg02").await.expect("worker").claude_agent_id.as_deref(),
            Some("found78")
        );
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn registering_the_same_agent_twice_is_a_no_op() {
    crate::mnemo2::test_budget::within_budget("registering_the_same_agent_twice_is_a_no_op", async move {
        let (fixture, projects, _transcript) = agent_watch_fixture("selfReg03").await;
        let team = &fixture.team;
        let worker = team.worker("selfReg03").await.expect("worker");
        // The sweep registers the agent first; the lead's call comes after.
        write_launched_transcript(&projects, &worker, "a1b2c3");
        team.sweep_launched_agents().await;
        let before = team.worker("selfReg03").await.expect("worker");
        assert_eq!(before.claude_agent_id.as_deref(), Some("a1b2c3"));
        let again = start_agent(team, "selfReg03", json!({})).await;
        assert!(again.success, "{}", again.output);
        assert!(
            again.output.contains("is already registered for selfReg03"),
            "{}",
            again.output
        );
        let after = team.worker("selfReg03").await.expect("worker");
        assert_eq!(after.claude_agent_id, before.claude_agent_id);
        assert_eq!(after.claude_agent_transcript, before.claude_agent_transcript);
        assert_eq!(after.status, before.status);
        assert_eq!(after.last_activity_ms, before.last_activity_ms, "no new activity");
        // A different agent while one is registered replaces it, as before.
        let other = team
            .handle_lead_host_tool(
                "team_agent_started",
                json!({"worker_id": "selfReg03", "agent_id": "other99"}),
            )
            .await;
        assert!(other.success, "{}", other.output);
        assert!(other.output.contains("Registered Claude Code agent other99"), "{}", other.output);
        assert_eq!(
            team.worker("selfReg03").await.expect("worker").claude_agent_id.as_deref(),
            Some("other99")
        );
        team.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_unfound_agent_is_reported_once_after_three_minutes() {
    crate::mnemo2::test_budget::within_budget("an_unfound_agent_is_reported_once_after_three_minutes", async move {
        let (fixture, _projects, _transcript) = agent_watch_fixture("selfReg04").await;
        let team = &fixture.team;
        let mut notices = team.signals.subscribe();
        let worker = team.worker("selfReg04").await.expect("worker");
        let since = super::agent_watch::agent_since_ms(&worker);
        let limit = super::agent_watch::UNFOUND_AGENT_MS;
        team.sweep_launched_agents_at(since + limit - 1).await;
        assert!(count_notices(&mut notices, "selfReg04").is_empty(), "not yet");
        team.sweep_launched_agents_at(since + limit).await;
        let unfound = count_notices(&mut notices, "selfReg04");
        assert_eq!(unfound.len(), 1, "{unfound:?}");
        assert!(
            unfound[0].contains("call team_agent_started with worker_id=selfReg04"),
            "{}",
            unfound[0]
        );
        team.sweep_launched_agents_at(since + limit + 60_000).await;
        team.sweep_launched_agents_at(since + 2 * limit).await;
        assert!(count_notices(&mut notices, "selfReg04").is_empty(), "once");
        assert!(team.worker("selfReg04").await.expect("worker").claude_agent_id.is_none());
        team.shutdown().await;
    })
    .await;
}

/// An agent dispatch starts the watcher: nothing else does when the lead
/// launches the agent without `isolation`, so the launch sweep would never
/// run and the agent would stay unregistered (plan 0b24b59d, step 2).
#[tokio::test]
async fn a_dispatched_agent_worker_starts_the_watch() {
    crate::mnemo2::test_budget::within_budget("a_dispatched_agent_worker_starts_the_watch", async move {
        let fixture = agent_fixture(
            RoutingMode::Off,
            None,
            false,
            "opus",
            vec!["test/scripted-difficult".into()],
        )
        .await;
        let team = &fixture.team;
        assert!(team.attach_external_lead());
        assert!(
            !team.agent_watch.running_for_test(),
            "no watcher runs before the dispatch"
        );
        let (worker, _) = team
            .dispatch_request(agent_dispatch_request(
                &fixture.plan_id,
                "implement the agent-tier handling",
                "watchStart01",
            ))
            .await
            .expect("the agent dispatch");
        assert!(worker.claude_agent.is_some(), "the dispatch took the agent tier");
        assert!(
            team.agent_watch.running_for_test(),
            "the agent dispatch started the watcher"
        );
        team.shutdown().await;
        assert!(
            !team.agent_watch.running_for_test(),
            "shutdown stops the watcher"
        );
    })
    .await;
}

/// An agent launched without `isolation` leaves no WorktreeCreate claim
/// behind: the launch sweep still finds it by the "on branch" line of its
/// prompt and registers it, so the worker never stalls awaiting its launch
/// (plan 0b24b59d, step 2).
#[tokio::test]
async fn an_agent_launched_without_isolation_is_found_by_the_sweep() {
    crate::mnemo2::test_budget::within_budget("an_agent_launched_without_isolation_is_found_by_the_sweep", async move {
        let (fixture, projects, _transcript) = agent_watch_fixture("noIso0001").await;
        let team = &fixture.team;
        assert!(
            team.agent_watch.running_for_test(),
            "the agent dispatch started the watcher"
        );
        let worker = team.worker("noIso0001").await.expect("worker");
        // No worktree claim registered it: only the prompt names its branch.
        let transcript = write_launched_transcript(&projects, &worker, "noIso77");
        team.sweep_launched_agents().await;
        let worker = team.worker("noIso0001").await.expect("worker");
        assert_eq!(worker.claude_agent_id.as_deref(), Some("noIso77"));
        assert_eq!(
            worker.claude_agent_transcript.as_deref(),
            Some(transcript.to_string_lossy().as_ref())
        );
        assert_eq!(worker.status, WorkerStatus::Working);
        team.shutdown().await;
    })
    .await;
}
